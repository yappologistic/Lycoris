//! First-day trouble: what gets pasted into the clone dialog instead of a clone URL, the
//! writes a repository cannot run before its first commit, a branch name git cannot store
//! beside the branches there are, a fetch or clone without a
//! network, and commands reached for in the middle of a merge or on the first commit. Each
//! says what to do in plain words, or is not offered, and leaves the files alone.

use gpui::{TestAppContext, VisualTestContext};
use lycoris_app::CommandRegistry;
use lycoris_app::branches::CreateBranchDialog;
use lycoris_app::repositories::{CloneDialog, CloneRequest, CloneSource, CloneState, Clones};
use lycoris_app::sync::SyncController;
use lycoris_app::worktrees::NewWorktreeDialog;
use lycoris_git::CloneOptions;
use lycoris_state::Severity;
use lycoris_testkit::TestRepo;

use crate::operations::{all_notices, dialog};
use crate::support::TestApp;

/// What the clone dialog would clone, and under which name, with `pasted` in its URL field.
fn cloned_for(app: &TestApp, pasted: &str, cx: &mut VisualTestContext) -> (String, String) {
    let clone = dialog::<CloneDialog>(app, cx).expect("the clone dialog is open");
    let dest = app.dirs.home().join("anywhere");
    clone.update(cx, |clone, cx| {
        clone
            .url_input()
            .update(cx, |input, cx| input.set_text(pasted, cx));
        clone.path_input().update(cx, |input, cx| {
            input.set_text(&dest.display().to_string(), cx);
        });
    });
    let request = clone
        .read_with(cx, CloneDialog::request)
        .expect("a URL and a folder make a request");
    (request.url, request.name.to_string())
}

#[gpui::test]
fn a_pasted_command_or_repository_page_clones_its_repository(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::new(cx);
    cx.simulate_keystrokes("ctrl-shift-o");
    cx.run_until_parked();
    let clone = dialog::<CloneDialog>(&app, cx).expect("Ctrl+Shift+O opens the clone dialog");
    clone.update_in(cx, |clone, window, cx| {
        clone.set_source(CloneSource::Url, window, cx);
    });

    for (pasted, url) in [
        // A command copied from a README or from the "Code" button.
        (
            "git clone https://github.com/octo/hello.git",
            "https://github.com/octo/hello.git",
        ),
        (
            "git clone --recurse-submodules git@github.com:octo/hello.git hello-copy",
            "git@github.com:octo/hello.git",
        ),
        (
            "gh repo clone octo/hello",
            "https://github.com/octo/hello.git",
        ),
        ("git clone /srv/git/hello.git", "/srv/git/hello.git"),
        // The address bar, on a page inside the repository.
        (
            "https://github.com/octo/hello/tree/main/src",
            "https://github.com/octo/hello.git",
        ),
        (
            "https://github.com/octo/hello/pull/7#issuecomment-1",
            "https://github.com/octo/hello.git",
        ),
        (
            "https://github.com/octo/hello?tab=readme-ov-file",
            "https://github.com/octo/hello.git",
        ),
        (
            "https://github.com/octo/hello.git#readme",
            "https://github.com/octo/hello.git",
        ),
        (
            "https://www.github.com/octo/hello",
            "https://github.com/octo/hello.git",
        ),
        // Typed without the scheme.
        ("github.com/octo/hello", "https://github.com/octo/hello.git"),
        (
            "GitHub.com/octo/hello/issues",
            "https://github.com/octo/hello.git",
        ),
    ] {
        assert_eq!(
            cloned_for(&app, pasted, cx),
            (url.to_owned(), "hello".to_owned()),
            "{pasted}"
        );
    }

    // What git can clone as typed stays as typed, other hosts' nested groups included.
    for (typed, name) in [
        ("https://github.com/octo/hello", "hello"),
        ("https://github.com/octo/hello.git", "hello"),
        ("https://github.com/octo/hello/", "hello"),
        ("git@github.com:octo/hello.git", "hello"),
        ("https://gitlab.com/group/sub/project", "project"),
        ("https://gitlab.com/group/sub/project/-/tree/main", "main"),
        ("https://ghe.example.com/octo/hello/tree/main", "main"),
        ("/srv/git clone/project", "project"),
    ] {
        assert_eq!(
            cloned_for(&app, typed, cx),
            (typed.to_owned(), name.to_owned()),
            "{typed}"
        );
    }
}

