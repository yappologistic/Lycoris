//! `DiffView` and `CodeView` on GPUI's test platform: keyboard and mouse line selection, text
//! selection and copying, find, context expansion, hunk actions, the context menu request, and
//! the per-frame cost of very large inputs.

use std::{fmt::Write as _, path::Path, sync::Arc, time::Instant};

use gpui::{
    Entity, Focusable as _, Modifiers, MouseButton, ScrollDelta, ScrollEvent, ScrollSource,
    SharedString, TestAppContext, TouchPhase, VisualTestContext, point, px, size,
};
use lycoris_diff::{FileDiff, LineId, LineSelection, PatchMode, parse};
use lycoris_ui::{
    CodeView, CodeViewEvent, ContextRequest, DiffLayout, DiffView, DiffViewEvent,
    LineSelectionMode, TextPoint, TextSelection, TextSide,
};

use crate::support::{init, record_events};

/// A hunk with context around three removed and three added lines:
///
/// ```text
/// row 0  @@ −10,8 +10,8 @@
/// row 1    fn fetch() {          line 0
/// row 2  −     let a = 1;        line 1
/// row 3  −     let b = 2;        line 2
/// row 4  −     let c = 3;        line 3
/// row 5  +     let a = 10;       line 4
/// row 6  +     let b = 20;       line 5
/// row 7  +     let c = 30;       line 6
/// row 8    }                     line 7
/// ```
const SMALL: &str = "diff --git a/src/fetch.rs b/src/fetch.rs\n--- a/src/fetch.rs\n+++ b/src/fetch.rs\n\
@@ -10,5 +10,5 @@ impl Fetcher\n fn fetch() {\n-    let a = 1;\n-    let b = 2;\n-    let c = 3;\n\
+    let a = 10;\n+    let b = 20;\n+    let c = 30;\n }\n";

fn file(diff: &str) -> Arc<FileDiff> {
    Arc::new(parse(diff.as_bytes()).files.remove(0))
}

fn id(line: usize) -> LineId {
    LineId { hunk: 0, line }
}

fn selection(lines: &[usize]) -> LineSelection {
    let mut selection = LineSelection::new();
    for &line in lines {
        selection.insert(id(line));
    }
    selection
}

fn mode() -> LineSelectionMode {
    LineSelectionMode {
        hunk_action: "Stage hunk".into(),
        selected_word: "staged".into(),
        patch: PatchMode::Stage,
    }
}

/// A focused 1200×800 diff view showing `diff`, painted once.
fn setup<'a>(
    cx: &'a mut TestAppContext,
    diff: &str,
    selectable: bool,
) -> (Entity<DiffView>, &'a mut VisualTestContext) {
    init(cx);
    let (view, cx) = cx.add_window_view(|_, cx| DiffView::new(cx));
    cx.simulate_resize(size(px(1200.), px(800.)));
    let diff = file(diff);
    view.update_in(cx, |view, window, cx| {
        view.set_file(diff, cx);
        if selectable {
            view.set_line_selection(Some(mode()), cx);
        }
        window.focus(&view.focus_handle(cx), cx);
    });
    draw(cx);
    (view, cx)
}

/// Lets background work land and paints, then delivers the next frame if the paint asked
/// for one (the views do after the list's width changes) and paints again.
fn draw(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    if cx.update(gpui::Window::simulate_next_frame) > 0 {
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
    }
}

fn selected(view: &Entity<DiffView>, cx: &mut VisualTestContext) -> LineSelection {
    view.read_with(cx, |view, _| view.selection().clone())
}

#[gpui::test]
fn space_toggles_the_cursor_line(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx, SMALL, true);
    let events = record_events::<_, DiffViewEvent>(&view, cx);
    cx.simulate_keystrokes("down down space");
    assert_eq!(selected(&view, cx), selection(&[1]));
    assert_eq!(
        events.borrow().as_slice(),
        [DiffViewEvent::SelectionChanged]
    );
    cx.simulate_keystrokes("space");
    assert_eq!(selected(&view, cx), LineSelection::new());
    // Context lines have nothing to select.
    cx.simulate_keystrokes("up space");
    assert_eq!(selected(&view, cx), LineSelection::new());
}

