//! A message being written in the commit box is never lost to another one that needs the
//! fields: Amend, "Undo last commit" and recall set it aside, and it comes back by itself or
//! with "Switch to it", across a repository switch and a restart too.

use gpui::{Keystroke, Modifiers, TestAppContext, VisualTestContext};
use lycoris_state::DraftKey;
use lycoris_store::RepoId;
use lycoris_testkit::TestRepo;

use crate::drafts::{kept, launch, stop_typing};
use crate::operations::refresh;
use crate::support::{Dirs, TestApp, active_model, app_state};

/// Two commits, and `b.txt` changed since.
const SCRIPT: &str = "write a.txt one
write b.txt one
commit first
write a.txt two
commit Second
write b.txt two";

fn keys(cx: &mut VisualTestContext, keystrokes: &str) {
    cx.simulate_keystrokes(keystrokes);
    cx.run_until_parked();
}

fn dispatch(cx: &mut VisualTestContext, name: &str) {
    let action = cx.update(|_, cx| cx.build_action(name, None)).unwrap();
    cx.update(|window, cx| window.dispatch_action(action, cx));
    cx.run_until_parked();
}

fn write_summary(cx: &mut VisualTestContext, summary: &str) {
    keys(cx, "ctrl-g");
    cx.simulate_input(summary);
    cx.run_until_parked();
}

/// The summaries of the last `count` commits, newest first.
fn subjects(repo: &TestRepo, count: usize) -> Vec<String> {
    repo.git(&["log", &format!("-{count}"), "--format=%s"])
        .lines()
        .map(ToOwned::to_owned)
        .collect()
}

/// Changes `path`, stages it and commits with what the commit box holds.
fn commit_change(repo: &TestRepo, path: &str, content: &str, cx: &mut VisualTestContext) {
    repo.write(path, content);
    repo.git(&["add", path]);
    refresh(cx);
    keys(cx, "ctrl-g ctrl-enter");
}

/// Whether the commit box says that another message is kept.
fn says_so(cx: &mut VisualTestContext) -> bool {
    cx.debug_bounds("message-set-aside").is_some()
}

fn active_id(cx: &mut VisualTestContext) -> RepoId {
    let model = active_model(cx).expect("a repository is active");
    model.read_with(cx, |model, _| model.id)
}

fn activate(id: RepoId, cx: &mut VisualTestContext) {
    let workspace = app_state(cx, |state, _| state.workspace.clone());
    cx.update(|_, cx| workspace.update(cx, |workspace, cx| workspace.activate(id, cx)));
}

#[gpui::test]
fn undo_last_commit_keeps_the_message_being_written_for_the_next_commit(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(SCRIPT, cx);
    write_summary(cx, "Half typed");
    dispatch(cx, "changes::UndoLastCommit");
    assert_eq!(subjects(app.repo(), 1), ["first"]);
    assert!(says_so(cx), "a line says that a message is kept");

    keys(cx, "ctrl-g ctrl-enter");
    assert_eq!(subjects(app.repo(), 1), ["Second"], "committed again");
    assert!(!says_so(cx));
    commit_change(app.repo(), "b.txt", "three\n", cx);
    assert_eq!(subjects(app.repo(), 2), ["Half typed", "Second"]);
}

#[gpui::test]
fn undoing_undo_last_commit_brings_the_message_being_written_back(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(SCRIPT, cx);
    write_summary(cx, "Half typed");
    dispatch(cx, "changes::UndoLastCommit");
    cx.dispatch_action(lycoris_app::undo::Undo);
    cx.run_until_parked();
    assert_eq!(subjects(app.repo(), 1), ["Second"], "the commit is back");
    assert!(!says_so(cx));

    commit_change(app.repo(), "b.txt", "three\n", cx);
    assert_eq!(subjects(app.repo(), 2), ["Half typed", "Second"]);
}

#[gpui::test]
fn switch_to_it_trades_the_two_messages(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(SCRIPT, cx);
    write_summary(cx, "Half typed");
    dispatch(cx, "changes::UndoLastCommit");
    let button = cx
        .debug_bounds("message-set-aside")
        .expect("the line is drawn");
    // The button ends the line.
    let at = gpui::point(button.right() - gpui::px(12.), button.center().y);
    cx.simulate_click(at, Modifiers::none());
    cx.run_until_parked();
    assert!(
        says_so(cx),
        "now the undone commit's message is the one kept"
    );

    keys(cx, "ctrl-g ctrl-enter");
    commit_change(app.repo(), "b.txt", "three\n", cx);
    assert_eq!(subjects(app.repo(), 2), ["Second", "Half typed"]);
}

