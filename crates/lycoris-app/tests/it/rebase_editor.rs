//! The rebase editor over real repositories: verbs and moves from the keyboard, validation,
//! inline reword, carrying the plan out (and undoing it), Esc, autosquash, merges and pushed
//! history.

use gpui::{Entity, Focusable as _, TestAppContext, VisualTestContext};
use lycoris_app::operations::run_history_edit;
use lycoris_app::rebase_editor::{EditBase, Open, RebaseEditor};
use lycoris_git::{TodoError, Verb};
use lycoris_testkit::TestRepo;

use crate::operations::{all_notices, dialog, last_toast, refresh};
use crate::support::TestApp;

/// Four commits on `main`: `c0` (the base) then `c1`, `c2`, `c3`.
const FOUR: &str = "write a.txt zero
commit c0
write b.txt one
commit c1
write c.txt two
commit c2
write d.txt three
commit c3";

/// Subjects from HEAD down, newest first.
fn log(app: &TestApp) -> Vec<String> {
    app.repo()
        .git(&["log", "--format=%s"])
        .lines()
        .map(str::to_owned)
        .collect()
}

/// Opens the editor above `base` (a revision) and returns it.
fn open_above(app: &TestApp, base: &str, cx: &mut VisualTestContext) -> Entity<RebaseEditor> {
    cx.dispatch_action(Open {
        base: EditBase::Above(app.repo().rev_parse(base)),
    });
    cx.run_until_parked();
    dialog::<RebaseEditor>(app, cx).expect("the rebase editor opens")
}

/// The verbs of the plan, in row order.
fn verbs(editor: &Entity<RebaseEditor>, cx: &mut VisualTestContext) -> Vec<Verb> {
    editor.read_with(cx, |editor, _| {
        editor
            .plan()
            .items
            .iter()
            .map(|item| item.verb.clone())
            .collect()
    })
}

/// The summaries of the plan, in row order.
fn rows(editor: &Entity<RebaseEditor>, cx: &mut VisualTestContext) -> Vec<String> {
    editor.read_with(cx, |editor, _| {
        editor
            .plan()
            .items
            .iter()
            .map(|item| item.summary.to_string())
            .collect()
    })
}

#[gpui::test]
fn letters_set_the_verb_and_advance(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(FOUR, cx);
    let editor = open_above(&app, "HEAD~3", cx);
    assert_eq!(rows(&editor, cx), ["c1", "c2", "c3"], "oldest first");
    assert_eq!(editor.read_with(cx, |editor, _| editor.selected()), 0);

    cx.simulate_keystrokes("e s d");
    assert_eq!(verbs(&editor, cx), [Verb::Edit, Verb::Squash, Verb::Drop]);
    assert_eq!(
        editor.read_with(cx, |editor, _| editor.selected()),
        2,
        "the selection stops at the last row"
    );
    let result: Vec<(String, usize, bool)> = editor.read_with(cx, |editor, _| {
        editor
            .result()
            .into_iter()
            .map(|commit| (commit.summary, commit.melded, commit.stops))
            .collect()
    });
    assert_eq!(result, [("c1".to_owned(), 1, true)], "the preview follows");

    cx.simulate_keystrokes("up up p");
    assert_eq!(verbs(&editor, cx), [Verb::Pick, Verb::Squash, Verb::Drop]);
    cx.simulate_keystrokes("f");
    assert_eq!(verbs(&editor, cx), [Verb::Pick, Verb::Fixup, Verb::Drop]);
}

#[gpui::test]
fn alt_arrows_move_the_selected_row(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(FOUR, cx);
    let editor = open_above(&app, "HEAD~3", cx);
    cx.simulate_keystrokes("alt-down");
    assert_eq!(rows(&editor, cx), ["c2", "c1", "c3"]);
    assert_eq!(editor.read_with(cx, |editor, _| editor.selected()), 1);
    cx.simulate_keystrokes("alt-down alt-down");
    assert_eq!(
        rows(&editor, cx),
        ["c2", "c3", "c1"],
        "the last row stays last"
    );
    cx.simulate_keystrokes("alt-up");
    assert_eq!(rows(&editor, cx), ["c2", "c1", "c3"]);
}

