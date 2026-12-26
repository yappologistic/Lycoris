//! Stashes over real repositories, with git as the oracle: stash all (Ctrl+Shift+S), the list
//! (message, branch, files), apply and pop, drop and its undo, branch from a stash, conflicts
//! kept for the banner, and the empty list.

use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use lycoris_app::stashes::{BranchFromStashDialog, PopSelected, StashesScreen};
use lycoris_app::{Screen, Shell};
use lycoris_state::{NoticeAction, Severity};
use lycoris_testkit::TestRepo;

use crate::operations::last_toast;
use crate::support::{TestApp, active_model, double_click};

/// Two stashes: an older one with a message on `main`, a newer automatic one on `feature`
/// with a new, staged file.
const TWO_STASHES: &str = "write a.txt base
commit first
write a.txt one
git stash push -m 'half-done parser'
branch feature
switch feature
write b.txt two
add b.txt
git stash push
switch main";

fn stash_list(app: &TestApp) -> Vec<String> {
    app.repo()
        .git(&["stash", "list", "--format=%gs"])
        .lines()
        .map(str::to_owned)
        .collect()
}

fn status(app: &TestApp) -> String {
    app.repo().git(&["status", "--porcelain"])
}

/// A Stashes screen in the test window, following the active repository.
fn screen(cx: &mut VisualTestContext) -> Entity<StashesScreen> {
    let screen = cx.update(|window, cx| cx.new(|cx| StashesScreen::new(window, cx)));
    cx.run_until_parked();
    screen
}

/// Shows the Stashes screen in the shell with Ctrl+H, pressed on the Changes screen.
fn show_stashes(app: &TestApp, cx: &mut VisualTestContext) {
    assert_eq!(
        app.shell.read_with(cx, |shell, _| shell.screen()),
        Screen::Changes
    );
    cx.simulate_keystrokes("ctrl-h");
    cx.run_until_parked();
    assert_eq!(
        app.shell.read_with(cx, |shell, _| shell.screen()),
        Screen::Stashes
    );
}

#[gpui::test]
fn ctrl_shift_s_stashes_every_change_including_untracked_files(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt base
commit first
write a.txt changed
write new.txt untracked",
        cx,
    );
    cx.simulate_keystrokes("ctrl-shift-s");
    cx.run_until_parked();
    assert_eq!(status(&app), "", "nothing is left in the working tree");
    assert_eq!(stash_list(&app).len(), 1);
    let files = app.repo().git(&[
        "stash",
        "show",
        "--include-untracked",
        "--name-only",
        "stash@{0}",
    ]);
    assert_eq!(files.lines().collect::<Vec<_>>(), ["a.txt", "new.txt"]);
    let toast = last_toast(cx).expect("a toast reports the stash");
    assert_eq!(toast.title, "Stashed 2 files");
}

#[gpui::test]
fn the_list_shows_message_branch_and_files_newest_first(cx: &mut TestAppContext) {
    let (_app, cx) = TestApp::with_repo(TWO_STASHES, cx);
    let screen = screen(cx);
    let rows: Vec<(String, bool, Option<String>)> = screen.read_with(cx, |screen, _| {
        screen
            .entries()
            .iter()
            .map(|entry| {
                (
                    entry.title.to_string(),
                    entry.automatic,
                    entry.branch.as_ref().map(ToString::to_string),
                )
            })
            .collect()
    });
    assert_eq!(
        rows,
        [
            (
                "WIP on feature".to_owned(),
                true,
                Some("feature".to_owned())
            ),
            (
                "half-done parser".to_owned(),
                false,
                Some("main".to_owned())
            ),
        ]
    );
    // The newest is selected and its first file is in the diff pane.
    screen.read_with(cx, |screen, _| {
        assert_eq!(screen.selected().map(|entry| entry.index), Some(0));
        assert_eq!(
            screen.selected_files(),
            Some(vec![bstr::BString::from("b.txt")])
        );
        assert_eq!(
            screen.selected_file().map(ToString::to_string).as_deref(),
            Some("b.txt")
        );
    });
    let shown = screen.read_with(cx, |screen, cx| {
        screen
            .diff_pane()
            .read(cx)
            .file()
            .map(|file| file.path.to_string())
    });
    assert_eq!(shown.as_deref(), Some("b.txt"));
}

