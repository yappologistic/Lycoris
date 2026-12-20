//! User stories of a developer on a busy team repository, end to end through the real UI:
//! teammates push to `main` all day (a second clone and the git CLI play them), the
//! developer fetches, switches between recent branches, rebases a feature branch onto `main`
//! and resolves its conflicts file by file, cleans the branch up in the rebase editor before
//! review, force-pushes with a lease that must never drop a teammate's commit, merges,
//! cherry-picks and reverts with conflicts, and works with pull requests and their checks.
//!
//! Every story presses the keys (or clicks the elements) a user would, then checks what the
//! user sees and what git says, git being the oracle. GitHub answers come from hand-written
//! replay exchanges; nothing goes to the network.

use std::fmt::Write as _;

use gpui::{Modifiers, TestAppContext, VisualTestContext};
use lycoris_app::conflicts::ConflictPanel;
use lycoris_git::Resolution;
use lycoris_state::{Notice, NoticeAction};
use lycoris_testkit::TestRepo;

use crate::operations::{all_notices, banners, conflict_panel, dialog, last_toast, toasts};
use crate::support::{TestApp, active_model};

// ---------------------------------------------------------------------------------------
// The team: a shared bare remote, a teammate's clone and the developer's clone.
// ---------------------------------------------------------------------------------------

/// The shared remote, a teammate's clone that pushes behind the developer's back, and the
/// developer's clone (the one the app opens). `main` holds `a.txt`, `b.txt` and `c.txt`.
fn team() -> (TestRepo, TestRepo, TestRepo) {
    let origin = TestRepo::new_bare();
    let teammate = TestRepo::clone_of(&origin);
    teammate.run(
        "write a.txt base a
         write b.txt base b
         write c.txt base c
         commit Start the project
         git push -q origin HEAD",
    );
    let mine = TestRepo::clone_of(&origin);
    (origin, teammate, mine)
}

/// The teammate catches up with `branch` on the remote, runs `script`, and pushes it.
fn teammate_pushes(teammate: &TestRepo, branch: &str, script: &str) {
    teammate.run(&format!(
        "git fetch -q origin\ngit checkout -q -B {branch} origin/{branch}\n{script}\n\
         git push -q origin HEAD:{branch}"
    ));
}

// ---------------------------------------------------------------------------------------
// What the user does and sees.
// ---------------------------------------------------------------------------------------

/// Presses `keys` and lets the work they start finish.
fn keys(cx: &mut VisualTestContext, keys: &str) {
    cx.simulate_keystrokes(keys);
    cx.run_until_parked();
}

/// Runs the palette command that `query` finds first, as a user typing it would.
fn palette(cx: &mut VisualTestContext, query: &str) {
    keys(cx, "ctrl-k");
    cx.simulate_input(query);
    cx.run_until_parked();
    keys(cx, "enter");
}

/// Clicks the element drawn with debug selector `selector`.
fn click(selector: &str, cx: &mut VisualTestContext) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let selector: &'static str = Box::leak(selector.to_owned().into_boxed_str());
    let bounds = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is drawn"));
    cx.simulate_click(bounds.center(), Modifiers::none());
    cx.run_until_parked();
}

/// Clicks the operation banner's button labelled `label`.
fn click_banner(label: &str, cx: &mut VisualTestContext) {
    click(&format!("banner-action:{label}"), cx);
}

/// The newest banner's title.
fn banner_title(cx: &mut VisualTestContext) -> Option<String> {
    banners(cx).pop().map(|banner| banner.title.to_string())
}

/// Every notice title showing, for failure messages.
fn titles(cx: &mut VisualTestContext) -> Vec<String> {
    all_notices(cx)
        .iter()
        .map(|notice| notice.title.to_string())
        .collect()
}

/// Selects the conflicted file `path` in `panel` and resolves it with `resolution`.
fn resolve(
    panel: &gpui::Entity<ConflictPanel>,
    path: &str,
    resolution: Resolution,
    cx: &mut VisualTestContext,
) {
    let index = panel
        .read_with(cx, |panel, _| {
            panel.files().iter().position(|file| file.path == path)
        })
        .unwrap_or_else(|| panic!("{path} is listed as conflicted"));
    panel.update(cx, |panel, cx| {
        panel.select(index, cx);
        panel.resolve(resolution, cx);
    });
    cx.run_until_parked();
}

/// Makes the app read the repository again (tests have no file watcher).
fn refresh(cx: &mut VisualTestContext) {
    keys(cx, "f5");
}

// ---------------------------------------------------------------------------------------
// git, the oracle.
// ---------------------------------------------------------------------------------------

fn current_branch(repo: &TestRepo) -> String {
    repo.git(&["branch", "--show-current"]).trim().to_owned()
}

/// Subjects reachable from `rev`, newest first.
fn subjects(repo: &TestRepo, rev: &str) -> Vec<String> {
    repo.git(&["log", "--format=%s", rev])
        .lines()
        .map(str::to_owned)
        .collect()
}

/// The paths git still reports as unmerged.
fn unmerged(repo: &TestRepo) -> String {
    repo.git(&["diff", "--name-only", "--diff-filter=U"])
}

fn rebase_in_progress(repo: &TestRepo) -> bool {
    let git_dir = repo.path().join(".git");
    git_dir.join("rebase-merge").exists() || git_dir.join("rebase-apply").exists()
}

fn is_ancestor(repo: &TestRepo, ancestor: &str, of: &str) -> bool {
    repo.git_output(&["merge-base", "--is-ancestor", ancestor, of])
        .status
        .success()
}

// ---------------------------------------------------------------------------------------
// Stories.
// ---------------------------------------------------------------------------------------