/// A repository with files and no commit yet.
const NO_COMMIT_YET: &str = "write a.txt one\nwrite b.txt two\nadd b.txt";

#[gpui::test]
fn stashing_before_the_first_commit_says_what_to_do(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(NO_COMMIT_YET, cx);
    let before = app.repo().git(&["status", "--porcelain"]);

    cx.simulate_keystrokes("ctrl-shift-s");
    cx.run_until_parked();

    let notices = all_notices(cx);
    let failure = notices
        .iter()
        .find(|notice| notice.severity == Severity::Error)
        .unwrap_or_else(|| panic!("the refused stash is reported: {notices:?}"));
    assert_eq!(failure.title, "Stashing changes failed");
    let detail = failure.detail.as_ref().expect("the reason is given");
    assert!(
        detail.contains("no commits yet") && detail.contains("first commit"),
        "{detail}"
    );
    assert_eq!(app.repo().git(&["status", "--porcelain"]), before);
    assert_eq!(app.repo().git(&["stash", "list"]), "");
}

#[gpui::test]
fn a_new_branch_before_the_first_commit_says_what_to_do(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(NO_COMMIT_YET, cx);

    cx.simulate_keystrokes("ctrl-shift-n");
    cx.run_until_parked();
    let create = dialog::<CreateBranchDialog>(&app, cx).expect("the create dialog opens");
    let field = create.read_with(cx, |dialog, _| dialog.name_field().clone());
    field.update(cx, |input, cx| input.set_text("topic", cx));
    create.update_in(cx, CreateBranchDialog::create);
    cx.run_until_parked();

    assert!(
        dialog::<CreateBranchDialog>(&app, cx).is_some(),
        "the dialog stays, with the reason under the field"
    );
    let error = field
        .read_with(cx, |input, _| input.error().cloned())
        .expect("the field says why");
    assert!(
        error.starts_with("This repository has no commits yet"),
        "a sentence, not git's output: {error}"
    );
    assert!(error.contains("first commit"), "{error}");
    assert_eq!(app.repo().git(&["for-each-ref"]), "");
    assert_eq!(
        app.repo().git(&["symbolic-ref", "HEAD"]).trim(),
        "refs/heads/main"
    );
}

/// git keeps branches as files in folders, so `fix/login` cannot exist beside `fix`. git says
/// "cannot lock ref"; the dialog names the branch in the way.
#[gpui::test]
fn a_branch_name_under_an_existing_branch_says_which_one_is_in_the_way(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first\ngit branch fix", cx);
    let refs = app.repo().git(&["for-each-ref"]);

    cx.simulate_keystrokes("ctrl-shift-n");
    cx.run_until_parked();
    let create = dialog::<CreateBranchDialog>(&app, cx).expect("the create dialog opens");
    let field = create.read_with(cx, |dialog, _| dialog.name_field().clone());
    field.update(cx, |input, cx| input.set_text("fix/login", cx));
    create.update_in(cx, CreateBranchDialog::create);
    cx.run_until_parked();

    assert!(
        dialog::<CreateBranchDialog>(&app, cx).is_some(),
        "the dialog stays, with the reason under the field"
    );
    let error = field
        .read_with(cx, |input, _| input.error().cloned())
        .expect("the field says why");
    assert!(
        error.starts_with("A branch named “fix” already exists"),
        "a sentence, not git's output: {error}"
    );
    assert!(error.contains("“fix/”"), "{error}");
    assert_eq!(app.repo().git(&["for-each-ref"]), refs);
    assert_eq!(
        app.repo().git(&["symbolic-ref", "HEAD"]).trim(),
        "refs/heads/main"
    );
}