#[gpui::test]
fn a_leading_meld_and_dropping_everything_are_refused(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(FOUR, cx);
    let editor = open_above(&app, "HEAD~3", cx);
    cx.simulate_keystrokes("s");
    assert!(matches!(
        editor.read_with(cx, |editor, _| editor.validation()),
        Err(TodoError::LeadingSquash { .. })
    ));
    assert!(!editor.read_with(cx, |editor, _| editor.can_start()));
    cx.simulate_keystrokes("ctrl-enter");
    assert!(
        dialog::<RebaseEditor>(&app, cx).is_some(),
        "an invalid plan does not start"
    );

    cx.simulate_keystrokes("up d d d");
    assert_eq!(
        editor.read_with(cx, |editor, _| editor.validation()),
        Err(TodoError::AllDropped)
    );
    let head = app.repo().rev_parse("HEAD");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(
        dialog::<RebaseEditor>(&app, cx).is_none(),
        "Esc closes the editor"
    );
    assert_eq!(app.repo().rev_parse("HEAD"), head, "Esc changes nothing");
}

#[gpui::test]
fn ctrl_enter_carries_out_the_plan_and_undo_restores(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(FOUR, cx);
    let before = app.repo().rev_parse("HEAD");
    let editor = open_above(&app, "HEAD~3", cx);
    // c2 first, c1 squashed into it, c3 dropped.
    cx.simulate_keystrokes("alt-down");
    cx.simulate_keystrokes("s d");
    assert_eq!(rows(&editor, cx), ["c2", "c1", "c3"]);
    assert_eq!(verbs(&editor, cx), [Verb::Pick, Verb::Squash, Verb::Drop]);
    cx.simulate_keystrokes("ctrl-enter");
    cx.run_until_parked();

    assert!(dialog::<RebaseEditor>(&app, cx).is_none());
    assert_eq!(log(&app), ["c2", "c0"], "the history matches the plan");
    assert_eq!(
        app.repo().git(&["log", "-1", "--format=%B"]).trim_end(),
        "c2\n\nc1",
        "a squash keeps both messages"
    );
    assert!(
        !app.repo().path().join("d.txt").exists(),
        "the dropped commit is gone"
    );
    let toast = last_toast(cx).expect("a toast reports the edit");
    assert!(
        toast.undo.is_some(),
        "the history edit is undoable: {toast:?}"
    );

    cx.simulate_keystrokes("ctrl-z");
    cx.run_until_parked();
    assert_eq!(app.repo().rev_parse("HEAD"), before);
}

#[gpui::test]
fn r_rewords_inline_with_the_full_message(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt zero\ncommit c0\nwrite b.txt one\ncommit c1\\n\\nThe body.\n\
         write c.txt two\ncommit c2",
        cx,
    );
    let editor = open_above(&app, "HEAD~2", cx);
    cx.simulate_keystrokes("r");
    cx.run_until_parked();
    let (verb, field) = editor.read_with(cx, |editor, _| {
        (
            editor.plan().items[0].verb.clone(),
            editor.message_field().cloned(),
        )
    });
    assert_eq!(verb, Verb::Reword("c1\n\nThe body.".to_owned()));
    let field = field.expect("the message field shows");
    assert!(
        cx.update(|window, cx| field.focus_handle(cx).is_focused(window)),
        "focus moves to the field"
    );
    assert_eq!(
        editor.read_with(cx, |editor, _| editor.selected()),
        0,
        "R stays on the row while its message is written"
    );

    // Typing goes to the field, not to the verb keys.
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("reworded\n\nNew body.");
    assert_eq!(
        verbs(&editor, cx)[0],
        Verb::Reword("reworded\n\nNew body.".to_owned())
    );
    assert_eq!(
        verbs(&editor, cx)[1],
        Verb::Pick,
        "letters typed did not set verbs"
    );

    // Esc goes back to the list on the next row, as the other verbs advance; Ctrl+Enter
    // there starts.
    cx.simulate_keystrokes("escape");
    assert!(
        dialog::<RebaseEditor>(&app, cx).is_some(),
        "Esc in the field keeps the editor"
    );
    assert_eq!(editor.read_with(cx, |editor, _| editor.selected()), 1);
    assert!(
        editor.read_with(cx, |editor, _| editor.message_field().is_none()),
        "the field hides on a row that is not a reword"
    );
    cx.simulate_keystrokes("ctrl-enter");
    cx.run_until_parked();
    assert_eq!(log(&app), ["c2", "reworded", "c0"]);
    assert_eq!(
        app.repo()
            .git(&["log", "-1", "--skip=1", "--format=%B"])
            .trim_end(),
        "reworded\n\nNew body."
    );
}

