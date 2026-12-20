//! The shared diff pane (tier 1 for History, Stashes and pull requests): it loads a file of
//! any diff source off the UI thread, keeps the shown diff (and a line selection in
//! progress) across refreshes that did not change it, reveals hidden context through
//! `read_file`, and turns patches off while whitespace is hidden. Next and previous file are
//! tested through their host, the Changes screen.

use std::sync::Arc;

use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use lycoris_app::{DiffFile, DiffPane, DiffSource};
use lycoris_diff::LineSelection;
use lycoris_git::Oid;
use lycoris_ui::{ContextRequest, DiffViewEvent, LineSelectionMode};

use crate::support::{TestApp, active_model, app_state};

const TWENTY_LINES: &str = "
    write f.txt 1\\n2\\n3\\n4\\n5\\n6\\n7\\n8\\n9\\n10\\n11\\n12\\n13\\n14\\n15\\n16\\n17\\n18\\n19\\n20
    commit initial
    write f.txt 1\\n2\\n3\\n4\\n5\\n6\\n7\\n8\\n9\\n10\\n11\\n12\\n13\\n14\\n15\\n16\\n17\\n18\\n19\\nTWENTY
";

/// A pane in the app's window showing `file` of the fixture's repository.
fn pane(cx: &mut VisualTestContext, file: DiffFile) -> Entity<DiffPane> {
    let model = active_model(cx).expect("a repository is active");
    let pane = cx.update(|window, cx| cx.new(|cx| DiffPane::new(window, cx)));
    pane.update(cx, |pane, cx| pane.show(&model, file, cx));
    cx.run_until_parked();
    pane
}

fn shown_path(pane: &Entity<DiffPane>, cx: &mut VisualTestContext) -> Option<String> {
    pane.read_with(cx, |pane, cx| {
        pane.diff(cx)
            .and_then(|diff| diff.path().map(ToString::to_string))
    })
}

#[gpui::test]
fn loads_a_working_tree_file_off_the_ui_thread(cx: &mut TestAppContext) {
    let (_app, cx) = TestApp::with_repo(TWENTY_LINES, cx);
    let pane = pane(cx, DiffFile::new(DiffSource::Unstaged, "f.txt"));
    assert_eq!(shown_path(&pane, cx).as_deref(), Some("f.txt"));
    assert!(!pane.read_with(cx, |pane, _| pane.is_loading()));
}

#[gpui::test]
fn loads_a_commit_and_a_stash(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        &format!("{TWENTY_LINES}\ncommit second\nwrite f.txt stashed\ngit stash"),
        cx,
    );
    let head: Oid = app.repo().rev_parse("HEAD").trim().parse().unwrap();
    let stash: Oid = app.repo().rev_parse("stash@{0}").trim().parse().unwrap();
    let commit = pane(cx, DiffFile::new(DiffSource::Commit(head), "f.txt"));
    assert_eq!(shown_path(&commit, cx).as_deref(), Some("f.txt"));
    let stashed = pane(cx, DiffFile::new(DiffSource::Stash(stash), "f.txt"));
    let added = stashed.read_with(cx, |pane, cx| pane.diff(cx).unwrap().stats().added);
    assert_eq!(added, 1, "the stash diffs against its first parent");
}

#[gpui::test]
fn a_file_without_changes_shows_no_diff(cx: &mut TestAppContext) {
    let (_app, cx) = TestApp::with_repo(TWENTY_LINES, cx);
    let pane = pane(cx, DiffFile::new(DiffSource::Staged, "f.txt"));
    assert_eq!(shown_path(&pane, cx), None);
    assert!(!pane.read_with(cx, |pane, _| pane.is_loading()));
}

#[gpui::test]
fn reload_keeps_an_unchanged_diff_and_its_line_selection(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(TWENTY_LINES, cx);
    let pane = pane(cx, DiffFile::new(DiffSource::Unstaged, "f.txt"));
    pane.update(cx, |pane, cx| {
        pane.set_line_selection(
            Some(LineSelectionMode {
                hunk_action: "Stage hunk".into(),
                selected_word: "selected".into(),
                patch: lycoris_diff::PatchMode::Stage,
            }),
            cx,
        );
    });
    let first = pane.read_with(cx, |pane, cx| pane.diff(cx).unwrap());
    let all = LineSelection::all(&first);
    let view = pane.read_with(cx, |pane, _| pane.view().clone());
    view.update(cx, |view, cx| view.set_selection(&all, cx));
    // A refresh that leaves the file as it was keeps the same diff and the selection.
    app.repo().run("write other.txt x");
    let model = active_model(cx).unwrap();
    model.update(cx, |model, cx| {
        model.refresh(lycoris_state::RefreshScope::STATUS, cx);
    });
    cx.run_until_parked();
    pane.update(cx, DiffPane::reload);
    cx.run_until_parked();
    assert_eq!(
        view.read_with(cx, |view, _| view.selection().len()),
        all.len()
    );
    // A real change replaces the diff.
    app.repo().run("write f.txt changed");
    model.update(cx, |model, cx| {
        model.refresh(lycoris_state::RefreshScope::STATUS, cx);
    });
    cx.run_until_parked();
    pane.update(cx, DiffPane::reload);
    cx.run_until_parked();
    let second = pane.read_with(cx, |pane, cx| pane.diff(cx).unwrap());
    assert!(!Arc::ptr_eq(&first, &second));
}