#[gpui::test]
fn enter_applies_and_keeps_the_stash_and_pop_drops_it(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(TWO_STASHES, cx);
    show_stashes(&app, cx);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(
        status(&app),
        "A  b.txt\n",
        "the staged file comes back staged"
    );
    assert_eq!(stash_list(&app).len(), 2, "apply keeps the stash");
    assert_eq!(last_toast(cx).unwrap().title, "Applied the stash");

    app.repo().git(&["reset", "--hard", "-q"]);
    cx.simulate_keystrokes("f5");
    cx.run_until_parked();
    cx.dispatch_action(PopSelected);
    cx.run_until_parked();
    assert_eq!(status(&app), "A  b.txt\n");
    assert_eq!(
        stash_list(&app),
        ["On main: half-done parser"],
        "pop drops it"
    );
    let toast = last_toast(cx).unwrap();
    assert_eq!(toast.title, "Popped the stash");
    assert!(
        toast
            .actions
            .iter()
            .any(|action| matches!(action, NoticeAction::Undo(_))),
        "a pop can be undone"
    );
}

#[gpui::test]
fn delete_drops_the_stash_and_undo_brings_it_back(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(TWO_STASHES, cx);
    let dropped = app.repo().rev_parse("stash@{0}");
    show_stashes(&app, cx);
    cx.simulate_keystrokes("delete");
    cx.run_until_parked();
    assert_eq!(stash_list(&app), ["On main: half-done parser"]);
    assert_eq!(last_toast(cx).unwrap().title, "Dropped the stash");
    assert!(
        !app.repo()
            .git(&["for-each-ref", "refs/lycoris/oplog"])
            .is_empty(),
        "the drop was recorded for undo"
    );

    cx.simulate_keystrokes("ctrl-z");
    cx.run_until_parked();
    assert_eq!(stash_list(&app).len(), 2);
    assert_eq!(
        app.repo().rev_parse("stash@{0}"),
        dropped,
        "the same stash is back"
    );
}

#[gpui::test]
fn a_branch_from_a_stash_starts_where_it_was_made_and_applies_it(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(TWO_STASHES, cx);
    let screen = screen(cx);
    let stash = screen.read_with(cx, |screen, _| {
        screen
            .entries()
            .iter()
            .find(|entry| !entry.automatic)
            .map(|entry| entry.oid)
            .unwrap()
    });
    let model = active_model(cx).unwrap();
    let branch_dialog = cx.update(|window, cx| {
        Shell::open_dialog(window, cx, |window, cx| {
            BranchFromStashDialog::new(model, stash, window, cx)
        })
        .unwrap()
    });
    let field = branch_dialog.read_with(cx, |dialog, _| dialog.name_field().clone());

    // A taken name is refused next to the field, and nothing changes.
    field.update(cx, |field, cx| field.set_text("feature", cx));
    branch_dialog.update_in(cx, BranchFromStashDialog::create);
    cx.run_until_parked();
    assert_eq!(
        branch_dialog.read_with(cx, |dialog, _| dialog.error().map(ToString::to_string)),
        Some("A branch with that name exists.".to_owned())
    );
    assert_eq!(app.repo().git(&["branch", "--show-current"]), "main\n");

    field.update(cx, |field, cx| field.set_text("parser-wip", cx));
    branch_dialog.update_in(cx, BranchFromStashDialog::create);
    cx.run_until_parked();
    assert_eq!(
        app.repo().git(&["branch", "--show-current"]),
        "parser-wip\n"
    );
    assert_eq!(status(&app), " M a.txt\n");
    assert_eq!(
        stash_list(&app).len(),
        1,
        "the stash applied cleanly and was dropped"
    );
    assert!(
        app.shell.read_with(cx, |shell, _| shell.dialog().is_none()),
        "the dialog closed"
    );
}