#[gpui::test]
fn autosquash_commits_arrive_pre_arranged(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "git config rebase.autoSquash true
         write a.txt zero
         commit c0
         write b.txt one
         commit c1
         write c.txt two
         commit c2
         write b.txt one fixed
         commit fixup! c1",
        cx,
    );
    let editor = open_above(&app, "HEAD~3", cx);
    assert_eq!(rows(&editor, cx), ["c1", "fixup! c1", "c2"]);
    assert_eq!(verbs(&editor, cx), [Verb::Pick, Verb::Fixup, Verb::Pick]);
    cx.simulate_keystrokes("ctrl-enter");
    cx.run_until_parked();
    assert_eq!(log(&app), ["c2", "c1", "c0"]);
    assert_eq!(app.repo().read("b.txt"), b"one fixed\n");
}

#[gpui::test]
fn a_stale_autosquash_reword_goes_back_to_pick(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "git config rebase.autoSquash true
         write a.txt zero
         commit c0
         write b.txt one
         commit c1
         write b.txt amended
         commit amend! c1\\n\\nc1 amended
         write c.txt two
         commit c2",
        cx,
    );
    let editor = open_above(&app, "HEAD~3", cx);
    assert_eq!(rows(&editor, cx), ["c1", "amend! c1", "c2"]);
    assert_eq!(
        verbs(&editor, cx),
        [
            Verb::Reword("c1 amended\n".to_owned()),
            Verb::Fixup,
            Verb::Pick
        ]
    );
    // Taking the amend out of c1's group makes its message stale.
    cx.simulate_keystrokes("down p");
    assert_eq!(verbs(&editor, cx), [Verb::Pick, Verb::Pick, Verb::Pick]);
}

#[gpui::test]
fn merges_in_the_range_refuse_to_open(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt zero
         commit c0
         branch side
         switch side
         write s.txt side
         commit side work
         switch main
         write m.txt main
         commit main work
         merge side",
        cx,
    );
    cx.dispatch_action(Open {
        base: EditBase::Above(app.repo().rev_parse("HEAD~2")),
    });
    cx.run_until_parked();
    assert!(dialog::<RebaseEditor>(&app, cx).is_none());
    assert!(
        all_notices(cx)
            .iter()
            .any(|notice| notice.title.as_ref() == "Can't edit history that contains merge commits")
    );
}

#[gpui::test]
fn a_plan_made_before_the_branch_moved_is_refused(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(FOUR, cx);
    let editor = open_above(&app, "HEAD~3", cx);
    app.repo().run("write e.txt four\ncommit c4");
    refresh(cx);
    cx.simulate_keystrokes("d");
    editor.update_in(cx, RebaseEditor::start);
    cx.run_until_parked();
    assert_eq!(
        log(&app),
        ["c4", "c3", "c2", "c1", "c0"],
        "nothing was lost"
    );
    assert!(
        all_notices(cx)
            .iter()
            .any(|notice| notice.title.as_ref() == "The branch changed; try again")
    );
}

