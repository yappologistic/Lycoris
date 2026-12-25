//! The rewrites of more than one git step, each checked against git and its undo
//! entry: run from the History screen's commands, git's state asserted, `Ctrl+Z` back to the
//! state before (every ref, `HEAD`, the index, the working tree, the stash list),
//! `Ctrl+Shift+Z` forward again, and exactly one oplog entry added.
//!
//! Also here: the refusals that make no git call, the pending task drawn in the click's
//! frame, and the rebase editor opened with rows already set.

use std::collections::BTreeMap;
use std::time::SystemTime;

use gpui::{Entity, TestAppContext, VisualTestContext};
use lycoris_app::history::{
    AmendWithStaged, CherryPickOnto, HistoryScreen, MoveToBranchDialog, MoveToNewBranch,
    PickOntoDialog, RevertCommit, Show,
};
use lycoris_app::operations::rewrite;
use lycoris_app::rebase_editor::{self, RebaseEditor};
use lycoris_app::{AppState, Screen};
use lycoris_git::{Oid, Verb};
use lycoris_state::NoticeAction;
use lycoris_store::DataDb;
use lycoris_testkit::{TestRepo, porcelain_status};

use crate::operations::{dialog, last_toast, refresh};
use crate::support::{TestApp, active_model};

/// Four commits on `main`, each adding a file: `c0` to `c3`.
const FOUR: &str = "write a.txt zero
commit c0
write b.txt one
commit c1
write c.txt two
commit c2
write d.txt three
commit c3";

/// Shows the History screen and returns its view.
fn open(app: &TestApp, cx: &mut VisualTestContext) -> Entity<HistoryScreen> {
    cx.dispatch_action(Show);
    cx.run_until_parked();
    app.shell
        .read_with(cx, |shell, _| shell.screen_view(Screen::History))
        .expect("the screen was built")
        .downcast::<HistoryScreen>()
        .expect("a history screen")
}

fn oid(app: &TestApp, rev: &str) -> Oid {
    app.repo().rev_parse(rev).parse().unwrap()
}

/// Selects the commits from `newest` down to `oldest` in the list.
fn select(
    app: &TestApp,
    history: &Entity<HistoryScreen>,
    newest: &str,
    oldest: &str,
    cx: &mut VisualTestContext,
) {
    let (anchor, cursor) = (oid(app, newest), oid(app, oldest));
    cx.update(|window, cx| {
        history.update(cx, |history, cx| {
            history.select_range(anchor, cursor, window, cx);
        });
    });
    cx.run_until_parked();
}

fn stdout(repo: &TestRepo, args: &[&str]) -> String {
    String::from_utf8_lossy(&repo.git_output(args).stdout).into_owned()
}