#[gpui::test]
fn shift_arrows_extend_over_the_rows_shown(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx, SMALL, true);
    // Cursor on row 2 (line 1), then extend down to row 5 (line 4).
    cx.simulate_keystrokes("down down shift-down shift-down shift-down");
    assert_eq!(selected(&view, cx), selection(&[1, 2, 3, 4]));
    // Back up one row shrinks the range again; the context row adds nothing.
    cx.simulate_keystrokes("shift-up");
    assert_eq!(selected(&view, cx), selection(&[1, 2, 3]));
    // A plain move ends the extension; the next one starts from the new cursor and keeps
    // what was selected.
    cx.simulate_keystrokes("down down down shift-down shift-down");
    assert_eq!(selected(&view, cx), selection(&[1, 2, 3, 6]));
}

#[gpui::test]
fn split_rows_select_both_of_their_lines(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx, SMALL, true);
    view.update(cx, |view, cx| view.set_layout(DiffLayout::Split, cx));
    draw(cx);
    // Split rows: header, (0,0), (1,4), (2,5), (3,6), (7,7).
    cx.simulate_keystrokes("down down space");
    assert_eq!(selected(&view, cx), selection(&[1, 4]));
    cx.simulate_keystrokes("shift-down");
    assert_eq!(selected(&view, cx), selection(&[1, 2, 4, 5]));
}

#[gpui::test]
fn selection_includes_what_git_needs_at_a_missing_final_newline(cx: &mut TestAppContext) {
    // The file's last line gains a newline: `-last` (no newline) / `+last`.
    let diff = "diff --git a/f.txt b/f.txt\n--- a/f.txt\n+++ b/f.txt\n@@ -1,2 +1,3 @@\n one\n\
                -last\n\\ No newline at end of file\n+last\n+more\n";
    let (view, cx) = setup(cx, diff, true);
    // Rows: header, ` one`, `-last`, `+last`, `+more`. Staging `+more` alone would leave
    // `-last` as context, a line without a newline followed by another, so its removal
    // comes along and shows as selected.
    cx.simulate_keystrokes("down down down down space");
    assert_eq!(selected(&view, cx), selection(&[1, 3]));
    // Deselecting the partner alone changes nothing while `+more` needs it.
    cx.simulate_keystrokes("up up space");
    assert_eq!(selected(&view, cx), selection(&[1, 3]));
}

#[gpui::test]
fn read_only_views_do_not_select(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx, SMALL, false);
    cx.simulate_keystrokes("down down space shift-down");
    assert_eq!(selected(&view, cx), LineSelection::new());
}

#[gpui::test]
fn gutter_clicks_toggle_and_drags_select_a_range(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx, SMALL, true);
    // Rows are 20 px below the 32 px header; the gutter is the first 28 px.
    let row = |index: u16| point(px(14.), px(32. + 20. * (f32::from(index) - 1.) + 10.));
    cx.simulate_click(row(3), Modifiers::none());
    draw(cx);
    assert_eq!(selected(&view, cx), selection(&[2]));
    cx.simulate_click(row(3), Modifiers::none());
    draw(cx);
    assert_eq!(selected(&view, cx), LineSelection::new());

    cx.simulate_mouse_down(row(2), MouseButton::Left, Modifiers::none());
    draw(cx);
    cx.simulate_mouse_move(row(4), MouseButton::Left, Modifiers::none());
    draw(cx);
    cx.simulate_mouse_move(row(6), MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(row(6), MouseButton::Left, Modifiers::none());
    draw(cx);
    assert_eq!(selected(&view, cx), selection(&[1, 2, 3, 4, 5]));

    cx.simulate_click(row(7), Modifiers::shift());
    draw(cx);
    assert_eq!(selected(&view, cx), selection(&[1, 2, 3, 4, 5, 6]));
}