/// As a developer with a local commit on `main`, when a teammate pushes, auto-fetch brings
/// their commit in quietly; Pull asks how to join the diverged histories, rebasing replays my
/// commit on theirs, and Push publishes it. Pressing Push twice in a row pushes once and
/// shows no error.
#[gpui::test]
fn a_teammates_push_arrives_by_auto_fetch_and_pull_rebase_replays_my_work(cx: &mut TestAppContext) {
    let (origin, teammate, mine) = team();
    mine.run("write mine.txt my work\ncommit My work");
    let (app, cx) = TestApp::with(mine, cx);

    teammate_pushes(
        &teammate,
        "main",
        "write a.txt teammate a\ncommit Teammate's fix",
    );
    let minutes = crate::support::app_state(cx, |state, cx| {
        state
            .settings
            .read(cx)
            .settings()
            .behaviour
            .auto_fetch_minutes
    });
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(u64::from(minutes) * 60 + 1));
    cx.run_until_parked();
    assert_eq!(
        app.repo().rev_parse("origin/main"),
        origin.rev_parse("main"),
        "auto-fetch brought the teammate's commit"
    );
    assert!(
        toasts(cx).is_empty(),
        "auto-fetch is quiet: {:?}",
        titles(cx)
    );

    // Pull: the histories diverged, so it asks; Rebase replays my commit on theirs.
    keys(cx, "ctrl-shift-down");
    click("sync-ask-rebase", cx);
    assert_eq!(
        app.repo().rev_parse("HEAD~1"),
        origin.rev_parse("main"),
        "my commit sits on the teammate's"
    );
    assert_eq!(subjects(app.repo(), "HEAD")[0], "My work");
    assert_eq!(app.repo().read("a.txt"), b"teammate a\n");

    // The clicked button goes away with the question and takes the focus with it, so click
    // back into the Changes screen before using the keyboard again.
    click("nav-Changes", cx);
    // An impatient double press of Push: one push, no rejection, no error.
    keys(cx, "ctrl-shift-up ctrl-shift-up");
    assert_eq!(origin.rev_parse("main"), app.repo().rev_parse("HEAD"));
    assert!(
        banners(cx).is_empty() && toasts(cx).iter().all(|toast| !toast.title.contains("ail")),
        "a second press while pushing is harmless: {:?}",
        titles(cx)
    );
}

/// As a developer hopping between review branches, the switcher lists the branches I was on
/// most recently first, so Ctrl+B ↓ Enter takes me back to the previous one, like
/// `git switch -`.
#[gpui::test]
fn the_switcher_lists_recent_branches_first_so_down_enter_goes_back(cx: &mut TestAppContext) {
    let (_origin, _teammate, mine) = team();
    // Visited in this order: alpha, beta, gamma, then back on main.
    mine.run(
        "branch alpha
         branch beta
         branch gamma
         branch zulu
         switch alpha
         switch beta
         switch gamma
         switch main",
    );
    let (app, cx) = TestApp::with(mine, cx);

    keys(cx, "ctrl-b");
    keys(cx, "down enter");
    // (The recent branches load after the switcher opens; ↓ Enter typed in the same instant
    // still lands on an alphabetical row.)
    assert_eq!(
        current_branch(app.repo()),
        "gamma",
        "the first row under Current is the branch I left last"
    );
    keys(cx, "ctrl-b");
    keys(cx, "down enter");
    assert_eq!(current_branch(app.repo()), "main", "and back again");
    keys(cx, "ctrl-b");
    keys(cx, "down down enter");
    assert_eq!(
        current_branch(app.repo()),
        "beta",
        "the second most recent comes next, before alphabetical alpha"
    );
}

/// `feature` has two commits; the teammate changed the same three files on `main`. Rebasing
/// `feature` onto `main` stops at each commit; the developer keeps their side of one file,
/// edits another by hand and marks it resolved, continues from the banner, resolves the next
/// stop, and the rebase finishes. Ctrl+Z then takes the whole rebase back in one step and
/// Ctrl+Shift+Z redoes it.
#[gpui::test]
fn rebasing_onto_main_resolving_file_by_file_then_undo_and_redo_the_whole_rebase(
    cx: &mut TestAppContext,
) {
    let (_origin, teammate, mine) = team();
    mine.run(
        "switch -c feature
         write a.txt feature a
         write b.txt feature b
         commit Feature touches a and b
         write c.txt feature c
         commit Feature touches c",
    );
    teammate_pushes(
        &teammate,
        "main",
        "write a.txt main a\nwrite b.txt main b\nwrite c.txt main c\ncommit Teammate rewrites all",
    );
    mine.run("git fetch -q\ngit branch -f main origin/main");
    let before = mine.rev_parse("feature");
    let (app, cx) = TestApp::with(mine, cx);
    let panel = conflict_panel(cx);

    // "Rebase current branch onto main" (as the Branches screen's menu opens it), Enter.
    let model = active_model(cx).expect("a repository is open");
    cx.update(|_, cx| {
        lycoris_app::branches::RebaseDialog::open(model, Some("main".to_owned()), cx);
    });
    cx.run_until_parked();
    keys(cx, "enter");
    assert!(
        rebase_in_progress(app.repo()),
        "the rebase stopped: {:?}",
        titles(cx)
    );
    assert_eq!(
        banner_title(cx).as_deref(),
        Some("Rebasing feature onto main, commit 1 of 2: 2 files have conflicts")
    );

    // a.txt: keep mine. b.txt: merge by hand, then mark resolved.
    resolve(&panel, "a.txt", Resolution::Theirs, cx);
    app.repo().write("b.txt", "main b and feature b\n");
    refresh(cx);
    resolve(&panel, "b.txt", Resolution::MarkResolved, cx);
    assert_eq!(unmerged(app.repo()), "");
    assert_eq!(
        banner_title(cx).as_deref(),
        Some("Rebasing feature onto main, commit 1 of 2: ready to continue")
    );
    click_banner("Continue rebase", cx);

    assert_eq!(
        banner_title(cx).as_deref(),
        Some("Rebasing feature onto main, commit 2 of 2: 1 file has conflicts"),
        "{:?}",
        titles(cx)
    );
    resolve(&panel, "c.txt", Resolution::Theirs, cx);
    click_banner("Continue rebase", cx);

    assert!(!rebase_in_progress(app.repo()), "{:?}", titles(cx));
    assert!(banners(cx).is_empty(), "{:?}", titles(cx));
    assert_eq!(current_branch(app.repo()), "feature");
    assert_eq!(
        subjects(app.repo(), "feature"),
        [
            "Feature touches c",
            "Feature touches a and b",
            "Teammate rewrites all",
            "Start the project"
        ]
    );
    assert_eq!(app.repo().git(&["show", "feature:a.txt"]), "feature a\n");
    assert_eq!(
        app.repo().git(&["show", "feature:b.txt"]),
        "main b and feature b\n"
    );
    assert_eq!(app.repo().git(&["show", "feature:c.txt"]), "feature c\n");
    assert_eq!(app.repo().git(&["status", "--porcelain"]), "");
    let rebased = app.repo().rev_parse("feature");
    let toast = last_toast(cx).expect("the finished rebase is reported");
    assert!(toast.undo.is_some(), "the rebase is undoable: {toast:?}");

    // The clicked banner button goes away with the banner and takes the focus with it: click
    // back into the Changes screen before using the keyboard again.
    click("nav-Changes", cx);
    // One Ctrl+Z takes back the whole rebase, both stops included.
    keys(cx, "ctrl-z");
    assert_eq!(app.repo().rev_parse("feature"), before, "{:?}", titles(cx));
    assert_eq!(current_branch(app.repo()), "feature");
    keys(cx, "ctrl-shift-z");
    assert_eq!(
        app.repo().rev_parse("feature"),
        rebased,
        "redo puts the rebased branch back: {:?}",
        titles(cx)
    );
}

