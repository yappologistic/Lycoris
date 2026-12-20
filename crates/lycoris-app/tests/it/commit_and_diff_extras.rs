//! Commit and diff extras, and patch files.
//!
//! - **Restore from a commit:** the diff of a commit restores the file as `git show` has it,
//!   in the index and the working tree; one Undo puts the local version back.
//! - **Line links:** "Copy link to this line" copies the blob URL with the full SHA; text
//!   copied from a diff has no `+`/`-` markers.
//! - **Patches:** a selection patch applies to the diff's old side (`git apply --check`);
//!   three commits copied as a patch apply with `git am` onto their parent (same tree)
//!   through "Apply patch…", and one Undo returns `HEAD` to the parent.
//! - **Diff tool:** "Open in diff tool" runs `git difftool` with the configured tool (a fake
//!   tool records what it was given); with none set it shows the setting.
//! - **Completion:** `#12`, `@ali` and `:tad` complete in the commit message from cached
//!   data with no request while typing; the emoji setting switches the inserted text.

use std::path::PathBuf;

use gpui::{Action, AppContext as _, Entity, TestAppContext, VisualTestContext};
use lycoris_app::history::{HistoryScreen, Show as ShowHistory};
use lycoris_app::settings_screen::{Page, SettingsScreen};
use lycoris_app::{AppState, DiffFile, DiffPane, DiffSource, Screen};
use lycoris_diff::LineSelection;
use lycoris_git::Oid;
use lycoris_store::{EmojiStyle, Settings};
use lycoris_ui::{TextPoint, TextSide};

use crate::pull_requests::{no_collaborators, no_rules};
use crate::support::{TestApp, active_model};

fn keys(cx: &mut VisualTestContext, keystrokes: &str) {
    cx.simulate_keystrokes(keystrokes);
    cx.run_until_parked();
}

fn dispatch(cx: &mut VisualTestContext, name: &str) {
    let action: Box<dyn Action> = cx.update(|_, cx| cx.build_action(name, None)).unwrap();
    cx.update(|window, cx| window.dispatch_action(action, cx));
    cx.run_until_parked();
}

/// Changes the settings as the Settings screen does.
fn set(cx: &mut VisualTestContext, change: impl FnOnce(&mut Settings)) {
    cx.update(|_, cx| {
        let settings = AppState::global(cx).settings.clone();
        settings.update(cx, |settings, cx| settings.update(change, cx));
    });
    cx.run_until_parked();
}

fn oid(app: &TestApp, rev: &str) -> Oid {
    app.repo().rev_parse(rev).trim().parse().unwrap()
}

fn clipboard(cx: &mut VisualTestContext) -> String {
    cx.read_from_clipboard()
        .and_then(|item| item.text())
        .expect("something was copied")
}

/// A pane in the app's window showing `file` of the fixture's repository.
fn pane(cx: &mut VisualTestContext, file: DiffFile) -> Entity<DiffPane> {
    let model = active_model(cx).expect("a repository is active");
    let pane = cx.update(|window, cx| cx.new(|cx| DiffPane::new(window, cx)));
    pane.update(cx, |pane, cx| pane.show(&model, file, cx));
    cx.run_until_parked();
    pane
}

fn open_history(app: &TestApp, cx: &mut VisualTestContext) -> Entity<HistoryScreen> {
    cx.dispatch_action(ShowHistory);
    cx.run_until_parked();
    app.shell
        .read_with(cx, |shell, _| shell.screen_view(Screen::History))
        .expect("the screen was built")
        .downcast::<HistoryScreen>()
        .expect("a history screen")
}

#[gpui::test]
fn restoring_a_commits_version_matches_git_show_and_one_undo_brings_back_the_local_file(
    cx: &mut TestAppContext,
) {
    let (app, cx) = TestApp::with_repo(
        "write notes.txt first\\n
         commit first
         write notes.txt second\\n
         commit second
         write notes.txt local\\n",
        cx,
    );
    let first = oid(&app, "HEAD~1");
    let (local, staged) = (
        app.repo().read("notes.txt"),
        app.repo().git(&["show", ":notes.txt"]),
    );
    let pane = pane(cx, DiffFile::new(DiffSource::Commit(first), "notes.txt"));
    assert!(pane.read_with(cx, DiffPane::can_restore_version));

    pane.update(cx, DiffPane::restore_version);
    cx.run_until_parked();
    let shown = app.repo().git(&["show", &format!("{first}:notes.txt")]);
    assert_eq!(app.repo().read("notes.txt"), shown.as_bytes());
    assert_eq!(app.repo().git(&["show", ":notes.txt"]), shown, "staged too");

    dispatch(cx, "undo::Undo");
    assert_eq!(app.repo().read("notes.txt"), local);
    assert_eq!(
        app.repo().git(&["show", ":notes.txt"]),
        staged,
        "the index is back as well"
    );
}

#[gpui::test]
fn a_local_diff_has_no_version_to_restore(cx: &mut TestAppContext) {
    let (_app, cx) = TestApp::with_repo(
        "write notes.txt first\\n
         commit first
         write notes.txt local\\n",
        cx,
    );
    let pane = pane(cx, DiffFile::new(DiffSource::Unstaged, "notes.txt"));
    assert!(!pane.read_with(cx, DiffPane::can_restore_version));
}

#[gpui::test]
fn copy_link_gives_the_blob_url_and_copied_text_has_no_markers(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write \"notes/read me.txt\" 1\\n2\\n3\\n4\\n5
         commit first
         write \"notes/read me.txt\" 1\\n2\\nthree\\n4\\n5
         commit second
         git remote add origin https://github.com/octo/repo.git",
        cx,
    );
    let history = open_history(&app, cx);
    let target = oid(&app, "HEAD");
    cx.update(|window, cx| {
        history.update(cx, |history, cx| history.select_commit(target, window, cx));
    });
    cx.run_until_parked();
    let pane = history.read_with(cx, HistoryScreen::diff_pane);
    pane.update(cx, |pane, cx| pane.go_to_line(3, cx));
    cx.run_until_parked();

    let more = cx
        .debug_bounds("diff-more")
        .expect("the diff header is drawn");
    cx.simulate_click(more.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    // "Copy link to this line" is just above "Open on GitHub at this line", the last entry.
    keys(cx, "end up enter");
    assert_eq!(
        clipboard(cx),
        format!("https://github.com/octo/repo/blob/{target}/notes/read%20me.txt#L3")
    );
    assert_eq!(cx.opened_url(), None, "copied, not opened");

    // Rows: hunk header, 1, 2, -3, +three, 4, 5. Select from the removed line to the added.
    let view = pane.read_with(cx, |pane, _| pane.view().clone());
    view.update(cx, |view, cx| {
        view.select_text(
            TextPoint { row: 3, offset: 0 },
            TextPoint { row: 4, offset: 5 },
            TextSide::Unified,
            cx,
        );
    });
    cx.update(|window, cx| {
        let focus = gpui::Focusable::focus_handle(view.read(cx), cx);
        focus.focus(window, cx);
    });
    keys(cx, "ctrl-c");
    assert_eq!(clipboard(cx), "3\nthree");
}

#[gpui::test]
fn a_selection_patch_applies_to_the_old_side(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write f.txt 1\\n2\\n3\\n4\\n5\\n6\\n7\\n8\\n9\\n10\\n11\\n12
         commit first
         write f.txt one\\n2\\n3\\n4\\n5\\n6\\n7\\n8\\n9\\n10\\n11\\ntwelve",
        cx,
    );
    let pane = pane(cx, DiffFile::new(DiffSource::Unstaged, "f.txt"));
    // Only the first hunk's lines.
    let view = pane.read_with(cx, |pane, _| pane.view().clone());
    view.update(cx, |view, cx| {
        let file = view.file().cloned().expect("the diff is shown");
        assert_eq!(file.hunks().len(), 2, "two separate changes");
        view.set_selection(&LineSelection::hunk(&file, 0), cx);
    });
    pane.update(cx, DiffPane::copy_selection_patch);
    let patch = clipboard(cx);
    let path = app.repo().home().join("selection.patch");
    std::fs::write(&path, &patch).unwrap();
    let path = path.to_str().unwrap();
    app.repo().git(&["apply", "--check", "--cached", path]);
    app.repo().git(&["apply", "--cached", path]);
    assert_eq!(
        app.repo().git(&["show", ":f.txt"]),
        "one\n2\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12\n",
        "only the selected change"
    );
}

#[gpui::test]
fn three_commits_copied_as_a_patch_apply_with_git_am_and_undo_returns_head(
    cx: &mut TestAppContext,
) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt base\\n
         commit base
         write a.txt one\\n
         commit One
         write b.txt two\\n
         commit Two
         write c.txt three\\n
         commit Three",
        cx,
    );
    let tree = app.repo().rev_parse("HEAD^{tree}");
    let base = app.repo().rev_parse("HEAD~3");
    let history = open_history(&app, cx);
    let (newest, oldest) = (oid(&app, "HEAD"), oid(&app, "HEAD~2"));
    cx.update(|window, cx| {
        history.update(cx, |history, cx| {
            history.select_range(newest, oldest, window, cx);
        });
    });
    cx.run_until_parked();
    assert_eq!(
        history.read_with(cx, HistoryScreen::selected_commits).len(),
        3
    );
    dispatch(cx, "patches::CopyAsPatch");
    let patch = clipboard(cx);
    assert_eq!(
        patch.matches("Subject: [PATCH").count(),
        3,
        "one mail per commit"
    );
    let file: PathBuf = app.repo().home().join("series.mbox");
    std::fs::write(&file, &patch).unwrap();

    app.repo().git(&["reset", "-q", "--hard", base.trim()]);
    dispatch(cx, "patches::ApplyPatch");
    assert!(cx.did_prompt_for_paths());
    cx.simulate_path_prompt_response(move |_| Some(vec![file]));
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("apply-patch-dialog").is_some(),
        "the preview shows before anything is written"
    );
    assert_eq!(app.repo().rev_parse("HEAD"), base, "nothing applied yet");
    keys(cx, "enter");
    assert_eq!(app.repo().rev_parse("HEAD^{tree}"), tree, "the same tree");
    assert_eq!(
        app.repo().git(&["log", "--format=%s", "-3"]),
        "Three\nTwo\nOne\n"
    );

    dispatch(cx, "undo::Undo");
    assert_eq!(
        app.repo().rev_parse("HEAD"),
        base,
        "one undo for the series"
    );
}