#[gpui::test]
fn a_conflicting_apply_keeps_the_stash(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt base
commit first
write a.txt stashed
git stash push
write a.txt committed
commit second",
        cx,
    );
    show_stashes(&app, cx);
    cx.dispatch_action(PopSelected);
    cx.run_until_parked();
    assert_eq!(stash_list(&app).len(), 1, "the stash was kept");
    assert_eq!(
        app.repo().git(&["diff", "--name-only", "--diff-filter=U"]),
        "a.txt\n"
    );
    let toast = last_toast(cx).unwrap();
    assert_eq!(
        toast.title,
        "Stash applied with conflicts; the stash was kept"
    );
    assert_eq!(toast.severity, Severity::Warning);
}

#[gpui::test]
fn applying_during_a_conflicted_merge_asks_to_resolve_first_and_changes_nothing(
    cx: &mut TestAppContext,
) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt base
write b.txt base
commit first
write b.txt stashed
git stash push
branch other
write a.txt ours
commit ours
switch other
write a.txt theirs
commit theirs
switch main
git! merge -q other",
        cx,
    );
    show_stashes(&app, cx);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    let toast = last_toast(cx).unwrap();
    assert_eq!(toast.title, "Resolve the conflicts before applying a stash");
    assert_eq!(toast.severity, Severity::Error);
    assert_eq!(stash_list(&app).len(), 1, "the stash was kept");
    assert_eq!(app.repo().read("b.txt"), b"base\n", "nothing was applied");
    assert_eq!(
        status(&app),
        "UU a.txt\n",
        "the merge's conflict is untouched"
    );
}

#[gpui::test]
fn a_repository_without_stashes_shows_the_empty_list(cx: &mut TestAppContext) {
    let (_app, cx) = TestApp::with_repo("write a.txt base\ncommit first", cx);
    let screen = screen(cx);
    screen.read_with(cx, |screen, _| {
        assert_eq!(screen.entries(), []);
        assert!(screen.selected().is_none());
    });
}

#[gpui::test]
fn untracked_files_of_a_stash_are_listed_and_shown(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt base
commit first
write a.txt changed
write new.txt untracked
git stash push --include-untracked",
        cx,
    );
    assert_eq!(status(&app), "", "both changes are in the stash");
    let screen = screen(cx);
    let files = screen.read_with(cx, |screen, _| screen.selected_files());
    assert_eq!(
        files,
        Some(vec![
            bstr::BString::from("a.txt"),
            bstr::BString::from("new.txt")
        ]),
        "the untracked file, kept in the stash's third parent, is listed"
    );

    screen.update(cx, |screen, cx| screen.select_file("new.txt".into(), cx));
    cx.run_until_parked();
    let shown = screen.read_with(cx, |screen, cx| {
        let pane = screen.diff_pane().read(cx);
        (
            pane.file().map(|file| file.path.to_string()),
            pane.diff(cx).map(|diff| diff.status),
        )
    });
    assert_eq!(
        shown,
        (
            Some("new.txt".to_owned()),
            Some(lycoris_diff::FileStatus::Added)
        ),
        "its diff shows the file as added"
    );
}

#[gpui::test]
fn a_drop_aimed_at_a_stash_that_moved_drops_that_stash(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(TWO_STASHES, cx);
    show_stashes(&app, cx);
    let selected = app.repo().rev_parse("stash@{0}");
    // A stash pushed outside the app shifts every position before the list reads it again.
    app.repo()
        .run("write c.txt three\ngit stash push --include-untracked");
    let outside = app.repo().rev_parse("stash@{0}");
    cx.simulate_keystrokes("delete");
    cx.run_until_parked();
    let left: Vec<String> = (0..2)
        .map(|n| app.repo().rev_parse(&format!("stash@{{{n}}}")))
        .collect();
    assert_eq!(stash_list(&app).len(), 2, "one stash was dropped");
    assert!(
        !left.contains(&selected),
        "the selected stash went, wherever it had moved"
    );
    assert_eq!(left[0], outside, "the stash pushed outside stays");
    assert_eq!(last_toast(cx).unwrap().title, "Dropped the stash");
}

#[gpui::test]
fn applying_a_stash_dropped_outside_changes_nothing(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(TWO_STASHES, cx);
    show_stashes(&app, cx);
    // Dropped in a terminal before the list reads it again.
    app.repo().git(&["stash", "drop", "-q", "stash@{0}"]);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(status(&app), "", "nothing was applied");
    assert_eq!(stash_list(&app), ["On main: half-done parser"]);
    assert_eq!(
        last_toast(cx)
            .map(|toast| toast.title.to_string())
            .as_deref(),
        Some("The stash list changed; select the stash again")
    );
}