/// Everything an undo must put back: `HEAD`, every ref, the index, the working tree's
/// status and changes, and the stash list.
fn state(app: &TestApp) -> String {
    let repo = app.repo();
    let symbolic = stdout(repo, &["symbolic-ref", "-q", "HEAD"]);
    let head = if symbolic.is_empty() {
        stdout(repo, &["rev-parse", "HEAD"])
    } else {
        symbolic
    };
    let refs: String = stdout(repo, &["for-each-ref", "--format=%(refname) %(objectname)"])
        .lines()
        .filter(|line| !line.starts_with("refs/lycoris/"))
        .flat_map(|line| [line, "\n"])
        .collect();
    format!(
        "HEAD {head}\n{refs}\nindex:\n{}\nstatus: {:?}\nchanges:\n{}\nstashes:\n{}",
        stdout(repo, &["ls-files", "-s"]),
        porcelain_status(repo.path()),
        stdout(repo, &["diff"]),
        stdout(repo, &["stash", "list", "--format=%H"]),
    )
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

/// Presses `keys` with the shell root focused (outside any text field, whose own undo would
/// take them).
fn press_keys(app: &TestApp, keys: &str, cx: &mut VisualTestContext) {
    let root = app.shell.read_with(cx, gpui::Focusable::focus_handle);
    cx.update(|window, cx| root.focus(window, cx));
    cx.simulate_keystrokes(keys);
    cx.run_until_parked();
}

/// The check every rewrite passes: it changed the repository and added exactly one oplog
/// entry; `Ctrl+Z` gives the state before, `Ctrl+Shift+Z` the state after. Returns the state
/// after.
fn undoes_and_redoes_as_one_entry(
    app: &TestApp,
    before: &str,
    entries_before: usize,
    cx: &mut VisualTestContext,
) -> String {
    let after = state(app);
    assert_ne!(after, before, "the rewrite changed the repository");
    assert_eq!(
        entries(app, cx),
        entries_before + 1,
        "exactly one oplog entry for the rewrite"
    );
    press_keys(app, "ctrl-z", cx);
    assert_eq!(state(app), before, "Ctrl+Z restores the state before");
    press_keys(app, "ctrl-shift-z", cx);
    assert_eq!(state(app), after, "Ctrl+Shift+Z redoes the rewrite");
    after
}

fn subjects(app: &TestApp, rev: &str) -> Vec<String> {
    app.repo()
        .git(&["log", "--format=%s", rev])
        .lines()
        .map(str::to_owned)
        .collect()
}

fn toast_title(cx: &mut VisualTestContext) -> String {
    last_toast(cx).map_or_else(String::new, |toast| toast.title.to_string())
}

/// A clone of an origin holding `c0` and `c1`, with `c2` and `c3` not pushed yet, and
/// the origin.
fn two_unpushed() -> (TestRepo, TestRepo) {
    let origin = TestRepo::script(
        "write a.txt zero
         commit c0
         write b.txt one
         commit c1",
    );
    let repo = TestRepo::clone_of(&origin);
    repo.run(
        "write c.txt two
         commit c2
         write d.txt three
         commit c3",
    );
    // The caller keeps the origin alive for the test's length; tests read only the
    // remote-tracking refs, but a fetch must still find it.
    (repo, origin)
}

// ---- Revert several commits ----

#[gpui::test]
fn reverting_three_commits_makes_three_reverts_and_one_entry(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(FOUR, cx);
    let history = open(&app, cx);
    select(&app, &history, "HEAD", "HEAD~2", cx);
    let (before, entries_before) = (state(&app), entries(&app, cx));

    cx.dispatch_action(RevertCommit);
    cx.run_until_parked();

    assert_eq!(
        subjects(&app, "HEAD"),
        [
            "Revert \"c1\"",
            "Revert \"c2\"",
            "Revert \"c3\"",
            "c3",
            "c2",
            "c1",
            "c0"
        ],
        "newest first, one revert commit each"
    );
    assert_eq!(app.repo().git(&["ls-files"]).trim(), "a.txt");
    assert_eq!(toast_title(cx), "Reverted 3 commits");
    undoes_and_redoes_as_one_entry(&app, &before, entries_before, cx);
}

// ---- Amend an older commit ----

#[gpui::test]
fn amending_an_older_commit_folds_the_staged_changes_into_it(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(FOUR, cx);
    app.repo().write("b.txt", "one, amended\n");
    app.repo().git(&["add", "b.txt"]);
    // An unstaged change rides along untouched.
    app.repo().write("d.txt", "three, edited\n");
    refresh(cx);
    let history = open(&app, cx);
    select(&app, &history, "HEAD~2", "HEAD~2", cx);
    let (before, entries_before) = (state(&app), entries(&app, cx));

    cx.dispatch_action(AmendWithStaged);
    cx.run_until_parked();

    assert_eq!(subjects(&app, "HEAD"), ["c3", "c2", "c1", "c0"]);
    assert_eq!(
        app.repo().git(&["show", "HEAD~2:b.txt"]),
        "one, amended\n",
        "c1's tree holds the staged change"
    );
    assert_eq!(
        app.repo()
            .git(&["show", "--stat", "--format=", "HEAD~2"])
            .lines()
            .next()
            .map(|line| line.split('|').next().unwrap_or("").trim().to_owned()),
        Some("b.txt".to_owned())
    );
    assert_eq!(
        app.repo().git(&["diff", "--cached", "--name-only"]),
        "",
        "nothing is left staged"
    );
    assert_eq!(app.repo().git(&["diff", "--name-only"]).trim(), "d.txt");
    assert!(
        toast_title(cx).starts_with("Amended "),
        "{}",
        toast_title(cx)
    );
    undoes_and_redoes_as_one_entry(&app, &before, entries_before, cx);
}

#[gpui::test]
fn amending_with_nothing_staged_says_so_and_runs_nothing(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(FOUR, cx);
    let history = open(&app, cx);
    select(&app, &history, "HEAD~2", "HEAD~2", cx);
    let (before, entries_before) = (state(&app), entries(&app, cx));
    let tasks_before = cx.update(|_, cx| AppState::global(cx).tasks.read(cx).tasks().count());

    cx.dispatch_action(AmendWithStaged);
    cx.run_until_parked();

    assert_eq!(toast_title(cx), rewrite::NOTHING_STAGED);
    assert_eq!(state(&app), before);
    assert_eq!(entries(&app, cx), entries_before);
    assert_eq!(
        cx.update(|_, cx| AppState::global(cx).tasks.read(cx).tasks().count()),
        tasks_before,
        "no job was queued: no git call"
    );
}

#[gpui::test]
fn amending_a_pushed_commit_asks_first(cx: &mut TestAppContext) {
    let (repo, _origin) = two_unpushed();
    repo.write("b.txt", "one, amended\n");
    repo.git(&["add", "b.txt"]);
    let (app, cx) = TestApp::with(repo, cx);
    let history = open(&app, cx);
    // c1 is on origin/main.
    select(&app, &history, "HEAD~2", "HEAD~2", cx);
    let (before, entries_before) = (state(&app), entries(&app, cx));

    cx.dispatch_action(AmendWithStaged);
    cx.run_until_parked();
    assert!(
        app.shell.read_with(cx, |shell, _| shell.dialog().is_some()),
        "the pushed-history question is asked"
    );
    assert_eq!(state(&app), before, "nothing changes before the answer");
    assert_eq!(entries(&app, cx), entries_before, "and nothing is recorded");

    cx.dispatch_action(lycoris_ui::dialog::Cancel);
    cx.run_until_parked();
    assert_eq!(state(&app), before, "Cancel changes nothing");
    assert_eq!(entries(&app, cx), entries_before);

    cx.dispatch_action(AmendWithStaged);
    cx.run_until_parked();
    cx.dispatch_action(lycoris_ui::dialog::Confirm);
    cx.run_until_parked();
    assert_eq!(app.repo().git(&["show", "HEAD~2:b.txt"]), "one, amended\n");
    undoes_and_redoes_as_one_entry(&app, &before, entries_before, cx);
}

/// Asked before the refusal, "Rewrite pushed history?" could only be answered in vain.
#[gpui::test]
fn amending_the_commit_a_shallow_clone_is_cut_at_is_refused_without_a_question(
    cx: &mut TestAppContext,
) {
    let origin = TestRepo::script(FOUR);
    let clone = TestRepo::new();
    let url = format!("file://{}", origin.path().display());
    clone.git(&["remote", "add", "origin", &url]);
    clone.git(&["fetch", "-q", "--depth=2", "origin"]);
    clone.git(&["checkout", "-q", "-B", "main", "--track", "origin/main"]);
    clone.write("c.txt", "two, amended\n");
    clone.git(&["add", "c.txt"]);
    let (app, cx) = TestApp::with(clone, cx);
    let history = open(&app, cx);
    select(&app, &history, "HEAD~1", "HEAD~1", cx);
    let before = state(&app);

    cx.dispatch_action(AmendWithStaged);
    cx.run_until_parked();

    assert!(app.shell.read_with(cx, |shell, _| shell.dialog().is_none()));
    let title = toast_title(cx);
    assert!(
        title.starts_with("This clone has only part of the history"),
        "{title}"
    );
    assert_eq!(state(&app), before);
}

// ---- Move commits to a new branch ----

fn set_text(field: &Entity<lycoris_ui::TextInput>, text: &str, cx: &mut VisualTestContext) {
    let text = text.to_owned();
    field.update(cx, |field, cx| field.set_text(&text, cx));
}

/// Opens "Move to new branch…" for the two unpushed commits and types `name`.
fn move_dialog(
    app: &TestApp,
    name: &str,
    cx: &mut VisualTestContext,
) -> Entity<MoveToBranchDialog> {
    let history = open(app, cx);
    select(app, &history, "HEAD", "HEAD~1", cx);
    cx.dispatch_action(MoveToNewBranch);
    cx.run_until_parked();
    let dialog = dialog::<MoveToBranchDialog>(app, cx).expect("the name dialog opens");
    let field = dialog.read_with(cx, |dialog, _| dialog.name_field().clone());
    set_text(&field, name, cx);
    dialog
}

#[gpui::test]
fn moving_unpushed_commits_to_a_new_branch_switches_to_it(cx: &mut TestAppContext) {
    let (repo, _origin) = two_unpushed();
    let (app, cx) = TestApp::with(repo, cx);
    let tip = app.repo().rev_parse("HEAD");
    let upstream = app.repo().rev_parse("origin/main");
    // A local change is carried along: no file is touched by the move.
    app.repo().write("a.txt", "zero, edited\n");
    refresh(cx);
    let (before, entries_before) = (state(&app), entries(&app, cx));

    move_dialog(&app, "rescue", cx);
    cx.dispatch_action(lycoris_ui::dialog::Confirm);
    cx.run_until_parked();

    assert_eq!(
        app.repo().rev_parse("rescue"),
        tip,
        "the new branch has them"
    );
    assert_eq!(
        app.repo().rev_parse("main"),
        upstream,
        "main is back at its upstream"
    );
    assert_eq!(
        app.repo().git(&["symbolic-ref", "HEAD"]).trim(),
        "refs/heads/rescue"
    );
    assert_eq!(app.repo().git(&["diff", "--name-only"]).trim(), "a.txt");
    assert_eq!(toast_title(cx), "Moved 2 commits to rescue");
    undoes_and_redoes_as_one_entry(&app, &before, entries_before, cx);
}

#[gpui::test]
fn moving_commits_without_switching_rewinds_the_files(cx: &mut TestAppContext) {
    let (repo, _origin) = two_unpushed();
    let (app, cx) = TestApp::with(repo, cx);
    let tip = app.repo().rev_parse("HEAD");
    let upstream = app.repo().rev_parse("origin/main");
    let (before, entries_before) = (state(&app), entries(&app, cx));

    let dialog = move_dialog(&app, "rescue", cx);
    dialog.update(cx, |dialog, cx| dialog.set_switch(false, cx));
    cx.dispatch_action(lycoris_ui::dialog::Confirm);
    cx.run_until_parked();

    assert_eq!(app.repo().rev_parse("rescue"), tip);
    assert_eq!(app.repo().rev_parse("HEAD"), upstream);
    assert_eq!(
        app.repo().git(&["symbolic-ref", "HEAD"]).trim(),
        "refs/heads/main"
    );
    assert_eq!(
        app.repo().git(&["ls-files"]).lines().collect::<Vec<_>>(),
        ["a.txt", "b.txt"],
        "the moved commits' files left the checkout"
    );
    assert_eq!(porcelain_status(app.repo().path()), []);
    undoes_and_redoes_as_one_entry(&app, &before, entries_before, cx);
}

#[gpui::test]
fn a_pushed_commit_in_the_run_is_refused_before_any_git_call(cx: &mut TestAppContext) {
    let (repo, _origin) = two_unpushed();
    let (app, cx) = TestApp::with(repo, cx);
    let history = open(&app, cx);
    // c3, c2 and the pushed c1.
    select(&app, &history, "HEAD", "HEAD~2", cx);
    let (before, entries_before) = (state(&app), entries(&app, cx));
    let tasks_before = cx.update(|_, cx| AppState::global(cx).tasks.read(cx).tasks().count());

    cx.dispatch_action(MoveToNewBranch);
    cx.run_until_parked();

    assert_eq!(toast_title(cx), rewrite::ONLY_UNPUSHED);
    assert!(dialog::<MoveToBranchDialog>(&app, cx).is_none());
    assert_eq!(state(&app), before);
    assert_eq!(entries(&app, cx), entries_before);
    assert_eq!(
        cx.update(|_, cx| AppState::global(cx).tasks.read(cx).tasks().count()),
        tasks_before,
        "no job was queued: no git call"
    );
}

#[gpui::test]
fn the_helper_refuses_pushed_commits_and_commits_below_the_tip(cx: &mut TestAppContext) {
    let (repo, _origin) = two_unpushed();
    let (app, cx) = TestApp::with(repo, cx);
    let model = active_model(cx).unwrap();
    let (before, entries_before) = (state(&app), entries(&app, cx));
    let run = |commits: Vec<Oid>, cx: &mut VisualTestContext| {
        let model = model.clone();
        cx.update(|window, cx| {
            rewrite::move_to_new_branch(&model, "rescue".to_owned(), commits, true, window, cx);
        });
        cx.run_until_parked();
    };

    run(
        vec![oid(&app, "HEAD"), oid(&app, "HEAD~1"), oid(&app, "HEAD~2")],
        cx,
    );
    assert_eq!(toast_title(cx), rewrite::ONLY_UNPUSHED);
    run(vec![oid(&app, "HEAD~1")], cx);
    assert_eq!(toast_title(cx), rewrite::ONLY_THE_TIP);
    assert_eq!(state(&app), before, "a refusal changes nothing");
    assert_eq!(entries(&app, cx), entries_before, "and records nothing");
}

#[gpui::test]
fn a_taken_branch_name_stays_in_the_dialog(cx: &mut TestAppContext) {
    let (repo, _origin) = two_unpushed();
    repo.git(&["branch", "rescue", "HEAD~1"]);
    let (app, cx) = TestApp::with(repo, cx);
    let before = state(&app);

    let name_dialog = move_dialog(&app, "rescue", cx);
    cx.dispatch_action(lycoris_ui::dialog::Confirm);
    cx.run_until_parked();

    assert!(dialog::<MoveToBranchDialog>(&app, cx).is_some());
    let error = name_dialog.read_with(cx, |dialog, _| dialog.refusal().map(ToString::to_string));
    assert_eq!(
        error.as_deref(),
        Some("A branch named “rescue” already exists.")
    );
    assert_eq!(state(&app), before);
}

// ---- Cherry-pick onto another branch ----

/// `main` with `m1` and `m2` on top of `base`; `topic` with `t1` on top of `base`.
const TWO_BRANCHES: &str = "write a.txt base
commit base
branch topic
switch topic
write t.txt topic
commit t1
switch main
write m.txt one
commit m1
write n.txt two
commit m2";

/// The modification time of every tracked file and of the index.
fn mtimes(app: &TestApp) -> BTreeMap<String, SystemTime> {
    let repo = app.repo();
    let mut times: BTreeMap<String, SystemTime> = repo
        .git(&["ls-files"])
        .lines()
        .map(|path| {
            let modified = std::fs::metadata(repo.path().join(path))
                .and_then(|meta| meta.modified())
                .unwrap();
            (path.to_owned(), modified)
        })
        .collect();
    let index = std::fs::metadata(repo.path().join(".git/index"))
        .and_then(|meta| meta.modified())
        .unwrap();
    times.insert(".git/index".to_owned(), index);
    times
}

/// Opens "Cherry-pick onto…" for the selection and confirms the preselected branch.
fn pick_onto_first_branch(app: &TestApp, cx: &mut VisualTestContext) {
    cx.dispatch_action(CherryPickOnto);
    cx.run_until_parked();
    let picker = dialog::<PickOntoDialog>(app, cx).expect("the branch dialog opens");
    assert_eq!(
        picker.read_with(cx, |dialog, _| dialog
            .selection()
            .map(|candidate| candidate.name.to_string())),
        Some("topic".to_owned())
    );
    cx.dispatch_action(lycoris_ui::dialog::Confirm);
    cx.run_until_parked();
}

#[gpui::test]
fn cherry_picking_onto_another_branch_leaves_the_checkout_alone(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(TWO_BRANCHES, cx);
    // Local changes, staged and not, stay exactly as they are.
    app.repo().write("a.txt", "base, edited\n");
    app.repo().write("m.txt", "one, staged\n");
    app.repo().git(&["add", "m.txt"]);
    refresh(cx);
    let history = open(&app, cx);
    select(&app, &history, "HEAD", "HEAD~1", cx);
    let (before, entries_before) = (state(&app), entries(&app, cx));
    let (head, status, touched) = (
        app.repo().rev_parse("HEAD"),
        porcelain_status(app.repo().path()),
        mtimes(&app),
    );

    pick_onto_first_branch(&app, cx);

    assert_eq!(
        mtimes(&app),
        touched,
        "no tracked file and not the index was written"
    );
    assert_eq!(subjects(&app, "topic"), ["m2", "m1", "t1", "base"]);
    assert_eq!(app.repo().rev_parse("HEAD"), head);
    assert_eq!(porcelain_status(app.repo().path()), status);
    assert_eq!(
        app.repo()
            .git(&["log", "-2", "--format=%an <%ae>", "topic"]),
        app.repo().git(&["log", "-2", "--format=%an <%ae>", "main"]),
        "the authors are kept"
    );
    assert_eq!(toast_title(cx), "Cherry-picked 2 commits onto topic");
    undoes_and_redoes_as_one_entry(&app, &before, entries_before, cx);
}

#[gpui::test]
fn a_conflict_onto_another_branch_moves_no_ref_and_offers_to_switch(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt base
         commit base
         branch topic
         switch topic
         write a.txt topic
         commit t1
         switch main
         write a.txt main
         commit m1",
        cx,
    );
    let history = open(&app, cx);
    select(&app, &history, "HEAD", "HEAD", cx);
    let (before, entries_before) = (state(&app), entries(&app, cx));

    pick_onto_first_branch(&app, cx);

    assert_eq!(state(&app), before, "no ref moved, nothing was touched");
    assert_eq!(
        entries(&app, cx),
        entries_before,
        "and nothing was recorded"
    );
    let toast = last_toast(cx).expect("the conflict is reported");
    assert_eq!(
        toast.title.as_ref(),
        "Conflicts in 1 file; switch to topic to cherry-pick there"
    );
    let switch = NoticeAction::Custom(rewrite::SWITCH.into());
    assert!(toast.actions.contains(&switch));

    crate::operations::press(&toast, &switch, cx);
    refresh(cx);
    assert_eq!(
        app.repo().git(&["symbolic-ref", "HEAD"]).trim(),
        "refs/heads/topic"
    );
    assert!(
        app.repo().path().join(".git/CHERRY_PICK_HEAD").exists(),
        "the cherry-pick is in progress on topic, where the conflict can be resolved"
    );
}