#[gpui::test]
fn control_undo_last_commit_with_nothing_typed_keeps_nothing(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(SCRIPT, cx);
    dispatch(cx, "changes::UndoLastCommit");
    assert!(!says_so(cx));
    keys(cx, "ctrl-g ctrl-enter");
    assert_eq!(subjects(app.repo(), 2), ["Second", "first"]);
}

#[gpui::test]
fn an_amend_gives_the_message_being_written_back_once_it_is_made(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(SCRIPT, cx);
    write_summary(cx, "Half typed");
    dispatch(cx, "changes::AmendLastCommit");
    cx.simulate_input(", amended");
    cx.run_until_parked();
    commit_change(app.repo(), "a.txt", "three\n", cx);
    let amended = subjects(app.repo(), 2);
    assert!(amended[0].contains("amended"), "{amended:?}");
    assert_eq!(amended[1], "first", "the commit was replaced");

    commit_change(app.repo(), "b.txt", "three\n", cx);
    assert_eq!(subjects(app.repo(), 1), ["Half typed"]);
}

/// The same when another repository is on screen by the time the amend is made.
#[gpui::test]
fn an_amend_that_ends_after_a_switch_keeps_the_message_being_written(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(SCRIPT, cx);
    let other = TestRepo::script("write c.txt one\ncommit other");
    let a = active_id(cx);
    cx.update(|_, cx| lycoris_app::repositories::add_folder(other.path().to_owned(), cx));
    cx.run_until_parked();
    let b = active_id(cx);
    activate(a, cx);
    cx.run_until_parked();

    write_summary(cx, "Half typed");
    dispatch(cx, "changes::AmendLastCommit");
    app.repo().git(&["add", "b.txt"]);
    refresh(cx);
    keys(cx, "ctrl-g");
    let commit = Keystroke::parse("ctrl-enter").unwrap();
    cx.update(|window, cx| window.dispatch_keystroke(commit, cx));
    activate(b, cx);
    cx.run_until_parked();
    assert_eq!(subjects(app.repo(), 2), ["Second", "first"], "amended");
    let stored = format!("{:?}", kept(&DraftKey::Commit(a), cx));
    assert!(stored.contains("Half typed"), "kept for a crash: {stored}");

    activate(a, cx);
    cx.run_until_parked();
    commit_change(app.repo(), "a.txt", "three\n", cx);
    assert_eq!(subjects(app.repo(), 2), ["Half typed", "Second"]);
}

/// Lycoris closed with Amend checked: both the last commit's text and the message being
/// written before it are there again.
#[gpui::test]
fn a_restart_with_amend_checked_keeps_the_message_being_written(
    first: &mut TestAppContext,
    second: &mut TestAppContext,
) {
    let dirs = Dirs::new();
    let repo = TestRepo::script(SCRIPT);
    let cx = launch(&dirs, Some(&repo), false, first);
    write_summary(cx, "Half typed");
    dispatch(cx, "changes::AmendLastCommit");
    keys(cx, "ctrl-g end");
    cx.simulate_input(", amended");
    cx.run_until_parked();
    stop_typing(cx);

    let cx = launch(&dirs, Some(&repo), false, second);
    commit_change(&repo, "a.txt", "three\n", cx);
    assert_eq!(subjects(&repo, 2), ["Second, amended", "first"]);
    commit_change(&repo, "b.txt", "three\n", cx);
    assert_eq!(subjects(&repo, 2), ["Half typed", "Second, amended"]);
}

/// Alt+↑ works in an empty summary; a description written first is not lost to it.
#[gpui::test]
fn recalling_a_message_keeps_the_description_being_written(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(SCRIPT, cx);
    keys(cx, "ctrl-g enter");
    cx.simulate_input("Why it was done.");
    for _ in 0..2 {
        keys(cx, "ctrl-g alt-up");
    }
    commit_change(app.repo(), "b.txt", "three\n", cx);
    assert_eq!(subjects(app.repo(), 1), ["first"], "the recalled message");

    write_summary(cx, "Reasoned");
    commit_change(app.repo(), "b.txt", "four\n", cx);
    assert_eq!(
        app.repo().git(&["log", "-1", "--format=%B"]).trim(),
        "Reasoned\n\nWhy it was done."
    );
}