/// A mailbox refused for a local change to a file it touches offers "Stash and retry", as a
/// merge does: the retry applies the mailbox and puts the change back on top.
#[gpui::test]
fn a_mailbox_refused_for_local_changes_stashes_and_retries(cx: &mut TestAppContext) {
    // The mail changes the first line of a.txt; the local edit changes the last one.
    let (app, cx) = TestApp::with_repo(
        "write a.txt one\\ntwo\\nthree\ncommit first\nwrite a.txt ONE\\ntwo\\nthree\n\
         commit Upper",
        cx,
    );
    let base = app.repo().rev_parse("HEAD~1");
    let mail = app
        .repo()
        .git(&["format-patch", "--stdout", "HEAD~1..HEAD"]);
    let file: PathBuf = app.repo().home().join("upper.mbox");
    std::fs::write(&file, &mail).unwrap();
    app.repo().git(&["reset", "-q", "--hard", base.trim()]);
    app.repo().write("a.txt", "one\ntwo\nTHREE\n");
    let model = active_model(cx).unwrap();
    model.update(cx, |model, cx| {
        model.refresh(lycoris_state::RefreshScope::ALL, cx);
    });
    cx.run_until_parked();

    dispatch(cx, "patches::ApplyPatch");
    cx.simulate_path_prompt_response(move |_| Some(vec![file]));
    cx.run_until_parked();
    keys(cx, "enter");
    let banner = crate::operations::banners(cx)
        .pop()
        .expect("a banner names the file in the way");
    let retry =
        lycoris_state::NoticeAction::Custom(lycoris_app::operations::STASH_AND_RETRY.into());
    assert!(
        banner.actions.contains(&retry),
        "the banner offers the retry"
    );
    assert_eq!(app.repo().rev_parse("HEAD"), base, "nothing applied yet");

    crate::operations::press(&banner, &retry, cx);
    assert_eq!(
        app.repo().git(&["log", "--format=%s", "-1"]),
        "Upper\n",
        "the retry applied the mail"
    );
    assert_eq!(
        app.repo().read("a.txt"),
        b"ONE\ntwo\nTHREE\n",
        "the local change is back on top"
    );
}

#[gpui::test]
fn the_diff_tool_gets_the_commits_sides_and_unset_shows_the_setting(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write f.txt old\\n
         commit first
         write f.txt new\\n
         commit second",
        cx,
    );
    let out = app.repo().home().join("difftool.out");
    let command = format!(r#"cat "$LOCAL" "$REMOTE" > '{}'"#, out.display());
    app.repo().git(&["config", "difftool.fake.cmd", &command]);
    let pane = pane(
        cx,
        DiffFile::new(DiffSource::Commit(oid(&app, "HEAD")), "f.txt"),
    );

    set(cx, |settings| {
        settings.integrations.diff_tool = "fake".to_owned();
    });
    pane.update(cx, DiffPane::open_in_diff_tool);
    cx.run_until_parked();
    assert_eq!(
        std::fs::read_to_string(&out).unwrap(),
        format!(
            "{}{}",
            app.repo().git(&["show", "HEAD~1:f.txt"]),
            app.repo().git(&["show", "HEAD:f.txt"])
        ),
        "the commit's parent side, then its own"
    );

    set(cx, |settings| {
        settings.integrations.diff_tool = String::new();
    });
    pane.update(cx, DiffPane::open_in_diff_tool);
    cx.run_until_parked();
    assert_eq!(
        app.shell.read_with(cx, |shell, _| shell.screen()),
        Screen::Settings,
        "no tool set: the setting is shown instead"
    );
    let settings = app
        .shell
        .read_with(cx, |shell, _| shell.screen_view(Screen::Settings))
        .and_then(|view| view.downcast::<SettingsScreen>().ok())
        .expect("the Settings screen");
    assert_eq!(settings.read_with(cx, |screen, _| screen.page()), Page::Git);
}

/// `GET`s and `POST`s the transport has seen.
fn requests(transport: &lycoris_github::ReplayTransport) -> usize {
    transport.requests().len()
}

#[gpui::test]
fn the_commit_message_completes_issues_people_and_emoji_without_requests(cx: &mut TestAppContext) {
    let (repo, _bare) = crate::pull_requests::fixture(true);
    repo.write("c.txt", "change\n");
    let collaborators = crate::pull_requests::graphql(
        "AssignableUsers",
        serde_json::json!({ "owner": "ada", "name": "widgets", "search": "" }),
        serde_json::json!({ "repository": { "assignableUsers": { "nodes": [
            { "login": "alice", "databaseId": 7, "name": "Alice Liddell", "avatarUrl": "" }
        ] } } }),
    );
    let mut served = vec![crate::repositories::viewer(), collaborators, noreply_only()];
    served.extend(keys_of_ada(&[]));
    served.extend(crate::branches::quiet_followed_branch(
        "ada/widgets",
        "feature",
        &repo.rev_parse("feature"),
    ));
    let (app, transport, cx) = crate::repositories::open_app(Some(repo), &served, None, cx);
    let cache =
        crate::support::app_state(cx, |state, _| std::sync::Arc::clone(&state.github.cache));
    let id = match cache.repo_id("github.com", "ada", "widgets").unwrap() {
        Some(id) => id,
        None => cache
            .upsert_repo(&lycoris_store::CachedRepo {
                host: "github.com".to_owned(),
                owner: "ada".to_owned(),
                name: "widgets".to_owned(),
                node_id: None,
                json: "{}".to_owned(),
                synced_at: chrono::Utc::now(),
            })
            .unwrap(),
    };
    cache
        .upsert_issues(&[lycoris_store::CachedIssue {
            repo: id,
            number: 12,
            node_id: None,
            state: "open".to_owned(),
            state_reason: None,
            title: "Fetches back off too fast".to_owned(),
            author: None,
            updated_at: chrono::Utc::now(),
            list_json: "{}".to_owned(),
        }])
        .unwrap();
    crate::repositories::sign_in(cx);
    cx.run_until_parked();
    app.shell.update_in(cx, |shell, window, cx| {
        shell.navigate(Screen::Changes, window, cx);
    });
    cx.run_until_parked();
    dispatch(cx, "changes::StageAll");
    // The collaborators are read at idle once the commit box is used, not before.
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(5));
    cx.run_until_parked();
    let unused = requests(&transport);
    keys(cx, "ctrl-g");
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(5));
    cx.run_until_parked();
    assert!(
        requests(&transport) > unused,
        "focusing the message starts the reads (collaborators, account checks)"
    );
    let before = requests(&transport);

    cx.simulate_input("Fix #1");
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("commit-completion-0").is_some(),
        "#1 lists #12"
    );
    keys(cx, "tab");
    cx.simulate_input("thanks @ali");
    cx.run_until_parked();
    keys(cx, "enter");
    cx.simulate_input(":tad");
    cx.run_until_parked();
    keys(cx, "enter");
    assert_eq!(requests(&transport), before, "typing asks GitHub nothing");

    // Enter with the list closed goes on to the description, which inserts the character
    // once the setting says so.
    set(cx, |settings| settings.commit.emoji = EmojiStyle::Unicode);
    keys(cx, "enter");
    cx.simulate_input("Ship it :tad");
    cx.run_until_parked();
    keys(cx, "enter");
    keys(cx, "ctrl-enter");
    let message = app.repo().git(&["log", "-1", "--format=%B"]);
    let lines: Vec<&str> = message.lines().map(str::trim_end).collect();
    assert_eq!(
        lines.get(..3),
        Some(&["Fix #12 thanks @alice :tada:", "", "Ship it 🎉"][..]),
        "{message:?}"
    );
}

// The notes above the commit box.

/// `GET /user/emails`, answered with `status` and `body`.
fn emails(status: u16, body: serde_json::Value) -> String {
    crate::pull_requests::exchange(
        serde_json::json!({ "method": "GET", "url": "https://api.github.com/user/emails?per_page=100" }),
        status,
        body,
    )
}

/// ada's addresses (read once per account per run, whatever the repository's address): her
/// noreply one alone.
fn noreply_only() -> String {
    emails(
        200,
        serde_json::json!([
            { "email": "1+ada@users.noreply.github.com", "verified": true, "primary": true }
        ]),
    )
}

/// ada's public GPG and SSH signing keys: `ssh` lists the SSH ones' `key` lines.
fn keys_of_ada(ssh: &[&str]) -> [String; 2] {
    let ssh: Vec<serde_json::Value> = ssh
        .iter()
        .enumerate()
        .map(|(index, key)| serde_json::json!({ "id": index + 1, "key": key, "title": "laptop" }))
        .collect();
    [
        crate::pull_requests::get(
            "https://api.github.com/users/ada/gpg_keys?per_page=100",
            serde_json::json!([]),
        ),
        crate::pull_requests::get(
            "https://api.github.com/users/ada/ssh_signing_keys?per_page=100",
            serde_json::Value::Array(ssh),
        ),
    ]
}