// ---- Pending in the click's frame ----

/// Labels of the tasks that have not finished.
fn pending(cx: &gpui::App) -> Vec<String> {
    AppState::global(cx)
        .tasks
        .read(cx)
        .tasks()
        .filter(|task| !task.state.is_finished())
        .map(|task| task.label.to_string())
        .collect()
}

#[gpui::test]
fn every_rewrite_is_pending_in_the_clicks_frame_and_runs_git_in_its_job(cx: &mut TestAppContext) {
    type Start = Box<dyn Fn(&mut gpui::Window, &mut gpui::App)>;
    let (repo, _origin) = two_unpushed();
    repo.git(&["branch", "topic", "HEAD~2"]);
    let (app, cx) = TestApp::with(repo, cx);
    let model = active_model(cx).unwrap();
    let (head, below) = (oid(&app, "HEAD"), oid(&app, "HEAD~1"));

    let rewrites: Vec<(&str, Start)> = vec![
        ("Reverting 2 commits", {
            let model = model.clone();
            Box::new(move |window, cx| rewrite::revert_many(&model, vec![head, below], window, cx))
        }),
        ("Moving 1 commit to rescue", {
            let model = model.clone();
            Box::new(move |window, cx| {
                rewrite::move_to_new_branch(
                    &model,
                    "rescue".to_owned(),
                    vec![head],
                    true,
                    window,
                    cx,
                );
            })
        }),
        ("Cherry-picking 1 commit onto topic", {
            let model = model.clone();
            Box::new(move |window, cx| {
                rewrite::cherry_pick_onto(&model, vec![head], "topic".into(), window, cx);
            })
        }),
        // Last: it needs a staged change, which a revert refuses to run over.
        ("Amending", {
            Box::new(move |window, cx| rewrite::amend_older(&model, below, window, cx))
        }),
    ];
    for (label, start) in rewrites {
        if label == "Amending" {
            app.repo().write("b.txt", "one, amended\n");
            app.repo().git(&["add", "b.txt"]);
            refresh(cx);
        }
        let before = state(&app);
        // One update is one frame: the rewrite is queued and shown, and git has not run.
        let shown = cx.update(|window, cx| {
            start(window, cx);
            pending(cx)
        });
        assert!(
            shown.iter().any(|task| task.starts_with(label)),
            "{label}: pending in the same frame, got {shown:?}"
        );
        assert_eq!(state(&app), before, "{label}: nothing ran on the UI thread");
        cx.run_until_parked();
        assert_ne!(state(&app), before, "{label}: the job did the work");
        press_keys(&app, "ctrl-z", cx);
        assert_eq!(state(&app), before, "{label}: undone for the next one");
    }
}

