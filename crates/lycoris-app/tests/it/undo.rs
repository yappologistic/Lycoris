//! Undo and redo: Ctrl+Z and Ctrl+Shift+Z with their toasts, a toast's Undo acting only while
//! its entry is the newest, and one undo offer at a time, whichever feature made it.

use gpui::{TestAppContext, VisualTestContext};
use lycoris_app::operations::run_history_edit;
use lycoris_git::Verb;
use lycoris_state::NoticeAction;

use crate::operations::{last_toast, press, toasts};
use crate::support::{TestApp, active_model};

/// The label every Undo button shows.
const UNDO: &str = "Undo";

/// Three commits: `c0`, `c1`, `c2`.
const THREE: &str = "write a.txt zero
commit c0
write b.txt one
commit c1
write c.txt two
commit c2";

/// Rewords HEAD to `message` through the history-edit runner (an undoable operation).
fn reword_head(message: &str, cx: &mut VisualTestContext) {
    let model = active_model(cx).expect("a repository is active");
    let repository = model.read_with(cx, |model, _| model.repository().cloned().unwrap());
    let head = repository.head().unwrap().oid().unwrap();
    let parent = repository.commit(head).unwrap().parents[0];
    let mut plan = repository.history_plan(Some(parent)).unwrap();
    plan.items[0].verb = Verb::Reword(message.to_owned());
    cx.update(|window, cx| run_history_edit(&model, plan, window, cx));
    cx.run_until_parked();
}

/// Presses `keys` with the shell root focused (inside the `Workspace` context, outside any
/// text field, whose own undo would take them).
fn press_keys(app: &TestApp, keys: &str, cx: &mut VisualTestContext) {
    let root = app.shell.read_with(cx, gpui::Focusable::focus_handle);
    cx.update(|window, cx| root.focus(window, cx));
    cx.simulate_keystrokes(keys);
    cx.run_until_parked();
}

fn subject(app: &TestApp) -> String {
    app.repo()
        .git(&["log", "-1", "--format=%s"])
        .trim_end()
        .to_owned()
}

/// The toasts offering Undo or Redo.
fn offers(cx: &mut VisualTestContext) -> usize {
    toasts(cx)
        .iter()
        .filter(|toast| {
            toast.undo.is_some()
                || toast.actions.iter().any(|action| {
                    matches!(action, NoticeAction::Custom(name) if name == "Redo" || name == UNDO)
                })
        })
        .count()
}

#[gpui::test]
fn ctrl_z_undoes_and_ctrl_shift_z_redoes(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(THREE, cx);
    reword_head("renamed", cx);
    assert_eq!(subject(&app), "renamed");

    press_keys(&app, "ctrl-z", cx);
    assert_eq!(subject(&app), "c2");
    let toast = last_toast(cx).expect("the undo is reported");
    assert_eq!(toast.title.as_ref(), "Undid the history edit");
    assert_eq!(toast.actions, [NoticeAction::Custom("Redo".into())]);
    assert_eq!(offers(cx), 1, "the undo toast replaced the edit's toast");

    press_keys(&app, "ctrl-shift-z", cx);
    assert_eq!(subject(&app), "renamed");
    let toast = last_toast(cx).expect("the redo is reported");
    assert_eq!(toast.title.as_ref(), "Redid the history edit");
    assert!(toast.undo.is_some(), "a redo can be undone again");
    assert_eq!(offers(cx), 1);
}

#[gpui::test]
fn ctrl_z_with_nothing_recorded_says_so(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(THREE, cx);
    let head = app.repo().rev_parse("HEAD");
    press_keys(&app, "ctrl-z", cx);
    assert_eq!(
        last_toast(cx)
            .map(|toast| toast.title.to_string())
            .as_deref(),
        Some("Nothing to undo")
    );
    assert_eq!(app.repo().rev_parse("HEAD"), head);
}

#[gpui::test]
fn a_toast_undoes_only_while_its_entry_is_the_newest(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(THREE, cx);
    reword_head("first edit", cx);
    let first = last_toast(cx).expect("the first edit's toast");
    let first_undo = first.actions[0].clone();
    assert!(matches!(first_undo, NoticeAction::Undo(_)));

    reword_head("second edit", cx);
    let second = last_toast(cx).expect("the second edit's toast");
    assert_eq!(offers(cx), 1, "the newer undo toast replaced the older one");
    assert!(toasts(cx).iter().all(|toast| toast.id != first.id));

    // The older toast's Undo no longer applies: undoing now would undo the second edit.
    press(&first, &first_undo, cx);
    assert_eq!(subject(&app), "second edit", "nothing was undone");
    assert_eq!(
        last_toast(cx)
            .map(|toast| toast.title.to_string())
            .as_deref(),
        Some("Can't undo that anymore: the history edit came after it")
    );

    let second_undo = second.actions[0].clone();
    press(&second, &second_undo, cx);
    assert_eq!(
        subject(&app),
        "first edit",
        "the newest entry's toast undoes it"
    );
}

#[gpui::test]
fn the_redo_button_redoes_while_its_undo_is_the_newest(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(THREE, cx);
    reword_head("renamed", cx);
    press_keys(&app, "ctrl-z", cx);
    let toast = last_toast(cx).expect("the undo toast");
    let redo = toast.actions[0].clone();
    press(&toast, &redo, cx);
    assert_eq!(subject(&app), "renamed");
    assert!(
        toasts(cx).iter().all(|other| other.id != toast.id),
        "Redo dismissed its toast"
    );
}

#[gpui::test]
fn removing_a_repository_offers_undo_under_the_same_rules(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(THREE, cx);
    reword_head("renamed", cx);
    let edit = last_toast(cx).expect("the edit's toast");

    // Removing the repository from the list is no git operation, but its toast's Undo is an
    // undo offer like any other: it replaces the edit's.
    cx.simulate_keystrokes("ctrl-backspace");
    cx.run_until_parked();
    assert!(active_model(cx).is_none(), "the repository left the list");
    let removed = last_toast(cx).expect("the removal is announced");
    assert_eq!(offers(cx), 1, "one undo offer at a time");
    assert!(toasts(cx).iter().all(|toast| toast.id != edit.id));
    let undo = removed
        .actions
        .iter()
        .find(|action| matches!(action, NoticeAction::Custom(name) if name == UNDO))
        .cloned()
        .expect("the removal offers Undo");

    press(&removed, &undo, cx);
    assert!(active_model(cx).is_some(), "Undo listed the folder again");
    assert!(
        toasts(cx).iter().all(|toast| toast.id != removed.id),
        "Undo dismissed its toast"
    );
    // A second press of the same (now dismissed) toast does nothing.
    press(&removed, &undo, cx);
    assert_eq!(subject(&app), "renamed", "nothing in git was undone");
}