/// The GitHub fixture repository on Changes with a staged file, signed in as ada, with the
/// commit message focused and after the idle wait that lets the account checks run. Serves
/// `exchanges` and what the branch indicator asks while it follows the pushed `feature`
/// (its pull requests and checks, none); the branch's rules and the collaborators the used
/// commit box reads are each test's to serve.
fn changes_with(
    exchanges: Vec<String>,
    setup: impl FnOnce(&lycoris_testkit::TestRepo),
    cx: &mut TestAppContext,
) -> (
    TestApp,
    std::sync::Arc<lycoris_github::ReplayTransport>,
    &mut VisualTestContext,
) {
    let (repo, _bare) = crate::pull_requests::fixture(true);
    repo.write("c.txt", "change\n");
    repo.git(&["add", "c.txt"]);
    setup(&repo);
    let mut served = vec![crate::repositories::viewer()];
    served.extend(crate::branches::quiet_branch(
        "ada/widgets",
        "feature",
        &repo.rev_parse("feature"),
    ));
    served.extend(exchanges);
    let (app, transport, cx) = crate::repositories::open_app(Some(repo), &served, None, cx);
    crate::repositories::sign_in(cx);
    cx.run_until_parked();
    app.shell.update_in(cx, |shell, window, cx| {
        shell.navigate(Screen::Changes, window, cx);
    });
    cx.run_until_parked();
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(5));
    cx.run_until_parked();
    assert_eq!(
        identity_requests(&transport),
        0,
        "nothing is asked before the commit box is used"
    );
    keys(cx, "ctrl-g");
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(5));
    cx.run_until_parked();
    (app, transport, cx)
}

fn identity_requests(transport: &lycoris_github::ReplayTransport) -> usize {
    transport
        .requests()
        .iter()
        .filter(|request| {
            let url = request.url().as_str();
            url.contains("/user/emails") || url.contains("_keys")
        })
        .count()
}

const SSH_KEY: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIGl5Y29yaXN0ZXN0a2V5MDAwMDAwMDAwMDAwMDAwMDA";

#[gpui::test]
fn an_address_github_does_not_know_gets_a_note_and_use_noreply_fixes_it(cx: &mut TestAppContext) {
    let [gpg, ssh] = keys_of_ada(&[]);
    let verified = serde_json::json!([
        { "email": "1+ada@users.noreply.github.com", "verified": true, "primary": true }
    ]);
    let served = vec![
        emails(200, verified),
        gpg,
        ssh,
        no_rules("feature"),
        no_collaborators(),
    ];
    let (app, transport, cx) = changes_with(served, |_| {}, cx);
    assert!(
        cx.debug_bounds("commit-note-attribution").is_some(),
        "ada@example.com is not among the account's verified addresses"
    );
    assert!(
        cx.debug_bounds("commit-note-signing").is_none(),
        "signing is off"
    );
    let asked = identity_requests(&transport);
    assert_eq!(asked, 3, "emails, GPG keys and SSH keys, once");

    let action = cx
        .debug_bounds("commit-note-attribution-use-address")
        .expect("the note offers the private address");
    cx.simulate_click(action.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    assert_eq!(
        app.repo().git(&["config", "--local", "user.email"]).trim(),
        "1+ada@users.noreply.github.com"
    );
    assert!(cx.debug_bounds("commit-note-attribution").is_none());

    // Committing, and coming back to the screen, asks GitHub nothing more.
    keys(cx, "ctrl-g");
    cx.simulate_input("Add c");
    keys(cx, "ctrl-enter");
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(5));
    cx.run_until_parked();
    assert_eq!(
        identity_requests(&transport),
        asked,
        "once per account per run"
    );
}

/// A token without `user:email` is refused the email list (403). That hides the attribution
/// check and nothing else: the keys are still read, and the signing check still speaks.
#[gpui::test]
fn a_token_without_the_email_scope_hides_the_attribution_check(cx: &mut TestAppContext) {
    let sign = |repo: &lycoris_testkit::TestRepo| {
        repo.git(&["config", "commit.gpgsign", "true"]);
        repo.git(&["config", "gpg.format", "ssh"]);
        repo.git(&["config", "user.signingKey", &format!("key::{SSH_KEY}")]);
    };
    let [gpg, ssh] = keys_of_ada(&[]);
    let refused = serde_json::json!({ "message": "Resource not accessible by integration" });
    let served = vec![
        emails(403, refused),
        gpg,
        ssh,
        no_rules("feature"),
        no_collaborators(),
    ];
    let (_app, transport, cx) = changes_with(served, sign, cx);
    assert_eq!(
        identity_requests(&transport),
        3,
        "the emails were asked for (and refused), and both key lists read"
    );
    assert!(
        cx.debug_bounds("commit-note-attribution").is_none(),
        "an address that cannot be checked gets no note"
    );
    assert!(
        cx.debug_bounds("commit-note-signing").is_some(),
        "the refused email list does not silence the key check"
    );
}

/// The repository signs with GPG key `key` (`user.signingKey` as written), from a noreply
/// address so only the signing check can speak; ada's account lists no keys.
fn signing_note_for_gpg_key(key: &'static str, cx: &mut TestAppContext) -> bool {
    let sign = move |repo: &lycoris_testkit::TestRepo| {
        repo.git(&["config", "commit.gpgsign", "true"]);
        repo.git(&["config", "user.signingKey", key]);
        repo.git(&["config", "user.email", "1+ada@users.noreply.github.com"]);
    };
    let [gpg, ssh] = keys_of_ada(&[]);
    let served = vec![
        noreply_only(),
        gpg,
        ssh,
        no_rules("feature"),
        no_collaborators(),
    ];
    let (_app, transport, cx) = changes_with(served, sign, cx);
    assert!(
        identity_requests(&transport) >= 2,
        "the account's keys were read"
    );
    cx.debug_bounds("commit-note-signing").is_some()
}

/// A GPG key configured by email address is gpg's to resolve: the account's key list cannot
/// be compared with it, so no "Unverified" note is shown (it would be wrong whenever the key
/// behind that address is on the account).
#[gpui::test]
fn a_gpg_key_named_by_email_gets_no_unverified_note(cx: &mut TestAppContext) {
    assert!(!signing_note_for_gpg_key("ada@example.com", cx));
}

/// The same for a short key id: eight digits name no key for certain.
#[gpui::test]
fn a_gpg_key_named_by_short_id_gets_no_unverified_note(cx: &mut TestAppContext) {
    assert!(!signing_note_for_gpg_key("0x5BA0D270", cx));
}

/// A long id the account does not list is what the note is for.
#[gpui::test]
fn a_gpg_key_id_missing_from_the_account_says_github_shows_unverified(cx: &mut TestAppContext) {
    assert!(signing_note_for_gpg_key("0x1111222233334444", cx));
}

#[gpui::test]
fn a_signing_key_missing_from_the_account_says_github_shows_unverified(cx: &mut TestAppContext) {
    let sign = |repo: &lycoris_testkit::TestRepo| {
        repo.git(&["config", "commit.gpgsign", "true"]);
        repo.git(&["config", "gpg.format", "ssh"]);
        repo.git(&["config", "user.signingKey", &format!("key::{SSH_KEY}")]);
        repo.git(&["config", "user.email", "1+ada@users.noreply.github.com"]);
    };
    let [gpg, ssh] = keys_of_ada(&[]);
    let served = vec![
        noreply_only(),
        gpg,
        ssh,
        no_rules("feature"),
        no_collaborators(),
    ];
    let (_app, _transport, cx) = changes_with(served, sign, cx);
    assert!(cx.debug_bounds("commit-note-signing").is_some());
    assert!(
        cx.debug_bounds("commit-note-attribution").is_none(),
        "a noreply address always passes"
    );
}

#[gpui::test]
fn a_signing_key_the_account_lists_needs_no_note(cx: &mut TestAppContext) {
    let sign = |repo: &lycoris_testkit::TestRepo| {
        repo.git(&["config", "commit.gpgsign", "true"]);
        repo.git(&["config", "gpg.format", "ssh"]);
        repo.git(&["config", "user.signingKey", &format!("key::{SSH_KEY}")]);
    };
    let [gpg, ssh] = keys_of_ada(&[SSH_KEY]);
    let served = vec![
        noreply_only(),
        gpg,
        ssh,
        no_rules("feature"),
        no_collaborators(),
    ];
    let (_app, _transport, cx) = changes_with(served, sign, cx);
    assert!(cx.debug_bounds("commit-note-signing").is_none());
}