#[gpui::test]
fn a_new_worktree_before_the_first_commit_says_what_to_do(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(NO_COMMIT_YET, cx);
    cx.simulate_keystrokes("ctrl-shift-w");
    cx.run_until_parked();
    let new = dialog::<NewWorktreeDialog>(&app, cx).expect("Ctrl+Shift+W opens the dialog");

    cx.simulate_input("wip");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();

    // Not git's "invalid reference: HEAD" as "Couldn't find that starting point": nobody
    // typed a starting point.
    let error = new
        .read_with(cx, |new, _| new.error().cloned())
        .expect("the dialog says why under the form");
    assert!(
        error.starts_with("This repository has no commits yet"),
        "{error}"
    );
    assert!(error.contains("first commit"), "{error}");
    let worktrees = app.repo().git(&["worktree", "list", "--porcelain"]);
    assert_eq!(worktrees.matches("worktree ").count(), 1, "{worktrees}");
    assert_eq!(app.repo().git(&["branch", "--list", "wip"]), "");
}

/// An address where nothing listens: the connection is refused at once, which is how every
/// fetch and clone fails without a network.
const NOBODY_HOME: &str = "https://127.0.0.1:1/octo/hello.git";

#[gpui::test]
fn a_fetch_that_cannot_reach_its_server_says_so_in_plain_words(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    repo.git(&["remote", "add", "origin", NOBODY_HOME]);
    let (_app, cx) = TestApp::with(repo, cx);
    let controller = cx
        .update(|_, cx| SyncController::global(cx))
        .expect("the sync controller is installed");

    cx.simulate_keystrokes("ctrl-shift-t");
    cx.run_until_parked();

    // What follows "The last fetch failed: " on the button and in the status bar: the server,
    // not the command line that failed.
    let failure = cx.read(|cx| controller.read(cx).failure(cx));
    assert_eq!(
        failure.as_deref(),
        Some("couldn't reach 127.0.0.1. Check the network connection.")
    );
}

#[gpui::test]
fn a_clone_that_cannot_reach_its_server_says_so_in_plain_words(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::new(cx);
    let dest = app.dirs.home().join("hello");
    let clones = cx.update(|_, cx| Clones::global(cx));
    clones.update(cx, |clones, cx| {
        clones.start(
            CloneRequest {
                name: "hello".into(),
                url: NOBODY_HOME.to_owned(),
                dest: dest.clone(),
                options: CloneOptions::default(),
            },
            cx,
        );
    });
    cx.run_until_parked();

    let state = clones.read_with(cx, |clones, _| clones.run().map(|run| run.state.clone()));
    let Some(CloneState::Failed(failure)) = state else {
        panic!("the clone failed, got {state:?}");
    };
    assert_eq!(
        failure.message.as_ref(),
        "Couldn't reach 127.0.0.1. Check the network connection."
    );
    let detail = failure.detail.expect("git's own words stay behind Details");
    assert!(detail.contains("Failed to connect"), "{detail}");
    assert!(!dest.exists(), "nothing is left behind");
}

/// Two branches that changed the same line of `f.txt`; merging `topic` into `main` stops on
/// the conflict.
const TWO_SIDES: &str = "write f.txt base\ncommit base\nswitch -c topic\nwrite f.txt topic\n\
                         commit topic edit\nswitch main\nwrite f.txt main\ncommit main edit";

#[gpui::test]
fn undoing_the_last_commit_during_a_merge_is_refused_in_a_sentence(cx: &mut TestAppContext) {
    let repo = TestRepo::script(TWO_SIDES);
    let merge = repo.git_output(&["merge", "topic"]);
    assert!(!merge.status.success(), "the merge stops on the conflict");
    let head = repo.rev_parse("HEAD");
    let (app, cx) = TestApp::with(repo, cx);

    // As the palette runs it. History's menu leaves the command out during a merge; the
    // palette and the composer's Undo do not.
    run_command("Undo last commit", cx);

    let notices = all_notices(cx);
    let titles: Vec<&str> = notices.iter().map(|notice| notice.title.as_ref()).collect();
    assert!(
        titles.contains(&"Finish the operation in progress first"),
        "{titles:?}"
    );
    assert!(
        !notices
            .iter()
            .any(|notice| matches!(notice.severity, Severity::Error)),
        "git was not asked for a reset it refuses: {titles:?}"
    );
    assert_eq!(app.repo().rev_parse("HEAD"), head);
    assert!(
        app.repo().path().join(".git/MERGE_HEAD").exists(),
        "the merge is still in progress"
    );
}