#[gpui::test]
fn enter_asks_for_the_hunk_action(cx: &mut TestAppContext) {
    let two_hunks = format!("{SMALL}@@ -40,2 +40,2 @@ fn next\n-old\n+new\n context\n");
    let (view, cx) = setup(cx, &two_hunks, true);
    let events = record_events::<_, DiffViewEvent>(&view, cx);
    // With no cursor, `]` goes to the first hunk.
    cx.simulate_keystrokes("] ] enter");
    assert_eq!(view.read_with(cx, |view, _| view.cursor_hunk()), Some(1));
    cx.simulate_keystrokes("[ enter shift-enter");
    assert_eq!(
        events.borrow().as_slice(),
        [
            DiffViewEvent::HunkAction(1),
            DiffViewEvent::HunkAction(0),
            DiffViewEvent::FileAction
        ]
    );
}

#[gpui::test]
fn find_moves_between_matches(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx, SMALL, false);
    let events = record_events::<_, DiffViewEvent>(&view, cx);
    view.update(cx, |view, cx| view.find("LET", cx));
    draw(cx);
    let status = |cx: &mut VisualTestContext| view.read_with(cx, |view, _| view.find_status());
    assert_eq!(status(cx), Some((1, 6)));
    assert_eq!(events.borrow().as_slice(), [DiffViewEvent::FindChanged]);
    cx.simulate_keystrokes("f3 f3");
    assert_eq!(status(cx), Some((3, 6)));
    cx.simulate_keystrokes("shift-f3 shift-f3 shift-f3");
    assert_eq!(status(cx), Some((6, 6)), "wraps around");
    view.update(cx, |view, cx| view.find("no such text", cx));
    draw(cx);
    assert_eq!(status(cx), Some((0, 0)));
    view.update(cx, |view, cx| view.find("", cx));
    draw(cx);
    assert_eq!(status(cx), None);
}

#[gpui::test]
fn find_steps_in_reading_order_in_split_layout(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx, SMALL, false);
    view.update(cx, |view, cx| {
        view.set_layout(DiffLayout::Split, cx);
        view.find("let", cx);
    });
    draw(cx);
    // Split rows pair line 1 with 4, 2 with 5 and 3 with 6; the cursor reports the new side.
    let mut lines = Vec::new();
    for _ in 0..6 {
        lines.push(view.read_with(cx, |view, _| view.cursor_line().unwrap().line));
        cx.simulate_keystrokes("f3");
    }
    assert_eq!(
        lines,
        [4, 4, 5, 5, 6, 6],
        "old side, then new side, row by row"
    );
    // Back in unified layout the order is line by line again, from the same match.
    view.update(cx, |view, cx| view.set_layout(DiffLayout::Unified, cx));
    let status = view.read_with(cx, |view, _| view.find_status());
    assert_eq!(status, Some((1, 6)));
    cx.simulate_keystrokes("f3");
    assert_eq!(
        view.read_with(cx, |view, _| view.cursor_line()),
        Some(id(2))
    );
}

#[gpui::test]
fn expand_buttons_ask_for_context_and_show_it(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx, SMALL, false);
    view.update(cx, |view, cx| {
        view.set_context_expansion(true, cx);
        view.set_new_line_count(Some(100), cx);
    });
    draw(cx);
    let events = record_events::<_, DiffViewEvent>(&view, cx);
    let rows = view.read_with(cx, |view, _| view.row_count());
    // The expand button sits at the left of the hunk header.
    cx.simulate_click(point(px(16.), px(16.)), Modifiers::none());
    draw(cx);
    let request = ContextRequest {
        gap: 0,
        new_lines: 1..10,
        old_lines: 1..10,
    };
    assert_eq!(
        events.borrow().as_slice(),
        [DiffViewEvent::ExpandContext(request)]
    );
    let lines: Vec<SharedString> = (1..10).map(|line| format!("line {line}").into()).collect();
    view.update(cx, |view, cx| view.provide_context(0, 1, lines, cx));
    draw(cx);
    assert_eq!(view.read_with(cx, |view, _| view.row_count()), rows + 9);
}