#[gpui::test]
fn a_file_over_100_mb_blocks_the_commit_until_it_leaves_it(cx: &mut TestAppContext) {
    let repo = lycoris_testkit::TestRepo::script("write a.txt one\ncommit first");
    repo.git(&[
        "remote",
        "add",
        "origin",
        "https://github.com/ada/widgets.git",
    ]);
    let file = std::fs::File::create(repo.path().join("big.bin")).unwrap();
    // Sparse: 101 MiB on paper, a few blocks on disk.
    file.set_len(101 * 1024 * 1024).unwrap();
    drop(file);
    repo.git(&["add", "big.bin"]);
    let (app, cx) = TestApp::with(repo, cx);
    app.shell.update_in(cx, |shell, window, cx| {
        shell.navigate(Screen::Changes, window, cx);
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("commit-note-large-files").is_some());
    let head = app.repo().rev_parse("HEAD");
    keys(cx, "ctrl-g");
    cx.simulate_input("Add the data");
    keys(cx, "ctrl-enter");
    assert_eq!(
        app.repo().rev_parse("HEAD"),
        head,
        "the note blocks the commit"
    );

    let changes = changes_screen(&app, cx);
    let labels: Vec<Vec<String>> = changes
        .update(cx, |changes, cx| changes.commit_notes(cx))
        .into_iter()
        .map(|(_, actions)| actions)
        .collect();
    assert_eq!(
        labels,
        [["Track with LFS", "Unstage"]],
        "the way out is named as every other unstage is"
    );
    let remove = cx
        .debug_bounds("commit-note-large-files-remove-large")
        .expect("the note offers to leave the file out");
    cx.simulate_click(remove.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    assert_eq!(app.repo().git(&["diff", "--cached", "--name-only"]), "");
    assert!(cx.debug_bounds("commit-note-large-files").is_none());

    // It is an unstage like any other: recorded, so Ctrl+Z (from the list, where it is not
    // the message's own undo) stages the file again and the note is back.
    let row = cx
        .debug_bounds("changes-row-big.bin")
        .expect("the file is listed, unstaged");
    cx.simulate_click(row.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    keys(cx, "ctrl-z");
    assert_eq!(
        app.repo().git(&["diff", "--cached", "--name-only"]),
        "big.bin\n",
        "Ctrl+Z takes the unstage back"
    );
    assert!(cx.debug_bounds("commit-note-large-files").is_some());
}

// Built earlier (the template test is `changes::commit_template_fills_the_description`);
// this proves the recall.

/// Alt+↑ in an empty message brings back the last commit's message, whole; pressed again it
/// walks further back.
#[gpui::test]
fn alt_up_recalls_earlier_commit_messages_one_at_a_time(cx: &mut TestAppContext) {
    let repo = lycoris_testkit::TestRepo::script("write a.txt one\ncommit init");
    repo.write("a.txt", "two\n");
    repo.git(&["commit", "-am", "Spin the widget", "-m", "It was too slow."]);
    repo.write("a.txt", "three\n");
    repo.git(&["add", "a.txt"]);
    let (app, cx) = TestApp::with(repo, cx);
    app.shell.update_in(cx, |shell, window, cx| {
        shell.navigate(Screen::Changes, window, cx);
    });
    cx.run_until_parked();
    keys(cx, "ctrl-g alt-up");
    keys(cx, "ctrl-enter");
    assert_eq!(
        app.repo().git(&["log", "-1", "--format=%B"]).trim_end(),
        "Spin the widget\n\nIt was too slow."
    );

    app.repo().write("a.txt", "four\n");
    app.repo().git(&["add", "a.txt"]);
    cx.run_until_parked();
    keys(cx, "ctrl-g alt-up alt-up");
    keys(cx, "ctrl-enter");
    assert_eq!(
        app.repo().git(&["log", "-1", "--format=%B"]).trim_end(),
        "Spin the widget\n\nIt was too slow.",
        "the second press goes one further back: the commit before the last"
    );
}

/// From Changes: the file menu's "Restore from commit…" lists the commits that changed
/// the file, newest first; typing narrows them and Enter restores the chosen version.
#[gpui::test]
fn restore_from_commit_picks_a_version_from_the_files_history(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt one\ncommit first\nwrite a.txt two\ncommit Second\nwrite b.txt bee\ncommit Third\nwrite a.txt three",
        cx,
    );
    let row = cx
        .debug_bounds("changes-row-a.txt")
        .expect("the row is drawn");
    cx.simulate_mouse_down(
        row.center(),
        gpui::MouseButton::Right,
        gpui::Modifiers::none(),
    );
    cx.simulate_mouse_up(
        row.center(),
        gpui::MouseButton::Right,
        gpui::Modifiers::none(),
    );
    cx.run_until_parked();
    // From the bottom: Stash file (Stash staged changes is disabled), Blame, File history,
    // Apply patch…, then Restore from commit….
    keys(cx, "end up up up up enter");
    let rows = [
        "restore-picker-row-0",
        "restore-picker-row-1",
        "restore-picker-row-2",
    ]
    .map(|row| cx.debug_bounds(row).is_some());
    assert_eq!(rows, [true, true, false], "Third did not change a.txt");

    cx.simulate_input("first");
    cx.run_until_parked();
    assert!(cx.debug_bounds("restore-picker-row-1").is_none());
    keys(cx, "enter");
    assert_eq!(
        std::fs::read_to_string(app.repo().path().join("a.txt")).unwrap(),
        app.repo().git(&["show", "HEAD~2:a.txt"])
    );
    assert_eq!(
        app.repo().git(&["diff", "--cached", "--name-only"]).trim(),
        "a.txt"
    );
}

/// A co-author whose address no commit of the repository's history has is marked
/// "Unknown user" and noted above the commit box, once GitHub's collaborators are known.
#[gpui::test]
fn a_co_author_github_does_not_know_is_marked_and_noted(cx: &mut TestAppContext) {
    let [gpg, ssh] = keys_of_ada(&[]);
    let verified = serde_json::json!([
        { "email": "1+ada@users.noreply.github.com", "verified": true, "primary": true }
    ]);
    let collaborators = crate::pull_requests::graphql(
        "AssignableUsers",
        serde_json::json!({ "owner": "ada", "name": "widgets", "search": "" }),
        serde_json::json!({ "repository": { "assignableUsers": { "nodes": [
            { "login": "alice", "databaseId": 7, "name": "Alice Liddell", "avatarUrl": "" }
        ] } } }),
    );
    let noreply = |repo: &lycoris_testkit::TestRepo| {
        repo.git(&["config", "user.email", "1+ada@users.noreply.github.com"]);
    };
    let (_app, _transport, cx) = changes_with(
        vec![
            emails(200, verified),
            gpg,
            ssh,
            collaborators,
            no_rules("feature"),
        ],
        noreply,
        cx,
    );
    assert!(cx.debug_bounds("commit-note-co-authors").is_none());
    let button = cx
        .debug_bounds("co-authors-button")
        .expect("the co-authors button is drawn");
    cx.simulate_click(button.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    cx.simulate_input("Bob <bob@example.org>");
    keys(cx, "enter escape");
    assert!(
        cx.debug_bounds("commit-note-co-authors").is_some(),
        "bob@example.org is in no commit of the repository"
    );
}

/// Without GitHub: a repository with no GitHub remote may hold a file over 100 MB
/// (nothing will refuse it), so the note only warns and the commit goes through.
#[gpui::test]
fn a_file_over_100_mb_only_warns_without_a_github_remote(cx: &mut TestAppContext) {
    let repo = lycoris_testkit::TestRepo::script("write a.txt one\ncommit first");
    repo.git(&[
        "remote",
        "add",
        "origin",
        "https://git.example.org/ada/widgets.git",
    ]);
    let file = std::fs::File::create(repo.path().join("big.bin")).unwrap();
    // Sparse: 101 MiB on paper, a few blocks on disk.
    file.set_len(101 * 1024 * 1024).unwrap();
    drop(file);
    repo.git(&["add", "big.bin"]);
    let (app, cx) = TestApp::with(repo, cx);
    app.shell.update_in(cx, |shell, window, cx| {
        shell.navigate(Screen::Changes, window, cx);
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("commit-note-large-files").is_some(),
        "the note still says what GitHub would do"
    );
    let head = app.repo().rev_parse("HEAD");
    keys(cx, "ctrl-g");
    cx.simulate_input("Add the data");
    keys(cx, "ctrl-enter");
    assert_ne!(
        app.repo().rev_parse("HEAD"),
        head,
        "the commit is not blocked"
    );
    assert_eq!(
        app.repo()
            .git(&["show", "--name-only", "--format=", "HEAD"])
            .trim(),
        "big.bin"
    );
}

/// Speed: fifty commits are formatted on a background thread; the clipboard holds
/// the whole series once git is done, oldest first, and the UI thread only posts the result.
#[gpui::test]
fn fifty_commits_copied_as_a_patch_arrive_whole_and_in_order(cx: &mut TestAppContext) {
    let script: String = std::iter::once("write a.txt 0\ncommit base\n".to_owned())
        .chain((1..=50).map(|n| format!("write a.txt {n}\ncommit Change {n}\n")))
        .collect();
    let (app, cx) = TestApp::with_repo(&script, cx);
    let history = open_history(&app, cx);
    let (newest, oldest) = (oid(&app, "HEAD"), oid(&app, "HEAD~49"));
    cx.update(|window, cx| {
        history.update(cx, |history, cx| {
            history.select_range(newest, oldest, window, cx);
        });
    });
    cx.run_until_parked();
    dispatch(cx, "patches::CopyAsPatch");
    let patch = clipboard(cx);
    let subjects: Vec<&str> = patch
        .lines()
        .filter_map(|line| line.strip_prefix("Subject: "))
        .collect();
    assert_eq!(subjects.len(), 50);
    assert_eq!(subjects.first(), Some(&"[PATCH 01/50] Change 1"));
    assert_eq!(subjects.last(), Some(&"[PATCH 50/50] Change 50"));
}

// ---- What the package left unproven ----

/// Runs the palette command whose name starts with `label`, typed into the palette.
fn palette(cx: &mut VisualTestContext, label: &str) {
    keys(cx, "ctrl-k");
    cx.simulate_input(label);
    cx.run_until_parked();
    keys(cx, "enter");
}

fn notice_titles(cx: &mut VisualTestContext) -> Vec<String> {
    crate::support::notices(cx).read_with(cx, |notices, _| {
        notices
            .notices()
            .iter()
            .map(|notice| notice.title.to_string())
            .collect()
    })
}

/// "Save as patch…": the palette command asks where to save History's selected
/// commits, starting in the repository's folder, and writes exactly what
/// `git format-patch --stdout` gives for them; `git am` of that file onto their parent
/// rebuilds the same tree. A dismissed dialog writes nothing.
#[gpui::test]
fn save_as_patch_writes_the_selected_commits_and_git_am_rebuilds_them(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt base\\n
         commit base
         write a.txt one\\n
         commit One
         write b.txt two\\n
         commit Two",
        cx,
    );
    let history = open_history(&app, cx);
    let (newest, oldest) = (oid(&app, "HEAD"), oid(&app, "HEAD~1"));
    cx.update(|window, cx| {
        history.update(cx, |history, cx| {
            history.select_range(newest, oldest, window, cx);
        });
    });
    cx.run_until_parked();
    let target: PathBuf = app.repo().home().join("series.patch");

    palette(cx, "Save as patch");
    assert!(cx.did_prompt_for_new_path(), "the save dialog opened");
    cx.simulate_new_path_selection(|_| None);
    cx.run_until_parked();
    assert!(!target.exists(), "dismissed: nothing is written");

    palette(cx, "Save as patch");
    let chosen = target.clone();
    let mut started_in = None;
    cx.simulate_new_path_selection(|folder| {
        started_in = Some(folder.to_path_buf());
        Some(chosen)
    });
    cx.run_until_parked();
    assert_eq!(
        started_in.as_deref(),
        Some(app.repo().path()),
        "the dialog starts in the repository"
    );
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        app.repo()
            .git(&["format-patch", "--stdout", "HEAD~2..HEAD"]),
        "the file is git's own mailbox of the two commits, oldest first"
    );
    assert!(
        notice_titles(cx).contains(&"Saved 2 commits to series.patch".to_owned()),
        "{:?}",
        notice_titles(cx)
    );

    let tree = app.repo().rev_parse("HEAD^{tree}");
    app.repo()
        .git(&["switch", "-q", "-c", "replayed", "HEAD~2"]);
    app.repo().git(&["am", "-q", target.to_str().unwrap()]);
    assert_eq!(app.repo().rev_parse("replayed^{tree}"), tree);
    assert_eq!(
        app.repo().git(&["log", "--format=%s", "HEAD~2..HEAD"]),
        "Two\nOne\n"
    );
}

/// A merge commit has no patch of its own. Selecting one alone copies nothing and saves no
/// file, and says so: it must not hand over the patch of some other commit, nor write an
/// empty file and call it saved.
#[gpui::test]
fn a_merge_commit_alone_is_neither_copied_nor_saved_as_a_patch(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt one
         commit base
         branch topic
         write b.txt bee
         commit on main
         switch topic
         write c.txt sea
         commit on topic
         switch main
         git merge -q --no-edit topic",
        cx,
    );
    let history = open_history(&app, cx);
    let merge = oid(&app, "HEAD");
    cx.update(|window, cx| {
        history.update(cx, |history, cx| history.select_commit(merge, window, cx));
    });
    cx.run_until_parked();

    dispatch(cx, "patches::CopyAsPatch");
    assert!(
        cx.read_from_clipboard().is_none(),
        "nothing was copied: {:?}",
        cx.read_from_clipboard().and_then(|item| item.text())
    );
    let target: PathBuf = app.repo().home().join("merge.patch");
    dispatch(cx, "patches::SaveAsPatch");
    let chosen = target.clone();
    cx.simulate_new_path_selection(|_| Some(chosen));
    cx.run_until_parked();
    assert!(!target.exists(), "no file for a selection without a patch");
    let titles = notice_titles(cx);
    assert!(
        titles.contains(&"Merge commits have no patch; nothing was copied".to_owned())
            && titles.contains(&"Merge commits have no patch; nothing was saved".to_owned()),
        "{titles:?}"
    );
}

/// From History: "Restore file from this commit" writes the file the diff shows as
/// the selected commit has it, over staged and unstaged work, and one Undo brings both back.
/// Before a commit is selected there is no version to restore and nothing is written.
#[gpui::test]
fn history_restores_the_shown_file_and_undo_brings_the_local_work_back(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write notes.txt first\\n
         commit first
         write notes.txt second\\n
         commit second
         write notes.txt staged\\n
         git add notes.txt
         write notes.txt local\\n",
        cx,
    );
    let first = oid(&app, "HEAD~1");
    let (local, staged) = (
        app.repo().read("notes.txt"),
        app.repo().git(&["show", ":notes.txt"]),
    );
    assert_ne!(local, staged.as_bytes(), "staged and unstaged work differ");

    // Before History was ever shown, the command has no diff to read.
    palette(cx, "Restore file from this commit");
    assert_eq!(app.repo().read("notes.txt"), local);

    let history = open_history(&app, cx);
    cx.update(|window, cx| {
        history.update(cx, |history, cx| history.select_commit(first, window, cx));
    });
    cx.run_until_parked();
    palette(cx, "Restore file from this commit");
    let shown = app.repo().git(&["show", &format!("{first}:notes.txt")]);
    assert_eq!(app.repo().read("notes.txt"), shown.as_bytes());
    assert_eq!(app.repo().git(&["show", ":notes.txt"]), shown, "staged too");
    let restored = format!("Restored notes.txt from {}", first.short(7));
    assert!(
        notice_titles(cx).contains(&restored),
        "{:?}",
        notice_titles(cx)
    );

    dispatch(cx, "undo::Undo");
    assert_eq!(app.repo().read("notes.txt"), local, "the unstaged work");
    assert_eq!(
        app.repo().git(&["show", ":notes.txt"]),
        staged,
        "and what was staged"
    );
}