#[gpui::test]
fn the_upstream_base_lists_only_unpushed_commits_and_pushed_ones_ask(cx: &mut TestAppContext) {
    let origin = TestRepo::script("write a.txt zero\ncommit c0\nwrite b.txt one\ncommit c1");
    let clone = TestRepo::clone_of(&origin);
    clone.run("write c.txt two\ncommit c2\nwrite d.txt three\ncommit c3");
    let (app, cx) = TestApp::with(clone, cx);

    cx.dispatch_action(Open::default());
    cx.run_until_parked();
    let editor = dialog::<RebaseEditor>(&app, cx).expect("the editor opens on the upstream");
    assert_eq!(rows(&editor, cx), ["c2", "c3"]);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    // Above c0, c1 is on origin: rewriting it asks first.
    let head = app.repo().rev_parse("HEAD");
    let editor = open_above(&app, "HEAD~3", cx);
    cx.simulate_keystrokes("d");
    editor.update_in(cx, RebaseEditor::start);
    cx.run_until_parked();
    assert!(
        app.shell.read_with(cx, |shell, _| shell.dialog().is_some()),
        "the pushed-history confirmation is showing"
    );
    assert_eq!(
        app.repo().rev_parse("HEAD"),
        head,
        "nothing changes before confirming"
    );
    cx.dispatch_action(lycoris_ui::dialog::Confirm);
    cx.run_until_parked();
    assert_eq!(log(&app), ["c3", "c2", "c0"]);
}

#[gpui::test]
fn the_result_shows_what_melds_into_a_long_subject(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt zero
         commit c0
         write b.txt one
         commit A subject long enough to fill the whole result column and then some more
         write c.txt two
         commit c2",
        cx,
    );
    let editor = open_above(&app, "HEAD~2", cx);
    cx.simulate_keystrokes("down s");
    let result = editor.read_with(cx, |editor, _| editor.result());
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].melded, 1);
    cx.run_until_parked();
    let note = cx
        .debug_bounds("rebase-result-note-0")
        .expect("the note is drawn");
    let column = cx
        .debug_bounds("rebase-result")
        .expect("the result column is drawn");
    assert!(note.size.width > gpui::Pixels::ZERO, "the note has room");
    assert!(
        note.right() <= column.right(),
        "the note fits in the column: {note:?} in {column:?}"
    );
}

#[gpui::test]
fn editing_from_a_pushed_root_asks_first(cx: &mut TestAppContext) {
    let origin = TestRepo::script("write a.txt zero\ncommit c0\nwrite b.txt one\ncommit c1");
    let clone = TestRepo::clone_of(&origin);
    let (app, cx) = TestApp::with(clone, cx);
    let head = app.repo().rev_parse("HEAD");

    // The whole history, root included, with the newest commit dropped.
    let model = crate::support::active_model(cx).expect("a repository is active");
    let repository = model.read_with(cx, |model, _| model.repository().cloned().unwrap());
    let mut plan = repository.history_plan(None).unwrap();
    assert_eq!(plan.base, None, "the plan starts at the root");
    plan.items[1].verb = Verb::Drop;
    cx.update(|window, cx| run_history_edit(&model, plan, window, cx));
    cx.run_until_parked();

    assert!(
        app.shell.read_with(cx, |shell, _| shell.dialog().is_some()),
        "rewriting history that is on origin asks first"
    );
    assert_eq!(app.repo().rev_parse("HEAD"), head);
    cx.dispatch_action(lycoris_ui::dialog::Confirm);
    cx.run_until_parked();
    assert_eq!(log(&app), ["c0"]);
}

#[gpui::test]
fn editing_from_the_root_asks_when_only_the_root_is_pushed(cx: &mut TestAppContext) {
    let origin = TestRepo::script("write a.txt zero\ncommit c0");
    let clone = TestRepo::clone_of(&origin);
    clone.run("write b.txt one\ncommit c1");
    let (app, cx) = TestApp::with(clone, cx);
    let head = app.repo().rev_parse("HEAD");

    // Rewording the root rewrites the one commit origin has; c1 is local.
    let model = crate::support::active_model(cx).expect("a repository is active");
    let repository = model.read_with(cx, |model, _| model.repository().cloned().unwrap());
    let mut plan = repository.history_plan(None).unwrap();
    plan.items[0].verb = Verb::Reword("c0 reworded".to_owned());
    cx.update(|window, cx| run_history_edit(&model, plan, window, cx));
    cx.run_until_parked();

    assert!(
        app.shell.read_with(cx, |shell, _| shell.dialog().is_some()),
        "the pushed root makes it ask"
    );
    assert_eq!(app.repo().rev_parse("HEAD"), head, "nothing changed yet");
}

