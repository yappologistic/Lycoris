//! Pushes GitHub refuses for safety reasons, over a local bare repository whose
//! `pre-receive` hook answers with GitHub's own words: a private email address
//! (GH007) and detected secrets (GH013).
//!
//! `origin` names `https://github.com/ada/widgets.git` and pushes reach the bare repository
//! through `url.<bare>.pushInsteadOf`, so nothing goes to the network. GitHub's answers come
//! from replay fixtures.

use std::os::unix::fs::PermissionsExt as _;
use std::sync::Arc;

use gpui::{TestAppContext, VisualTestContext};
use lycoris_app::branches::CreateBranchDialog;
use lycoris_app::rebase_editor::RebaseEditor;
use lycoris_app::sync::{BypassDialog, Fetch, NoreplyDialog, Push};
use lycoris_git::{GitEnv, Verb, command_log};
use lycoris_github::ReplayTransport;
use lycoris_state::{Notice, NoticeAction};
use lycoris_store::DataDb;
use lycoris_testkit::TestRepo;

use crate::actions::click;
use crate::operations::{all_notices, banners, dialog, last_toast, press, refresh};
use crate::pull_requests::{ORIGIN, exchange};
use crate::repositories::{open_app, sign_in, viewer};
use crate::support::{TestApp, active_model};

/// The address the commits under test were made with (the home's `user.email`).
const PRIVATE: &str = "ada@example.com";
/// The noreply address of the signed-in account (`viewer`: `ada`, id 1).
const NOREPLY: &str = "1+ada@users.noreply.github.com";
const PRIVATE_EMAIL_TITLE: &str =
    "GitHub refused the push because a commit uses your private email.";

/// GitHub's refusal of a push that would publish a private address
/// (`lycoris-git/tests/fixtures/push/private_email.stderr`, without git's `remote:` prefix).
const GH007: &str = "error: GH007: Your push would publish a private email address.\n\
     You can make your email public or disable this protection by visiting:\n\
     http://github.com/settings/emails";

