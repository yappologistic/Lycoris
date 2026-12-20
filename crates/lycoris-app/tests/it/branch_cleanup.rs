//! "Clean up branches…" and "Push to…" over real repositories and local
//! bare remotes, with git as the oracle: which branches the cleanup offers, that deleting
//! them is one step with one Undo, that a branch that moved stops the whole deletion, and
//! that "Push to…" runs the refspec it shows.

use std::collections::BTreeSet;

use gpui::{TestAppContext, VisualTestContext};
use lycoris_app::branches::{CleanUp, CleanupDialog};
use lycoris_app::sync::{PushTo, PushToDialog};
use lycoris_git::command_log;
use lycoris_state::NoticeAction;
use lycoris_store::DataDb;
use lycoris_testkit::TestRepo;

use crate::operations::{banners, dialog, last_toast};
use crate::support::{TestApp, active_model};

/// A clone of a bare `origin` on `main` with: `merged-a` and `merged-b` (behind `main`),
/// `merged-c` (merged with a merge commit), `gone-x` (its upstream deleted on the remote,
/// one commit `main` lacks) and `wip` (never pushed, one commit `main` lacks).
fn cleanup_fixture() -> (TestRepo, TestRepo) {
    let origin = TestRepo::new_bare();
    let seed = TestRepo::clone_of(&origin);
    seed.run("write a.txt one\ncommit first\ngit push -q origin HEAD");
    let repo = TestRepo::clone_of(&origin);
    repo.run(
        "branch merged-a\nbranch merged-b\n\
         switch -c merged-c\nwrite c.txt c\ncommit c work\nswitch main\n\
         write m.txt m\ncommit main work\nmerge merged-c\n\
         switch -c gone-x\nwrite g.txt g\ncommit g work\ngit push -q -u origin gone-x\n\
         switch main\ngit push -q origin --delete gone-x\ngit fetch -q --prune\n\
         switch -c wip\nwrite w.txt w\ncommit w work\nswitch main",
    );
    (origin, repo)
}