/// Before asking for review, the developer cleans up a pushed feature branch in the rebase
/// editor (newest first, as `git log` shows it): rewords the WIP commit, folds the typo fix
/// into it, squashes the tests into the API commit, drops the debug logging and moves the
/// docs commit last. A teammate pushed a review nit to the branch meanwhile: the force push
/// with lease is refused and their commit survives; the banner's Fetch brings it in. (The
/// lease is the fetched tip, so once fetched a second force push replaces their commit.)
#[gpui::test]
fn cleaning_up_before_review_then_force_push_is_refused_when_the_remote_moved(
    cx: &mut TestAppContext,
) {
    use lycoris_app::rebase_editor::{EditBase, Open, RebaseEditor};
    use lycoris_git::Verb;

    let (origin, teammate, mine) = team();
    mine.run(
        "switch -c feature
         write p.txt parser
         commit WIP
         write d.txt docs
         commit Write docs
         write p.txt parser fixed
         commit fix typo
         write api.txt api
         commit Add the API
         write t.txt tests
         commit Test the API
         write log.txt debug
         commit debug logging
         git push -q -u origin feature",
    );
    let (app, cx) = TestApp::with(mine, cx);
    let base = app.repo().rev_parse("main");

    cx.dispatch_action(Open {
        base: EditBase::Above(base.parse().unwrap()),
    });
    cx.run_until_parked();
    let editor = dialog::<RebaseEditor>(&app, cx).expect("the rebase editor opens");
    editor.update(cx, |editor, cx| editor.set_newest_first(true, cx));
    cx.run_until_parked();
    // Git's order underneath: WIP, docs, typo, API, tests, logging. Newest first on screen.
    let summaries = |cx: &mut VisualTestContext| -> Vec<String> {
        editor.read_with(cx, |editor, _| {
            editor
                .plan()
                .items
                .iter()
                .map(|item| item.summary.to_string())
                .collect()
        })
    };
    let row = |name: &str, cx: &mut VisualTestContext| -> usize {
        summaries(cx)
            .iter()
            .position(|summary| summary == name)
            .unwrap_or_else(|| panic!("{name} is in the plan"))
    };
    let select = |name: &str, cx: &mut VisualTestContext| {
        let index = row(name, cx);
        editor.update(cx, |editor, cx| editor.select(index, cx));
        let focus = editor.read_with(cx, gpui::Focusable::focus_handle);
        cx.update(|window, cx| window.focus(&focus, cx));
    };
    // Drop the logging, squash the tests into the API commit, fold the typo fix into WIP
    // after moving it up under WIP (Alt+↓ moves down the screen: earlier in the plan).
    select("debug logging", cx);
    keys(cx, "d");
    select("Test the API", cx);
    keys(cx, "s");
    select("fix typo", cx);
    keys(cx, "alt-down f");
    // Reword WIP.
    select("WIP", cx);
    keys(cx, "r");
    keys(cx, "ctrl-a");
    cx.simulate_input("Add the parser");
    keys(cx, "escape");
    // Move the docs commit last (to the top of the screen): Alt+↑ until it is newest.
    select("Write docs", cx);
    keys(cx, "alt-up alt-up alt-up alt-up");
    assert_eq!(
        summaries(cx),
        [
            "WIP",
            "fix typo",
            "Add the API",
            "Test the API",
            "debug logging",
            "Write docs"
        ],
        "the plan in git's order"
    );
    let verbs: Vec<Verb> = editor.read_with(cx, |editor, _| {
        editor.plan().items.iter().map(|i| i.verb.clone()).collect()
    });
    assert_eq!(
        verbs,
        [
            Verb::Reword("Add the parser".to_owned()),
            Verb::Fixup,
            Verb::Pick,
            Verb::Squash,
            Verb::Drop,
            Verb::Pick
        ]
    );
    keys(cx, "ctrl-enter");
    // The branch is pushed: rewriting it asks first.
    assert!(
        app.shell.read_with(cx, |shell, _| shell.dialog().is_some()),
        "rewriting pushed history asks"
    );
    keys(cx, "enter");
    assert_eq!(
        subjects(app.repo(), "feature"),
        [
            "Write docs",
            "Add the API",
            "Add the parser",
            "Start the project"
        ],
        "{:?}",
        titles(cx)
    );
    assert_eq!(app.repo().read("p.txt"), b"parser fixed\n");
    assert!(!app.repo().path().join("log.txt").exists());
    assert_eq!(
        app.repo()
            .git(&["log", "-1", "--format=%B", "feature~1"])
            .trim_end(),
        "Add the API\n\nTest the API"
    );

    // The teammate pushes to the feature branch after my last fetch: the lease refuses.
    teammate_pushes(
        &teammate,
        "feature",
        "write review.txt nit\ncommit Address review nit",
    );
    let theirs = origin.rev_parse("feature");
    palette(cx, "force push");
    assert!(
        dialog::<lycoris_app::sync::ForcePushDialog>(&app, cx).is_some(),
        "force push asks first"
    );
    keys(cx, "enter");
    assert_eq!(origin.rev_parse("feature"), theirs, "their commit survives");
    let rejected = banners(cx)
        .into_iter()
        .find(|notice| notice.title.starts_with("Push rejected"))
        .unwrap_or_else(|| panic!("the rejection shows: {:?}", titles(cx)));
    assert!(
        rejected
            .actions
            .contains(&NoticeAction::Custom("Fetch".into()))
    );

    // The banner's Fetch brings their commit in, so I can see what I would replace.
    click_banner("Fetch", cx);
    assert_eq!(app.repo().rev_parse("origin/feature"), theirs);
    assert_eq!(
        origin.rev_parse("feature"),
        theirs,
        "their commit is still there"
    );
}