/// A new file of `lines` lines in one hunk.
fn big_diff(lines: usize) -> String {
    let mut diff = format!(
        "diff --git a/big.rs b/big.rs\nnew file mode 100644\n--- /dev/null\n+++ b/big.rs\n@@ -0,0 +1,{lines} @@\n"
    );
    for line in 0..lines {
        writeln!(
            diff,
            "+    let value_{line} = compute({line}, \"text\"); // comment"
        )
        .unwrap();
    }
    diff
}

fn scroll(cx: &mut VisualTestContext, pixels: f32) {
    cx.simulate_event(ScrollEvent {
        position: point(px(600.), px(400.)),
        delta: ScrollDelta::Pixels(point(px(0.), px(-pixels))),
        modifiers: Modifiers::none(),
        touch_phase: TouchPhase::Moved,
        source: ScrollSource::default(),
    });
    draw(cx);
}

#[gpui::test]
fn fifty_thousand_lines_draw_only_what_is_visible(cx: &mut TestAppContext) {
    let diff = file(&big_diff(50_000));
    init(cx);
    let (view, cx) = cx.add_window_view(|_, cx| DiffView::new(cx));
    cx.simulate_resize(size(px(1200.), px(800.)));

    let started = Instant::now();
    view.update(cx, |view, cx| {
        view.set_file(diff, cx);
        view.load_collapsed(cx);
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let first_paint = started.elapsed();
    println!("first paint of 50,000 lines: {first_paint:?}");
    // The 100 ms budget is for release builds; debug builds are several times slower.
    let budget = if cfg!(debug_assertions) { 1_000 } else { 100 };
    assert!(
        first_paint.as_millis() <= budget,
        "first paint took {first_paint:?}"
    );

    let rows = |cx: &mut VisualTestContext| view.read_with(cx, |view, _| view.drawn_rows());
    draw(cx);
    let at_top = rows(cx);
    // 800 px of 20 px rows, plus overdraw once scrolled.
    assert!(
        (30..=70).contains(&at_top.len()),
        "drew rows {at_top:?} at the top"
    );
    let mut previous = at_top.clone();
    for _ in 0..5 {
        scroll(cx, 5_000.);
        let drawn = rows(cx);
        // 5,000 px is 250 rows: the rows not drawn yet must count as one line tall each.
        assert!(
            drawn.start >= previous.start + 200,
            "scrolled from {previous:?} to {drawn:?}"
        );
        assert!(
            drawn.len() <= at_top.len() + 15,
            "drew rows {drawn:?} after scrolling"
        );
        previous = drawn;
    }
    view.update_in(cx, |view, window, cx| {
        window.focus(&view.focus_handle(cx), cx);
    });
    draw(cx);
    cx.simulate_keystrokes("end");
    draw(cx);
    let at_end = rows(cx);
    let total = view.read_with(cx, |view, _| view.row_count());
    assert_eq!(at_end.end, total, "the last row is drawn");
    assert!(
        at_end.len() <= at_top.len() + 15,
        "drew rows {at_end:?} at the end"
    );
}

#[gpui::test]
fn code_view_highlights_finds_and_stays_virtual(cx: &mut TestAppContext) {
    init(cx);
    let (view, cx) = cx.add_window_view(|_, cx| CodeView::new(cx));
    cx.simulate_resize(size(px(1200.), px(800.)));
    let mut source = String::new();
    for line in 0..50_000 {
        writeln!(source, "fn item_{line}() -> u32 {{ {line} }}").unwrap();
    }
    view.update(cx, |view, cx| {
        view.set_source(Path::new("big.rs"), Arc::from(source.into_bytes()), cx);
    });
    draw(cx);
    assert_eq!(view.read_with(cx, |view, _| view.line_count()), 50_000);
    let at_top = view.read_with(cx, |view, _| view.drawn_rows());
    assert!((30..=70).contains(&at_top.len()), "drew rows {at_top:?}");

    let events = record_events::<_, CodeViewEvent>(&view, cx);
    view.update(cx, |view, cx| view.find("item_4999", cx));
    draw(cx);
    // item_4999 and item_49990..=49999.
    assert_eq!(
        view.read_with(cx, |view, _| view.find_status()),
        Some((1, 11))
    );
    assert_eq!(events.borrow().as_slice(), [CodeViewEvent::FindChanged]);
    view.update_in(cx, |view, window, cx| {
        window.focus(&view.focus_handle(cx), cx);
    });
    cx.simulate_keystrokes("shift-f3");
    draw(cx);
    assert_eq!(
        view.read_with(cx, |view, _| view.find_status()),
        Some((11, 11))
    );
    let near_end = view.read_with(cx, |view, _| view.drawn_rows());
    assert!(
        near_end.contains(&49_999),
        "drew rows {near_end:?}, not the match"
    );
    assert!(
        near_end.len() <= at_top.len() + 15,
        "drew rows {near_end:?} near the end"
    );
}

#[gpui::test]
fn switching_layout_keeps_the_cursor_line(cx: &mut TestAppContext) {
    let two_hunks = format!("{SMALL}@@ -40,2 +40,2 @@ fn next\n-old\n+new\n context\n");
    let (view, cx) = setup(cx, &two_hunks, true);
    cx.simulate_keystrokes("] ] down");
    view.update(cx, |view, cx| view.set_layout(DiffLayout::Split, cx));
    draw(cx);
    assert_eq!(view.read_with(cx, |view, _| view.cursor_hunk()), Some(1));
    view.update(cx, |view, cx| view.set_layout(DiffLayout::Unified, cx));
    draw(cx);
    assert_eq!(view.read_with(cx, |view, _| view.cursor_hunk()), Some(1));
}

#[gpui::test]
fn go_to_line_moves_the_cursor_to_the_new_side_line_or_the_nearest_shown(cx: &mut TestAppContext) {
    // New side: hunk 0 shows lines 10–14, hunk 1 shows 40–41.
    let two_hunks = format!("{SMALL}@@ -40,2 +40,2 @@ fn next\n-old\n+new\n context\n");
    let (view, cx) = setup(cx, &two_hunks, false);
    let go = |line: u32, cx: &mut VisualTestContext| {
        let exact = view.update(cx, |view, cx| view.go_to_line(line, cx));
        draw(cx);
        (exact, view.read_with(cx, |view, _| view.cursor_line()))
    };

    assert_eq!(go(12, cx), (true, Some(id(5))), "line 12 is `let b = 20`");
    assert_eq!(go(10, cx), (true, Some(id(0))), "a context line counts");
    assert_eq!(
        go(30, cx),
        (false, Some(LineId { hunk: 1, line: 1 })),
        "hidden line 30 lands on 40, nearer than 14"
    );
    assert_eq!(go(27, cx), (false, Some(id(7))), "27 is nearer to 14");
    assert_eq!(
        go(999, cx),
        (false, Some(LineId { hunk: 1, line: 2 })),
        "past the end lands on the last line"
    );

    view.update(cx, |view, cx| view.set_layout(DiffLayout::Split, cx));
    draw(cx);
    assert_eq!(
        go(12, cx),
        (true, Some(id(5))),
        "split rows go by their new side"
    );
}

#[gpui::test]
fn go_to_line_scrolls_a_far_line_into_view(cx: &mut TestAppContext) {
    let diff = file(&big_diff(20_000));
    init(cx);
    let (view, cx) = cx.add_window_view(|_, cx| DiffView::new(cx));
    cx.simulate_resize(size(px(1200.), px(800.)));
    view.update(cx, |view, cx| {
        view.set_file(diff, cx);
        view.load_collapsed(cx);
    });
    draw(cx);
    assert!(view.update(cx, |view, cx| view.go_to_line(15_000, cx)));
    draw(cx);
    let drawn = view.read_with(cx, |view, _| view.drawn_rows());
    // Row 0 is the hunk header, so line 15,000 is row 15,000.
    assert!(drawn.contains(&15_000), "drew rows {drawn:?}");
}

/// Where text point (`row`, `offset`) is drawn on `side`, one pixel into its cell (so the
/// press lands on the boundary before the character).
fn text_at(
    view: &Entity<DiffView>,
    row: usize,
    offset: usize,
    side: TextSide,
    cx: &mut VisualTestContext,
) -> gpui::Point<gpui::Pixels> {
    let position = view
        .read_with(cx, |view, _| {
            view.text_position(TextPoint { row, offset }, side)
        })
        .expect("the row is laid out");
    point(position.x + px(1.), position.y)
}

/// Presses at `from`, drags to `to` and releases there.
fn drag(
    cx: &mut VisualTestContext,
    from: gpui::Point<gpui::Pixels>,
    to: gpui::Point<gpui::Pixels>,
) {
    cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
    draw(cx);
    cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::none());
    draw(cx);
    cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
    draw(cx);
}

fn selected_text(view: &Entity<DiffView>, cx: &mut VisualTestContext) -> Option<String> {
    view.read_with(cx, |view, _| view.selected_text())
}

/// The line `big_diff` writes at 0-based `line`, without the `+` marker.
fn big_line(line: usize) -> String {
    format!("    let value_{line} = compute({line}, \"text\"); // comment")
}

#[gpui::test]
fn dragging_across_a_long_diff_selects_characters_and_ctrl_c_copies_only_code(
    cx: &mut TestAppContext,
) {
    let (view, cx) = setup(cx, &big_diff(3_000), false);
    view.update(cx, DiffView::load_collapsed);
    draw(cx);
    // Row 0 is the hunk header; row `n` shows line `n - 1`.
    let from = text_at(&view, 2, 4, TextSide::Unified, cx);
    let to = text_at(&view, 30, 9, TextSide::Unified, cx);
    drag(cx, from, to);

    let mut expected = vec![big_line(1)[4..].to_owned()];
    expected.extend((2..29).map(big_line));
    expected.push(big_line(29)[..9].to_owned());
    let expected = expected.join("\n");
    assert_eq!(selected_text(&view, cx).as_deref(), Some(expected.as_str()));
    cx.simulate_keystrokes("ctrl-c");
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some(expected.clone()),
        "no line numbers, markers or hunk header"
    );

    // Far away the selected rows are no longer drawn; the selection and copy stay.
    scroll(cx, 20_000.);
    assert_eq!(selected_text(&view, cx), Some(expected));

    // Back at the top, a press that does not drag clears it.
    scroll(cx, -20_000.);
    let row = text_at(&view, 5, 0, TextSide::Unified, cx);
    cx.simulate_click(row, Modifiers::none());
    draw(cx);
    assert_eq!(selected_text(&view, cx), None);
}