/// Every local branch with its tip, as git lists them.
fn heads(repo: &TestRepo) -> String {
    repo.git(&[
        "for-each-ref",
        "--format=%(refname:short) %(objectname)",
        "refs/heads",
    ])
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

fn open_cleanup(app: &TestApp, cx: &mut VisualTestContext) -> gpui::Entity<CleanupDialog> {
    cx.dispatch_action(CleanUp);
    cx.run_until_parked();
    dialog::<CleanupDialog>(app, cx).expect("the cleanup dialog opens")
}

/// The candidates are git's own answer: the branches `git branch --merged main` lists plus
/// those whose upstream is gone, without `main` (current and default). Merged ones start
/// ticked; the gone one with commits of its own does not.
#[gpui::test]
fn the_cleanup_offers_merged_and_gone_branches_only(cx: &mut TestAppContext) {
    let (_origin, repo) = cleanup_fixture();
    let (app, cx) = TestApp::with(repo, cx);

    let cleanup = open_cleanup(&app, cx);

    let rows = cleanup.read_with(cx, |dialog, _| dialog.rows());
    let merged = app
        .repo()
        .git(&["branch", "--merged", "main", "--format=%(refname:short)"]);
    let gone = app.repo().git(&[
        "for-each-ref",
        "--format=%(refname:short) %(upstream:track)",
        "refs/heads",
    ]);
    let oracle: BTreeSet<String> = merged
        .lines()
        .map(str::to_owned)
        .chain(
            gone.lines()
                .filter(|line| line.ends_with("[gone]"))
                .filter_map(|line| line.split(' ').next().map(str::to_owned)),
        )
        .filter(|name| name != "main")
        .collect();
    assert_eq!(
        oracle,
        ["gone-x", "merged-a", "merged-b", "merged-c"]
            .map(str::to_owned)
            .into(),
        "the fixture has what the test is about"
    );
    assert_eq!(
        rows.iter()
            .map(|(name, _)| name.clone())
            .collect::<BTreeSet<_>>(),
        oracle
    );
    assert_eq!(
        rows,
        [
            ("gone-x".to_owned(), false),
            ("merged-a".to_owned(), true),
            ("merged-b".to_owned(), true),
            ("merged-c".to_owned(), true),
        ],
        "only the branch with commits main lacks starts unticked"
    );
}

/// Deleting three branches is one job: git no longer lists them, the oplog gains exactly one
/// entry, and one Undo puts all three back at their commits.
#[gpui::test]
fn the_cleanup_deletes_the_ticked_branches_as_one_undoable_step(cx: &mut TestAppContext) {
    let (_origin, repo) = cleanup_fixture();
    let (app, cx) = TestApp::with(repo, cx);
    let before = heads(app.repo());
    let entries_before = entries(&app, cx);
    let cleanup = open_cleanup(&app, cx);

    // Enter alone confirms nothing: the dialog has no default action.
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(heads(app.repo()), before);

    cleanup.update_in(cx, CleanupDialog::delete);
    cx.run_until_parked();

    let after = heads(app.repo());
    let names: Vec<&str> = after
        .lines()
        .filter_map(|line| line.split(' ').next())
        .collect();
    assert_eq!(names, ["gone-x", "main", "wip"]);
    assert!(dialog::<CleanupDialog>(&app, cx).is_none(), "it closed");
    assert_eq!(
        entries(&app, cx),
        entries_before + 1,
        "exactly one oplog entry for the three branches"
    );
    let toast = last_toast(cx).expect("a toast offers Undo");
    assert_eq!(toast.title.as_ref(), "Deleted 3 branches");
    assert!(
        toast
            .actions
            .iter()
            .any(|action| matches!(action, NoticeAction::Undo(_)))
    );
    // The upstream settings went with the branches.
    assert_eq!(
        app.repo()
            .git_output(&["config", "--get-regexp", r"^branch\.merged-"])
            .stdout,
        b""
    );

    let root = app.shell.read_with(cx, gpui::Focusable::focus_handle);
    cx.update(|window, cx| root.focus(window, cx));
    cx.simulate_keystrokes("ctrl-z");
    cx.run_until_parked();
    assert_eq!(heads(app.repo()), before, "one Undo restores all three");
}

/// A branch that moved after the list was read stops the whole deletion: nothing goes, and
/// the dialog says which branch it was.
#[gpui::test]
fn a_branch_that_moved_since_the_list_was_read_deletes_nothing(cx: &mut TestAppContext) {
    let (_origin, repo) = cleanup_fixture();
    let (app, cx) = TestApp::with(repo, cx);
    let cleanup = open_cleanup(&app, cx);
    app.repo().git(&["branch", "-f", "merged-b", "wip"]);
    let before = heads(app.repo());

    cleanup.update_in(cx, CleanupDialog::delete);
    cx.run_until_parked();

    assert_eq!(heads(app.repo()), before, "all or nothing");
    let error = cleanup
        .read_with(cx, |dialog, _| dialog.error())
        .expect("the dialog says why");
    assert_eq!(
        error.as_ref(),
        "Nothing was deleted: merged-b changed since this list was read."
    );
    assert!(dialog::<CleanupDialog>(&app, cx).is_some(), "it stays open");
}

/// With nothing merged and nothing gone there is no dialog, only a sentence.
#[gpui::test]
fn the_cleanup_says_so_when_there_is_nothing_to_clean_up(cx: &mut TestAppContext) {
    let origin = TestRepo::new_bare();
    let seed = TestRepo::clone_of(&origin);
    seed.run("write a.txt one\ncommit first\ngit push -q origin HEAD");
    let repo = TestRepo::clone_of(&origin);
    repo.run("switch -c wip\nwrite w.txt w\ncommit w work\nswitch main");
    let (app, cx) = TestApp::with(repo, cx);

    cx.dispatch_action(CleanUp);
    cx.run_until_parked();

    assert!(dialog::<CleanupDialog>(&app, cx).is_none());
    assert_eq!(
        last_toast(cx).map(|toast| toast.title.to_string()),
        Some("No branches to clean up".to_owned())
    );
}

// Push to…

/// The `git push` lines the runner received after log position `since`.
fn pushes_since(since: u64) -> Vec<String> {
    command_log()
        .entries()
        .into_iter()
        .filter(|entry| entry.sequence > since && entry.line.starts_with("git push"))
        .map(|entry| entry.line)
        .collect()
}

/// A clone of `origin` one commit ahead on `main`, with a second empty remote `backup`.
fn two_remotes() -> (TestRepo, TestRepo, TestRepo) {
    let origin = TestRepo::new_bare();
    let backup = TestRepo::new_bare();
    let seed = TestRepo::clone_of(&origin);
    seed.run("write a.txt one\ncommit first\ngit push -q origin HEAD");
    let repo = TestRepo::clone_of(&origin);
    repo.git(&["remote", "add", "backup", backup.path().to_str().unwrap()]);
    repo.run("write b.txt two\ncommit second");
    (origin, backup, repo)
}

fn open_push_to(app: &TestApp, cx: &mut VisualTestContext) -> gpui::Entity<PushToDialog> {
    cx.dispatch_action(PushTo);
    cx.run_until_parked();
    dialog::<PushToDialog>(app, cx).expect("the push dialog opens")
}

/// The dialog starts at the default remote and the same branch name; what it shows is what
/// git receives, and the branch arrives under the chosen name on the chosen remote only.
#[gpui::test]
fn push_to_runs_the_refspec_it_shows(cx: &mut TestAppContext) {
    let (origin, backup, repo) = two_remotes();
    let (app, cx) = TestApp::with(repo, cx);
    let origin_before = origin.rev_parse("main");
    let push_to = open_push_to(&app, cx);
    assert_eq!(
        push_to.read_with(cx, PushToDialog::preview),
        Some("git push origin refs/heads/main:refs/heads/main".to_owned())
    );

    let backup_index = push_to.read_with(cx, |dialog, _| {
        dialog
            .remotes()
            .iter()
            .position(|remote| remote == "backup")
            .expect("backup is offered")
    });
    push_to.update(cx, |dialog, cx| dialog.choose_remote(backup_index, cx));
    let field = push_to.read_with(cx, |dialog, _| dialog.destination_field().clone());
    field.update(cx, |field, cx| field.set_text("release/1", cx));
    cx.run_until_parked();
    let shown = push_to
        .read_with(cx, PushToDialog::preview)
        .expect("a destination is named");
    assert_eq!(
        shown,
        "git push backup refs/heads/main:refs/heads/release/1"
    );

    let since = command_log().recorded();
    push_to.update_in(cx, PushToDialog::push);
    cx.run_until_parked();

    // The runner's line is the shown one plus the flags every push carries.
    let ran = pushes_since(since);
    assert_eq!(ran.len(), 1, "{ran:?}");
    assert_eq!(
        ran[0].replace(" --porcelain --progress --end-of-options", ""),
        shown
    );
    assert_eq!(
        backup.git(&["ls-remote", "--heads", "."]),
        format!("{}\trefs/heads/release/1\n", app.repo().rev_parse("main"))
    );
    assert_eq!(
        origin.rev_parse("main"),
        origin_before,
        "origin was not touched"
    );
    assert!(dialog::<PushToDialog>(&app, cx).is_none(), "it closed");
}

/// Ticking the upstream box adds `--set-upstream` to the shown command and to the one run;
/// the branch then tracks the destination.
#[gpui::test]
fn push_to_sets_the_upstream_only_when_asked(cx: &mut TestAppContext) {
    let (_origin, _backup, repo) = two_remotes();
    let (app, cx) = TestApp::with(repo, cx);
    let push_to = open_push_to(&app, cx);
    let backup_index = push_to.read_with(cx, |dialog, _| {
        dialog
            .remotes()
            .iter()
            .position(|remote| remote == "backup")
            .expect("backup is offered")
    });
    push_to.update(cx, |dialog, cx| {
        dialog.choose_remote(backup_index, cx);
        dialog.set_upstream(true, cx);
    });
    let shown = push_to
        .read_with(cx, PushToDialog::preview)
        .expect("a destination is named");
    assert_eq!(
        shown,
        "git push --set-upstream backup refs/heads/main:refs/heads/main"
    );

    let since = command_log().recorded();
    push_to.update_in(cx, PushToDialog::push);
    cx.run_until_parked();

    let ran = pushes_since(since);
    assert_eq!(ran.len(), 1, "{ran:?}");
    assert!(ran[0].contains(" --set-upstream "), "{ran:?}");
    assert!(
        ran[0].ends_with(" backup refs/heads/main:refs/heads/main"),
        "{ran:?}"
    );
    assert_eq!(
        app.repo()
            .git(&["rev-parse", "--abbrev-ref", "main@{upstream}"]),
        "backup/main\n"
    );
}

/// The dialog never forces: a destination that has commits the branch lacks refuses the
/// push, the remote keeps its commits, and the usual banner says so.
#[gpui::test]
fn push_to_a_branch_that_is_ahead_is_refused_not_forced(cx: &mut TestAppContext) {
    let (origin, _backup, repo) = two_remotes();
    let other = TestRepo::clone_of(&origin);
    other.run("write c.txt remote\ncommit remote work\ngit push -q origin HEAD");
    let remote_head = origin.rev_parse("main");
    let (app, cx) = TestApp::with(repo, cx);
    let push_to = open_push_to(&app, cx);

    let since = command_log().recorded();
    push_to.update_in(cx, PushToDialog::push);
    cx.run_until_parked();

    assert_eq!(
        origin.rev_parse("main"),
        remote_head,
        "nothing was overwritten"
    );
    assert!(
        pushes_since(since)
            .iter()
            .all(|line| !line.contains("--force")),
        "no force flag of any kind"
    );
    let banners = banners(cx);
    assert!(
        banners
            .iter()
            .any(|notice| notice.title.starts_with("Push rejected")),
        "{:?}",
        banners.iter().map(|n| &n.title).collect::<Vec<_>>()
    );
}

/// An empty destination shows no command and pushes nothing.
#[gpui::test]
fn push_to_needs_a_destination(cx: &mut TestAppContext) {
    let (_origin, _backup, repo) = two_remotes();
    let (app, cx) = TestApp::with(repo, cx);
    let push_to = open_push_to(&app, cx);
    let field = push_to.read_with(cx, |dialog, _| dialog.destination_field().clone());
    field.update(cx, |field, cx| field.set_text("  ", cx));
    cx.run_until_parked();
    assert_eq!(push_to.read_with(cx, PushToDialog::preview), None);

    let since = command_log().recorded();
    push_to.update_in(cx, PushToDialog::push);
    cx.run_until_parked();

    assert_eq!(pushes_since(since), Vec::<String>::new());
    assert!(dialog::<PushToDialog>(&app, cx).is_some(), "it stays open");
}

/// A dialog that is not the cleanup dialog: the prompt sheet git asks through, say.
struct OtherDialog;

impl gpui::Render for OtherDialog {
    fn render(
        &mut self,
        _: &mut gpui::Window,
        _: &mut gpui::Context<'_, Self>,
    ) -> impl gpui::IntoElement {
        gpui::div()
    }
}

/// A deletion that ends after another dialog took the cleanup dialog's place
/// closes only the cleanup dialog, never the one on top.
#[gpui::test]
fn a_deletion_that_ends_under_another_dialog_leaves_that_dialog_open(cx: &mut TestAppContext) {
    let (_origin, repo) = cleanup_fixture();
    let (app, cx) = TestApp::with(repo, cx);
    // Held, as a covering prompt sheet holds the dialog it covers.
    let cleanup = open_cleanup(&app, cx);
    cleanup.update_in(cx, CleanupDialog::delete);
    let other = cx.update(|window, cx| {
        let other = gpui::AppContext::new(cx, |_| OtherDialog);
        app.shell.update(cx, |shell, cx| {
            shell.show_dialog_view(other.clone().into(), window, cx);
        });
        other
    });
    cx.run_until_parked();

    assert!(
        !heads(app.repo()).contains("merged-a"),
        "the deletion went through"
    );
    assert_eq!(
        app.shell
            .read_with(cx, |shell, _| shell.dialog().map(gpui::AnyView::entity_id)),
        Some(other.entity_id()),
        "the dialog on top stays open"
    );
}