#[gpui::test]
fn context_expansion_reveals_the_lines_read_file_returns(cx: &mut TestAppContext) {
    let (_app, cx) = TestApp::with_repo(TWENTY_LINES, cx);
    let pane = pane(cx, DiffFile::new(DiffSource::Unstaged, "f.txt"));
    let view = pane.read_with(cx, |pane, _| pane.view().clone());
    let expand = |cx: &mut VisualTestContext, lines: std::ops::Range<u32>| {
        view.update(cx, |_, cx| {
            cx.emit(DiffViewEvent::ExpandContext(ContextRequest {
                gap: 0,
                new_lines: lines.clone(),
                old_lines: lines,
            }));
        });
        cx.run_until_parked();
        view.read_with(cx, |view, _| view.row_count())
    };
    // The hunk starts at line 17 (three lines of context): three more rows above it.
    let before = view.read_with(cx, |view, _| view.row_count());
    let first = expand(cx, 14..17);
    assert_eq!(first, before + 3);
    // The next comes from the lines already read: three more rows above.
    assert_eq!(expand(cx, 11..14), first + 3);
}

#[gpui::test]
fn a_last_hunk_that_reaches_the_end_has_no_expand_row_below(cx: &mut TestAppContext) {
    let (_app, cx) = TestApp::with_repo(TWENTY_LINES, cx);
    let pane = pane(cx, DiffFile::new(DiffSource::Unstaged, "f.txt"));
    let view = pane.read_with(cx, |pane, _| pane.view().clone());
    let expandable = view.read_with(cx, |view, _| view.row_count());
    view.update(cx, |view, cx| view.set_context_expansion(false, cx));
    let plain = view.read_with(cx, |view, _| view.row_count());
    // Lines 1 to 16 expand from the hunk's header row. The edited line is the file's last,
    // so no expand row follows the hunk: reading the file on load told the view where it
    // ends, and the expandable diff has exactly the rows of the plain one.
    assert_eq!(expandable, plain);
}

#[gpui::test]
fn hiding_whitespace_turns_patches_off(cx: &mut TestAppContext) {
    let (_app, cx) = TestApp::with_repo(TWENTY_LINES, cx);
    let pane = pane(cx, DiffFile::new(DiffSource::Unstaged, "f.txt"));
    assert!(pane.read_with(cx, |pane, _| pane.allows_patches()));
    let settings = app_state(cx, |state, _| state.settings.clone());
    cx.update(|_, cx| {
        settings.update(cx, |settings, cx| {
            settings.update(|settings| settings.diff.hide_whitespace = true, cx);
        });
    });
    cx.run_until_parked();
    assert!(!pane.read_with(cx, |pane, _| pane.allows_patches()));
    assert_eq!(
        shown_path(&pane, cx).as_deref(),
        Some("f.txt"),
        "reloaded without whitespace"
    );
}

#[gpui::test]
fn patches_come_only_from_a_finished_read_of_the_shown_file(cx: &mut TestAppContext) {
    let (_app, cx) = TestApp::with_repo(&format!("{TWENTY_LINES}\nwrite g.txt new"), cx);
    let model = active_model(cx).expect("a repository is active");
    let pane = pane(cx, DiffFile::new(DiffSource::Unstaged, "f.txt"));
    let current = |pane: &Entity<DiffPane>, cx: &mut VisualTestContext| {
        pane.read_with(cx, |pane, cx| {
            pane.current_diff(cx)
                .and_then(|diff| diff.path().map(ToString::to_string))
        })
    };
    assert_eq!(current(&pane, cx).as_deref(), Some("f.txt"));
    pane.update(cx, |pane, cx| {
        pane.show(
            &model,
            DiffFile::new(DiffSource::Untracked("g.txt".into()), "g.txt"),
            cx,
        );
    });
    // The view still shows f.txt while g.txt is read: nothing to build a patch from.
    assert_eq!(shown_path(&pane, cx).as_deref(), Some("f.txt"));
    assert_eq!(current(&pane, cx), None);
    cx.run_until_parked();
    assert_eq!(current(&pane, cx).as_deref(), Some("g.txt"));
}