#[gpui::test]
fn shift_click_extends_and_a_double_click_selects_a_word(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx, SMALL, false);
    // Row 2 is `    let a = 1;`, row 3 `    let b = 2;`.
    let let_a = text_at(&view, 2, 5, TextSide::Unified, cx);
    for click_count in [1, 2] {
        cx.simulate_event(gpui::MouseDownEvent {
            button: MouseButton::Left,
            position: let_a,
            modifiers: Modifiers::none(),
            click_count,
            first_mouse: false,
        });
        cx.simulate_event(gpui::MouseUpEvent {
            button: MouseButton::Left,
            position: let_a,
            modifiers: Modifiers::none(),
            click_count,
        });
    }
    draw(cx);
    assert_eq!(selected_text(&view, cx).as_deref(), Some("let"));

    // After a double-click, Shift extends by whole words: the `b` under the pointer.
    let b = text_at(&view, 3, 8, TextSide::Unified, cx);
    cx.simulate_click(b, Modifiers::shift());
    draw(cx);
    assert_eq!(
        selected_text(&view, cx).as_deref(),
        Some("let a = 1;\n    let b"),
        "Shift extends from where the selection started"
    );
}

#[gpui::test]
fn a_split_selection_stays_on_its_side(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx, SMALL, false);
    view.update(cx, |view, cx| view.set_layout(DiffLayout::Split, cx));
    draw(cx);
    // Split rows 2..=4 pair `let a = 1;` with `let a = 10;` and so on.
    let from = text_at(&view, 2, 4, TextSide::Old, cx);
    // Dragged over the new side of row 4: the head stays on the old side's line.
    let to = text_at(&view, 4, 8, TextSide::New, cx);
    drag(cx, from, to);
    assert_eq!(
        view.read_with(cx, |view, _| view.text_selection().map(TextSelection::side)),
        Some(TextSide::Old)
    );
    assert_eq!(
        selected_text(&view, cx).as_deref(),
        Some("let a = 1;\n    let b = 2;\n    let c = 3;"),
        "only the old side's lines, the last one to the pointer's column"
    );

    let from = text_at(&view, 3, 8, TextSide::New, cx);
    let to = text_at(&view, 4, 14, TextSide::New, cx);
    drag(cx, from, to);
    assert_eq!(
        selected_text(&view, cx).as_deref(),
        Some("b = 20;\n    let c = 30")
    );
}

