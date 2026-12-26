//! Regression tests over real repositories with keys pressed: a commit that ends after a
//! repository switch, resolutions over hand edits and Undo, the conflicts panel from the
//! keyboard, automatic staging after an unstage, the pushed-history question after a
//! reorder, a pull whose commit hook fails, and the rebase editor's reword load.

use std::fmt::Write as _;

use gpui::{Entity, Focusable as _, Keystroke, Modifiers, TestAppContext, VisualTestContext};
use lycoris_app::operations::run_history_edit;
use lycoris_app::stashes::{BranchFromStashDialog, StashesScreen};
use lycoris_app::{Shell, changes::Changes};
use lycoris_git::{Resolution, command_log};
use lycoris_state::Workspace;
use lycoris_store::RepoId;
use lycoris_testkit::TestRepo;

use lycoris_state::NoticeAction;

use crate::operations::{all_notices, banners, conflict_panel, last_toast, refresh};
use crate::support::{TestApp, active_model, app_state};

fn keys(cx: &mut VisualTestContext, keystrokes: &str) {
    cx.simulate_keystrokes(keystrokes);
    cx.run_until_parked();
}

/// Presses `keys` with the shell root focused (inside the `Workspace` context, outside any
/// text field, whose own undo would take Ctrl+Z).
fn press_at_root(app: &TestApp, keys: &str, cx: &mut VisualTestContext) {
    let root = app.shell.read_with(cx, gpui::Focusable::focus_handle);
    cx.update(|window, cx| root.focus(window, cx));
    cx.simulate_keystrokes(keys);
    cx.run_until_parked();
}

/// Presses one key without letting any task run afterwards.
fn press_without_running(cx: &mut VisualTestContext, key: &'static str) {
    let keystroke = Keystroke::parse(key).unwrap();
    cx.update(|window, cx| {
        window.dispatch_keystroke(keystroke, cx);
    });
}

fn subject(repo: &TestRepo) -> String {
    repo.git(&["log", "-1", "--format=%s"])
        .trim_end()
        .to_owned()
}

fn xy(repo: &TestRepo, path: &str) -> String {
    lycoris_testkit::porcelain_status(repo.path())
        .into_iter()
        .find(|entry| entry.path == path)
        .map_or_else(String::new, |entry| entry.xy)
}

fn workspace(cx: &mut VisualTestContext) -> Entity<Workspace> {
    app_state(cx, |state, _| state.workspace.clone())
}

fn active_id(cx: &mut VisualTestContext) -> RepoId {
    let model = active_model(cx).expect("a repository is active");
    model.read_with(cx, |model, _| model.id)
}

fn activate(id: RepoId, cx: &mut VisualTestContext) {
    let workspace = workspace(cx);
    cx.update(|_, cx| workspace.update(cx, |workspace, cx| workspace.activate(id, cx)));
}

/// Types a summary into the composer (Ctrl+G focuses it).
fn write_summary(cx: &mut VisualTestContext, summary: &str) {
    keys(cx, "ctrl-g");
    cx.simulate_input(summary);
    cx.run_until_parked();
}

// 1.1: a resolution over a hand-edited conflicted file.

#[gpui::test]
fn ctrl_z_brings_back_a_hand_edit_that_using_a_side_replaced(cx: &mut TestAppContext) {
    // A stash applied with conflicts: no operation is in progress, so Undo is available.
    let (app, cx) = TestApp::with_repo(
        "write a.txt base
commit first
write a.txt stashed
git stash push
write a.txt committed
commit second
git! stash apply",
        cx,
    );
    let panel = conflict_panel(cx);
    assert_eq!(panel.read_with(cx, |panel, _| panel.files().len()), 1);
    app.repo().write("a.txt", "merged by hand\n");
    refresh(cx);

    panel.update(cx, |panel, cx| panel.resolve(Resolution::Ours, cx));
    cx.run_until_parked();
    assert_eq!(app.repo().read("a.txt"), b"committed\n", "ours was used");

    press_at_root(&app, "ctrl-z", cx);
    assert_eq!(
        app.repo().read("a.txt"),
        b"merged by hand\n",
        "Ctrl+Z restores the file as it was before the resolution"
    );
}

/// A stash applied with conflicts on `a.txt` alone, so the conflicts panel is all Changes
/// shows; no operation is in progress.
const STASH_CONFLICT: &str = "write a.txt base
commit first
write a.txt stashed
git stash push
write a.txt committed
commit second
git! stash apply";

/// Whether the Changes screen's conflicts panel itself has the focus (not a menu it opened).
fn panel_has_focus(app: &TestApp, cx: &mut VisualTestContext) -> bool {
    let changes = changes_screen(app, cx);
    cx.update(|window, cx| {
        changes
            .read(cx)
            .conflict_panel()
            .read(cx)
            .focus_handle(cx)
            .is_focused(window)
    })
}

#[gpui::test]
fn alt_2_over_a_hand_edit_offers_undo_and_ctrl_z_brings_the_edit_back(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(STASH_CONFLICT, cx);
    app.repo().write("a.txt", "merged by hand\n");
    refresh(cx);
    assert!(
        panel_has_focus(&app, cx),
        "with only conflicts left the panel has the focus"
    );

    keys(cx, "alt-2");
    assert_eq!(app.repo().read("a.txt"), b"stashed\n", "theirs was used");
    assert_eq!(xy(app.repo(), "a.txt"), "M.", "and staged");
    let toast = last_toast(cx).expect("the resolution says what it did");
    assert_eq!(toast.title.as_ref(), "Resolved a.txt");
    assert!(
        toast
            .actions
            .iter()
            .any(|action| matches!(action, NoticeAction::Undo(_))),
        "with Undo"
    );

    press_at_root(&app, "ctrl-z", cx);
    assert_eq!(app.repo().read("a.txt"), b"merged by hand\n");
    assert_eq!(xy(app.repo(), "a.txt"), "UU", "conflicted again");
}

#[gpui::test]
fn shift_delete_never_deletes_a_file_both_sides_changed(cx: &mut TestAppContext) {
    // Deleting is offered only when a side deleted the file; the key does nothing here.
    let (app, cx) = TestApp::with_repo(STASH_CONFLICT, cx);
    assert!(panel_has_focus(&app, cx));
    keys(cx, "shift-delete");
    assert!(app.repo().path().join("a.txt").exists());
    assert_eq!(xy(app.repo(), "a.txt"), "UU");
}

/// A merge of `feature` into `main` stopped on `a.txt`.
const MERGE_STOPPED: &str = "write a.txt base
commit first
branch feature
switch feature
write a.txt feature
commit feature work
switch main
write a.txt main
commit main work
git! merge --no-edit feature";

fn dialog_open(app: &TestApp, cx: &mut VisualTestContext) -> bool {
    app.shell.read_with(cx, |shell, _| shell.dialog().is_some())
}

#[gpui::test]
fn mid_merge_using_a_side_over_a_hand_edit_is_undone_with_the_edit(cx: &mut TestAppContext) {
    // Resolutions are recorded mid-merge, so Undo brings a hand edit back; nothing is
    // asked first (this guard asked first while Undo had to wait for the merge to end).
    let (app, cx) = TestApp::with_repo(MERGE_STOPPED, cx);
    app.repo().write("a.txt", "merged by hand\n");
    refresh(cx);
    assert!(panel_has_focus(&app, cx));

    keys(cx, "alt-1");
    assert!(!dialog_open(&app, cx), "Undo can bring the edit back");
    assert_eq!(app.repo().read("a.txt"), b"main\n");
    assert_eq!(xy(app.repo(), "a.txt"), "", "resolved to HEAD's content");
    assert!(
        last_toast(cx).is_some_and(|toast| toast.undo.is_some()),
        "the toast offers Undo"
    );

    cx.dispatch_action(lycoris_app::undo::Undo);
    cx.run_until_parked();
    assert_eq!(
        app.repo().read("a.txt"),
        b"merged by hand\n",
        "the hand edit is back"
    );
    assert_eq!(xy(app.repo(), "a.txt"), "UU", "and so is the conflict");
}