/// Over staged work: a mailbox is refused before `git am` starts. git would refuse it
/// too, but only after setting its operation up, and "Continue" from there commits the staged
/// work under the patch's message.
#[gpui::test]
fn applying_a_mailbox_over_staged_changes_starts_nothing(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt base\\n
         commit base
         write a.txt one\\n
         commit One",
        cx,
    );
    let file: PathBuf = app.repo().home().join("one.mbox");
    std::fs::write(&file, app.repo().git(&["format-patch", "--stdout", "-1"])).unwrap();
    app.repo().git(&["reset", "-q", "--hard", "HEAD~1"]);
    app.repo().write("b.txt", "staged work\n");
    app.repo().git(&["add", "b.txt"]);
    let head = app.repo().rev_parse("HEAD");
    cx.update(|_, cx| {
        let model = active_model_of(cx);
        model.update(cx, |model, cx| {
            model.refresh(lycoris_state::RefreshScope::ALL, cx);
        });
    });
    cx.run_until_parked();

    dispatch(cx, "patches::ApplyPatch");
    cx.simulate_path_prompt_response(move |_| Some(vec![file]));
    cx.run_until_parked();
    keys(cx, "enter");
    assert_eq!(app.repo().rev_parse("HEAD"), head, "nothing was applied");
    assert_eq!(
        app.repo().git(&["status", "--porcelain"]),
        "A  b.txt\n",
        "the staged work is as it was"
    );
    assert!(
        !app.repo().path().join(".git/rebase-apply").exists(),
        "no `am` is left in progress"
    );
}

fn active_model_of(cx: &mut gpui::App) -> Entity<lycoris_state::RepositoryModel> {
    AppState::global(cx)
        .workspace
        .read(cx)
        .active(cx)
        .cloned()
        .expect("a repository is active")
}

/// The Changes screen of the app's window.
fn changes_screen(
    app: &TestApp,
    cx: &mut VisualTestContext,
) -> Entity<lycoris_app::changes::Changes> {
    app.shell.update_in(cx, |shell, window, cx| {
        shell.navigate(Screen::Changes, window, cx);
    });
    cx.run_until_parked();
    app.shell
        .read_with(cx, |shell, _| shell.screen_view(Screen::Changes))
        .expect("the screen was built")
        .downcast::<lycoris_app::changes::Changes>()
        .expect("the Changes screen")
}

/// Frame rule of the commit notes: they never hold up the commit button. With one file
/// staged and a summary written the button is enabled; staging a 101 MiB file as well starts
/// the size check off the UI thread, and at every step until its note lands the button is
/// still enabled. Only the finished note blocks, with its sentence as the reason.
///
/// Stepped one task at a time (`run_until_parked` would run the measuring to its end): a
/// button that waited for the measuring would show as disabled in one of the steps.
#[gpui::test(iterations = 4)]
fn the_commit_button_stays_enabled_while_staged_files_are_measured(cx: &mut TestAppContext) {
    let repo = lycoris_testkit::TestRepo::script("write a.txt one\ncommit first\nwrite a.txt two");
    repo.git(&[
        "remote",
        "add",
        "origin",
        "https://github.com/ada/widgets.git",
    ]);
    repo.git(&["add", "a.txt"]);
    let file = std::fs::File::create(repo.path().join("big.bin")).unwrap();
    // Sparse: 101 MiB on paper, a few blocks on disk.
    file.set_len(101 * 1024 * 1024).unwrap();
    drop(file);
    let (app, cx) = TestApp::with(repo, cx);
    let screen = changes_screen(&app, cx);
    keys(cx, "ctrl-g");
    cx.simulate_input("Add the data");
    cx.run_until_parked();
    let state = |cx: &mut VisualTestContext| {
        screen.read_with(cx, |screen, cx| {
            (
                screen.commit_blocked(cx).map(|reason| reason.to_string()),
                screen.is_measuring_staged_files(cx),
            )
        })
    };
    assert_eq!(state(cx), (None, false), "a.txt is staged: ready to commit");

    // Not `dispatch`, which runs every task (the measuring too) before it returns.
    let stage: Box<dyn Action> = cx
        .update(|_, cx| cx.build_action("changes::StageAll", None))
        .unwrap();
    cx.update(|window, cx| window.dispatch_action(stage, cx));
    let mut enabled_while_measuring = 0;
    loop {
        let (blocked, measuring) = state(cx);
        match blocked {
            None if measuring => enabled_while_measuring += 1,
            None => {}
            Some(reason) => assert!(
                reason.contains("100 MB"),
                "nothing but the finished note may disable the button: {reason:?} (measuring: {measuring})"
            ),
        }
        if !cx.executor().tick() {
            break;
        }
    }
    assert!(
        enabled_while_measuring > 0,
        "the size check ran while the button was enabled"
    );

    cx.run_until_parked();
    assert!(cx.debug_bounds("commit-note-large-files").is_some());
    let (blocked, measuring) = state(cx);
    assert!(!measuring);
    assert!(
        blocked.is_some_and(|reason| reason.contains("100 MB")),
        "the finished note blocks, with its sentence as the reason"
    );
}