#[gpui::test]
fn text_selection_leaves_the_staging_gutter_alone(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx, SMALL, true);
    let from = text_at(&view, 2, 4, TextSide::Unified, cx);
    let to = text_at(&view, 5, 7, TextSide::Unified, cx);
    drag(cx, from, to);
    assert_eq!(
        selected(&view, cx),
        LineSelection::new(),
        "dragging over code selects text, not lines"
    );
    assert!(selected_text(&view, cx).is_some());

    // The gutter's checkbox toggles its line and keeps the text selected.
    cx.simulate_click(point(px(14.), from.y), Modifiers::none());
    draw(cx);
    assert_eq!(selected(&view, cx), selection(&[1]));
    assert_eq!(
        selected_text(&view, cx).as_deref(),
        Some("let a = 1;\n    let b = 2;\n    let c = 3;\n    let")
    );
}

#[gpui::test]
fn code_view_selects_and_copies_lines_without_numbers(cx: &mut TestAppContext) {
    init(cx);
    let (view, cx) = cx.add_window_view(|_, cx| CodeView::new(cx));
    cx.simulate_resize(size(px(1200.), px(800.)));
    let source = "fn main() {\n\tprintln!(\"hi\");\n}\n";
    view.update(cx, |view, cx| {
        view.set_source(Path::new("main.rs"), Arc::from(source.as_bytes()), cx);
    });
    draw(cx);
    let at = |row: usize, offset: usize, cx: &mut VisualTestContext| {
        let position = view
            .read_with(cx, |view, _| view.text_position(TextPoint { row, offset }))
            .expect("the row is laid out");
        point(position.x + px(1.), position.y)
    };
    // From `main` to after the tab-indented `println`.
    let (from, to) = (at(0, 3, cx), at(1, 8, cx));
    drag(cx, from, to);
    assert_eq!(
        view.read_with(cx, |view, _| view.selected_text())
            .as_deref(),
        Some("main() {\n\tprintln")
    );
    view.update_in(cx, |view, window, cx| {
        window.focus(&view.focus_handle(cx), cx);
    });
    cx.simulate_keystrokes("ctrl-c");
    assert_eq!(
        cx.read_from_clipboard()
            .and_then(|item| item.text())
            .as_deref(),
        Some("main() {\n\tprintln")
    );
}

