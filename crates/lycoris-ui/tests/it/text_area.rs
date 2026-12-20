//! `TextArea` behaviour: line breaks, vertical movement by visual row, wrapping, scrolling
//! and the submit key reaching the surrounding form.

use gpui::{
    AppContext as _, Bounds, Context, Entity, EntityInputHandler as _, Focusable as _, IntoElement,
    KeyBinding, Modifiers, ParentElement as _, Render, Styled as _, TestAppContext,
    VisualTestContext, Window, actions, div, point, prelude::*, px, size,
};
use lycoris_ui::{TextArea, TextAreaEvent};

use crate::support::{init, record_events};

actions!(area_harness, [HarnessSubmit, HarnessEnter]);

/// The type scale's `md` line height, the height of one row of text.
const LINE: f32 = 18.;

/// Hosts an area 16 px from the top-left inside a form context that binds both Enter and
/// Ctrl+Enter, like a dialog does.
struct Harness {
    area: Entity<TextArea>,
    width: f32,
    submitted: usize,
    entered: usize,
}

impl Render for Harness {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        div()
            .key_context("Form")
            .on_action(cx.listener(|this, _: &HarnessSubmit, _, _| this.submitted += 1))
            .on_action(cx.listener(|this, _: &HarnessEnter, _, _| this.entered += 1))
            .size_full()
            .p(px(16.))
            .child(div().w(px(self.width)).child(self.area.clone()))
    }
}

/// The window position `x` pixels into row `row` of the text (border 1 + padding 8 across,
/// border 1 + padding 6 down, after the 16 px inset).
fn text_point(x: f32, row: f32) -> gpui::Point<gpui::Pixels> {
    point(
        px(16. + 1. + 8. + x),
        px(16. + 1. + 6. + LINE * row + LINE / 2.),
    )
}

fn setup(
    cx: &mut TestAppContext,
    width: f32,
    build: impl FnOnce(TextArea) -> TextArea + 'static,
) -> (Entity<Harness>, Entity<TextArea>, &mut VisualTestContext) {
    init(cx);
    cx.update(|cx| {
        cx.bind_keys([
            KeyBinding::new("ctrl-enter", HarnessSubmit, Some("Form")),
            KeyBinding::new("enter", HarnessEnter, Some("Form")),
        ]);
    });
    let (harness, cx) = cx.add_window_view(move |_, cx| Harness {
        area: cx.new(|cx| build(TextArea::new(cx))),
        width,
        submitted: 0,
        entered: 0,
    });
    let area = harness.read_with(cx, |harness, _| harness.area.clone());
    cx.update(|window, cx| window.focus(&area.focus_handle(cx), cx));
    cx.run_until_parked();
    (harness, area, cx)
}

fn text(area: &Entity<TextArea>, cx: &mut VisualTestContext) -> String {
    area.read_with(cx, |area, _| area.text().to_owned())
}

fn cursor(area: &Entity<TextArea>, cx: &mut VisualTestContext) -> usize {
    area.read_with(cx, |area, _| area.selection().end)
}

/// Paints, so the next vertical move or hit test sees the current layout.
fn draw(cx: &mut VisualTestContext) {
    cx.update(|window, cx| window.draw(cx).clear(cx));
}

#[gpui::test]
fn enter_breaks_the_line_and_ctrl_enter_submits_the_form(cx: &mut TestAppContext) {
    let (harness, area, cx) = setup(cx, 300., |area| area);
    let events = record_events::<_, TextAreaEvent>(&area, cx);
    cx.simulate_input("Subject");
    cx.simulate_keystrokes("enter enter");
    cx.simulate_input("Body");
    assert_eq!(text(&area, cx), "Subject\n\nBody");
    harness.read_with(cx, |harness, _| assert_eq!(harness.entered, 0));

    cx.simulate_keystrokes("ctrl-enter");
    harness.read_with(cx, |harness, _| assert_eq!(harness.submitted, 1));
    assert_eq!(events.borrow().last(), Some(&TextAreaEvent::Confirmed));
    assert!(events.borrow().contains(&TextAreaEvent::Changed));
}