/// As [`TWO_SIDES`], and `topic` also adds a file that merges cleanly.
const TWO_SIDES_AND_A_NEW_FILE: &str = "write f.txt base\ncommit base\nswitch -c topic\nwrite f.txt topic\n\
                                        write theirs.txt new\ncommit topic edit\nswitch main\n\
                                        write f.txt main\ncommit main edit";

/// During a merge everything the merge brought is a change. With all of it discarded the
/// merge stayed in progress, and committing recorded `topic` as merged without any of its
/// work. "Discard all changes" points to aborting the merge instead.
#[gpui::test]
fn discarding_everything_during_a_merge_points_to_aborting_it(cx: &mut TestAppContext) {
    let repo = TestRepo::script(TWO_SIDES_AND_A_NEW_FILE);
    let merge = repo.git_output(&["merge", "topic"]);
    assert!(!merge.status.success(), "the merge stops on the conflict");
    let before = repo.git(&["status", "--porcelain"]);
    assert!(
        before.contains("A  theirs.txt"),
        "the merge staged a file: {before}"
    );
    let (app, cx) = TestApp::with(repo, cx);

    cx.simulate_keystrokes("ctrl-shift-backspace");
    cx.run_until_parked();

    let notices = all_notices(cx);
    let titles: Vec<&str> = notices.iter().map(|notice| notice.title.as_ref()).collect();
    assert!(
        titles.contains(&"Abort the merge to discard everything"),
        "{titles:?}"
    );
    assert!(
        !titles.contains(&"Discarded all changes"),
        "nothing was discarded: {titles:?}"
    );
    assert_eq!(app.repo().git(&["status", "--porcelain"]), before);
    assert_eq!(app.repo().read("theirs.txt"), b"new\n");
    assert!(
        app.repo().path().join(".git/MERGE_HEAD").exists(),
        "the merge is still in progress"
    );
}

/// Runs the palette command titled `title` in the focused window.
fn run_command(title: &str, cx: &mut VisualTestContext) {
    let action = cx
        .update(|_, cx| {
            let commands = cx.global::<CommandRegistry>().commands();
            let command = commands
                .iter()
                .find(|command| command.title.as_ref() == title)?;
            Some(command.action.boxed_clone())
        })
        .unwrap_or_else(|| panic!("{title} is registered"));
    cx.update(|window, cx| window.dispatch_action(action, cx));
    cx.run_until_parked();
}

/// Whether "Cherry-pick onto another branch…" asks for the branch, with History showing the
/// repository made by `script` and its newest commit selected.
fn pick_onto_asks_for_a_branch(script: &str, cx: &mut TestAppContext) -> bool {
    let (app, cx) = TestApp::with_repo(script, cx);
    cx.simulate_keystrokes("ctrl-2");
    cx.run_until_parked();
    run_command("Cherry-pick onto another branch…", cx);
    app.shell.read_with(cx, |shell, _| shell.dialog().is_some())
}

#[gpui::test]
fn a_commit_with_a_parent_can_be_picked_onto_another_branch(cx: &mut TestAppContext) {
    assert!(pick_onto_asks_for_a_branch(
        "write a.txt one\ncommit first\nbranch other\nwrite b.txt two\ncommit second",
        cx
    ));
}

/// The first commit of a history has no parent to take its change against: picked onto
/// another branch it failed with "the single parent of … that a pick is made against not
/// found". It is not offered.
#[gpui::test]
fn the_first_commit_is_not_offered_for_a_pick_onto_another_branch(cx: &mut TestAppContext) {
    assert!(!pick_onto_asks_for_a_branch(
        "write a.txt one\ncommit first\nbranch other",
        cx
    ));
}