#[gpui::test]
fn mid_merge_an_untouched_conflict_resolves_without_asking(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(MERGE_STOPPED, cx);
    assert!(panel_has_focus(&app, cx));
    keys(cx, "alt-2");
    assert!(!dialog_open(&app, cx), "nothing of the user's is replaced");
    assert_eq!(app.repo().read("a.txt"), b"feature\n");
    assert_eq!(xy(app.repo(), "a.txt"), "M.");
}

/// Mid-merge with no record of git's result (`AUTO_MERGE`) and no markers to read (a file
/// deleted on one side), the file may hold edits: keeping a side replaces
/// it, and Undo brings the edit and the conflict back (this guard asked first while
/// Undo had to wait for the merge to end).
#[gpui::test]
fn mid_merge_a_delete_conflict_without_gits_record_is_undone_with_the_edit(
    cx: &mut TestAppContext,
) {
    let repo = TestRepo::script(
        "write a.txt base
         write b.txt base
         commit first
         branch feature
         switch feature
         write a.txt feature
         commit feature work
         switch main
         rm a.txt
         commit main deletes
         git! merge --no-edit feature",
    );
    // Older git, or a merge strategy that keeps no record.
    let _ = std::fs::remove_file(repo.path().join(".git/AUTO_MERGE"));
    repo.write("a.txt", "merged by hand\n");
    let (app, cx) = TestApp::with(repo, cx);
    cx.run_until_parked();
    let panel = conflict_panel(cx);
    let markers = panel.read_with(cx, |panel, _| panel.files()[0].markers);
    assert_eq!(markers, None, "a deleted side has no markers to read");
    let conflicted = xy(app.repo(), "a.txt");

    panel.update(cx, |panel, cx| panel.resolve(Resolution::Theirs, cx));
    cx.run_until_parked();
    assert!(!dialog_open(&app, cx), "Undo can bring the edit back");
    assert_eq!(app.repo().read("a.txt"), b"feature\n");

    cx.dispatch_action(lycoris_app::undo::Undo);
    cx.run_until_parked();
    assert_eq!(
        app.repo().read("a.txt"),
        b"merged by hand\n",
        "the hand edit is back"
    );
    assert_eq!(
        xy(app.repo(), "a.txt"),
        conflicted,
        "and so is the conflict"
    );
}

// 4.4: the conflicts panel from the keyboard.

#[gpui::test]
fn f6_reaches_the_conflicts_panel_and_its_keys_resolve(cx: &mut TestAppContext) {
    // A changed file besides the conflict: the file list has the focus first.
    let (app, cx) = TestApp::with_repo(&format!("{STASH_CONFLICT}\nwrite notes.txt n"), cx);
    assert!(!panel_has_focus(&app, cx));
    // The panel is the pane before the file list.
    keys(cx, "shift-f6");
    assert!(panel_has_focus(&app, cx), "Shift+F6 from the list");
    keys(cx, "alt-1");
    assert_eq!(app.repo().read("a.txt"), b"committed\n");
    assert_eq!(xy(app.repo(), "a.txt"), "", "resolved to HEAD's content");
}

#[gpui::test]
fn shift_f10_on_the_conflicts_panel_offers_its_resolutions(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(STASH_CONFLICT, cx);
    app.repo().write("a.txt", "merged by hand\n");
    refresh(cx);
    keys(cx, "shift-f10");
    assert!(!panel_has_focus(&app, cx), "the menu has the focus");
    keys(cx, "escape");
    assert!(
        panel_has_focus(&app, cx),
        "Escape gives it back to the panel"
    );

    // Use the current branch, Use the incoming change, Mark resolved, Open in editor;
    // opened from the keyboard the menu starts on its first entry.
    keys(cx, "shift-f10");
    keys(cx, "down down enter");
    assert_eq!(app.repo().read("a.txt"), b"merged by hand\n");
    assert_eq!(xy(app.repo(), "a.txt"), "M.", "marked resolved as edited");
}

/// The menu was opened for one file. When that file is resolved elsewhere meanwhile, the
/// selection moves on to the next one, which the menu must not resolve in its place.
#[gpui::test]
fn the_resolutions_menu_never_resolves_another_file(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(&many_conflicts(2), cx);
    refresh(cx);
    let before = app.repo().read("f01.txt");
    keys(cx, "shift-f10");
    assert!(!panel_has_focus(&app, cx), "the menu has the focus");

    app.repo().git(&["add", "f00.txt"]);
    refresh(cx);
    assert!(
        panel_has_focus(&app, cx),
        "its file is gone: so is the menu"
    );
    keys(cx, "enter");
    assert_eq!(xy(app.repo(), "f01.txt"), "UU");
    assert_eq!(app.repo().read("f01.txt"), before);
}

/// The other repository has a conflict in a file of the same name: the menu was not about it.
#[gpui::test]
fn the_resolutions_menu_closes_when_the_repository_changes(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(&many_conflicts(1), cx);
    let a = active_id(cx);
    let other = TestRepo::script(&many_conflicts(1));
    cx.update(|_, cx| lycoris_app::repositories::add_folder(other.path().to_owned(), cx));
    cx.run_until_parked();
    let b = active_id(cx);
    activate(a, cx);
    cx.run_until_parked();
    let panel =
        changes_screen(&app, cx).read_with(cx, |changes, _| changes.conflict_panel().clone());
    cx.update(|window, cx| panel.focus_handle(cx).focus(window, cx));
    cx.run_until_parked();
    keys(cx, "shift-f10");
    assert!(!panel_has_focus(&app, cx), "the menu has the focus");

    activate(b, cx);
    cx.run_until_parked();
    let before = other.read("f00.txt");
    keys(cx, "down enter");
    assert_eq!(
        xy(&other, "f00.txt"),
        "UU",
        "the menu was for the other one"
    );
    assert_eq!(other.read("f00.txt"), before);
}

/// Two files marked resolved one right after the other: the first still has markers, which is
/// said although the second is on its way already.
#[gpui::test]
fn a_refused_resolution_is_said_when_the_next_file_follows_at_once(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(&many_conflicts(2), cx);
    let conflicted = app.repo().read("f00.txt");
    app.repo().write("f00.txt", "merged\n");
    app.repo().write("f01.txt", "merged\n");
    refresh(cx);
    let panel = conflict_panel(cx);
    cx.run_until_parked();
    // Undone in the editor since the panel looked.
    app.repo().write("f00.txt", &conflicted);
    panel.update(cx, |panel, cx| {
        panel.resolve(Resolution::MarkResolved, cx);
        panel.select(1, cx);
        panel.resolve(Resolution::MarkResolved, cx);
    });
    cx.run_until_parked();
    assert_eq!(xy(app.repo(), "f00.txt"), "UU");
    assert_eq!(xy(app.repo(), "f01.txt"), "M.");
    let said: Vec<String> = all_notices(cx)
        .iter()
        .map(|notice| notice.title.to_string())
        .collect();
    let refusal = "f00.txt still has conflict markers; edit them out first";
    assert!(said.contains(&refusal.to_owned()), "{said:?}");
}

/// A stash applied with conflicts on `files` files, `f00.txt` and on.
fn many_conflicts(files: usize) -> String {
    let mut script = String::new();
    for i in 0..files {
        writeln!(script, "write f{i:02}.txt base").unwrap();
    }
    script.push_str("commit first\n");
    for i in 0..files {
        writeln!(script, "write f{i:02}.txt stashed").unwrap();
    }
    script.push_str("git stash push\n");
    for i in 0..files {
        writeln!(script, "write f{i:02}.txt committed").unwrap();
    }
    script.push_str("commit second\ngit! stash apply");
    script
}

#[gpui::test]
fn many_conflicts_leave_the_file_list_room(cx: &mut TestAppContext) {
    let (_app, cx) = TestApp::with_repo(&format!("{}\nwrite notes.txt n", many_conflicts(40)), cx);
    let window = cx.update(|window, _| window.viewport_size());
    let panel = cx
        .debug_bounds("conflict-panel")
        .expect("the panel is drawn");
    assert!(
        panel.size.height <= window.height / 2.,
        "the panel takes at most half the column: {panel:?} in {window:?}"
    );
    let row = cx
        .debug_bounds("changes-row-notes.txt")
        .expect("the changed file is still listed");
    let composer = cx
        .debug_bounds("commit-composer")
        .expect("the composer is drawn");
    assert!(row.bottom() <= composer.top(), "{row:?} above {composer:?}");
}