#[gpui::test]
fn up_and_down_keep_the_column_across_a_short_line(cx: &mut TestAppContext) {
    let (_, area, cx) = setup(cx, 300., |area| area.with_text("abcdef\nab\nabcdef"));
    draw(cx);
    assert_eq!(cursor(&area, cx), 16);

    cx.simulate_keystrokes("up");
    assert_eq!(cursor(&area, cx), 9, "clamped to the end of the short line");
    draw(cx);
    cx.simulate_keystrokes("up");
    assert_eq!(
        cursor(&area, cx),
        6,
        "back to the column the moves started from"
    );
    draw(cx);
    cx.simulate_keystrokes("up");
    assert_eq!(cursor(&area, cx), 0, "past the first row goes to the start");
    draw(cx);
    cx.simulate_keystrokes("down down down");
    assert_eq!(cursor(&area, cx), 16, "past the last row goes to the end");

    cx.simulate_keystrokes("shift-up");
    assert_eq!(area.read_with(cx, |area, _| area.selection()), 9..16);
}

#[gpui::test]
fn home_and_end_stay_on_the_current_line(cx: &mut TestAppContext) {
    let (_, area, cx) = setup(cx, 300., |area| area.with_text("one\ntwo\nthree"));
    cx.simulate_keystrokes("up");
    cx.simulate_keystrokes("home");
    assert_eq!(cursor(&area, cx), 4);
    cx.simulate_keystrokes("shift-end");
    assert_eq!(area.read_with(cx, |area, _| area.selection()), 4..7);
    cx.simulate_keystrokes("ctrl-home");
    assert_eq!(cursor(&area, cx), 0);
}

#[gpui::test]
fn a_long_line_wraps_and_down_moves_one_visual_row(cx: &mut TestAppContext) {
    let long = "wrap ".repeat(40);
    let (_, area, cx) = setup(cx, 160., move |area| area.with_text(long.trim_end()));
    draw(cx);
    cx.simulate_keystrokes("ctrl-home");
    draw(cx);
    cx.simulate_keystrokes("down");
    let after_down = cursor(&area, cx);
    let length = text(&area, cx).len();
    assert!(
        after_down > 0 && after_down < length,
        "one row down inside the same logical line, got {after_down} of {length}"
    );
}

#[gpui::test]
fn clicking_a_row_puts_the_caret_on_it(cx: &mut TestAppContext) {
    let (_, area, cx) = setup(cx, 300., |area| area.with_text("first\nsecond\nthird"));
    draw(cx);
    cx.simulate_click(text_point(0., 1.), Modifiers::none());
    assert_eq!(cursor(&area, cx), 6);
    cx.simulate_click(text_point(250., 2.), Modifiers::none());
    assert_eq!(
        cursor(&area, cx),
        18,
        "right of the text goes to the line's end"
    );
}

#[gpui::test]
fn the_caret_stays_visible_past_the_maximum_height(cx: &mut TestAppContext) {
    let (_, area, cx) = setup(cx, 300., |area| area.rows(2, 4));
    for line in 0..12 {
        cx.simulate_input(&format!("line {line}"));
        cx.simulate_keystrokes("enter");
    }
    draw(cx);
    let window_bounds = Bounds::new(point(px(0.), px(0.)), size(px(1000.), px(1000.)));
    let (caret, first) = cx.update(|window, cx| {
        area.update(cx, |area, cx| {
            let end = area.text().encode_utf16().count();
            (
                area.bounds_for_range(end..end, window_bounds, window, cx),
                area.bounds_for_range(0..0, window_bounds, window, cx),
            )
        })
    });
    let (Some(caret), Some(first)) = (caret, first) else {
        panic!("the area has been laid out");
    };
    let top = px(16. + 1. + 6.);
    let bottom = top + px(LINE * 4.);
    assert!(
        caret.top() >= top && caret.bottom() <= bottom,
        "caret {caret:?} is visible"
    );
    assert!(first.top() < top, "the first line scrolled out of view");
}

#[gpui::test]
fn a_disabled_area_ignores_typing(cx: &mut TestAppContext) {
    let (_, area, cx) = setup(cx, 300., |area| area.with_text("keep"));
    cx.update(|window, cx| area.update(cx, |area, cx| area.set_disabled(true, window, cx)));
    cx.simulate_input("x");
    cx.simulate_keystrokes("backspace enter");
    assert_eq!(text(&area, cx), "keep");
}