/// The developer merges `main` into their branch, gets conflicts, resolves one file, then
/// changes their mind: Abort warns that the resolution will be lost, and confirming leaves
/// the branch exactly as it was.
#[gpui::test]
fn merging_main_with_conflicts_then_aborting_warns_that_resolutions_are_lost(
    cx: &mut TestAppContext,
) {
    let (_origin, teammate, mine) = team();
    mine.run(
        "switch -c feature
         write a.txt feature a
         write b.txt feature b
         commit Feature work",
    );
    teammate_pushes(
        &teammate,
        "main",
        "write a.txt main a\nwrite b.txt main b\ncommit Teammate work",
    );
    mine.run("git fetch -q\ngit branch -f main origin/main");
    let before = mine.rev_parse("HEAD");
    let (app, cx) = TestApp::with(mine, cx);
    let panel = conflict_panel(cx);

    keys(cx, "ctrl-shift-m");
    cx.simulate_input("main");
    cx.run_until_parked();
    keys(cx, "enter");
    assert!(
        app.repo().path().join(".git/MERGE_HEAD").exists(),
        "{:?}",
        titles(cx)
    );
    assert_eq!(
        banner_title(cx).as_deref(),
        Some("Merging main into feature: 2 files have conflicts")
    );
    resolve(&panel, "a.txt", Resolution::Ours, cx);

    click_banner("Abort merge", cx);
    assert!(
        app.shell.read_with(cx, |shell, _| shell.dialog().is_some()),
        "aborting would lose the resolution of a.txt, so it asks"
    );
    assert!(app.repo().path().join(".git/MERGE_HEAD").exists());
    keys(cx, "enter");
    assert!(!app.repo().path().join(".git/MERGE_HEAD").exists());
    assert_eq!(app.repo().rev_parse("HEAD"), before);
    assert_eq!(app.repo().git(&["status", "--porcelain"]), "");
    assert_eq!(banners(cx), Vec::<Notice>::new());
}

// ---------------------------------------------------------------------------------------
// Pull requests: the repository's `origin` is `ada/widgets` on github.com. git reaches the
// team's bare remote through `url.<bare>.insteadOf` in the fixture home's global
// configuration, which the app's git reads and its repository reader (gix, repository
// configuration only) does not, so the app still sees a GitHub remote.
// ---------------------------------------------------------------------------------------

/// [`team`] with the developer's clone pointing `origin` at `ada/widgets` on GitHub.
fn hosted_team() -> (TestRepo, TestRepo, TestRepo) {
    let (origin, teammate, mine) = team();
    mine.git(&["remote", "set-url", "origin", crate::pull_requests::ORIGIN]);
    let rewrite = format!("url.{}.insteadOf", origin.path().display());
    mine.git(&["config", "--global", &rewrite, crate::pull_requests::ORIGIN]);
    (origin, teammate, mine)
}

/// The exchanges of the scenario file `name` under `tests/fixtures/scenarios_team/`, as the
/// JSON objects [`crate::repositories::open_app`] takes, after the sign-in's.
fn scenario(name: &str) -> Vec<String> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/scenarios_team")
        .join(format!("{name}.json"));
    let text = std::fs::read_to_string(&path).unwrap();
    // The file must load as a replay scenario on its own too.
    let validation = lycoris_github::ReplayTransport::from_json(&text).unwrap();
    // Intentional: this temporary transport only validates scenario JSON syntax before prepending viewer.
    validation.allow_unused("load-only schema validation of scenario JSON");
    let file: serde_json::Value = serde_json::from_str(&text).unwrap();
    let mut exchanges = vec![crate::repositories::viewer()];
    exchanges.extend(
        file["exchanges"]
            .as_array()
            .unwrap()
            .iter()
            .map(ToString::to_string),
    );
    exchanges
}

/// Opens the app over `repo` signed in to github.com, serving scenario `name`.
fn signed_in<'a>(
    repo: TestRepo,
    name: &str,
    cx: &'a mut TestAppContext,
) -> (
    TestApp,
    std::sync::Arc<lycoris_github::ReplayTransport>,
    &'a mut VisualTestContext,
) {
    let (app, transport, cx) = crate::repositories::open_app(Some(repo), &scenario(name), None, cx);
    crate::repositories::sign_in(cx);
    cx.run_until_parked();
    (app, transport, cx)
}