/// A repository on `main` (pushed, tracking `origin/main`) whose later pushes the remote
/// refuses printing `refusal`, and that remote.
fn refusing_remote(refusal: &str) -> (TestRepo, TestRepo) {
    let bare = TestRepo::new_bare();
    let repo = TestRepo::script("write a.txt one\ncommit first");
    repo.git(&["remote", "add", "origin", ORIGIN]);
    let rewrite = format!("url.{}.pushInsteadOf", bare.path().display());
    repo.git(&["config", &rewrite, ORIGIN]);
    repo.git(&["push", "-q", "-u", "origin", "main"]);
    let hooks = bare.path().join("hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    std::fs::write(hooks.join("refusal.txt"), refusal).unwrap();
    let hook = hooks.join("pre-receive");
    std::fs::write(
        &hook,
        "#!/bin/sh\ncat \"$(dirname \"$0\")/refusal.txt\"\nexit 1\n",
    )
    .unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    (repo, bare)
}

/// Commits `file` as [`PRIVATE`] with the summary `summary`.
fn commit_privately(repo: &TestRepo, file: &str, summary: &str) {
    repo.run(&format!("write {file} {summary}\nadd {file}"));
    let author = format!("Ada <{PRIVATE}>");
    repo.git(&["commit", "-q", "-m", summary, "--author", &author]);
}

/// The app over `repo`, signed in as `ada`, whose git takes the commit identity from the
/// configuration (the hermetic environment pins it otherwise, and the tests are about
/// `user.email`).
fn signed_in(
    repo: TestRepo,
    exchanges: Vec<String>,
    cx: &mut TestAppContext,
) -> (TestApp, Arc<ReplayTransport>, &mut VisualTestContext) {
    let mut all = vec![viewer()];
    all.extend(exchanges);
    let env: crate::repositories::EnvFor = Box::new(|home| {
        GitEnv::hermetic(home)
            .without_var("GIT_AUTHOR_EMAIL")
            .without_var("GIT_COMMITTER_EMAIL")
    });
    let (app, transport, cx) = open_app(Some(repo), &all, Some(env), cx);
    sign_in(cx);
    cx.run_until_parked();
    (app, transport, cx)
}

/// What the branch indicator asks while it follows `main` of `repo` (a [`refusing_remote`]
/// clone): its pull requests and the checks of the pushed tip, none, and its rules, none.
/// The refused pushes never move the pushed tip, so nothing else is asked.
fn main_followed(repo: &TestRepo) -> Vec<String> {
    crate::branches::quiet_followed_branch("ada/widgets", "main", &repo.rev_parse("origin/main"))
}

/// The indicator's reads of `main` followed, left and followed again: its pull requests each
/// time, its (settled) checks once. Without the rules, which are read once per branch per run
/// and served by the test.
fn main_twice(repo: &TestRepo) -> Vec<String> {
    let pushed = repo.rev_parse("origin/main");
    let mut exchanges = crate::branches::quiet_branch("ada/widgets", "main", &pushed);
    exchanges.push(crate::branches::no_branch_pulls("ada/widgets", "main"));
    exchanges
}

fn push(cx: &mut VisualTestContext) {
    cx.dispatch_action(Push);
    cx.run_until_parked();
}

fn banner(title: &str, cx: &mut VisualTestContext) -> Notice {
    let banners = banners(cx);
    banners
        .iter()
        .find(|notice| notice.title.as_ref() == title)
        .cloned()
        .unwrap_or_else(|| {
            panic!(
                "no banner “{title}” among {:?}",
                banners.iter().map(|n| &n.title).collect::<Vec<_>>()
            )
        })
}

fn custom(label: &'static str) -> NoticeAction {
    NoticeAction::Custom(label.into())
}

/// The repository's own `user.email` (empty when it has none).
fn local_email(repo: &TestRepo) -> String {
    String::from_utf8(
        repo.git_output(&["config", "--local", "--get", "user.email"])
            .stdout,
    )
    .unwrap()
    .trim()
    .to_owned()
}

/// `HEAD`'s author and committer addresses.
fn head_emails(repo: &TestRepo) -> String {
    repo.git(&["log", "-1", "--format=%ae %ce"])
        .trim()
        .to_owned()
}

/// How many oplog entries the repository has.
fn entries(app: &TestApp, cx: &mut VisualTestContext) -> usize {
    let repo = active_model(cx)
        .expect("a repository is active")
        .read_with(cx, |model, _| model.id);
    DataDb::open(&app.dirs.paths)
        .unwrap()
        .oplog(repo, 1_000)
        .unwrap()
        .len()
}

// GH007: a private email address

/// The refusal has its own banner with both ways out, and "Use my noreply address" names
/// `<id>+<login>@users.noreply.github.com` and writes it only once confirmed.
#[gpui::test]
fn a_private_email_refusal_offers_the_noreply_address_after_a_confirmation(
    cx: &mut TestAppContext,
) {
    let (repo, bare) = refusing_remote(GH007);
    commit_privately(&repo, "b.txt", "second");
    let remote_head = bare.rev_parse("main");
    let followed = main_followed(&repo);
    let (app, _transport, cx) = signed_in(repo, followed, cx);

    push(cx);

    assert_eq!(bare.rev_parse("main"), remote_head, "the remote refused");
    let refused = banner(PRIVATE_EMAIL_TITLE, cx);
    assert_eq!(
        refused.actions,
        [
            custom("Use my noreply address"),
            custom("Fix the refused commits")
        ]
    );
    assert!(
        refused
            .detail
            .as_ref()
            .is_some_and(|detail| detail.contains("GH007")),
        "GitHub's own words stay readable: {:?}",
        refused.detail
    );

    press(&refused, &custom("Use my noreply address"), cx);
    let confirm = dialog::<NoreplyDialog>(&app, cx).expect("the address is named first");
    assert_eq!(
        confirm.read_with(cx, |dialog, _| dialog.address().to_owned()),
        NOREPLY
    );
    assert_eq!(
        local_email(app.repo()),
        "",
        "nothing is written before the answer"
    );

    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(dialog::<NoreplyDialog>(&app, cx).is_none());
    assert_eq!(local_email(app.repo()), "", "cancelling writes nothing");

    press(&refused, &custom("Use my noreply address"), cx);
    let confirm = dialog::<NoreplyDialog>(&app, cx).expect("the address is named first");
    confirm.update_in(cx, NoreplyDialog::confirm);
    cx.run_until_parked();
    assert_eq!(local_email(app.repo()), NOREPLY);
    assert_eq!(
        head_emails(app.repo()),
        format!("{PRIVATE} {}", lycoris_testkit::EMAIL),
        "no commit was rewritten"
    );
    assert_eq!(
        last_toast(cx).map(|toast| toast.title.to_string()),
        Some(format!("Commits here now use {NOREPLY}"))
    );
}

/// "Fix the refused commits" with only the last commit affected: the address first, then one
/// confirmed amend that changes the author and nothing else, as one oplog entry with Undo.
#[gpui::test]
fn fixing_a_refused_last_commit_amends_it_with_the_new_address(cx: &mut TestAppContext) {
    let (repo, _bare) = refusing_remote(GH007);
    commit_privately(&repo, "b.txt", "second");
    let followed = main_followed(&repo);
    let (app, _transport, cx) = signed_in(repo, followed, cx);
    let before = app.repo().rev_parse("HEAD");
    let content = app.repo().git(&["log", "-1", "--format=%T %s %P"]);
    push(cx);
    let refused = banner(PRIVATE_EMAIL_TITLE, cx);
    let entries_before = entries(&app, cx);

    press(&refused, &custom("Fix the refused commits"), cx);
    // The new address comes first, or the amended commit would carry the old one again.
    let confirm = dialog::<NoreplyDialog>(&app, cx).expect("the address is set first");
    confirm.update_in(cx, NoreplyDialog::confirm);
    cx.run_until_parked();
    assert_eq!(local_email(app.repo()), NOREPLY);
    assert_eq!(
        app.repo().rev_parse("HEAD"),
        before,
        "nothing is amended unasked"
    );

    click("confirm-accept", cx);

    assert_ne!(app.repo().rev_parse("HEAD"), before);
    assert_eq!(head_emails(app.repo()), format!("{NOREPLY} {NOREPLY}"));
    assert_eq!(
        app.repo().git(&["log", "-1", "--format=%T %s %P"]),
        content,
        "tree, message and parent are the same"
    );
    assert_eq!(entries(&app, cx), entries_before + 1, "one oplog entry");
    let toast = last_toast(cx).expect("a toast offers Undo");
    assert!(
        toast
            .actions
            .iter()
            .any(|action| matches!(action, NoticeAction::Undo(_))),
        "{toast:?}"
    );

    let root = app.shell.read_with(cx, gpui::Focusable::focus_handle);
    cx.update(|window, cx| root.focus(window, cx));
    cx.simulate_keystrokes("ctrl-z");
    cx.run_until_parked();
    assert_eq!(
        app.repo().rev_parse("HEAD"),
        before,
        "Undo restores the commit"
    );
}

/// With an older commit affected too, nothing is rewritten: the rebase editor opens with
/// `edit` on exactly the commits carrying the address, and a note says what to do at each
/// stop.
#[gpui::test]
fn fixing_several_refused_commits_opens_the_rebase_editor_with_edit_set(cx: &mut TestAppContext) {
    let (repo, _bare) = refusing_remote(GH007);
    commit_privately(&repo, "b.txt", "second");
    repo.run("write c.txt three\ncommit third");
    commit_privately(&repo, "d.txt", "fourth");
    let followed = main_followed(&repo);
    let (app, _transport, cx) = signed_in(repo, followed, cx);
    let before = app.repo().rev_parse("HEAD");
    push(cx);
    let refused = banner(PRIVATE_EMAIL_TITLE, cx);

    press(&refused, &custom("Fix the refused commits"), cx);
    let confirm = dialog::<NoreplyDialog>(&app, cx).expect("the address is set first");
    confirm.update_in(cx, NoreplyDialog::confirm);
    cx.run_until_parked();

    let editor = dialog::<RebaseEditor>(&app, cx).expect("the editor opens");
    let rows: Vec<(String, Verb)> = editor.read_with(cx, |editor, _| {
        editor
            .plan()
            .items
            .iter()
            .map(|item| (item.summary.to_string(), item.verb.clone()))
            .collect()
    });
    assert_eq!(
        rows,
        [
            ("second".to_owned(), Verb::Edit),
            ("third".to_owned(), Verb::Pick),
            ("fourth".to_owned(), Verb::Edit)
        ]
    );
    assert_eq!(
        app.repo().rev_parse("HEAD"),
        before,
        "opening rewrites nothing"
    );
    let notices = all_notices(cx);
    assert!(
        notices.iter().any(|notice| notice.title.as_ref()
            == "The rebase stops at each marked commit. Run “Amend the last commit with the \
                new address” there, then continue."),
        "{:?}",
        notices.iter().map(|n| &n.title).collect::<Vec<_>>()
    );
}

// GH013: push protection

const PUSH_PROTECTION_TITLE: &str = "Push rejected: origin found a secret in the pushed commits.";
/// The id GitHub's unblock link carries in the recorded refusal.
const PLACEHOLDER: &str = "2abcDEFghiJKLmnoPQRstuVWXyz";
const BYPASSES: &str =
    "https://api.github.com/repos/ada/widgets/secret-scanning/push-protection-bypasses";

/// GitHub's refusal of a push with secrets in it, as the hook prints it: the recorded text
/// (`lycoris-git/tests/fixtures/push/push_protection_links.stderr`) without git's `remote:`
/// prefix, which git adds again.
fn gh013() -> String {
    include_str!("../../../lycoris-git/tests/fixtures/push/push_protection_links.stderr")
        .lines()
        .filter_map(|line| line.strip_prefix("remote:"))
        .map(|line| line.strip_prefix(' ').unwrap_or(line).trim_end())
        .collect::<Vec<_>>()
        .join("\n")
}

/// The `POST` requests GitHub was sent, as `(url, body)`.
fn posts(transport: &ReplayTransport) -> Vec<(String, serde_json::Value)> {
    transport
        .requests()
        .iter()
        .filter(|request| request.method().as_str() == "POST")
        .map(|request| {
            (
                request.url().to_string(),
                serde_json::from_slice(request.body_bytes()).unwrap(),
            )
        })
        .collect()
}

/// How many pushes the runner has been given.
fn pushes() -> usize {
    command_log()
        .entries()
        .iter()
        .filter(|entry| entry.line.starts_with("git push"))
        .count()
}

/// The refusal lists every secret (kind, file and line, commit) in place of GitHub's raw
/// text, and offers removing them first and the bypass second.
#[gpui::test]
fn a_push_with_secrets_lists_each_one_and_offers_both_ways_out(cx: &mut TestAppContext) {
    let (repo, bare) = refusing_remote(&gh013());
    repo.run("write b.txt two\ncommit second");
    let remote_head = bare.rev_parse("main");
    let followed = main_followed(&repo);
    let (_app, _transport, cx) = signed_in(repo, followed, cx);

    push(cx);

    assert_eq!(bare.rev_parse("main"), remote_head, "the remote refused");
    let refused = banner(PUSH_PROTECTION_TITLE, cx);
    assert_eq!(
        refused.actions,
        [custom("Remove from commits"), custom("Bypass…")]
    );
    let detail = refused.detail.as_ref().map(ToString::to_string).unwrap();
    assert_eq!(
        detail.lines().collect::<Vec<_>>(),
        [
            "GitHub Personal Access Token · README.md:4 · commit 8728dbe67",
            "GitHub Personal Access Token · README.md:4 · commit 03d69e5d3",
            "Stripe API Key · config/pay ments.toml:12 · commit 8053f7b27",
        ]
    );
}

/// "Bypass…" asks for a reason, tells GitHub exactly `{ reason, placeholder_id }` once per
/// secret id, and then offers the push again without running it.
#[gpui::test]
fn bypassing_push_protection_sends_the_reason_and_offers_the_push_again(cx: &mut TestAppContext) {
    let (repo, _bare) = refusing_remote(&gh013());
    repo.run("write b.txt two\ncommit second");
    let body = serde_json::json!({ "reason": "will_fix_later", "placeholder_id": PLACEHOLDER });
    let accepted = exchange(
        serde_json::json!({ "method": "POST", "url": BYPASSES, "body": body }),
        200,
        serde_json::json!({
            "reason": "will_fix_later",
            "expire_at": "2026-12-06T09:00:00Z",
            "token_type": "github_personal_access_token"
        }),
    );
    let mut followed = main_followed(&repo);
    followed.push(accepted);
    let (app, transport, cx) = signed_in(repo, followed, cx);
    push(cx);
    let refused = banner(PUSH_PROTECTION_TITLE, cx);

    press(&refused, &custom("Bypass…"), cx);
    let bypass = dialog::<BypassDialog>(&app, cx).expect("the bypass asks for a reason first");
    bypass.update_in(cx, BypassDialog::bypass);
    cx.run_until_parked();
    assert!(
        posts(&transport).is_empty(),
        "nothing is sent without a reason"
    );

    let pushed = pushes();
    bypass.update(cx, |dialog, cx| dialog.choose_reason(2, cx));
    bypass.update_in(cx, BypassDialog::bypass);
    cx.run_until_parked();

    // The token sits in two commits and has one id: one request, with exactly this body.
    assert_eq!(posts(&transport), [(BYPASSES.to_owned(), body)]);
    assert!(
        dialog::<BypassDialog>(&app, cx).is_none(),
        "accepted: the dialog closes"
    );
    let offered = all_notices(cx)
        .into_iter()
        .find(|notice| notice.actions == [custom("Push again")])
        .expect("the push is offered again");
    assert_eq!(
        offered.title.as_ref(),
        "GitHub will let the secret through for now. Push again."
    );
    assert_eq!(pushes(), pushed, "the push is offered, not run");

    press(&offered, &custom("Push again"), cx);
    assert_eq!(pushes(), pushed + 1);
}

/// A bypass GitHub refuses keeps the dialog open with the write queue's sentence.
#[gpui::test]
fn a_refused_bypass_says_why_and_keeps_the_dialog(cx: &mut TestAppContext) {
    let (repo, _bare) = refusing_remote(&gh013());
    repo.run("write b.txt two\ncommit second");
    let refused_write = exchange(
        serde_json::json!({ "method": "POST", "url": BYPASSES }),
        409,
        serde_json::json!({ "message": "Conflict" }),
    );
    let mut followed = main_followed(&repo);
    followed.push(refused_write);
    let (app, _transport, cx) = signed_in(repo, followed, cx);
    push(cx);
    let refused = banner(PUSH_PROTECTION_TITLE, cx);
    press(&refused, &custom("Bypass…"), cx);
    let bypass = dialog::<BypassDialog>(&app, cx).expect("the bypass asks for a reason first");

    bypass.update(cx, |dialog, cx| dialog.choose_reason(1, cx));
    bypass.update_in(cx, BypassDialog::bypass);
    cx.run_until_parked();

    assert_eq!(
        bypass
            .read_with(cx, |dialog, _| dialog.error())
            .map(|error| error.to_string()),
        Some("This changed on GitHub; refresh and try again.".to_owned())
    );
    assert!(dialog::<BypassDialog>(&app, cx).is_some());
}

/// The refusal of a bypass sent just before its dialog was closed is said all the same.
#[gpui::test]
fn a_bypass_refused_after_its_dialog_closed_still_says_why(cx: &mut TestAppContext) {
    let (repo, _bare) = refusing_remote(&gh013());
    repo.run("write b.txt two\ncommit second");
    let refused_write = exchange(
        serde_json::json!({ "method": "POST", "url": BYPASSES }),
        409,
        serde_json::json!({ "message": "Conflict" }),
    );
    let mut followed = main_followed(&repo);
    followed.push(refused_write);
    let (app, _transport, cx) = signed_in(repo, followed, cx);
    push(cx);
    let refused = banner(PUSH_PROTECTION_TITLE, cx);
    press(&refused, &custom("Bypass…"), cx);
    let bypass = dialog::<BypassDialog>(&app, cx).expect("the bypass asks for a reason first");

    bypass.update(cx, |dialog, cx| dialog.choose_reason(1, cx));
    bypass.update_in(cx, BypassDialog::bypass);
    drop(bypass);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    assert!(dialog::<BypassDialog>(&app, cx).is_none());
    let titles: Vec<String> = all_notices(cx)
        .iter()
        .map(|notice| notice.title.to_string())
        .collect();
    assert!(
        titles.contains(
            &"GitHub didn't let the secret through: This changed on GitHub; refresh and try again."
                .to_owned()
        ),
        "{titles:?}"
    );
}

/// GitHub's GH013 refusal naming local commits: the recorded text with the token's two
/// places put in `token` and the Stripe key in `stripe` (abbreviated ids, as GitHub prints).
fn gh013_naming(token: &str, stripe: &str) -> String {
    gh013()
        .replace("8728dbe67", token)
        .replace("03d69e5d3", token)
        .replace("8053f7b27", stripe)
}

/// Makes the refusing remote print `text` from now on.
fn refuse_with(bare: &TestRepo, text: &str) {
    std::fs::write(bare.path().join("hooks").join("refusal.txt"), text).unwrap();
}

/// `rev`'s commit id abbreviated as GitHub prints it.
fn short(repo: &TestRepo, rev: &str) -> String {
    repo.rev_parse(rev)[..9].to_owned()
}

fn notice_titles(cx: &mut VisualTestContext) -> Vec<String> {
    all_notices(cx)
        .iter()
        .map(|notice| notice.title.to_string())
        .collect()
}

/// Every secret in the last commit: with nothing staged it says what to stage and rewrites
/// nothing; with the fix staged, "Remove from commits" folds it into that commit.
#[gpui::test]
fn removing_secrets_from_the_last_commit_amends_it_with_the_staged_fix(cx: &mut TestAppContext) {
    let (repo, bare) = refusing_remote("");
    repo.run("write README.md token\ncommit second");
    let head = short(&repo, "HEAD");
    refuse_with(&bare, &gh013_naming(&head, &head));
    let followed = main_followed(&repo);
    let (app, _transport, cx) = signed_in(repo, followed, cx);
    let (before, parent) = (app.repo().rev_parse("HEAD"), app.repo().rev_parse("HEAD~1"));
    push(cx);
    let refused = banner(PUSH_PROTECTION_TITLE, cx);

    press(&refused, &custom("Remove from commits"), cx);
    let asked = "Delete the secret from README.md:4, config/pay ments.toml:12 and stage the \
                 change, then choose “Remove from commits” again.";
    assert!(
        notice_titles(cx).iter().any(|title| title == asked),
        "{:?}",
        notice_titles(cx)
    );
    assert_eq!(app.repo().rev_parse("HEAD"), before, "nothing rewritten");

    app.repo().run("write README.md clean\nadd README.md");
    refresh(cx);
    press(&refused, &custom("Remove from commits"), cx);

    assert_ne!(
        app.repo().rev_parse("HEAD"),
        before,
        "the commit was amended"
    );
    assert_eq!(
        app.repo().rev_parse("HEAD~1"),
        parent,
        "only the last commit changed"
    );
    assert_eq!(app.repo().git(&["show", "HEAD:README.md"]), "clean\n");
    assert_eq!(
        app.repo().git(&["log", "-1", "--format=%s"]).trim(),
        "second"
    );
    assert_eq!(app.repo().git(&["status", "--porcelain"]), "");
}

/// Secrets in two of three unpushed commits: the rebase editor opens with `edit` on each of
/// them, and nothing is rewritten until it runs.
#[gpui::test]
fn secrets_in_several_commits_open_the_rebase_editor_with_edit_on_each(cx: &mut TestAppContext) {
    let (repo, bare) = refusing_remote("");
    repo.run(
        "write README.md token
         commit second
         write c.txt three
         commit third
         write pay.toml key
         commit fourth",
    );
    refuse_with(
        &bare,
        &gh013_naming(&short(&repo, "HEAD~2"), &short(&repo, "HEAD")),
    );
    let followed = main_followed(&repo);
    let (app, _transport, cx) = signed_in(repo, followed, cx);
    let before = app.repo().rev_parse("HEAD");
    push(cx);
    let refused = banner(PUSH_PROTECTION_TITLE, cx);

    press(&refused, &custom("Remove from commits"), cx);

    let editor = dialog::<RebaseEditor>(&app, cx).expect("the editor opens");
    let rows: Vec<(String, Verb)> = editor.read_with(cx, |editor, _| {
        editor
            .plan()
            .items
            .iter()
            .map(|item| (item.summary.to_string(), item.verb.clone()))
            .collect()
    });
    assert_eq!(
        rows,
        [
            ("second".to_owned(), Verb::Edit),
            ("third".to_owned(), Verb::Pick),
            ("fourth".to_owned(), Verb::Edit)
        ]
    );
    assert_eq!(
        app.repo().rev_parse("HEAD"),
        before,
        "opening rewrites nothing"
    );
    assert!(
        notice_titles(cx).iter().any(|title| title
            == "The rebase stops at each marked commit. Delete the secret there, amend the \
                commit, then continue."),
        "{:?}",
        notice_titles(cx)
    );
}

// Branch rules

const RULES_MAIN: &str =
    "https://api.github.com/repos/ada/widgets/rules/branches/main?per_page=100";

/// GitHub's answer to the rules of `main` in ada/widgets.
fn rules_of_main(status: u16, body: serde_json::Value) -> String {
    exchange(
        serde_json::json!({ "method": "GET", "url": RULES_MAIN }),
        status,
        body,
    )
}

/// One rule object as `repos/get-branch-rules` lists it.
#[expect(
    clippy::needless_pass_by_value,
    reason = "callers pass fresh `json!` literals; `json!` only reads them"
)]
fn rule(kind: &str, parameters: serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "type": kind,
        "parameters": parameters,
        "ruleset_source_type": "Repository",
        "ruleset_source": "ada/widgets",
        "ruleset_id": 42
    })
}