/// A conflicts panel with more rows than room shows a scrollbar at rest, beside the rows; one
/// whose rows fit shows none.
#[gpui::test]
fn an_overflowing_conflicts_panel_shows_its_scrollbar(cx: &mut TestAppContext) {
    let (_app, cx) = TestApp::with_repo(&many_conflicts(30), cx);
    let rows = cx
        .debug_bounds("conflict-rows")
        .expect("the rows are drawn");
    let bar = cx
        .debug_bounds("conflict-scrollbar")
        .expect("thirty rows overflow: the scrollbar shows before any scroll");
    assert!(
        bar.right() <= rows.right() + gpui::px(1.) && bar.left() >= rows.left(),
        "the bar {bar:?} lies along the rows' right edge {rows:?}"
    );
    assert!(bar.top() >= rows.top() - gpui::px(1.) && bar.bottom() <= rows.bottom() + gpui::px(1.));
}

#[gpui::test]
fn control_a_conflicts_panel_whose_rows_fit_shows_no_scrollbar(cx: &mut TestAppContext) {
    let (_app, cx) = TestApp::with_repo(&many_conflicts(2), cx);
    assert!(cx.debug_bounds("conflict-rows").is_some());
    assert!(cx.debug_bounds("conflict-scrollbar").is_none());
}

/// The answers of the panel's one read are those of the engine asked file by file, and the
/// read starts one git process however many files there are.
#[gpui::test]
fn the_panel_asks_git_once_which_files_still_have_markers(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt as _;

    let (app, cx) = TestApp::with_repo(&many_conflicts(24), cx);
    let panel = conflict_panel(cx);
    let repo = app.repo();
    for i in (0..24).step_by(3) {
        repo.write(&format!("f{i:02}.txt"), "edited by hand\n");
    }
    repo.write(".gitattributes", "f01.txt conflict-marker-size=9\n");
    std::fs::remove_file(repo.path().join("f04.txt")).unwrap();
    let check = |cx: &mut VisualTestContext| {
        let since = command_log().recorded();
        panel.update(cx, |_, cx| cx.notify());
        refresh(cx);
        let asked = command_log()
            .entries()
            .into_iter()
            .filter(|entry| entry.sequence > since && entry.line.contains("check-attr"))
            .count();
        let engine = active_model(cx)
            .and_then(|model| model.read_with(cx, |model, _| model.repository().cloned()))
            .expect("a repository is open");
        let files = panel.read_with(cx, |panel, _| panel.files().to_vec());
        assert_eq!(files.len(), 24);
        for file in files {
            let alone = engine.has_conflict_markers(file.path.as_ref()).ok();
            assert_eq!(file.markers, alone, "{}", file.path);
        }
        asked
    };
    let asked = check(cx);
    // This panel's and the Changes screen's own, for each of the refreshes that ran.
    assert!((1..=8).contains(&asked), "{asked} processes for 24 files");

    // A file that cannot be read (unless root runs this) leaves the others their answers.
    let locked = repo.path().join("f05.txt");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    check(cx);
}

/// Rows below the view keep their place without being built.
#[gpui::test]
fn only_the_conflicts_in_view_are_drawn(cx: &mut TestAppContext) {
    let (_app, cx) = TestApp::with_repo(&many_conflicts(80), cx);
    assert!(cx.debug_bounds("conflict-row-1").is_some());
    assert!(cx.debug_bounds("conflict-row-70").is_none());
    for _ in 0..70 {
        cx.simulate_keystrokes("down");
    }
    cx.run_until_parked();
    assert!(cx.debug_bounds("conflict-row-1").is_none());
    assert!(cx.debug_bounds("conflict-row-69").is_some());
}

#[gpui::test]
fn many_conflicts_scroll_inside_the_panel_and_keep_the_composer_on_screen(cx: &mut TestAppContext) {
    const FILES: usize = 40;
    let (app, cx) = TestApp::with_repo(&many_conflicts(FILES), cx);
    assert!(panel_has_focus(&app, cx));

    let window = cx.update(|window, _| window.viewport_size());
    let composer = cx
        .debug_bounds("commit-composer")
        .expect("the composer is drawn");
    assert!(
        composer.bottom() <= window.height,
        "the composer stays on screen: {composer:?} in {window:?}"
    );

    // The last file, reached with ↓, scrolls into the panel's view.
    for _ in 1..FILES {
        cx.simulate_keystrokes("down");
    }
    cx.run_until_parked();
    let rows = cx
        .debug_bounds("conflict-rows")
        .expect("the rows are drawn");
    let selected = cx
        .debug_bounds("conflict-selected")
        .expect("a row is selected");
    assert!(
        selected.top() >= rows.top() && selected.bottom() <= rows.bottom() + gpui::px(1.),
        "the selected row {selected:?} shows inside {rows:?}"
    );
    keys(cx, "alt-1");
    assert_eq!(
        app.repo().read(&format!("f{:02}.txt", FILES - 1)),
        b"committed\n",
        "the keys act on the selected file"
    );
}

// 1.3: the pushed-history question for a reordered edit from the root.

#[gpui::test]
fn a_root_edit_that_moves_a_local_commit_first_still_asks_before_rewriting_pushed_ones(
    cx: &mut TestAppContext,
) {
    let origin = TestRepo::script("write a.txt zero\ncommit c0\nwrite b.txt one\ncommit c1");
    let clone = TestRepo::clone_of(&origin);
    clone.run("write c.txt two\ncommit c2");
    let (app, cx) = TestApp::with(clone, cx);
    let head = app.repo().rev_parse("HEAD");

    let model = active_model(cx).expect("a repository is active");
    let repository = model.read_with(cx, |model, _| model.repository().cloned().unwrap());
    let mut plan = repository.history_plan(None).unwrap();
    assert_eq!(plan.base, None, "the plan starts at the root");
    // c2 (local) first, then c0 and c1 (both on origin).
    plan.move_item(2, 0).unwrap();
    cx.update(|window, cx| run_history_edit(&model, plan, window, cx));
    cx.run_until_parked();

    assert!(
        app.shell.read_with(cx, |shell, _| shell.dialog().is_some()),
        "rewriting c0 and c1, which origin has, asks first"
    );
    assert_eq!(app.repo().rev_parse("HEAD"), head, "nothing changed yet");
}

// 4.1: a commit that finishes after the user switched repositories.

/// A bare remote holding `script`'s history, and a clone of it (a bare remote takes pushes to
/// any branch).
fn remote_and_clone(script: &str) -> (TestRepo, TestRepo) {
    let origin = TestRepo::new_bare();
    let seed = TestRepo::clone_of(&origin);
    seed.run(&format!("{script}\ngit push -q origin HEAD"));
    let clone = TestRepo::clone_of(&origin);
    (origin, clone)
}

/// Repository A (the app's) with `a.txt` staged and the summary "A commit" typed, and
/// repository B (`other`) listed with `b.txt` staged and the draft "B draft" in its composer.
/// A is active, with the focus in its summary field. Returns (A, B).
fn two_repositories_with_drafts(
    app: &TestApp,
    other: &TestRepo,
    cx: &mut VisualTestContext,
) -> (RepoId, RepoId) {
    let a = active_id(cx);
    cx.update(|_, cx| lycoris_app::repositories::add_folder(other.path().to_owned(), cx));
    cx.run_until_parked();
    let b = active_id(cx);
    assert_ne!(a, b, "the added repository is active");
    other.git(&["add", "b.txt"]);
    refresh(cx);
    write_summary(cx, "B draft");

    activate(a, cx);
    cx.run_until_parked();
    app.repo().git(&["add", "a.txt"]);
    refresh(cx);
    write_summary(cx, "A commit");
    (a, b)
}