/// The GraphQL operations sent, with their variables, for failure messages.
fn graphql_sent(transport: &lycoris_github::ReplayTransport) -> String {
    transport
        .requests()
        .iter()
        .filter(|request| request.url().path() == "/graphql")
        .fold(String::new(), |mut sent, request| {
            let body: serde_json::Value =
                serde_json::from_slice(request.body_bytes()).unwrap_or_default();
            let _ = writeln!(sent, "{} {}", body["operationName"], body["variables"]);
            sent
        })
}

/// The JSON body of the one request sent as `method url`.
fn sent_body(
    transport: &lycoris_github::ReplayTransport,
    method: &str,
    url: &str,
) -> serde_json::Value {
    let sent: Vec<_> = transport
        .requests()
        .into_iter()
        .filter(|request| request.method().as_str() == method && request.url().as_str() == url)
        .collect();
    assert_eq!(sent.len(), 1, "one {method} {url}");
    serde_json::from_slice(sent[0].body_bytes()).unwrap()
}

/// As a developer with a finished but unpublished branch, Ctrl+R opens the pull request form
/// filled from the commit and the repository's template; I make it a draft and press Enter:
/// the branch is pushed first, then GitHub receives exactly the title, body, head, base and
/// draft flag shown. (Enter in the reviewer field also submits the form, so no reviewer is
/// picked here.) The title bar then shows #12 with failing checks; the checks popover's
/// "Re-run failed" re-runs the failed workflow run once.
#[gpui::test]
fn creating_a_draft_pull_request_pushes_first_and_sends_what_the_form_shows(
    cx: &mut TestAppContext,
) {
    use lycoris_app::pull_requests::CreatePullRequestDialog;

    let (origin, _teammate, mine) = hosted_team();
    mine.run(
        "switch -c login-form
         write .github/pull_request_template.md ## What\\n\\n## Why\\n
         write login.txt validate
         commit Validate the login form",
    );
    let (app, transport, cx) = signed_in(mine, "create_pull_unpublished", cx);
    assert!(
        cx.debug_bounds("pull-request-number").is_none(),
        "an unpublished branch has no pull request to show"
    );

    keys(cx, "ctrl-r");
    let form = dialog::<CreatePullRequestDialog>(&app, cx).expect("Ctrl+R opens the create form");
    form.read_with(cx, |form, cx| {
        assert_eq!(
            form.title_field().read(cx).text(),
            "Validate the login form"
        );
        assert_eq!(
            form.body_field().read(cx).text(),
            "## What\n\n## Why",
            "the repository's template fills the body"
        );
        assert_eq!(form.head_ref(), "login-form");
        assert_eq!(form.base().1.as_deref(), Some("main"));
    });

    // Make it a draft, then Enter in the title field submits.
    form.update(cx, |form, cx| form.set_draft(true, cx));
    keys(cx, "enter");

    assert!(
        dialog::<CreatePullRequestDialog>(&app, cx).is_none(),
        "the form closes on success: {:?}",
        form.read_with(cx, |form, _| form.error().cloned())
    );
    assert_eq!(
        origin.rev_parse("refs/heads/login-form"),
        app.repo().rev_parse("login-form"),
        "the branch was pushed before the pull request was created"
    );
    assert_eq!(
        app.repo()
            .git(&["rev-parse", "--abbrev-ref", "login-form@{upstream}"]),
        "origin/login-form\n"
    );
    assert_eq!(
        sent_body(
            &transport,
            "POST",
            "https://api.github.com/repos/ada/widgets/pulls"
        ),
        serde_json::json!({
            "title": "Validate the login form",
            "head": "login-form",
            "base": "main",
            "body": "## What\n\n## Why",
            "draft": true,
            "maintainer_can_modify": true
        })
    );
    assert_eq!(
        last_toast(cx)
            .map(|toast| toast.title.to_string())
            .as_deref(),
        Some("Created #12")
    );

    // The indicator shows #12 with failing checks; Re-run failed re-runs run 41 once.
    assert!(cx.debug_bounds("pull-request-number").is_some());
    click("pull-request-checks", cx);
    click("checks-rerun-failed", cx);
    let reruns: Vec<String> = transport
        .requests()
        .iter()
        .map(|request| request.url().to_string())
        .filter(|url| url.contains("rerun-failed-jobs"))
        .collect();
    assert_eq!(
        reruns,
        ["https://api.github.com/repos/ada/widgets/actions/runs/41/rerun-failed-jobs"]
    );
    assert_eq!(
        transport.unmatched(),
        Vec::<String>::new(),
        "{}",
        graphql_sent(&transport)
    );
    assert_eq!(transport.unused(), Vec::<String>::new());
}

/// As a reviewer, I open the branch switcher, move to its Pull requests tab, filter for
/// alice's pull request and check it out with Ctrl+Enter: a local `fix-login` tracking
/// `origin/fix-login` at alice's latest commit.
#[gpui::test]
fn checking_out_a_teammates_pull_request_from_the_switcher(cx: &mut TestAppContext) {
    let (origin, teammate, mine) = hosted_team();
    teammate.run(
        "switch -c fix-login
         write login.txt redirect fixed
         commit Fix the login redirect
         git push -q origin fix-login",
    );
    mine.run("switch -c scratch");
    let (app, transport, cx) = signed_in(mine, "checkout_pull_from_switcher", cx);

    keys(cx, "ctrl-b ctrl-tab");
    cx.simulate_input("redirect");
    cx.run_until_parked();
    keys(cx, "ctrl-enter");

    assert_eq!(current_branch(app.repo()), "fix-login", "{:?}", titles(cx));
    assert_eq!(
        app.repo().rev_parse("fix-login"),
        origin.rev_parse("fix-login"),
        "at alice's latest commit"
    );
    assert_eq!(
        app.repo()
            .git(&["rev-parse", "--abbrev-ref", "fix-login@{upstream}"]),
        "origin/fix-login\n"
    );
    assert_eq!(
        transport.unmatched(),
        Vec::<String>::new(),
        "{}",
        graphql_sent(&transport)
    );
}