/// Crash guard: the message can be replaced under an open completion list (a
/// commit clears it). The list closes with the text it was made for, and Enter afterwards
/// accepts nothing: it used to cut the old word's range out of the new, shorter text.
#[gpui::test]
fn a_completion_list_closes_when_the_commit_clears_the_message(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first\nwrite a.txt two", cx);
    let screen = changes_screen(&app, cx);
    dispatch(cx, "changes::StageAll");
    keys(cx, "ctrl-g");
    cx.simulate_input("Ship :tad");
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("commit-completion-0").is_some(),
        ":tad lists :tada:"
    );
    keys(cx, "ctrl-enter");
    assert_eq!(
        app.repo().git(&["log", "-1", "--format=%s"]).trim_end(),
        "Ship :tad",
        "Ctrl+Enter commits the message as typed"
    );
    assert!(
        cx.debug_bounds("commit-completion-0").is_none(),
        "the list belonged to the message that is gone"
    );
    keys(cx, "enter tab");
    assert_eq!(
        screen.read_with(cx, |screen, cx| screen
            .commit_blocked(cx)
            .map(|reason| reason.to_string())),
        Some("Nothing staged".to_owned())
    );
    assert_eq!(
        app.repo().git(&["log", "-1", "--format=%s"]).trim_end(),
        "Ship :tad"
    );
}

/// With text that is not ASCII before the word: the replaced range is counted in
/// UTF-16 for the text field, so letters of two bytes and an emoji outside the basic plane
/// must not shift it.
#[gpui::test]
fn completion_replaces_the_right_range_after_non_ascii_text(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first\nwrite a.txt two", cx);
    changes_screen(&app, cx);
    dispatch(cx, "changes::StageAll");
    keys(cx, "ctrl-g");
    cx.simulate_input("\u{1f389} Gr\u{f6}\u{df}e :tad");
    cx.run_until_parked();
    keys(cx, "enter");
    cx.simulate_input("na\u{ef}ve");
    cx.run_until_parked();
    // Enter with the list closed goes on to the description.
    keys(cx, "enter");
    cx.simulate_input("\u{65e5}\u{672c}\u{8a9e} :tad");
    cx.run_until_parked();
    keys(cx, "enter");
    keys(cx, "ctrl-enter");
    let message = app.repo().git(&["log", "-1", "--format=%B"]);
    let lines: Vec<&str> = message.lines().map(str::trim_end).collect();
    assert_eq!(
        lines.get(..3),
        Some(
            &[
                "\u{1f389} Gr\u{f6}\u{df}e :tada: na\u{ef}ve",
                "",
                "\u{65e5}\u{672c}\u{8a9e} :tada:"
            ][..]
        ),
        "{message:?}"
    );
}

// With the account the checks are about.

const HUBOT_TOKEN: &str = "ghp_FAKEhubotidentitytoken";
const OCTOCAT_TOKEN: &str = "ghp_FAKEoctocatidentitytoken";

/// What GitHub answers `token`'s account `login` (numeric id `id`): its profile, an email
/// list holding only its noreply address, and no signing keys.
fn account_exchanges(token: &str, login: &str, id: u64) -> Vec<serde_json::Value> {
    let authorized = |url: String| {
        serde_json::json!({
            "method": "GET",
            "url": url,
            "headers": { "authorization": format!("Bearer {token}") }
        })
    };
    let answer = |request: serde_json::Value, body: serde_json::Value| {
        serde_json::json!({
            "request": request,
            "response": {
                "status": 200,
                "headers": { "x-oauth-scopes": "repo, read:org, user:email" },
                "body": body
            }
        })
    };
    vec![
        answer(
            authorized("https://api.github.com/user".to_owned()),
            serde_json::json!({ "login": login, "id": id, "name": null, "avatar_url": "" }),
        ),
        answer(
            authorized("https://api.github.com/user/emails?per_page=100".to_owned()),
            serde_json::json!([{
                "email": format!("{id}+{login}@users.noreply.github.com"),
                "verified": true,
                "primary": true
            }]),
        ),
        answer(
            authorized(format!(
                "https://api.github.com/users/{login}/gpg_keys?per_page=100"
            )),
            serde_json::json!([]),
        ),
        answer(
            authorized(format!(
                "https://api.github.com/users/{login}/ssh_signing_keys?per_page=100"
            )),
            serde_json::json!([]),
        ),
    ]
}

/// Two clones of one GitHub repository, bound to different accounts: each pushes as its
/// own, so the attribution note in each is about its own account, and "Use <address>"
/// writes that account's noreply address. Looked up by the remote alone, both clones would
/// be checked against whichever was bound first, and the other would be handed the wrong
/// account's address.
#[gpui::test]
fn each_clone_is_checked_against_the_account_it_is_bound_to(cx: &mut TestAppContext) {
    use lycoris_store::{AccountKey, MemoryStore, SecretStore as _, StoredToken};

    let clone = || {
        let repo = lycoris_testkit::TestRepo::script("write a.txt one\ncommit first");
        repo.git(&[
            "remote",
            "add",
            "origin",
            "https://github.com/ada/widgets.git",
        ]);
        repo.git(&["config", "user.email", "dev@workstation.example"]);
        repo.write("c.txt", "change\n");
        repo.git(&["add", "c.txt"]);
        repo
    };
    let (first, second) = (clone(), clone());
    let (hubot, octocat) = (
        AccountKey::new("github.com", "hubot"),
        AccountKey::new("github.com", "octocat"),
    );
    let secrets = std::sync::Arc::new(MemoryStore::new());
    secrets
        .set(&hubot, &StoredToken::new(HUBOT_TOKEN.to_owned()))
        .unwrap();
    secrets
        .set(&octocat, &StoredToken::new(OCTOCAT_TOKEN.to_owned()))
        .unwrap();
    let mut exchanges = account_exchanges(HUBOT_TOKEN, "hubot", 1);
    exchanges.extend(account_exchanges(OCTOCAT_TOKEN, "octocat", 2));
    // The host's default account polls the one Inbox; the commit box in use
    // reads ada/widgets' collaborators once (the two clones share the repository).
    exchanges.push(serde_json::from_str(&crate::repositories::quiet_inbox()).unwrap());
    exchanges.push(serde_json::from_str(&no_collaborators()).unwrap());
    let scenario = serde_json::json!({ "exchanges": exchanges });
    let transport = std::sync::Arc::new(
        lycoris_github::ReplayTransport::from_json(&scenario.to_string()).unwrap(),
    );

    let dirs = crate::support::Dirs::new();
    let paths = dirs.paths.clone();
    let home = second.home().to_owned();
    let for_app = transport.clone();
    let (first_id, second_id) = cx.update(|cx| {
        let mut services = crate::support::test_services(Some(paths), Some(&home), cx);
        services.secrets = secrets;
        services.transport = for_app;
        let now = chrono::Utc::now();
        let first_id = services.data.add_repo(first.path(), now).unwrap();
        let second_id = services.data.add_repo(second.path(), now).unwrap();
        // The second clone is the one opened last: it is active at start.
        services.data.mark_opened(second_id, now).unwrap();
        lycoris_app::init(services, cx);
        (first_id, second_id)
    });
    let (shell, cx) = cx.add_window_view(lycoris_app::Shell::new);
    cx.run_until_parked();
    cx.update(|_, cx| {
        let workspace = AppState::global(cx).workspace.clone();
        workspace.update(cx, |workspace, cx| {
            workspace
                .bind_account(first_id, Some(hubot.clone()), cx)
                .detach();
            workspace
                .bind_account(second_id, Some(octocat.clone()), cx)
                .detach();
        });
    });
    cx.run_until_parked();
    shell.update_in(cx, |shell, window, cx| {
        shell.navigate(Screen::Changes, window, cx);
    });
    cx.run_until_parked();

    // In `repo` (the active one): focus the message, wait out the idle delay, and take the
    // address the attribution note offers.
    let use_offered_address = |repo: &lycoris_testkit::TestRepo, cx: &mut VisualTestContext| {
        keys(cx, "ctrl-g");
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(5));
        cx.run_until_parked();
        let action = cx
            .debug_bounds("commit-note-attribution-use-address")
            .expect("the test address is not on the account: the note offers its noreply one");
        cx.simulate_click(action.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        repo.git(&["config", "--local", "user.email"])
            .trim()
            .to_owned()
    };
    // The first clone, then back to the second: by then the session knows both clones'
    // remotes, which is when a lookup by remote alone picks the same account for both.
    let activate = |id: lycoris_store::RepoId, cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            let workspace = AppState::global(cx).workspace.clone();
            workspace.update(cx, |workspace, cx| workspace.activate(id, cx));
        });
        cx.run_until_parked();
    };
    activate(first_id, cx);
    assert_eq!(
        use_offered_address(&first, cx),
        "1+hubot@users.noreply.github.com",
        "the first clone is bound to hubot"
    );
    activate(second_id, cx);
    assert_eq!(
        use_offered_address(&second, cx),
        "2+octocat@users.noreply.github.com",
        "the second clone is bound to octocat"
    );
    let asked: Vec<String> = transport
        .requests()
        .iter()
        .map(|request| request.url().path().to_owned())
        .filter(|path| path.ends_with("_keys"))
        .collect();
    assert_eq!(
        asked.len(),
        4,
        "each account's keys were read once, for its own clone: {asked:?}"
    );
    // The data directories outlive the app that reads them.
    drop(dirs);
}

// Proofs the checklist names but no test held.