fn right_click(cx: &mut VisualTestContext, at: gpui::Point<gpui::Pixels>) {
    cx.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(at, MouseButton::Right, Modifiers::none());
    draw(cx);
}

/// A right click asks for the context menu of the row under the pointer: the line (the side
/// under the pointer in a split diff) or the hunk of a header. The cursor moves there, so
/// "at this line" commands act on the line clicked, and selected text stays to be copied.
#[gpui::test]
fn a_right_click_asks_for_the_menu_of_the_row_under_the_pointer(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx, SMALL, false);
    let events = record_events::<_, DiffViewEvent>(&view, cx);
    let from = text_at(&view, 2, 4, TextSide::Unified, cx);
    let to = text_at(&view, 2, 7, TextSide::Unified, cx);
    drag(cx, from, to);
    assert_eq!(selected_text(&view, cx).as_deref(), Some("let"));

    let added = text_at(&view, 5, 6, TextSide::Unified, cx);
    right_click(cx, added);
    assert_eq!(
        events.borrow().last(),
        Some(&DiffViewEvent::ContextMenu {
            line: Some(id(4)),
            hunk: Some(0)
        })
    );
    view.read_with(cx, |view, _| {
        assert_eq!(view.cursor_line(), Some(id(4)));
        assert_eq!(view.context_position(), Some(added));
        assert_eq!(view.context_line_text().as_deref(), Some("    let a = 10;"));
        assert_eq!(
            view.selected_text().as_deref(),
            Some("let"),
            "the text stays"
        );
    });

    // The header is 32 px high, at the top: its hunk, with the cursor on the first line.
    right_click(cx, point(px(300.), px(16.)));
    assert_eq!(
        events.borrow().last(),
        Some(&DiffViewEvent::ContextMenu {
            line: None,
            hunk: Some(0)
        })
    );
    view.read_with(cx, |view, _| {
        assert_eq!(view.cursor_line(), Some(id(0)));
        assert_eq!(view.context_line_text(), None);
    });

    // Split: row 2 pairs `let a = 1;` with `let a = 10;`, and each side answers for itself.
    view.update(cx, |view, cx| view.set_layout(DiffLayout::Split, cx));
    draw(cx);
    for (side, line, text) in [
        (TextSide::Old, 1, "    let a = 1;"),
        (TextSide::New, 4, "    let a = 10;"),
    ] {
        let at = text_at(&view, 2, 6, side, cx);
        right_click(cx, at);
        assert_eq!(
            events.borrow().last(),
            Some(&DiffViewEvent::ContextMenu {
                line: Some(id(line)),
                hunk: Some(0)
            })
        );
        assert_eq!(
            view.read_with(cx, |view, _| view.context_line_text())
                .as_deref(),
            Some(text)
        );
    }
    let asked = events
        .borrow()
        .iter()
        .filter(|event| matches!(event, DiffViewEvent::ContextMenu { .. }))
        .count();
    assert_eq!(asked, 4, "one request per right click");
}