fn note(cx: &mut VisualTestContext) -> Option<String> {
    cx.update(|_, cx| lycoris_app::sync::direct_push_note(cx).map(|note| note.to_string()))
}

/// How many times the rules of `main` were asked for.
fn rule_reads(transport: &ReplayTransport) -> usize {
    transport
        .requests()
        .iter()
        .filter(|request| request.url().as_str() == RULES_MAIN)
        .count()
}

/// A rule that wants pull requests on `main` puts the note above the commit box; "Create a
/// branch and commit there" refuses a name the name rule forbids, then brings the staged
/// change along to an allowed one. Switching back to `main` asks nothing again.
#[gpui::test]
fn a_rule_on_main_says_so_and_branching_off_keeps_the_staged_change(cx: &mut TestAppContext) {
    let (repo, _bare) = refusing_remote("");
    repo.run("write b.txt staged\nadd b.txt");
    let rules = serde_json::json!([
        rule(
            "pull_request",
            serde_json::json!({
                "dismiss_stale_reviews_on_push": false,
                "require_code_owner_review": false,
                "require_last_push_approval": false,
                "required_approving_review_count": 1,
                "required_review_thread_resolution": false
            })
        ),
        rule(
            "branch_name_pattern",
            serde_json::json!({
                "name": "Topic prefixes", "negate": false, "operator": "starts_with",
                "pattern": "feature/"
            })
        ),
    ]);
    // Followed twice: on open, and again when `main` is checked out once more.
    let mut followed = main_twice(&repo);
    followed.push(rules_of_main(200, rules));
    let (app, transport, cx) = signed_in(repo, followed, cx);

    assert_eq!(note(cx).as_deref(), Some("You can't push to main directly"));
    assert_eq!(rule_reads(&transport), 1);

    cx.dispatch_action(lycoris_app::sync::BranchOff);
    cx.run_until_parked();
    let create = dialog::<CreateBranchDialog>(&app, cx).expect("the create dialog opens");
    let field = create.read_with(cx, |dialog, _| dialog.name_field().clone());
    field.update(cx, |field, cx| field.set_text("topic", cx));
    create.update_in(cx, CreateBranchDialog::create);
    cx.run_until_parked();
    assert_eq!(
        field.read_with(cx, |field, _| field.error().map(ToString::to_string)),
        Some("A rule on ada/widgets says branch names must start with feature/".to_owned())
    );
    assert_eq!(app.repo().git(&["branch", "--show-current"]).trim(), "main");

    field.update(cx, |field, cx| field.set_text("feature/login", cx));
    create.update_in(cx, CreateBranchDialog::create);
    cx.run_until_parked();
    assert_eq!(
        app.repo().git(&["branch", "--show-current"]).trim(),
        "feature/login"
    );
    assert_eq!(
        app.repo().git(&["status", "--porcelain"]),
        "A  b.txt\n",
        "the staged change came along, still staged"
    );

    app.repo().git(&["switch", "-q", "main"]);
    refresh(cx);
    assert_eq!(note(cx).as_deref(), Some("You can't push to main directly"));
    assert_eq!(rule_reads(&transport), 1, "once per branch per run");
}