/// The Git page has a "Diff tool" row, found by searching for git's own word for it,
/// and what is typed there becomes `[integrations] diff_tool`, the tool "Open in diff tool"
/// runs.
#[gpui::test]
fn the_diff_tool_row_is_found_by_search_and_saves_the_setting(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first", cx);
    let screen = crate::settings_screen::open_settings(&app, cx);
    crate::settings_screen::show_page(&screen, Page::Git, cx);
    // Found by search, so the row is on screen however tall the page above it grows.
    cx.simulate_keystrokes("ctrl-f");
    let search = screen.read_with(cx, |screen, _| screen.search_field().clone());
    search.update(cx, |field, cx| field.set_text("difftool", cx));
    cx.run_until_parked();
    assert_eq!(
        screen.update(cx, |screen, cx| screen.visible_rows(cx)),
        ["git-diff-tool"]
    );
    let control = cx
        .debug_bounds("settings-control-git-diff-tool")
        .expect("the row's field is drawn");
    cx.simulate_click(control.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    cx.simulate_input("meld");
    keys(cx, "enter");
    let saved = cx.update(|_, cx| {
        AppState::global(cx)
            .settings
            .read(cx)
            .settings()
            .integrations
            .diff_tool
            .clone()
    });
    assert_eq!(saved, "meld");
}

/// In the commit box: a rule that keeps direct pushes off the current branch is
/// drawn among the commit notes with "Create a branch and commit there", which opens the
/// create-branch dialog. The note is advice: it does not disable the commit button.
#[gpui::test]
fn a_branch_rule_is_drawn_among_the_commit_notes_with_its_way_out(cx: &mut TestAppContext) {
    let rules = crate::pull_requests::get(
        "https://api.github.com/repos/ada/widgets/rules/branches/feature?per_page=100",
        serde_json::json!([{
            "type": "pull_request",
            "parameters": {
                "dismiss_stale_reviews_on_push": false,
                "require_code_owner_review": false,
                "require_last_push_approval": false,
                "required_approving_review_count": 1,
                "required_review_thread_resolution": false
            },
            "ruleset_source_type": "Repository",
            "ruleset_source": "ada/widgets",
            "ruleset_id": 42
        }]),
    );
    let [gpg, ssh] = keys_of_ada(&[]);
    let served = vec![rules, noreply_only(), gpg, ssh, no_collaborators()];
    let (app, _transport, cx) = changes_with(served, |_| {}, cx);
    assert!(
        cx.debug_bounds("commit-note-branch-rules").is_some(),
        "the rule on `feature` is a commit note"
    );
    let screen = changes_screen(&app, cx);
    assert_eq!(
        screen.read_with(cx, |screen, cx| screen
            .commit_blocked(cx)
            .map(|reason| reason.to_string())),
        Some("Write a summary".to_owned()),
        "the note is advice: only the empty summary holds the button"
    );
    let way_out = cx
        .debug_bounds("commit-note-branch-rules-branch-off")
        .expect("the note offers to branch off");
    cx.simulate_click(way_out.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    assert!(
        app.shell.read_with(cx, |shell, _| shell.dialog().is_some()),
        "the create-branch dialog opens"
    );
}

/// With undo: a series that stops on a patch is one operation. With the first patch
/// committed and the second stopped on a conflict, resolving and Continue finishes the
/// series, and one Undo then takes all of it back to the commit before its first patch.
#[gpui::test]
fn a_mailbox_that_stopped_and_was_continued_is_undone_as_one_series(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt base\\n
         commit base
         write a.txt one\\n
         commit One
         write b.txt two\\n
         commit Two
         write c.txt three\\n
         commit Three",
        cx,
    );
    let file: PathBuf = app.repo().home().join("series.mbox");
    std::fs::write(
        &file,
        app.repo()
            .git(&["format-patch", "--stdout", "HEAD~3..HEAD"]),
    )
    .unwrap();
    app.repo().git(&["reset", "-q", "--hard", "HEAD~3"]);
    // `b.txt` exists here with other content: the second patch cannot add it.
    app.repo().run("write b.txt other\ncommit clash");
    let refresh = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            let model = active_model_of(cx);
            model.update(cx, |model, cx| {
                model.refresh(lycoris_state::RefreshScope::ALL, cx);
            });
        });
        cx.run_until_parked();
    };
    refresh(cx);
    let start = app.repo().rev_parse("HEAD");
    let applied = |app: &TestApp| {
        app.repo()
            .git(&["log", "--format=%s", &format!("{}..HEAD", start.trim())])
    };

    dispatch(cx, "patches::ApplyPatch");
    cx.simulate_path_prompt_response(move |_| Some(vec![file]));
    cx.run_until_parked();
    keys(cx, "enter");
    let stopped = app.repo().path().join(".git/rebase-apply");
    assert!(stopped.exists(), "the second patch stopped the series");
    assert_eq!(applied(&app), "One\n", "the first patch is committed");

    app.repo().write("b.txt", "two\n");
    app.repo().git(&["add", "b.txt"]);
    refresh(cx);
    cx.dispatch_action(lycoris_app::operations::Continue);
    cx.run_until_parked();
    assert!(!stopped.exists(), "the series finished");
    assert_eq!(applied(&app), "Three\nTwo\nOne\n");

    dispatch(cx, "undo::Undo");
    assert_eq!(
        app.repo().rev_parse("HEAD"),
        start,
        "one Undo takes back the whole series, not its last patch"
    );
    assert_eq!(app.repo().git(&["status", "--porcelain"]), "");
}

// More restores, undo and diff details.

/// Two restores started back to back each say how they ended. The second one used to
/// take the place of the first one's report, so the first ended without a word.
///
/// Both are posted, and both stay in the undo history. On screen the app keeps one Undo
/// offer at a time (`undo.rs`: a newer Undo toast replaces the older), so of two successes
/// the newer toast is the one left; a report without Undo ("… isn't in …") stays beside it.
#[gpui::test]
fn a_second_restore_does_not_swallow_the_firsts_report(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt first
         write b.txt first
         commit first
         write a.txt second
         write b.txt second
         write c.txt second
         commit second",
        cx,
    );
    let first = oid(&app, "HEAD~1");
    let short: String = first.to_string().chars().take(7).collect();
    let at_first = |name: &str| app.repo().git(&["show", &format!("{first}:{name}")]);
    let center = crate::support::notices(cx);
    let posted = std::rc::Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
    cx.update(|_, cx| {
        let posted = posted.clone();
        cx.subscribe(&center, move |center, event, cx| {
            if let lycoris_state::NoticeEvent::Posted(id) = event
                && let Some(notice) = center.read(cx).get(*id)
            {
                posted.borrow_mut().push(notice.title.to_string());
            }
        })
        .detach();
    });
    let pane = pane(cx, DiffFile::new(DiffSource::Commit(first), "a.txt"));
    let model = active_model(cx).expect("a repository is active");
    // All three are asked for before any has run: two files the commit has, one it lacks.
    pane.update(cx, |pane, cx| {
        for name in ["c.txt", "a.txt", "b.txt"] {
            pane.show(&model, DiffFile::new(DiffSource::Commit(first), name), cx);
            pane.restore_version(cx);
        }
    });
    cx.run_until_parked();
    assert_eq!(app.repo().read("a.txt"), at_first("a.txt").as_bytes());
    assert_eq!(app.repo().read("b.txt"), at_first("b.txt").as_bytes());
    assert_eq!(
        *posted.borrow(),
        [
            format!("c.txt isn't in {short}; nothing was restored"),
            format!("Restored a.txt from {short}"),
            format!("Restored b.txt from {short}"),
        ],
        "every restore reports, in the order asked"
    );
    let showing = notice_titles(cx);
    assert_eq!(
        showing,
        [
            format!("c.txt isn't in {short}; nothing was restored"),
            format!("Restored b.txt from {short}"),
        ],
        "the first report stays; one Undo offer at a time"
    );

    // Each restore has its own entry: two undos bring both files back.
    let kinds: Vec<lycoris_git::OpKind> = model.read_with(cx, |model, _| {
        model
            .undo_history()
            .iter()
            .map(|entry| entry.kind)
            .collect()
    });
    assert_eq!(kinds, [lycoris_git::OpKind::RestoreFile; 2]);
    dispatch(cx, "undo::Undo");
    dispatch(cx, "undo::Undo");
    let at_head = |name: &str| app.repo().git(&["show", &format!("HEAD:{name}")]);
    assert_eq!(app.repo().read("a.txt"), at_head("a.txt").as_bytes());
    assert_eq!(app.repo().read("b.txt"), at_head("b.txt").as_bytes());
}

/// A file the commit does not have is said so, nothing is written, and nothing is left
/// in the undo history (the restore is queued as destructive, but changed nothing).
#[gpui::test]
fn restoring_a_file_the_commit_lacks_says_so_and_leaves_nothing_to_undo(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt first
         commit first
         write b.txt new
         commit second
         write b.txt local",
        cx,
    );
    let first = oid(&app, "HEAD~1");
    let short: String = first.to_string().chars().take(7).collect();
    let pane = pane(cx, DiffFile::new(DiffSource::Commit(first), "b.txt"));
    pane.update(cx, DiffPane::restore_version);
    cx.run_until_parked();
    assert_eq!(app.repo().read("b.txt"), b"local\n", "nothing was written");
    let title = format!("b.txt isn't in {short}; nothing was restored");
    let titles = notice_titles(cx);
    assert!(titles.contains(&title), "{title:?} is among {titles:?}");
    let model = active_model(cx).expect("a repository is active");
    let entries = model.read_with(cx, |model, _| model.undo_history().len());
    assert_eq!(entries, 0, "no empty entry for Ctrl+Z to trip over");
}