/// `hunks` one-line hunks: a context line and an added line each, ten lines apart, so a
/// third of the rows are hunk headers (taller than a line).
fn dense_diff(hunks: usize) -> String {
    let mut diff =
        String::from("diff --git a/dense.rs b/dense.rs\n--- a/dense.rs\n+++ b/dense.rs\n");
    for hunk in 0..hunks {
        let start = hunk * 10 + 1;
        writeln!(
            diff,
            "@@ -{start},1 +{start},2 @@\n same_{hunk}();\n+added_{hunk}();"
        )
        .unwrap();
    }
    diff
}

/// A far line of a diff dense with hunk headers comes wholly into view: the reveal counts
/// unmeasured headers at a line's height and used to stop a row or two short, leaving the
/// cursor's line below the view.
#[gpui::test]
fn a_far_line_among_many_hunk_headers_is_revealed_whole(cx: &mut TestAppContext) {
    let diff = file(&dense_diff(400));
    init(cx);
    let (view, cx) = cx.add_window_view(|_, cx| DiffView::new(cx));
    cx.simulate_resize(size(px(1200.), px(800.)));
    view.update(cx, |view, cx| view.set_file(diff, cx));
    draw(cx);
    // Hunk 390's added line: new line 3902, row 390 × 3 + 2.
    assert!(view.update(cx, |view, cx| view.go_to_line(3_902, cx)));
    draw(cx);
    let row = 390 * 3 + 2;
    // `text_position` is the middle of the row's line, which is 20 px tall.
    let middle = view
        .read_with(cx, |view, _| {
            view.text_position(TextPoint { row, offset: 0 }, TextSide::Unified)
        })
        .unwrap_or_else(|| panic!("row {row} is drawn"));
    assert!(
        middle.y - px(10.) >= px(0.) && middle.y + px(10.) <= px(800.),
        "the cursor's line is inside the 800 px view: its middle at {:?}",
        middle.y
    );
}