/// Rules the token may not read (404) leave no note and are not asked for again.
#[gpui::test]
fn rules_github_will_not_show_leave_no_note(cx: &mut TestAppContext) {
    let (repo, _bare) = refusing_remote("");
    let hidden = rules_of_main(404, serde_json::json!({ "message": "Not Found" }));
    // Followed twice: on open, and again when `main` is checked out once more.
    let mut followed = main_twice(&repo);
    followed.push(hidden);
    let (app, transport, cx) = signed_in(repo, followed, cx);

    assert_eq!(note(cx), None);
    assert_eq!(rule_reads(&transport), 1);
    app.repo().git(&["switch", "-q", "-c", "topic"]);
    refresh(cx);
    app.repo().git(&["switch", "-q", "main"]);
    refresh(cx);
    assert_eq!(
        rule_reads(&transport),
        1,
        "the repository is left alone this run"
    );
}

// Leftover: a remote whose repository is gone

/// The "couldn't find the remote" banners showing.
fn gone_banners(cx: &mut VisualTestContext) -> Vec<String> {
    banners(cx)
        .iter()
        .map(|notice| notice.title.to_string())
        .filter(|title| title.starts_with("Couldn't find "))
        .collect()
}

/// Fetching from a remote whose repository was deleted says so calmly, once however often
/// the fetch fails, and the banner leaves when the remote answers again.
#[gpui::test]
fn a_fetch_from_a_remote_that_is_gone_says_so_once_until_it_is_back(cx: &mut TestAppContext) {
    let bare = TestRepo::new_bare();
    let repo = TestRepo::script("write a.txt one\ncommit first");
    repo.git(&[
        "remote",
        "add",
        "origin",
        &bare.path().display().to_string(),
    ]);
    repo.git(&["push", "-q", "-u", "origin", "main"]);
    let away = bare.path().with_extension("away");
    std::fs::rename(bare.path(), &away).unwrap();
    let (_app, _transport, cx) = signed_in(repo, Vec::new(), cx);

    cx.dispatch_action(Fetch);
    cx.run_until_parked();
    // git names the remote only when it fetched several; with one it does not say which.
    assert_eq!(
        gone_banners(cx),
        [
            "Couldn't find a remote of this repository. It may have been deleted, renamed or \
             made private."
        ]
    );

    cx.dispatch_action(Fetch);
    cx.run_until_parked();
    assert_eq!(gone_banners(cx).len(), 1, "said once");

    std::fs::rename(&away, bare.path()).unwrap();
    cx.dispatch_action(Fetch);
    cx.run_until_parked();
    assert_eq!(gone_banners(cx), Vec::<String>::new());
}

/// The bypass dialog lists a secret once, however many commits hold it (the
/// token is in two commits under one id), and only secrets GitHub gave an id (the Stripe
/// key has no unblock link).
#[gpui::test]
fn the_bypass_lists_each_secret_once_however_many_commits_hold_it(cx: &mut TestAppContext) {
    let (repo, _bare) = refusing_remote(&gh013());
    repo.run("write b.txt two\ncommit second");
    let followed = main_followed(&repo);
    let (app, _transport, cx) = signed_in(repo, followed, cx);
    push(cx);
    let refused = banner(PUSH_PROTECTION_TITLE, cx);

    press(&refused, &custom("Bypass…"), cx);
    let bypass = dialog::<BypassDialog>(&app, cx).expect("the bypass opens");
    let lines = bypass.read_with(cx, |dialog, _| dialog.lines());
    assert_eq!(lines.len(), 1, "one row for the token: {lines:?}");
    assert!(
        lines[0].starts_with("GitHub Personal Access Token in "),
        "{lines:?}"
    );
}