/// I already have an unrelated local `fix-login` of my own. Checking out alice's pull
/// request leaves mine alone and makes `pr-31-fix-login` tracking hers.
#[gpui::test]
fn checking_out_a_pull_request_whose_branch_name_is_taken_keeps_my_branch(cx: &mut TestAppContext) {
    let (origin, teammate, mine) = hosted_team();
    teammate.run(
        "switch -c fix-login
         write login.txt redirect fixed
         commit Fix the login redirect
         git push -q origin fix-login",
    );
    mine.run(
        "switch -c fix-login\nwrite mine.txt my own attempt\ncommit My attempt\nswitch -c scratch",
    );
    let my_attempt = mine.rev_parse("fix-login");
    let (app, transport, cx) = signed_in(mine, "checkout_pull_from_switcher", cx);

    keys(cx, "ctrl-b ctrl-tab");
    cx.simulate_input("redirect");
    cx.run_until_parked();
    keys(cx, "ctrl-enter");

    assert_eq!(
        current_branch(app.repo()),
        "pr-31-fix-login",
        "{:?}",
        titles(cx)
    );
    assert_eq!(
        app.repo().rev_parse("pr-31-fix-login"),
        origin.rev_parse("fix-login")
    );
    assert_eq!(
        app.repo().rev_parse("fix-login"),
        my_attempt,
        "mine is untouched"
    );
    assert_eq!(
        transport.unmatched(),
        Vec::<String>::new(),
        "{}",
        graphql_sent(&transport)
    );
}

// ---------------------------------------------------------------------------------------
// History: cherry-pick and revert that conflict.
// ---------------------------------------------------------------------------------------

/// Shows the History screen with Ctrl+2, lists every branch, and selects commit `rev`.
fn select_in_history(app: &TestApp, rev: &str, cx: &mut VisualTestContext) {
    use lycoris_app::history::{HistoryScreen, Scope};

    keys(cx, "ctrl-2");
    let history = app
        .shell
        .read_with(cx, |shell, _| {
            shell.screen_view(lycoris_app::Screen::History)
        })
        .expect("Ctrl+2 shows History")
        .downcast::<HistoryScreen>()
        .expect("a history screen");
    history.update(cx, |history, cx| history.set_scope(Scope::All, cx));
    cx.run_until_parked();
    let target: lycoris_git::Oid = app.repo().rev_parse(rev).parse().unwrap();
    cx.update(|window, cx| {
        history.update(cx, |history, cx| history.select_commit(target, window, cx));
    });
    cx.run_until_parked();
}

/// A teammate's fix on `main` touches a line my release branch changed too. Cherry-picking
/// it from History stops with the banner; I keep the fix's version, continue, and the
/// release branch gets the fix with its own message. Reverting an old commit whose lines
/// changed since stops too; Abort puts the branch back exactly.
#[gpui::test]
fn cherry_pick_and_revert_that_conflict_stop_with_the_banner_and_finish_or_abort(
    cx: &mut TestAppContext,
) {
    let (_origin, teammate, mine) = team();
    teammate_pushes(
        &teammate,
        "main",
        "write a.txt fixed a\ncommit Fix the crash in a",
    );
    mine.run(
        "git fetch -q
         switch -c release
         write a.txt release a
         commit Prepare the release
         write b.txt release b
         commit Bump b",
    );
    let (app, cx) = TestApp::with(mine, cx);
    let panel = conflict_panel(cx);

    select_in_history(&app, "origin/main", cx);
    palette(cx, "cherry-pick");
    assert!(
        app.repo().path().join(".git/CHERRY_PICK_HEAD").exists(),
        "the cherry-pick stopped: {:?}",
        titles(cx)
    );
    let stopped = banner_title(cx).unwrap_or_default();
    assert!(
        stopped.contains("1 file has conflicts"),
        "{stopped:?} / {:?}",
        titles(cx)
    );
    resolve(&panel, "a.txt", Resolution::Theirs, cx);
    let continue_label = banners(cx)
        .pop()
        .and_then(|banner| {
            banner.actions.iter().find_map(|action| match action {
                NoticeAction::Custom(name) if name.starts_with("Continue") => {
                    Some(name.to_string())
                }
                _ => None,
            })
        })
        .unwrap_or_else(|| panic!("the banner offers Continue: {:?}", titles(cx)));
    click_banner(&continue_label, cx);
    assert!(!app.repo().path().join(".git/CHERRY_PICK_HEAD").exists());
    assert_eq!(subjects(app.repo(), "HEAD")[0], "Fix the crash in a");
    assert_eq!(app.repo().read("a.txt"), b"fixed a\n");
    assert!(banners(cx).is_empty(), "{:?}", titles(cx));

    // Revert "Prepare the release": a.txt changed since, so it conflicts. Abort.
    let before = app.repo().rev_parse("HEAD");
    select_in_history(&app, "release~2", cx);
    palette(cx, "revert commit");
    assert!(
        app.repo().path().join(".git/REVERT_HEAD").exists(),
        "the revert stopped: {:?}",
        titles(cx)
    );
    let abort_label = banners(cx)
        .pop()
        .and_then(|banner| {
            banner.actions.iter().find_map(|action| match action {
                NoticeAction::Custom(name) if name.starts_with("Abort") => Some(name.to_string()),
                _ => None,
            })
        })
        .unwrap_or_else(|| panic!("the banner offers Abort: {:?}", titles(cx)));
    click_banner(&abort_label, cx);
    if app.shell.read_with(cx, |shell, _| shell.dialog().is_some()) {
        keys(cx, "enter");
    }
    assert!(!app.repo().path().join(".git/REVERT_HEAD").exists());
    assert_eq!(app.repo().rev_parse("HEAD"), before);
    assert_eq!(app.repo().git(&["status", "--porcelain"]), "");
}