// ---- The rebase editor opened with rows set ----

#[gpui::test]
fn the_rebase_editor_opens_with_the_given_rows_set(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(FOUR, cx);
    let (base, c1, c3) = (oid(&app, "HEAD~3"), oid(&app, "HEAD~2"), oid(&app, "HEAD"));
    let before = state(&app);

    cx.update(|window, cx| {
        rebase_editor::open_prefilled(base, vec![(c1, Verb::Edit), (c3, Verb::Drop)], window, cx);
    });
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
            ("c1".to_owned(), Verb::Edit),
            ("c2".to_owned(), Verb::Pick),
            ("c3".to_owned(), Verb::Drop)
        ]
    );
    assert_eq!(state(&app), before, "opening rewrites nothing");
}

#[gpui::test]
fn a_commit_outside_the_range_refuses_the_prefilled_editor(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(FOUR, cx);
    let (base, c0) = (oid(&app, "HEAD~1"), oid(&app, "HEAD~3"));

    cx.update(|window, cx| {
        rebase_editor::open_prefilled(base, vec![(c0, Verb::Edit)], window, cx);
    });
    cx.run_until_parked();

    assert!(dialog::<RebaseEditor>(&app, cx).is_none());
    assert_eq!(
        toast_title(cx),
        "A commit to edit isn't in that part of the current branch"
    );
}

