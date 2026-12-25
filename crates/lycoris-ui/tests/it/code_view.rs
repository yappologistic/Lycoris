//! The code view's line cursor and its gutter slot (blame's column).
//!
//! The speed guard: a gutter over a 50,000-line file builds cells for the rows drawn and no
//! others, in every frame and wherever the view is scrolled.

use std::{cell::Cell, fmt::Write as _, path::Path, rc::Rc, sync::Arc};

use gpui::{
    Entity, Focusable as _, IntoElement as _, ParentElement as _, TestAppContext,
    VisualTestContext, div, px, size,
};
use lycoris_ui::{CodeGutter, CodeView, CodeViewEvent};

use crate::support::{init, record_events};

/// Lets background work land and paints (twice when the paint asked for another frame).
fn draw(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    if cx.update(gpui::Window::simulate_next_frame) > 0 {
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
    }
}

/// A focused code view over a file of `lines` numbered lines.
fn view_of(lines: usize, cx: &mut TestAppContext) -> (Entity<CodeView>, &mut VisualTestContext) {
    init(cx);
    let (view, cx) = cx.add_window_view(|_, cx| CodeView::new(cx));
    cx.simulate_resize(size(px(1200.), px(800.)));
    let mut source = String::new();
    for line in 0..lines {
        writeln!(source, "line {line}").unwrap();
    }
    view.update(cx, |view, cx| {
        view.set_source(Path::new("notes.txt"), Arc::from(source.into_bytes()), cx);
    });
    view.update_in(cx, |view, window, cx| {
        window.focus(&view.focus_handle(cx), cx);
    });
    draw(cx);
    (view, cx)
}

fn cursor(view: &Entity<CodeView>, cx: &mut VisualTestContext) -> Option<usize> {
    view.read_with(cx, |view, _| view.cursor_line())
}

/// A new version of the file leaves the reader where they are, also with a find under way: the
/// matches are counted again, but only a search the reader asks for moves the view.
#[gpui::test]
fn a_new_version_found_in_again_does_not_move_the_view(cx: &mut TestAppContext) {
    let (view, cx) = view_of(500, cx);
    view.update(cx, |view, cx| view.find("line 400", cx));
    draw(cx);
    view.update(cx, |view, cx| view.go_to_line(100, cx));
    draw(cx);
    let before = view.read_with(cx, |view, _| view.drawn_rows());
    assert!(!before.contains(&400));
    let mut source = String::new();
    for line in 0..500 {
        writeln!(source, "line {line}").unwrap();
    }
    source.push_str("line 400 again\n");
    view.update(cx, |view, cx| {
        view.update_source(Path::new("notes.txt"), Arc::from(source.into_bytes()), cx);
    });
    draw(cx);
    view.read_with(cx, |view, _| {
        assert_eq!(view.find_status(), Some((1, 2)));
        assert_eq!(view.drawn_rows(), before);
    });
}

#[gpui::test]
fn the_cursor_moves_with_the_keys_and_reports_each_move(cx: &mut TestAppContext) {
    let (view, cx) = view_of(500, cx);
    assert_eq!(cursor(&view, cx), None, "no cursor until someone places it");
    assert_eq!(view.read_with(cx, |view, _| view.selected_lines()), None);
    let events = record_events::<_, CodeViewEvent>(&view, cx);

    cx.simulate_keystrokes("down");
    assert_eq!(
        cursor(&view, cx),
        Some(0),
        "the first key puts the cursor on the top row"
    );
    cx.simulate_keystrokes("down down up");
    assert_eq!(cursor(&view, cx), Some(1));
    assert_eq!(
        view.read_with(cx, |view, _| view.selected_lines()),
        Some(1..=1)
    );
    assert_eq!(events.borrow().len(), 4, "one event per move");

    cx.simulate_keystrokes("end");
    draw(cx);
    assert_eq!(cursor(&view, cx), Some(499));
    assert!(
        view.read_with(cx, |view, _| view.drawn_rows())
            .contains(&499),
        "the cursor's line scrolled into view"
    );
    cx.simulate_keystrokes("down");
    assert_eq!(cursor(&view, cx), Some(499), "the file ends");
    cx.simulate_keystrokes("home");
    draw(cx);
    assert_eq!(cursor(&view, cx), Some(0));
    cx.simulate_keystrokes("up");
    assert_eq!(cursor(&view, cx), Some(0));

    cx.simulate_keystrokes("pagedown");
    draw(cx);
    let paged = cursor(&view, cx).unwrap();
    assert!((10..200).contains(&paged), "a page is a viewport: {paged}");
    cx.simulate_keystrokes("pageup");
    assert_eq!(cursor(&view, cx), Some(0));
}