#[gpui::test]
fn control_each_repository_keeps_its_own_draft_across_a_switch(cx: &mut TestAppContext) {
    // The control for the 4.1 tests: without a commit in flight, B's draft commits B.
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first\nwrite a.txt two", cx);
    let other = TestRepo::script("write b.txt one\ncommit first\nwrite b.txt two");
    let (_, b) = two_repositories_with_drafts(&app, &other, cx);
    activate(b, cx);
    cx.run_until_parked();
    keys(cx, "ctrl-g ctrl-enter");
    assert_eq!(subject(&other), "B draft");
    assert_eq!(subject(app.repo()), "first");
}

#[gpui::test]
fn a_commit_finishing_after_a_switch_keeps_the_other_repositorys_draft(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first\nwrite a.txt two", cx);
    let other = TestRepo::script("write b.txt one\ncommit first\nwrite b.txt two");
    let (_, b) = two_repositories_with_drafts(&app, &other, cx);

    // Ctrl+Enter in A, then B is made active before the commit job has run.
    press_without_running(cx, "ctrl-enter");
    activate(b, cx);
    cx.run_until_parked();
    assert_eq!(subject(app.repo()), "A commit", "A was committed");
    assert_eq!(active_id(cx), b);

    // B's draft is still there: committing B uses it.
    keys(cx, "ctrl-g ctrl-enter");
    assert_eq!(subject(&other), "B draft", "B's draft survived A's commit");
}

/// Commit and Push in a repository without a remote, after a switch, says so in that
/// repository, whose banner then offers to publish it.
#[gpui::test]
fn commit_and_push_without_a_remote_after_a_switch_says_so_in_that_repository(
    cx: &mut TestAppContext,
) {
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first\nwrite a.txt two", cx);
    let other = TestRepo::script("write b.txt one\ncommit first\nwrite b.txt two");
    let (a, b) = two_repositories_with_drafts(&app, &other, cx);

    press_without_running(cx, "ctrl-shift-enter");
    activate(b, cx);
    cx.run_until_parked();
    assert_eq!(subject(app.repo()), "A commit", "A was committed");
    assert!(
        banners(cx).iter().all(|notice| notice.scope != Some(b)),
        "B shows nothing about A"
    );

    activate(a, cx);
    cx.run_until_parked();
    let shown = banners(cx);
    let banner = shown
        .iter()
        .find(|notice| notice.title.contains("not pushed"))
        .expect("A says its commit was not pushed");
    assert_eq!(banner.scope, Some(a));
    let publish = NoticeAction::Custom("Publish repository".into());
    assert!(banner.primary, "publishing is the next step");
    assert_eq!(banner.actions.first(), Some(&publish));
    crate::operations::press(banner, &publish, cx);
    // Publishing starts as the sync button's would: with no account yet, by signing in.
    assert!(
        app.shell.read_with(cx, |shell, _| shell.dialog().is_some()),
        "its button starts publishing A"
    );
}

#[gpui::test]
fn commit_and_push_pushes_the_repository_that_committed(cx: &mut TestAppContext) {
    let (origin_a, clone_a) = remote_and_clone("write a.txt one\ncommit first");
    clone_a.run("write a.txt two");
    let (origin_b, other) = remote_and_clone("write b.txt one\ncommit first");
    other.run("write l.txt local\ncommit local only\nwrite b.txt two");
    let origin_b_before = origin_b.rev_parse("main");
    let (app, cx) = TestApp::with(clone_a, cx);
    let (_, b) = two_repositories_with_drafts(&app, &other, cx);

    press_without_running(cx, "ctrl-shift-enter");
    activate(b, cx);
    cx.run_until_parked();

    assert_eq!(subject(app.repo()), "A commit");
    assert_eq!(
        origin_b.rev_parse("main"),
        origin_b_before,
        "B, which the user never pushed, stayed unpushed"
    );
    assert_eq!(
        origin_a.rev_parse("main"),
        app.repo().rev_parse("HEAD"),
        "A's commit was pushed"
    );
}

/// Two pushes asked for one right after the other in two repositories both go: the second
/// does not replace the first while git still reads where that one goes.
#[gpui::test]
fn pushes_started_in_two_repositories_at_once_both_go(cx: &mut TestAppContext) {
    let script = "write a.txt one\ncommit first";
    let (origin_a, clone_a) = remote_and_clone(script);
    let (origin_b, clone_b) = remote_and_clone(script);
    for clone in [&clone_a, &clone_b] {
        clone.run("write a.txt two\ncommit local");
    }
    let (app, cx) = TestApp::with(clone_a, cx);
    let a = active_id(cx);
    cx.update(|_, cx| lycoris_app::repositories::add_folder(clone_b.path().to_owned(), cx));
    cx.run_until_parked();
    let b = active_id(cx);
    activate(a, cx);
    cx.run_until_parked();

    let push = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            let push = cx.build_action("sync::Push", None).unwrap();
            window.dispatch_action(push, cx);
        });
    };
    push(cx);
    activate(b, cx);
    push(cx);
    cx.run_until_parked();
    assert_eq!(origin_b.rev_parse("main"), clone_b.rev_parse("HEAD"));
    assert_eq!(origin_a.rev_parse("main"), app.repo().rev_parse("HEAD"));
}

#[gpui::test]
fn a_commit_a_hook_rejects_after_a_switch_reports_in_its_own_repository(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first\nwrite a.txt two", cx);
    let other = TestRepo::script("write b.txt one\ncommit first\nwrite b.txt two");
    let (a, b) = two_repositories_with_drafts(&app, &other, cx);
    app.repo().run(
        "write .git/hooks/pre-commit #!/bin/sh\\necho lint failed >&2\\nexit 1\\n\n\
         chmod +x .git/hooks/pre-commit",
    );

    press_without_running(cx, "ctrl-enter");
    activate(b, cx);
    cx.run_until_parked();
    assert_eq!(subject(app.repo()), "first", "the hook stopped A's commit");
    assert!(
        cx.debug_bounds("commit-problem").is_none(),
        "B's composer shows nothing about A's commit"
    );

    activate(a, cx);
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("commit-problem").is_some(),
        "A's composer shows why its commit failed"
    );
    std::fs::remove_file(app.repo().path().join(".git/hooks/pre-commit")).unwrap();
    keys(cx, "ctrl-g ctrl-enter");
    assert_eq!(subject(app.repo()), "A commit", "A's draft was kept");
    assert_eq!(subject(&other), "first");
}

/// A commit that ends after a switch keeps its "Committed <sha> · Undo" row for when its
/// repository comes back.
#[gpui::test]
fn a_commit_finishing_after_a_switch_keeps_its_undo_row(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first\nwrite a.txt two", cx);
    let other = TestRepo::script("write b.txt one\ncommit first\nwrite b.txt two");
    let (a, b) = two_repositories_with_drafts(&app, &other, cx);

    press_without_running(cx, "ctrl-enter");
    activate(b, cx);
    cx.run_until_parked();
    assert_eq!(subject(app.repo()), "A commit", "A was committed");
    assert!(
        cx.debug_bounds("commit-undo-row").is_none(),
        "B's composer offers no Undo for A's commit"
    );

    activate(a, cx);
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("commit-undo-row").is_some(),
        "A's composer offers Undo for its commit"
    );

    // Shown once, it is kept across another switch while the commit is still `HEAD`.
    activate(b, cx);
    cx.run_until_parked();
    activate(a, cx);
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("commit-undo-row").is_some(),
        "A's Undo row is still there after another switch"
    );
}

/// Amend checked, then a switch before the last commit's message loaded: on return the
/// fields hold that message, so the amend keeps it.
#[gpui::test]
fn amend_checked_just_before_a_switch_loads_the_message_on_return(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first\nwrite a.txt two", cx);
    let other = TestRepo::script("write b.txt one\ncommit first\nwrite b.txt two");
    let (a, b) = two_repositories_with_drafts(&app, &other, cx);

    let amend = cx
        .update(|_, cx| cx.build_action("changes::AmendLastCommit", None))
        .unwrap();
    cx.update(|window, cx| window.dispatch_action(amend, cx));
    activate(b, cx);
    cx.run_until_parked();
    activate(a, cx);
    cx.run_until_parked();

    keys(cx, "ctrl-g ctrl-enter");
    assert_eq!(
        app.repo().git(&["rev-list", "--count", "HEAD"]).trim(),
        "1",
        "the last commit was amended"
    );
    assert_eq!(subject(app.repo()), "first", "with its own message");
}