/// Amending an older commit that stops on a conflict, resolved and continued,
/// is undone to exactly the state before: the branch back and the staged change staged
/// again as it was, not the resolution.
#[gpui::test]
fn undoing_an_amend_that_stopped_on_a_conflict_brings_back_the_staged_change(
    cx: &mut TestAppContext,
) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt zero
         commit c0
         write a.txt one
         commit c1
         write a.txt two
         commit c2",
        cx,
    );
    app.repo().write("a.txt", "staged\n");
    app.repo().git(&["add", "a.txt"]);
    refresh(cx);
    let history = open(&app, cx);
    select(&app, &history, "HEAD~1", "HEAD~1", cx);
    let before = state(&app);

    cx.dispatch_action(AmendWithStaged);
    cx.run_until_parked();
    // Each stop: resolved by hand, then Continue.
    for resolution in ["resolved\n", "final\n"] {
        if !app.repo().path().join(".git/rebase-merge").exists() {
            break;
        }
        app.repo().write("a.txt", resolution);
        app.repo().git(&["add", "a.txt"]);
        refresh(cx);
        cx.dispatch_action(lycoris_app::operations::Continue);
        cx.run_until_parked();
    }
    assert!(
        !app.repo().path().join(".git/rebase-merge").exists(),
        "the edit finished"
    );
    assert_ne!(state(&app), before);

    press_keys(&app, "ctrl-z", cx);
    assert_eq!(state(&app), before, "Ctrl+Z restores the state before");
    assert_eq!(app.repo().git(&["show", ":a.txt"]), "staged\n");
}