#[gpui::test]
fn shift_stretches_a_range_and_a_plain_move_lets_it_go(cx: &mut TestAppContext) {
    let (view, cx) = view_of(50, cx);
    view.update(cx, |view, cx| view.set_cursor(10, cx));
    cx.simulate_keystrokes("shift-down shift-down");
    assert_eq!(cursor(&view, cx), Some(12));
    assert_eq!(
        view.read_with(cx, |view, _| view.selected_lines()),
        Some(10..=12)
    );
    cx.simulate_keystrokes("shift-up shift-up shift-up");
    assert_eq!(
        view.read_with(cx, |view, _| view.selected_lines()),
        Some(9..=10),
        "the range keeps its first end and turns around it"
    );
    cx.simulate_keystrokes("down");
    assert_eq!(
        view.read_with(cx, |view, _| view.selected_lines()),
        Some(10..=10)
    );
}

#[gpui::test]
fn go_to_line_and_set_cursor_place_the_cursor_inside_the_file(cx: &mut TestAppContext) {
    let (view, cx) = view_of(300, cx);
    view.update(cx, |view, cx| view.go_to_line(250, cx));
    draw(cx);
    assert_eq!(
        cursor(&view, cx),
        Some(249),
        "lines count from 1, the cursor from 0"
    );
    assert!(
        view.read_with(cx, |view, _| view.drawn_rows())
            .contains(&249)
    );

    view.update(cx, |view, cx| view.go_to_line(301, cx));
    assert_eq!(
        cursor(&view, cx),
        Some(249),
        "a line past the end moves nothing"
    );
    view.update(cx, |view, cx| view.go_to_line(0, cx));
    assert_eq!(cursor(&view, cx), Some(249));
    view.update(cx, |view, cx| view.set_cursor(10_000, cx));
    assert_eq!(cursor(&view, cx), Some(299), "the cursor stays in the file");
}

#[gpui::test]
fn a_gutter_builds_cells_only_for_the_rows_drawn(cx: &mut TestAppContext) {
    let (view, cx) = view_of(50_000, cx);
    let built = Rc::new(Cell::new(0_usize));
    let highest = Rc::new(Cell::new(0_usize));
    let (count, top) = (Rc::clone(&built), Rc::clone(&highest));
    view.update(cx, |view, cx| {
        view.set_gutter(
            Some(CodeGutter::new(px(120.), move |row, _, _| {
                count.set(count.get() + 1);
                top.set(top.get().max(row));
                div().child(format!("cell {row}")).into_any_element()
            })),
            cx,
        );
    });

    let frame = |view: &Entity<CodeView>, cx: &mut VisualTestContext| {
        cx.run_until_parked();
        // Exactly one frame is counted: the one drawn here.
        built.set(0);
        highest.set(0);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        (
            built.get(),
            highest.get(),
            view.read_with(cx, |view, _| view.drawn_rows()),
        )
    };
    let (cells, last, drawn) = frame(&view, cx);
    assert!((30..=70).contains(&drawn.len()), "drew rows {drawn:?}");
    assert_eq!(cells, drawn.len(), "one cell per drawn row, built once");
    assert_eq!(last + 1, drawn.end);

    // The same holds far down the file.
    view.update(cx, |view, cx| view.set_cursor(40_000, cx));
    draw(cx);
    let (cells, last, drawn) = frame(&view, cx);
    assert!(drawn.contains(&40_000), "drew rows {drawn:?}");
    assert!(drawn.len() <= 80, "drew rows {drawn:?}");
    assert_eq!(cells, drawn.len());
    assert_eq!(last + 1, drawn.end);

    // Without a gutter nothing asks for cells.
    view.update(cx, |view, cx| view.set_gutter(None, cx));
    let (cells, _, _) = frame(&view, cx);
    assert_eq!(cells, 0);
}