#[gpui::test]
fn newest_first_turns_the_lists_over_and_the_keys_follow_the_screen(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(FOUR, cx);
    let editor = open_above(&app, "HEAD~3", cx);
    let order = cx
        .debug_bounds("rebase-order")
        .expect("the order toggle is drawn");
    // "Newest first" is the right-hand segment.
    let newest = gpui::point(order.right() - order.size.width / 4., order.center().y);
    cx.simulate_click(newest, gpui::Modifiers::none());
    cx.run_until_parked();
    assert!(editor.read_with(cx, |editor, _| editor.newest_first()));
    assert_eq!(
        rows(&editor, cx),
        ["c1", "c2", "c3"],
        "the plan keeps git's order underneath"
    );
    let top =
        |cx: &mut VisualTestContext| cx.debug_bounds("rebase-row-2").expect("c3 is drawn").top();
    let bottom = cx.debug_bounds("rebase-row-0").expect("c1 is drawn").top();
    assert!(top(cx) < bottom, "the newest commit is drawn at the top");

    // c1 (the commit chosen) stays selected; ↑ goes to the newer commit drawn above it.
    let focus = editor.read_with(cx, gpui::Focusable::focus_handle);
    cx.update(|window, cx| window.focus(&focus, cx));
    cx.simulate_keystrokes("up");
    assert_eq!(editor.read_with(cx, |editor, _| editor.selected()), 1);
    // A verb advances down the screen, towards the older commits.
    cx.simulate_keystrokes("d");
    assert_eq!(verbs(&editor, cx), [Verb::Pick, Verb::Drop, Verb::Pick]);
    assert_eq!(editor.read_with(cx, |editor, _| editor.selected()), 0);
    // Alt+↑ moves the commit up the screen: later in the plan.
    cx.simulate_keystrokes("alt-up");
    assert_eq!(rows(&editor, cx), ["c2", "c1", "c3"]);
    cx.simulate_keystrokes("home");
    assert_eq!(
        editor.read_with(cx, |editor, _| editor.selected()),
        2,
        "Home is the row at the top: the newest"
    );

    // The choice lasts for the session.
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    let again = open_above(&app, "HEAD~3", cx);
    assert!(again.read_with(cx, |editor, _| editor.newest_first()));
}

/// Sixty commits above the root commit.
fn long_branch() -> String {
    let commits: Vec<String> = (0..=60)
        .map(|commit| format!("write a.txt {commit}\ncommit c{commit}"))
        .collect();
    commits.join("\n")
}

/// A long branch: the commits below the view keep their place without being built.
#[gpui::test]
fn only_the_commits_in_view_are_drawn(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(&long_branch(), cx);
    open_above(&app, "HEAD~60", cx);
    assert!(cx.debug_bounds("rebase-row-1").is_some());
    assert!(cx.debug_bounds("rebase-row-59").is_none());
}

/// The list follows the selection from the keyboard, in either order, and shows it when the
/// order changes or the editor opens.
#[gpui::test]
fn the_selected_commit_stays_in_view(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(&long_branch(), cx);
    let editor = open_above(&app, "HEAD~60", cx);
    let in_view = |row: &'static str, cx: &mut VisualTestContext| {
        cx.run_until_parked();
        let list = cx.debug_bounds("rebase-list").expect("the list is drawn");
        cx.debug_bounds(row)
            .is_some_and(|row| row.top() >= list.top() && row.bottom() <= list.bottom())
    };
    for newest_first in [false, true] {
        editor.update(cx, |editor, cx| editor.set_newest_first(newest_first, cx));
        assert!(in_view("rebase-row-0", cx), "newest first: {newest_first}");
        cx.simulate_keystrokes("home");
        let (top, bottom) = if newest_first {
            ("rebase-row-59", "rebase-row-0")
        } else {
            ("rebase-row-0", "rebase-row-59")
        };
        assert!(in_view(top, cx) && !in_view(bottom, cx));
        for _ in 0..59 {
            cx.simulate_keystrokes("down");
        }
        assert!(in_view(bottom, cx) && !in_view(top, cx));
        cx.simulate_keystrokes("home");
        assert!(in_view(top, cx));
    }

    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    let again = open_above(&app, "HEAD~60", cx);
    assert!(again.read_with(cx, |editor, _| editor.newest_first()
        && editor.selected() == 0));
    assert!(in_view("rebase-row-0", cx), "opened newest first");
}