// 4.2: "Automatically stage new changes" and unstaging.

#[gpui::test]
fn unstaging_with_automatic_staging_on_stays_unstaged(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first", cx);
    let settings = app_state(cx, |state, _| state.settings.clone());
    cx.update(|_, cx| {
        settings.update(cx, |settings, cx| {
            settings.update(|settings| settings.behaviour.stage_new_changes = true, cx);
        });
    });
    cx.run_until_parked();

    app.repo().write("a.txt", "two\n");
    refresh(cx);
    assert_eq!(xy(app.repo(), "a.txt"), "M.", "the new change was staged");

    let row = cx
        .debug_bounds("changes-row-a.txt")
        .expect("the file is listed");
    cx.simulate_click(row.center(), Modifiers::none());
    keys(cx, "space");
    refresh(cx);
    assert_eq!(
        xy(app.repo(), "a.txt"),
        ".M",
        "the file the user unstaged stays unstaged"
    );
}

#[gpui::test]
fn automatic_staging_still_stages_a_file_that_starts_changing_after_an_unstage(
    cx: &mut TestAppContext,
) {
    let (app, cx) = TestApp::with_repo("write a.txt one\nwrite b.txt one\ncommit first", cx);
    let settings = app_state(cx, |state, _| state.settings.clone());
    cx.update(|_, cx| {
        settings.update(cx, |settings, cx| {
            settings.update(|settings| settings.behaviour.stage_new_changes = true, cx);
        });
    });
    cx.run_until_parked();
    app.repo().write("a.txt", "two\n");
    refresh(cx);
    let row = cx
        .debug_bounds("changes-row-a.txt")
        .expect("the file is listed");
    cx.simulate_click(row.center(), Modifiers::none());
    keys(cx, "space");
    refresh(cx);

    app.repo().write("b.txt", "two\n");
    app.repo().write("new.txt", "new\n");
    refresh(cx);
    assert_eq!(xy(app.repo(), "b.txt"), "M.");
    assert_eq!(xy(app.repo(), "new.txt"), "A.");
    assert_eq!(
        xy(app.repo(), "a.txt"),
        ".M",
        "the unstaged file stays unstaged"
    );
}

/// The setting's everyday case: a file it staged and the user edits again is staged again,
/// so the next commit holds the latest edit.
#[gpui::test]
fn automatic_staging_stages_a_staged_file_edited_again(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first", cx);
    let settings = app_state(cx, |state, _| state.settings.clone());
    cx.update(|_, cx| {
        settings.update(cx, |settings, cx| {
            settings.update(|settings| settings.behaviour.stage_new_changes = true, cx);
        });
    });
    cx.run_until_parked();

    app.repo().write("a.txt", "two\n");
    refresh(cx);
    assert_eq!(xy(app.repo(), "a.txt"), "M.", "the first edit was staged");
    app.repo().write("a.txt", "three\n");
    refresh(cx);
    assert_eq!(
        xy(app.repo(), "a.txt"),
        "M.",
        "the second edit of the staged file was staged too"
    );
    assert_eq!(
        app.repo().git(&["show", ":a.txt"]).trim(),
        "three",
        "the index holds the latest edit"
    );
}

#[gpui::test]
fn control_unstaging_with_automatic_staging_off_stays_unstaged(cx: &mut TestAppContext) {
    // The control for the 4.2 test: the same click and Space with the setting off.
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first", cx);
    app.repo().write("a.txt", "two\n");
    app.repo().git(&["add", "a.txt"]);
    refresh(cx);
    assert_eq!(xy(app.repo(), "a.txt"), "M.");
    let row = cx
        .debug_bounds("changes-row-a.txt")
        .expect("the file is listed");
    cx.simulate_click(row.center(), Modifiers::none());
    keys(cx, "space");
    refresh(cx);
    assert_eq!(xy(app.repo(), "a.txt"), ".M");
}

// 1.5: a pull whose merge commit a hook rejects.

#[gpui::test]
fn a_pull_whose_merge_commit_a_hook_rejects_says_the_commit_failed(cx: &mut TestAppContext) {
    let (origin, repo) = remote_and_clone("write a.txt one\ncommit first");
    let seed = TestRepo::clone_of(&origin);
    seed.run("write b.txt remote\ncommit remote\ngit push -q origin HEAD");
    repo.run(
        "write mine.txt mine\ncommit mine\ngit config pull.rebase false\n\
         write .git/hooks/pre-merge-commit #!/bin/sh\\necho HOOK-REJECTED >&2\\nexit 1\\n\n\
         chmod +x .git/hooks/pre-merge-commit",
    );
    let (app, cx) = TestApp::with(repo, cx);

    keys(cx, "ctrl-shift-down");

    assert!(
        app.repo().path().join(".git/MERGE_HEAD").exists(),
        "git stopped mid-merge"
    );
    let titles: Vec<String> = banners(cx)
        .iter()
        .map(|notice| notice.title.to_string())
        .collect();
    assert!(
        titles
            .iter()
            .any(|title| title.ends_with("the commit failed")),
        "the banner says the commit failed: {titles:?}"
    );
    assert!(
        !titles
            .iter()
            .any(|title| title.to_lowercase().contains("stopped to edit")),
        "never \"stopped to edit\": {titles:?}"
    );
}

// 4.7: the rebase editor's reword load and a later verb.

#[gpui::test]
fn a_verb_chosen_while_a_reword_loads_stays(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt zero\ncommit c0\nwrite b.txt one\ncommit c1\nwrite c.txt two\ncommit c2",
        cx,
    );
    cx.dispatch_action(lycoris_app::rebase_editor::Open {
        base: lycoris_app::rebase_editor::EditBase::Above(app.repo().rev_parse("HEAD~2")),
    });
    cx.run_until_parked();
    let editor = crate::operations::dialog::<lycoris_app::rebase_editor::RebaseEditor>(&app, cx)
        .expect("the rebase editor opens");

    // R starts reading c1's message; D drops c1 before the read ends.
    press_without_running(cx, "r");
    press_without_running(cx, "d");
    cx.run_until_parked();
    let verb = editor.read_with(cx, |editor, _| editor.plan().items[0].verb.clone());
    assert_eq!(verb, lycoris_git::Verb::Drop, "the later choice wins");
}

// 4.3: Create branch from stash and Undo.

fn changes_screen(app: &TestApp, cx: &mut VisualTestContext) -> Entity<Changes> {
    app.shell.read_with(cx, |shell, _| {
        shell
            .screen_view(lycoris_app::Screen::Changes)
            .and_then(|view| view.downcast::<Changes>().ok())
            .expect("the Changes screen is built")
    })
}

#[gpui::test]
fn branch_from_stash_keeps_every_stashed_change(cx: &mut TestAppContext) {
    // The stash is dropped only after it applied; nothing is lost.
    let (app, cx) = TestApp::with_repo(
        "write a.txt base
commit first
write a.txt one
write n.txt new
add n.txt
git stash push -m wip",
        cx,
    );
    let _ = changes_screen(&app, cx);
    create_branch_from_newest_stash("wip-branch", cx);
    assert_eq!(
        app.repo().git(&["branch", "--show-current"]),
        "wip-branch\n"
    );
    assert_eq!(app.repo().read("a.txt"), b"one\n");
    assert_eq!(
        xy(app.repo(), "n.txt"),
        "A.",
        "the staged file is staged again"
    );
    assert_eq!(app.repo().git(&["stash", "list"]), "");
}

#[gpui::test]
fn ctrl_z_after_branch_from_stash_returns_to_the_branch_and_the_stash(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt base
commit first
write a.txt one
git stash push -m wip",
        cx,
    );
    create_branch_from_newest_stash("wip-branch", cx);
    assert_eq!(
        app.repo().git(&["branch", "--show-current"]),
        "wip-branch\n"
    );

    press_at_root(&app, "ctrl-z", cx);
    assert_eq!(app.repo().git(&["branch", "--show-current"]), "main\n");
    assert_eq!(
        app.repo().git(&["stash", "list", "--format=%gs"]).trim(),
        "On main: wip"
    );
    assert_eq!(app.repo().read("a.txt"), b"base\n");
}