// ---------------------------------------------------------------------------------------
// Housekeeping: merged branches and tags.
// ---------------------------------------------------------------------------------------

/// After my pull request was merged, I delete the branch from the Branches screen with
/// Delete and Enter, delete it on the remote too, then tag the release on `main` and push
/// the tag. git and the remote agree at each step.
#[gpui::test]
fn deleting_a_merged_branch_here_and_on_the_remote_then_tagging_the_release(
    cx: &mut TestAppContext,
) {
    use lycoris_app::branches::{DeleteBranchDialog, DeleteRemoteBranchDialog};
    use lycoris_app::tags::{CreateTag, CreateTagDialog};

    let (origin, teammate, mine) = team();
    mine.run(
        "switch -c done-feature
         write f.txt feature
         commit Finish the feature
         git push -q -u origin done-feature",
    );
    // A teammate merges the pull request on the remote.
    teammate_pushes(
        &teammate,
        "main",
        "git merge -q --no-ff origin/done-feature -m Merge_pull_request_7",
    );
    mine.run("git fetch -q\nswitch main\ngit merge -q --ff-only origin/main");
    let (app, cx) = TestApp::with(mine, cx);

    click("nav-Branches", cx);
    // The list opens on the checked-out branch; the merged branch is the next row.
    keys(cx, "down delete");
    let delete = dialog::<DeleteBranchDialog>(&app, cx)
        .unwrap_or_else(|| panic!("Delete asks first: {:?}", titles(cx)));
    // Enter deletes it here. ("Also delete on origin" is out of the keyboard's reach: Tab
    // does not move between a dialog's controls.)
    keys(cx, "enter");
    assert!(
        dialog::<DeleteBranchDialog>(&app, cx).is_none(),
        "{delete:?}"
    );
    assert_eq!(
        app.repo().git(&["branch", "--list", "done-feature"]),
        "",
        "deleted here"
    );
    assert!(
        last_toast(cx).is_some_and(|toast| toast.undo.is_some()),
        "a local delete can be undone"
    );

    // Deleting origin/done-feature, as its row in the Remote section does, asks, then
    // deletes it on the remote.
    let model = active_model(cx).expect("a repository is open");
    cx.update(|window, cx| {
        lycoris_app::Shell::open_dialog(window, cx, |window, cx| {
            DeleteRemoteBranchDialog::new(
                model,
                "origin".to_owned(),
                "done-feature".to_owned(),
                window,
                cx,
            )
        })
    });
    cx.run_until_parked();
    keys(cx, "enter");
    assert_eq!(
        origin.git(&["ls-remote", "--heads", ".", "done-feature"]),
        "",
        "deleted on the remote"
    );
    assert_ne!(origin.git(&["ls-remote", "--heads", ".", "main"]), "");

    // Tag the release at main and push it.
    cx.dispatch_action(CreateTag { target: None });
    cx.run_until_parked();
    let create = dialog::<CreateTagDialog>(&app, cx).expect("the create tag dialog opens");
    let name = create.read_with(cx, |dialog, _| dialog.name_field().clone());
    name.update(cx, |field, cx| field.set_text("v1.2.0", cx));
    keys(cx, "enter");
    assert_eq!(
        app.repo().rev_parse("v1.2.0^{commit}"),
        app.repo().rev_parse("main")
    );
    palette(cx, "push all tags");
    assert_eq!(
        origin.rev_parse("refs/tags/v1.2.0^{commit}"),
        app.repo().rev_parse("main"),
        "{:?}",
        titles(cx)
    );
}

// ---------------------------------------------------------------------------------------
// Abuse: leaving a rebase stopped while doing other things.
// ---------------------------------------------------------------------------------------

/// The developer's clone with `feature` (two commits, each conflicting with the teammate's
/// rewrite of `main`), `main` caught up with the remote, and `feature` checked out.
fn conflicting_feature() -> (TestRepo, TestRepo, TestRepo) {
    let (origin, teammate, mine) = team();
    mine.run(
        "switch -c feature
         write a.txt feature a
         commit Feature touches a
         write b.txt feature b
         commit Feature touches b",
    );
    teammate_pushes(
        &teammate,
        "main",
        "write a.txt main a\nwrite b.txt main b\ncommit Teammate rewrites a and b",
    );
    mine.run("git fetch -q\ngit branch -f main origin/main");
    (origin, teammate, mine)
}

/// Starts "Rebase feature onto main" in the app and checks it stopped at the first commit.
fn start_rebase_onto_main(app: &TestApp, cx: &mut VisualTestContext) {
    let model = active_model(cx).expect("a repository is open");
    cx.update(|_, cx| {
        lycoris_app::branches::RebaseDialog::open(model, Some("main".to_owned()), cx);
    });
    cx.run_until_parked();
    keys(cx, "enter");
    assert!(rebase_in_progress(app.repo()), "{:?}", titles(cx));
}