/// A mailbox over an unstaged edit of a file it touches used to stop with
/// `am` in progress and the wording of a failed commit. It is refused before git starts,
/// with the reason and the file.
#[gpui::test]
fn applying_a_mailbox_over_an_unstaged_edit_of_its_file_starts_nothing_and_says_why(
    cx: &mut TestAppContext,
) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt base\\n
         commit base
         write a.txt one\\n
         commit One",
        cx,
    );
    let file: PathBuf = app.repo().home().join("one.mbox");
    std::fs::write(&file, app.repo().git(&["format-patch", "--stdout", "-1"])).unwrap();
    app.repo().git(&["reset", "-q", "--hard", "HEAD~1"]);
    app.repo().write("a.txt", "local work\n");
    let head = app.repo().rev_parse("HEAD");
    cx.update(|_, cx| {
        let model = active_model_of(cx);
        model.update(cx, |model, cx| {
            model.refresh(lycoris_state::RefreshScope::ALL, cx);
        });
    });
    cx.run_until_parked();

    dispatch(cx, "patches::ApplyPatch");
    cx.simulate_path_prompt_response(move |_| Some(vec![file]));
    cx.run_until_parked();
    keys(cx, "enter");
    assert_eq!(app.repo().rev_parse("HEAD"), head, "nothing was applied");
    assert_eq!(app.repo().read("a.txt"), b"local work\n");
    assert_eq!(app.repo().git(&["status", "--porcelain"]), " M a.txt\n");
    assert!(
        !app.repo().path().join(".git/rebase-apply").exists(),
        "no `am` is left in progress"
    );
    let titles = notice_titles(cx);
    assert!(
        titles.contains(&"Local changes would be overwritten in 1 file: a.txt".to_owned()),
        "{titles:?}"
    );
}

/// The preview lists each file as a path with the app's diffstat beside it, the
/// stats on one right edge and the paths on one left edge, whatever the paths' lengths.
#[gpui::test]
fn the_apply_preview_lists_files_with_their_counts_on_one_edge(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt base\\n
         commit base
         write a.txt one\\n
         write docs/guides/getting-started/first-steps.md 1\\n2\\n3\\n
         commit One",
        cx,
    );
    let file: PathBuf = app.repo().home().join("one.mbox");
    std::fs::write(&file, app.repo().git(&["format-patch", "--stdout", "-1"])).unwrap();
    app.repo().git(&["reset", "-q", "--hard", "HEAD~1"]);
    dispatch(cx, "patches::ApplyPatch");
    cx.simulate_path_prompt_response(move |_| Some(vec![file]));
    cx.run_until_parked();
    let dialog = cx
        .debug_bounds("apply-patch-dialog")
        .expect("the preview is open");
    let bounds = |cx: &mut VisualTestContext, selector: &'static str| {
        cx.debug_bounds(selector)
            .unwrap_or_else(|| panic!("`{selector}` is drawn"))
    };
    let paths = [
        bounds(cx, "apply-patch-path-0"),
        bounds(cx, "apply-patch-path-1"),
    ];
    let stats = [
        bounds(cx, "apply-patch-stat-0"),
        bounds(cx, "apply-patch-stat-1"),
    ];
    assert_eq!(paths[0].left(), paths[1].left(), "paths start together");
    assert_eq!(stats[0].right(), stats[1].right(), "counts end together");
    for (path, stat) in paths.iter().zip(&stats) {
        assert!(stat.size.width > gpui::px(0.), "a count is drawn");
        assert!(path.right() <= stat.left(), "the path never runs under it");
        assert!(stat.right() <= dialog.right(), "inside the dialog");
    }
    keys(cx, "escape");
    assert!(cx.debug_bounds("apply-patch-dialog").is_none());
}

/// The note stack has a ceiling. With three notes the two worst are drawn and the
/// third waits behind one small button, which unfolds it in place and folds it again.
#[gpui::test]
fn a_third_commit_note_folds_behind_a_button_that_unfolds_it(cx: &mut TestAppContext) {
    let setup = |repo: &lycoris_testkit::TestRepo| {
        repo.git(&["config", "commit.gpgsign", "true"]);
        repo.git(&["config", "gpg.format", "ssh"]);
        repo.git(&["config", "user.signingKey", &format!("key::{SSH_KEY}")]);
        let file = std::fs::File::create(repo.path().join("big.bin")).unwrap();
        // Sparse: 101 MiB on paper, a few blocks on disk.
        file.set_len(101 * 1024 * 1024).unwrap();
        drop(file);
        repo.git(&["add", "big.bin"]);
    };
    let [gpg, ssh] = keys_of_ada(&[]);
    let verified = serde_json::json!([
        { "email": "1+ada@users.noreply.github.com", "verified": true, "primary": true }
    ]);
    let served = vec![
        emails(200, verified),
        gpg,
        ssh,
        no_rules("feature"),
        no_collaborators(),
    ];
    let (app, _transport, cx) = changes_with(served, setup, cx);
    let changes = changes_screen(&app, cx);
    let stacked = changes.update(cx, |changes, cx| changes.commit_notes(cx).len());
    assert_eq!(
        stacked, 3,
        "too large, unlinked address, unverified signature"
    );

    let drawn = |cx: &mut VisualTestContext| {
        ["large-files", "attribution", "signing"].map(|name| {
            let selector: &'static str = match name {
                "large-files" => "commit-note-large-files",
                "attribution" => "commit-note-attribution",
                _ => "commit-note-signing",
            };
            cx.debug_bounds(selector).is_some()
        })
    };
    assert_eq!(drawn(cx), [true, true, false], "the two worst are drawn");
    let fold = |cx: &mut VisualTestContext| {
        let button = cx
            .debug_bounds("commit-notes-fold")
            .expect("the rest wait behind a button");
        cx.simulate_click(button.center(), gpui::Modifiers::none());
        cx.run_until_parked();
    };
    fold(cx);
    assert_eq!(drawn(cx), [true, true, true], "unfolded in place");
    fold(cx);
    assert_eq!(drawn(cx), [true, true, false], "and folded again");
}

/// "Track with LFS" on the large-file note writes the file's pattern to
/// `.gitattributes`, stages the file again as a pointer, and with that the note leaves and
/// the commit goes through.
#[gpui::test]
fn track_with_lfs_writes_the_pattern_and_unblocks_the_commit(cx: &mut TestAppContext) {
    let tools = lycoris_testkit::ToolPath::with_fake_git_lfs();
    let path = tools.path_var();
    let repo = lycoris_testkit::TestRepo::script("write a.txt one\ncommit first");
    repo.git(&[
        "remote",
        "add",
        "origin",
        "https://github.com/ada/widgets.git",
    ]);
    let file = std::fs::File::create(repo.path().join("big.bin")).unwrap();
    // Sparse: 101 MiB on paper, a few blocks on disk.
    file.set_len(101 * 1024 * 1024).unwrap();
    drop(file);
    repo.git(&["add", "big.bin"]);
    let env: crate::repositories::EnvFor =
        Box::new(move |home| lycoris_git::GitEnv::hermetic(home).with_var("PATH", path));
    let (app, _transport, cx) = crate::repositories::open_app(Some(repo), &[], Some(env), cx);
    let changes = changes_screen(&app, cx);
    assert!(cx.debug_bounds("commit-note-large-files").is_some());
    keys(cx, "ctrl-g");
    cx.simulate_input("Add the data");
    cx.run_until_parked();
    assert!(
        changes
            .read_with(cx, lycoris_app::changes::Changes::commit_blocked)
            .is_some(),
        "the note blocks the commit"
    );

    let track = cx
        .debug_bounds("commit-note-large-files-track-lfs")
        .expect("the note offers LFS");
    cx.simulate_click(track.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    assert_eq!(
        app.repo().read(".gitattributes"),
        b"*.bin filter=lfs diff=lfs merge=lfs -text\n"
    );
    let staged = app.repo().git(&["cat-file", "-p", ":big.bin"]);
    assert!(
        staged.starts_with("version https://git-lfs.github.com/spec/v1\n"),
        "the index holds a pointer: {staged}"
    );
    assert!(
        staged.contains(&format!("size {}", 101 * 1024 * 1024)),
        "{staged}"
    );
    assert!(cx.debug_bounds("commit-note-large-files").is_none());

    let head = app.repo().rev_parse("HEAD");
    keys(cx, "ctrl-enter");
    assert_ne!(
        app.repo().rev_parse("HEAD"),
        head,
        "the commit went through"
    );
    assert_eq!(
        app.repo()
            .git(&["show", "--format=", "--name-only", "HEAD"]),
        ".gitattributes\nbig.bin\n"
    );
    drop(tools);
}

/// The completion list is wider than the commit column and the Description field is
/// the lowest thing in it. At the smallest window the open list still lies inside the window,
/// whichever way it has to turn.
#[gpui::test]
fn the_completion_list_stays_inside_the_smallest_window(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first\nwrite a.txt two", cx);
    let _screen = changes_screen(&app, cx);
    let window = lycoris_theme::metrics::WINDOW_MIN_SIZE;
    cx.simulate_resize(window);
    cx.run_until_parked();
    dispatch(cx, "changes::StageAll");
    keys(cx, "ctrl-g");
    cx.simulate_input("Subject");
    cx.run_until_parked();
    // Enter with the list closed goes on to the description.
    keys(cx, "enter");
    cx.simulate_input("Thanks :sm");
    cx.run_until_parked();

    assert!(
        cx.debug_bounds("commit-completion-2").is_some(),
        ":sm lists several emoji, so the list is tall"
    );
    let list = cx
        .debug_bounds("commit-completion-list")
        .expect("the list is open under the description");
    assert!(
        list.left() >= gpui::px(0.) && list.right() <= window.width,
        "the list is inside the window's width: {list:?}"
    );
    assert!(
        list.top() >= gpui::px(0.) && list.bottom() <= window.height,
        "the list is inside the window's height: {list:?}"
    );
}