/// Ctrl+Z after a branch made from an older stash (not the newest) puts that stash back where
/// it was in the list, under its own message, and deletes the branch.
#[gpui::test]
fn ctrl_z_after_branch_from_an_older_stash_puts_it_back_in_its_place(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt base
commit first
write a.txt one
git stash push -m older
write b.txt two
git stash push -u -m newer",
        cx,
    );
    let before = app.repo().git(&["stash", "list", "--format=%H %gs"]);
    create_branch_from_stash(1, "older-branch", cx);
    assert_eq!(
        app.repo().git(&["branch", "--show-current"]),
        "older-branch\n"
    );
    assert_eq!(
        app.repo().git(&["stash", "list", "--format=%gs"]).trim(),
        "On main: newer",
        "the older stash was applied and dropped"
    );

    press_at_root(&app, "ctrl-z", cx);
    assert_eq!(app.repo().git(&["branch", "--show-current"]), "main\n");
    assert_eq!(
        app.repo().git(&["stash", "list", "--format=%H %gs"]),
        before,
        "both stashes are back, in order, as the same commits"
    );
    assert_eq!(app.repo().read("a.txt"), b"base\n");
    assert_eq!(
        app.repo().git(&["branch", "--list", "older-branch"]),
        "",
        "the branch is gone"
    );
}

/// Creates the branch `name` from the newest stash through its dialog.
fn create_branch_from_newest_stash(name: &str, cx: &mut VisualTestContext) {
    create_branch_from_stash(0, name, cx);
}

/// Creates the branch `name` from the stash at `index` (0 is the newest) through its dialog.
fn create_branch_from_stash(index: usize, name: &str, cx: &mut VisualTestContext) {
    let screen =
        cx.update(|window, cx| gpui::AppContext::new(cx, |cx| StashesScreen::new(window, cx)));
    cx.run_until_parked();
    let stash = screen.read_with(cx, |screen, _| screen.entries()[index].oid);
    let model = active_model(cx).unwrap();
    let dialog = cx.update(|window, cx| {
        Shell::open_dialog(window, cx, |window, cx| {
            BranchFromStashDialog::new(model, stash, window, cx)
        })
        .unwrap()
    });
    let field = dialog.read_with(cx, |dialog, _| dialog.name_field().clone());
    field.update(cx, |field, cx| field.set_text(name, cx));
    dialog.update_in(cx, BranchFromStashDialog::create);
    cx.run_until_parked();
}

// Amend and the operation in progress.

fn amend_last_commit(cx: &mut VisualTestContext) {
    let amend = cx
        .update(|_, cx| cx.build_action("changes::AmendLastCommit", None))
        .unwrap();
    cx.update(|window, cx| window.dispatch_action(amend, cx));
    cx.run_until_parked();
}

/// git refuses `commit --amend` in the middle of a merge. "Amend last commit" then says why
/// and ticks nothing, so the commit that follows concludes the merge.
#[gpui::test]
fn amend_during_a_merge_is_refused_and_the_commit_concludes_the_merge(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(MERGE_STOPPED, cx);
    app.repo().write("a.txt", "merged by hand\n");
    app.repo().git(&["add", "a.txt"]);
    refresh(cx);

    amend_last_commit(cx);
    assert!(
        all_notices(cx)
            .iter()
            .any(|notice| notice.title.as_ref() == "Finish or abort the merge before amending"),
        "the command says why it did nothing"
    );

    write_summary(cx, "Merge feature by hand");
    keys(cx, "ctrl-enter");
    assert!(
        !app.repo().path().join(".git/MERGE_HEAD").exists(),
        "the merge was concluded"
    );
    assert_eq!(subject(app.repo()), "Merge feature by hand");
    assert_eq!(
        app.repo()
            .git(&["rev-list", "--parents", "-1", "HEAD"])
            .split_whitespace()
            .count(),
        3,
        "a merge commit with both parents, not an amended one"
    );
}

/// Undoing the commit that concluded a merge (here one started in a terminal, so the commit is
/// the newest entry) leaves what the merge brought staged. The merge must be in progress
/// again: committing once more is then the merge, with both parents, not a one-parent commit
/// of everything the other branch had.
#[gpui::test]
fn undoing_the_commit_that_concluded_a_merge_puts_the_merge_back(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(MERGE_STOPPED, cx);
    let main = app.repo().rev_parse("HEAD");
    app.repo().write("a.txt", "merged by hand\n");
    app.repo().git(&["add", "a.txt"]);
    refresh(cx);
    write_summary(cx, "Merge feature by hand");
    keys(cx, "ctrl-enter");
    assert!(!app.repo().path().join(".git/MERGE_HEAD").exists());
    assert_ne!(
        app.repo().rev_parse("HEAD"),
        main,
        "the merge was concluded"
    );

    // Undo as an action: the composer keeps the focus (its field takes Ctrl+Z itself).
    cx.dispatch_action(lycoris_app::undo::Undo);
    cx.run_until_parked();
    assert_eq!(
        app.repo().rev_parse("HEAD"),
        main,
        "the commit is taken back"
    );
    assert!(
        app.repo().path().join(".git/MERGE_HEAD").exists(),
        "the merge is in progress again"
    );
    assert_eq!(
        xy(app.repo(), "a.txt"),
        "M.",
        "the resolution is still staged"
    );

    write_summary(cx, "Merge feature, second try");
    keys(cx, "ctrl-enter");
    assert_eq!(subject(app.repo()), "Merge feature, second try");
    assert_eq!(
        app.repo()
            .git(&["rev-list", "--parents", "-1", "HEAD"])
            .split_whitespace()
            .count(),
        3,
        "a merge commit with both parents"
    );
}

/// `feature` and `main` both edit `a.txt`; rebasing `feature` onto `main` stops on the
/// conflict with `HEAD` at "main work", the commit rebased onto.
const REBASE_STOPPED: &str = "write a.txt base
commit first
branch feature
switch feature
write a.txt feature
commit feature work
switch main
write a.txt main
commit main work
switch feature
git! rebase main";

/// A rebase stopped on conflicts has not made the commit of its step yet: `HEAD` is still the
/// commit below it, and git would amend that one without a word, folding the step into it.
/// "Amend last commit" says why it did nothing and ticks nothing, so the commit that follows
/// is the step's own, on top of the commit rebased onto.
#[gpui::test]
fn amend_during_a_rebase_stopped_on_conflicts_is_refused_and_the_commit_is_the_steps_own(
    cx: &mut TestAppContext,
) {
    let (app, cx) = TestApp::with_repo(REBASE_STOPPED, cx);
    let rebased_onto = app.repo().rev_parse("HEAD");
    assert_eq!(subject(app.repo()), "main work");
    app.repo().write("a.txt", "rebased by hand\n");
    app.repo().git(&["add", "a.txt"]);
    refresh(cx);

    amend_last_commit(cx);
    assert!(
        all_notices(cx)
            .iter()
            .any(|notice| notice.title.as_ref() == "Continue or abort the rebase before amending"),
        "the command says why it did nothing"
    );

    write_summary(cx, "Feature work, rebased by hand");
    keys(cx, "ctrl-enter");
    assert_eq!(subject(app.repo()), "Feature work, rebased by hand");
    assert_eq!(
        app.repo().rev_parse("HEAD~1"),
        rebased_onto,
        "the commit rebased onto is untouched, below the new commit"
    );
}

/// git amends during a stopped revert as if nothing were in progress: the revert would be
/// folded into the last commit, which is not what "Amend last commit" means there.
#[gpui::test]
fn amend_during_a_stopped_revert_is_refused_and_the_commit_is_the_revert(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt one\ncommit first\nwrite a.txt two\ncommit second\n\
         write a.txt three\ncommit third\ngit! revert --no-edit HEAD~1",
        cx,
    );
    let third = app.repo().rev_parse("HEAD");
    assert!(app.repo().path().join(".git/REVERT_HEAD").exists());
    app.repo().write("a.txt", "reverted by hand\n");
    app.repo().git(&["add", "a.txt"]);
    refresh(cx);

    amend_last_commit(cx);
    assert!(
        all_notices(cx)
            .iter()
            .any(|notice| notice.title.as_ref() == "Finish or abort the revert before amending"),
        "the command says why it did nothing"
    );

    write_summary(cx, "Revert second by hand");
    keys(cx, "ctrl-enter");
    assert_eq!(subject(app.repo()), "Revert second by hand");
    assert_eq!(
        app.repo().rev_parse("HEAD~1"),
        third,
        "the last commit is untouched, below the revert"
    );
}