/// Mid-rebase, the developer switches to another repository to answer a question there: its
/// screens show no banner and the conflict panel is empty. Switching back brings the stop
/// back, and the rebase finishes from the banner.
#[gpui::test]
fn switching_repositories_during_a_rebase_stop_keeps_each_repository_apart(
    cx: &mut TestAppContext,
) {
    let (_origin, _teammate, mine) = conflicting_feature();
    let (app, cx) = TestApp::with(mine, cx);
    let panel = conflict_panel(cx);
    start_rebase_onto_main(&app, cx);
    let other = TestRepo::script("write notes.txt notes\ncommit Notes");
    cx.update(|_, cx| lycoris_app::repositories::add_folder(other.path().to_owned(), cx));
    cx.run_until_parked();

    // The other repository is active now.
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("banner-action:Abort rebase").is_none(),
        "the other repository shows no rebase banner"
    );
    assert!(panel.read_with(cx, |panel, _| !panel.is_visible()));
    assert_eq!(other.git(&["status", "--porcelain"]), "");

    // Ctrl+T back to the team repository.
    keys(cx, "ctrl-t");
    let name = app
        .repo()
        .path()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    cx.simulate_input(&name);
    cx.run_until_parked();
    keys(cx, "enter");
    assert_eq!(
        banner_title(cx).as_deref(),
        Some("Rebasing feature onto main, commit 1 of 2: 1 file has conflicts"),
        "{:?}",
        titles(cx)
    );
    resolve(&panel, "a.txt", Resolution::Theirs, cx);
    click_banner("Continue rebase", cx);
    resolve(&panel, "b.txt", Resolution::Theirs, cx);
    click_banner("Continue rebase", cx);
    assert!(!rebase_in_progress(app.repo()), "{:?}", titles(cx));
    assert_eq!(
        subjects(app.repo(), "feature"),
        [
            "Feature touches b",
            "Feature touches a",
            "Teammate rewrites a and b",
            "Start the project"
        ]
    );
    assert_eq!(other.git(&["log", "--format=%s"]), "Notes\n", "untouched");
}

/// Opens a second app over the data directory and repository of a first one, as starting
/// Lycoris again after quitting does.
fn restart(
    dirs: crate::support::Dirs,
    repo: TestRepo,
    cx: &mut TestAppContext,
) -> (TestApp, &mut VisualTestContext) {
    let home = repo.home().to_owned();
    let paths = dirs.paths.clone();
    cx.update(|cx| {
        let services = crate::support::test_services(Some(paths), Some(&home), cx);
        lycoris_app::init(services, cx);
    });
    let (shell, cx) = cx.add_window_view(lycoris_app::Shell::new);
    cx.run_until_parked();
    (
        TestApp {
            dirs,
            repo: Some(repo),
            shell,
        },
        cx,
    )
}

/// The developer resolves the first file of a stopped rebase, quits, and starts the app
/// again: the banner is back at the same stop, the resolution is kept, the rebase finishes,
/// and one Ctrl+Z still takes back the whole rebase started before the restart.
#[gpui::test]
fn restarting_the_app_mid_rebase_resumes_the_stop_and_undo_still_covers_it(
    first: &mut TestAppContext,
    second: &mut TestAppContext,
) {
    let (_origin, _teammate, mine) = conflicting_feature();
    let before = mine.rev_parse("feature");
    let (app, cx) = TestApp::with(mine, first);
    let panel = conflict_panel(cx);
    start_rebase_onto_main(&app, cx);
    resolve(&panel, "a.txt", Resolution::Theirs, cx);
    let TestApp { dirs, repo, .. } = app;

    let (app, cx) = restart(dirs, repo.expect("the team clone"), second);
    let panel = conflict_panel(cx);
    assert!(rebase_in_progress(app.repo()));
    assert_eq!(
        banner_title(cx).as_deref(),
        Some("Rebasing feature onto main, commit 1 of 2: ready to continue"),
        "the stop and its resolution survive the restart: {:?}",
        titles(cx)
    );
    click_banner("Continue rebase", cx);
    resolve(&panel, "b.txt", Resolution::Theirs, cx);
    click_banner("Continue rebase", cx);
    assert!(!rebase_in_progress(app.repo()), "{:?}", titles(cx));
    assert_eq!(app.repo().read("a.txt"), b"feature a\n");
    assert_eq!(app.repo().read("b.txt"), b"feature b\n");

    click("nav-Changes", cx);
    keys(cx, "ctrl-z");
    assert_eq!(
        app.repo().rev_parse("feature"),
        before,
        "undo covers the rebase started before the restart: {:?}",
        titles(cx)
    );
}

/// My unpushed commit on `main` and a teammate's pushed commit change the same line. Pull
/// asks how to join them; rebasing stops on the conflict with a banner that names both
/// sides. I keep my line, continue, and push: the remote gets the teammate's commit with
/// mine on top. (Abort, tried first, puts my commit back untouched.)
#[gpui::test]
fn pull_rebase_that_conflicts_can_be_aborted_or_resolved_and_pushed(cx: &mut TestAppContext) {
    let (origin, teammate, mine) = team();
    mine.run("write a.txt my a\ncommit My change to a");
    let mine_head = mine.rev_parse("HEAD");
    let (app, cx) = TestApp::with(mine, cx);
    let panel = conflict_panel(cx);
    teammate_pushes(
        &teammate,
        "main",
        "write a.txt their a\ncommit Their change to a",
    );
    let theirs = origin.rev_parse("main");

    keys(cx, "ctrl-shift-t");
    keys(cx, "ctrl-shift-down");
    click("sync-ask-rebase", cx);
    assert!(rebase_in_progress(app.repo()), "{:?}", titles(cx));
    assert_eq!(
        banner_title(cx).as_deref(),
        Some("Rebasing main onto origin/main, commit 1 of 1: 1 file has conflicts")
    );
    click_banner("Abort rebase", cx);
    assert!(!rebase_in_progress(app.repo()));
    assert_eq!(app.repo().rev_parse("HEAD"), mine_head, "my commit is back");
    assert_eq!(app.repo().read("a.txt"), b"my a\n");

    // Again, and this time resolve: keep my line.
    click("nav-Changes", cx);
    keys(cx, "ctrl-shift-down");
    click("sync-ask-rebase", cx);
    resolve(&panel, "a.txt", Resolution::Theirs, cx);
    click_banner("Continue rebase", cx);
    assert!(!rebase_in_progress(app.repo()), "{:?}", titles(cx));
    assert_eq!(app.repo().rev_parse("HEAD~1"), theirs);
    assert_eq!(app.repo().read("a.txt"), b"my a\n");
    click("nav-Changes", cx);
    keys(cx, "ctrl-shift-up");
    assert_eq!(origin.rev_parse("main"), app.repo().rev_parse("HEAD"));
    assert!(
        is_ancestor(&origin, &theirs, "main"),
        "their commit is kept"
    );
}