#[gpui::test]
fn undoing_an_apply_takes_the_changes_back_and_keeps_the_stash(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(TWO_STASHES, cx);
    show_stashes(&app, cx);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(status(&app), "A  b.txt\n");
    let toast = last_toast(cx).unwrap();
    assert!(
        toast
            .actions
            .iter()
            .any(|action| matches!(action, NoticeAction::Undo(_))),
        "an apply can be undone"
    );

    cx.simulate_keystrokes("ctrl-z");
    cx.run_until_parked();
    assert_eq!(status(&app), "", "the applied file is gone again");
    assert_eq!(stash_list(&app).len(), 2, "the stash is still listed");
    assert_eq!(last_toast(cx).unwrap().title, "Undid the stash apply");
}

#[gpui::test]
fn shift_f10_opens_the_selected_stashs_menu(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(TWO_STASHES, cx);
    show_stashes(&app, cx);
    // Apply stash, Pop, Create branch from stash…, Drop: the last drops the newest stash.
    cx.simulate_keystrokes("shift-f10");
    cx.run_until_parked();
    cx.simulate_keystrokes("end enter");
    cx.run_until_parked();
    assert_eq!(stash_list(&app), ["On main: half-done parser"]);
}

#[gpui::test]
fn right_clicking_a_stash_selects_it_and_offers_its_commands(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(TWO_STASHES, cx);
    show_stashes(&app, cx);
    let older = cx
        .debug_bounds("stash-row-1")
        .expect("the older stash is drawn");
    cx.simulate_mouse_down(
        older.center(),
        gpui::MouseButton::Right,
        gpui::Modifiers::none(),
    );
    cx.simulate_mouse_up(
        older.center(),
        gpui::MouseButton::Right,
        gpui::Modifiers::none(),
    );
    cx.run_until_parked();
    // Type-ahead picks Pop whatever the menu highlights first.
    cx.simulate_keystrokes("p enter");
    cx.run_until_parked();
    assert_eq!(stash_list(&app).len(), 1, "the older stash was popped");
    assert_eq!(app.repo().read("a.txt"), b"one\n");
}

/// The first click takes the selected stash and selects the next one, which the second click
/// must leave alone.
fn double_click_takes_one_stash(button: &'static str, cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(TWO_STASHES, cx);
    show_stashes(&app, cx);
    double_click(button, cx);
    assert_eq!(stash_list(&app), ["On main: half-done parser"]);
}

#[gpui::test]
fn a_double_click_on_drop_takes_one_stash(cx: &mut TestAppContext) {
    double_click_takes_one_stash("stash-drop", cx);
}

#[gpui::test]
fn a_double_click_on_pop_takes_one_stash(cx: &mut TestAppContext) {
    double_click_takes_one_stash("stash-pop", cx);
}

/// Only the second click is left out, whatever became of the first: after a pop that git
/// refused, the button works again.
#[gpui::test]
fn a_double_click_on_pop_that_git_refuses_leaves_the_button_working(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(TWO_STASHES, cx);
    show_stashes(&app, cx);
    app.repo().write("b.txt", "in the way");
    double_click("stash-pop", cx);
    assert_eq!(stash_list(&app).len(), 2, "git refused");

    std::fs::remove_file(app.repo().path().join("b.txt")).unwrap();
    let button = cx.debug_bounds("stash-pop").unwrap().center();
    cx.simulate_click(button, gpui::Modifiers::none());
    cx.run_until_parked();
    assert_eq!(stash_list(&app), ["On main: half-done parser"]);
}

/// A stash of a whole reformatted tree: the files below the view are not built.
#[gpui::test]
fn only_the_files_in_view_of_a_large_stash_are_drawn(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    for file in 0..120 {
        repo.write(&format!("src/f{file:03}.txt"), "new");
    }
    repo.git(&["add", "."]);
    repo.git(&["stash", "push"]);
    let (app, cx) = TestApp::with(repo, cx);
    show_stashes(&app, cx);
    assert!(cx.debug_bounds("stash-file-0").is_some());
    assert!(cx.debug_bounds("stash-file-110").is_none());
}