/// A rebase stopped between two steps (an `edit` step; here a failed `exec`, which leaves git
/// in the same state without an editor) is where a commit is amended: the gate above must not
/// reach it.
#[gpui::test]
fn control_amend_at_a_rebase_stop_replaces_the_commit(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt one\ncommit first\nwrite a.txt two\ncommit second\n\
         git! rebase --exec false HEAD~1\nwrite a.txt three",
        cx,
    );
    assert!(
        app.repo().path().join(".git/rebase-merge").exists(),
        "the rebase stopped after its first step"
    );
    app.repo().git(&["add", "a.txt"]);
    refresh(cx);

    amend_last_commit(cx);
    keys(cx, "ctrl-g ctrl-enter");
    assert_eq!(
        app.repo().git(&["rev-list", "--count", "HEAD"]).trim(),
        "2",
        "no commit was added"
    );
    assert_eq!(
        subject(app.repo()),
        "second",
        "the stopped commit keeps its message"
    );
    assert_eq!(app.repo().git(&["show", "HEAD:a.txt"]), "three\n");
}

// What was asked for in one repository never happens in the one switched to meanwhile.

/// Stages everything and runs tasks one at a time until the size of the staged files is being
/// measured, which a commit waits for.
fn stage_until_measuring(changes: &Entity<Changes>, cx: &mut VisualTestContext) {
    let stage = cx
        .update(|_, cx| cx.build_action("changes::StageAll", None))
        .unwrap();
    cx.update(|window, cx| window.dispatch_action(stage, cx));
    while !changes.read_with(cx, Changes::is_measuring_staged_files) {
        assert!(cx.executor().tick(), "the staged files were never measured");
    }
}

/// Ctrl+Enter while the staged files are measured waits for the measuring. A switch before it
/// ends drops that commit, says so in its own repository, and commits nothing in the other.
#[gpui::test]
fn a_commit_waiting_for_the_size_check_never_commits_another_repository(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first\nwrite a.txt two", cx);
    let other = TestRepo::script("write b.txt one\ncommit first\nwrite b.txt two");
    let (a, b) = two_repositories_with_drafts(&app, &other, cx);
    app.repo().write("more.txt", "more\n");
    refresh(cx);
    let changes = changes_screen(&app, cx);

    stage_until_measuring(&changes, cx);
    press_without_running(cx, "ctrl-enter");
    assert_eq!(subject(app.repo()), "first", "the commit waits");
    activate(b, cx);
    cx.run_until_parked();

    assert_eq!(subject(&other), "first", "B was never asked to commit");
    assert_eq!(subject(app.repo()), "first");

    activate(a, cx);
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("commit-problem").is_some(),
        "A's composer says that nothing was committed"
    );
    keys(cx, "ctrl-g ctrl-enter");
    assert_eq!(subject(app.repo()), "A commit", "A's draft was kept");
}

/// The answer to "staged files are hidden by the filter" is about the repository it was asked
/// in: the next repository asks for itself, and the first one does not ask twice.
#[gpui::test]
fn agreeing_to_commit_hidden_files_counts_for_one_repository(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first\nwrite a.txt two", cx);
    let other = TestRepo::script("write b.txt one\ncommit first\nwrite b.txt two");
    let (a, b) = two_repositories_with_drafts(&app, &other, cx);
    keys(cx, "ctrl-l");
    cx.simulate_input("no such file");
    cx.run_until_parked();
    keys(cx, "ctrl-g ctrl-enter");
    assert_eq!(subject(app.repo()), "first", "A asks about its hidden file");

    activate(b, cx);
    cx.run_until_parked();
    keys(cx, "ctrl-g ctrl-enter");
    assert_eq!(subject(&other), "first", "B asks about its own");
    keys(cx, "ctrl-enter");
    assert_eq!(subject(&other), "B draft", "and commits once answered");

    activate(a, cx);
    cx.run_until_parked();
    keys(cx, "ctrl-g ctrl-enter");
    assert_eq!(subject(app.repo()), "A commit", "A was answered already");
}

/// Right after a switch the file list of the repository just left is gone: a key pressed
/// before the new list is ready acts on no file of the new repository.
#[gpui::test]
fn a_key_right_after_a_switch_never_acts_on_the_last_repositorys_files(cx: &mut TestAppContext) {
    let script = "write a.txt one\nwrite b.txt one\ncommit first\nwrite a.txt two";
    let (app, cx) = TestApp::with_repo(script, cx);
    let other = TestRepo::script(script);
    other.write("b.txt", "two\n");
    let (a, b) = two_repositories_with_drafts(&app, &other, cx);
    other.git(&["reset", "-q"]);
    activate(b, cx);
    cx.run_until_parked();
    refresh(cx);
    activate(a, cx);
    cx.run_until_parked();
    app.repo().git(&["reset", "-q"]);
    refresh(cx);
    let row = cx.debug_bounds("changes-row-a.txt").expect("A lists a.txt");
    cx.simulate_click(row.center(), Modifiers::none());
    cx.run_until_parked();

    // The first file of the list, staged.
    activate(b, cx);
    press_without_running(cx, "down");
    press_without_running(cx, "space");
    cx.run_until_parked();

    assert_eq!(active_id(cx), b);
    assert_eq!(xy(&other, "a.txt"), ".M", "nothing was staged in B");
    assert!(
        cx.debug_bounds("changes-row-b.txt").is_some(),
        "B's own files are listed"
    );
}

/// A repository opened while the last one's file list is still being worked out starts from
/// its own files: what it already had changed is not taken for new work.
#[gpui::test(iterations = 5)]
fn automatic_staging_leaves_a_newly_opened_repository_alone(
    first: &mut TestAppContext,
    second: &mut TestAppContext,
) {
    let dirs = crate::support::Dirs::new();
    let repo = TestRepo::script("write a.txt one\ncommit first\nwrite a.txt two");
    let other = TestRepo::script("write b.txt one\ncommit first\nwrite b.txt two");
    // The first run lists both; the second starts with A on screen and B not read yet.
    let cx = crate::drafts::launch(&dirs, Some(&repo), false, first);
    let a = active_id(cx);
    cx.update(|_, cx| lycoris_app::repositories::add_folder(other.path().to_owned(), cx));
    cx.run_until_parked();
    let b = active_id(cx);
    activate(a, cx);
    cx.run_until_parked();
    let cx = crate::drafts::launch(&dirs, Some(&repo), false, second);
    assert_eq!(active_id(cx), a);
    let settings = app_state(cx, |state, _| state.settings.clone());
    cx.update(|_, cx| {
        settings.update(cx, |settings, cx| {
            settings.update(|settings| settings.behaviour.stage_new_changes = true, cx);
        });
    });
    cx.run_until_parked();

    // Another staging mode lists A's files again; B is opened before that is done.
    cx.update(|_, cx| {
        settings.update(cx, |settings, cx| {
            settings.update(
                |settings| settings.behaviour.staging_mode = lycoris_store::StagingMode::Split,
                cx,
            );
        });
    });
    activate(b, cx);
    cx.run_until_parked();
    refresh(cx);

    assert_eq!(active_id(cx), b);
    assert_eq!(xy(&other, "b.txt"), ".M", "nobody asked to stage it");
    other.write("new.txt", "new\n");
    refresh(cx);
    assert_eq!(
        xy(&other, "new.txt"),
        "A.",
        "what starts changing now is staged"
    );
}