/// `f.txt` changed on line 20 and `g.txt` the same way, so both diffs show line 18; `h.txt`
/// unchanged.
const TWO_CHANGED_ONE_CLEAN: &str = "
    write f.txt 1\\n2\\n3\\n4\\n5\\n6\\n7\\n8\\n9\\n10\\n11\\n12\\n13\\n14\\n15\\n16\\n17\\n18\\n19\\n20
    write g.txt 1\\n2\\n3\\n4\\n5\\n6\\n7\\n8\\n9\\n10\\n11\\n12\\n13\\n14\\n15\\n16\\n17\\n18\\n19\\n20
    write h.txt 1\\n2\\n3\\n4\\n5\\n6\\n7\\n8\\n9\\n10\\n11\\n12\\n13\\n14\\n15\\n16\\n17\\n18\\n19\\n20
    commit initial
    write f.txt 1\\n2\\n3\\n4\\n5\\n6\\n7\\n8\\n9\\n10\\n11\\n12\\n13\\n14\\n15\\n16\\n17\\n18\\n19\\nTWENTY
    write g.txt 1\\n2\\n3\\n4\\n5\\n6\\n7\\n8\\n9\\n10\\n11\\n12\\n13\\n14\\n15\\n16\\n17\\n18\\n19\\nTWENTY
";

/// The new-side line under the diff view's cursor, `None` without a cursor.
fn cursor_new_line(pane: &Entity<DiffPane>, cx: &mut VisualTestContext) -> Option<u32> {
    pane.read_with(cx, |pane, cx| {
        let view = pane.view().read(cx);
        let id = view.cursor_line()?;
        view.file()?.hunks()[id.hunk].lines[id.line].new_line
    })
}

#[gpui::test]
fn go_to_line_waits_for_a_loading_diff_and_then_moves_the_cursor(cx: &mut TestAppContext) {
    let (_app, cx) = TestApp::with_repo(TWENTY_LINES, cx);
    let model = active_model(cx).expect("a repository is active");
    let pane = cx.update(|window, cx| cx.new(|cx| DiffPane::new(window, cx)));
    pane.update(cx, |pane, cx| {
        pane.show(&model, DiffFile::new(DiffSource::Unstaged, "f.txt"), cx);
        // Asked for before the read finishes: it applies once the diff is in the view.
        pane.go_to_line(18, cx);
    });
    cx.run_until_parked();
    assert_eq!(cursor_new_line(&pane, cx), Some(18));

    pane.update(cx, |pane, cx| pane.go_to_line(20, cx));
    assert_eq!(
        cursor_new_line(&pane, cx),
        Some(20),
        "a loaded diff moves at once"
    );
}

#[gpui::test]
fn showing_another_file_drops_a_waiting_go_to_line(cx: &mut TestAppContext) {
    let (_app, cx) = TestApp::with_repo(TWO_CHANGED_ONE_CLEAN, cx);
    let model = active_model(cx).expect("a repository is active");
    let pane = cx.update(|window, cx| cx.new(|cx| DiffPane::new(window, cx)));
    pane.update(cx, |pane, cx| {
        pane.show(&model, DiffFile::new(DiffSource::Unstaged, "f.txt"), cx);
        pane.go_to_line(18, cx);
        pane.show(&model, DiffFile::new(DiffSource::Unstaged, "g.txt"), cx);
    });
    cx.run_until_parked();
    assert_eq!(shown_path(&pane, cx).as_deref(), Some("g.txt"));
    assert_eq!(
        cursor_new_line(&pane, cx),
        None,
        "the line was meant for f.txt"
    );
}

#[gpui::test]
fn a_go_to_line_into_a_file_without_changes_is_dropped(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(TWO_CHANGED_ONE_CLEAN, cx);
    let model = active_model(cx).expect("a repository is active");
    let pane = cx.update(|window, cx| cx.new(|cx| DiffPane::new(window, cx)));
    let clean = DiffFile::new(DiffSource::Unstaged, "h.txt");
    pane.update(cx, |pane, cx| {
        pane.show(&model, clean.clone(), cx);
        pane.go_to_line(18, cx);
    });
    cx.run_until_parked();
    assert_eq!(cursor_new_line(&pane, cx), None, "no diff, no cursor");

    // Once the file changes, reading it again does not replay the old request.
    app.repo().run(
        "write h.txt 1\\n2\\n3\\n4\\n5\\n6\\n7\\n8\\n9\\n10\\n11\\n12\\n13\\n14\\n15\\n16\\n17\\n18\\n19\\nTWENTY",
    );
    crate::operations::refresh(cx);
    pane.update(cx, |pane, cx| pane.show(&model, clean, cx));
    cx.run_until_parked();
    assert_eq!(shown_path(&pane, cx).as_deref(), Some("h.txt"));
    assert_eq!(cursor_new_line(&pane, cx), None);
}