/// "Stash and retry" of a refused pull pulls the repository it was pressed in, also when
/// another one is on screen by the time the changes are stashed, and puts them back there.
#[gpui::test]
fn stash_and_retry_of_a_pull_stays_in_its_repository_after_a_switch(cx: &mut TestAppContext) {
    let script = "write a.txt one\\ntwo\\nthree\nwrite b.txt one\ncommit first";
    let (origin_a, clone_a) = remote_and_clone(script);
    let (origin_b, other) = remote_and_clone(script);
    for origin in [&origin_a, &origin_b] {
        TestRepo::clone_of(origin)
            .run("write a.txt ONE\\ntwo\\nthree\ncommit remote\ngit push -q origin HEAD");
    }
    let b_before = other.rev_parse("HEAD");
    clone_a.write("a.txt", "one\ntwo\nTHREE\n");
    let (app, cx) = TestApp::with(clone_a, cx);
    let a = active_id(cx);
    cx.update(|_, cx| lycoris_app::repositories::add_folder(other.path().to_owned(), cx));
    cx.run_until_parked();
    let b = active_id(cx);
    activate(a, cx);
    cx.run_until_parked();
    keys(cx, "ctrl-shift-down");
    let banner = banners(cx)
        .pop()
        .expect("the pull names the file in the way");
    let retry = NoticeAction::Custom(lycoris_app::operations::STASH_AND_RETRY.into());
    assert!(banner.actions.contains(&retry), "{banner:?}");

    cx.update(|window, cx| lycoris_app::notices::perform(&banner, &retry, window, cx));
    activate(b, cx);
    cx.run_until_parked();

    assert_eq!(other.rev_parse("HEAD"), b_before, "B was not pulled");
    assert_eq!(app.repo().rev_parse("HEAD"), origin_a.rev_parse("main"));
    assert_eq!(
        app.repo().read("a.txt"),
        b"ONE\ntwo\nTHREE\n",
        "the local change is back on top of the pull"
    );
}

/// Amend ticked, then the app is closed and another commit is made in a terminal: the draft
/// that comes back amends the commit it was loaded from or nothing, never the newer one.
#[gpui::test]
fn an_amend_kept_across_a_restart_never_replaces_a_newer_commit(
    first: &mut TestAppContext,
    second: &mut TestAppContext,
) {
    let dirs = crate::support::Dirs::new();
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let cx = crate::drafts::launch(&dirs, Some(&repo), false, first);
    let amend = cx
        .update(|_, cx| cx.build_action("changes::AmendLastCommit", None))
        .unwrap();
    cx.update(|window, cx| window.dispatch_action(amend, cx));
    cx.run_until_parked();
    crate::drafts::stop_typing(cx);

    repo.run("write a.txt two\ncommit made elsewhere\nwrite a.txt three");
    let newer = repo.rev_parse("HEAD");
    let cx = crate::drafts::launch(&dirs, Some(&repo), false, second);
    keys(cx, "space");
    keys(cx, "ctrl-g ctrl-enter");

    assert_eq!(repo.rev_parse("HEAD"), newer, "the newer commit stands");
    assert!(
        all_notices(cx)
            .iter()
            .any(|notice| format!("{notice:?}").contains("Nothing was amended")),
        "and the refusal says why"
    );
}

// What is typed while a commit runs.

/// Types `text` into the focused field without letting any task run.
fn type_without_running(cx: &mut VisualTestContext, text: &str) {
    for letter in text.chars() {
        let keystroke = Keystroke {
            key: letter.to_string(),
            key_char: Some(letter.to_string()),
            ..Keystroke::default()
        };
        cx.update(|window, cx| window.dispatch_keystroke(keystroke, cx));
    }
}

/// The fields stay editable while a commit runs (a slow hook). Once it is made, what it was
/// made from is gone and the message begun meanwhile stays, with the keyboard still in it.
#[gpui::test]
fn a_message_begun_while_a_commit_runs_is_kept_for_the_next_one(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first\nwrite a.txt two", cx);
    app.repo().git(&["add", "a.txt"]);
    refresh(cx);
    write_summary(cx, "A commit");
    keys(cx, "enter");
    cx.simulate_input("Why it was made.");
    keys(cx, "ctrl-g");

    press_without_running(cx, "ctrl-enter");
    press_without_running(cx, "ctrl-a");
    type_without_running(cx, "A commit, again");
    assert_eq!(subject(app.repo()), "first", "the commit still runs");
    cx.run_until_parked();
    assert_eq!(
        app.repo().git(&["log", "-1", "--format=%B"]).trim(),
        "A commit\n\nWhy it was made."
    );

    let repo = active_id(cx);
    let kept = crate::drafts::kept(&lycoris_state::DraftKey::Commit(repo), cx);
    assert!(
        format!("{kept:?}").contains("A commit, again"),
        "kept for a crash too: {kept:?}"
    );
    cx.simulate_input("!");
    app.repo().write("a.txt", "three\n");
    app.repo().git(&["add", "a.txt"]);
    refresh(cx);
    keys(cx, "ctrl-g ctrl-enter");
    assert_eq!(
        app.repo().git(&["log", "-1", "--format=%B"]).trim(),
        "A commit, again!",
        "the new summary, without the last commit's description"
    );
}

/// The same when another repository is on screen by the time the commit is made. Text added
/// behind the committed summary stays without it.
#[gpui::test]
fn a_message_begun_while_a_commit_runs_is_kept_across_a_switch(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first\nwrite a.txt two", cx);
    let other = TestRepo::script("write b.txt one\ncommit first\nwrite b.txt two");
    let (a, b) = two_repositories_with_drafts(&app, &other, cx);

    press_without_running(cx, "ctrl-enter");
    type_without_running(cx, " next one");
    activate(b, cx);
    cx.run_until_parked();
    assert_eq!(subject(app.repo()), "A commit");

    app.repo().write("a.txt", "three\n");
    app.repo().git(&["add", "a.txt"]);
    activate(a, cx);
    cx.run_until_parked();
    refresh(cx);
    keys(cx, "ctrl-g ctrl-enter");
    assert_eq!(subject(app.repo()), "next one");
    assert_eq!(subject(&other), "first", "B was never committed");
}

/// "Amend last commit" while a commit runs does nothing, like its checkbox: the message it would
/// load is not something typed for the next commit.
#[gpui::test]
fn amend_asked_for_while_a_commit_runs_leaves_the_fields_empty(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first\nwrite a.txt two", cx);
    app.repo().git(&["add", "a.txt"]);
    refresh(cx);
    write_summary(cx, "A commit");

    press_without_running(cx, "ctrl-enter");
    amend_last_commit(cx);
    assert_eq!(subject(app.repo()), "A commit");

    app.repo().write("a.txt", "three\n");
    app.repo().git(&["add", "a.txt"]);
    refresh(cx);
    write_summary(cx, "Another");
    keys(cx, "ctrl-enter");
    assert_eq!(subject(app.repo()), "Another");
    assert_eq!(
        app.repo().git(&["rev-list", "--count", "HEAD"]).trim(),
        "3",
        "a commit of its own"
    );
}

/// A commit that is rejected by a hook or cancelled takes nothing out of the fields.
#[gpui::test]
fn a_commit_that_is_not_made_keeps_what_was_typed_meanwhile(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first\nwrite a.txt two", cx);
    app.repo().run(
        "write .git/hooks/pre-commit #!/bin/sh\\necho lint failed >&2\\nexit 1\\n\n\
         chmod +x .git/hooks/pre-commit\ngit add a.txt",
    );
    refresh(cx);
    write_summary(cx, "A commit");
    press_without_running(cx, "ctrl-enter");
    type_without_running(cx, " typed on");
    cx.run_until_parked();
    assert_eq!(subject(app.repo()), "first", "the hook rejected it");
    std::fs::remove_file(app.repo().path().join(".git/hooks/pre-commit")).unwrap();

    press_without_running(cx, "ctrl-enter");
    type_without_running(cx, ", twice");
    let tasks = app_state(cx, |state, _| state.tasks.clone());
    let commit = tasks.read_with(cx, |tasks, _| {
        let task = tasks.tasks().find(|task| tasks.can_cancel(task.id));
        task.expect("the commit can be cancelled").id
    });
    cx.update(|_, cx| assert!(tasks.update(cx, |tasks, _| tasks.cancel(commit))));
    cx.run_until_parked();
    assert_eq!(subject(app.repo()), "first", "it was cancelled");

    keys(cx, "ctrl-g ctrl-enter");
    assert_eq!(subject(app.repo()), "A commit typed on, twice");
}
