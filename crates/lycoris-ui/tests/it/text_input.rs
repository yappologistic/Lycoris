//! `TextInput` behaviour through real keystrokes, mouse events and the input-method handler.

use gpui::{
    AppContext as _, ClipboardItem, Context, Entity, EntityInputHandler as _, Focusable as _,
    IntoElement, KeyBinding, Modifiers, MouseButton, ParentElement as _, Render, Styled as _,
    TestAppContext, VisualTestContext, Window, actions, div, point, prelude::*, px,
};
use lycoris_ui::{TextInput, TextInputEvent};

use crate::support::{init, record_events};

actions!(harness, [HarnessConfirm, HarnessCancel]);

/// Hosts a field at a known position (16 px from the top-left, 300 px wide) inside a
/// `Harness` key context that also binds Enter and Esc, like a palette or dialog would.
struct Harness {
    input: Entity<TextInput>,
    confirmed: usize,
    cancelled: usize,
}

impl Render for Harness {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        div()
            .key_context("Harness")
            .on_action(cx.listener(|this, _: &HarnessConfirm, _, _| this.confirmed += 1))
            .on_action(cx.listener(|this, _: &HarnessCancel, _, _| this.cancelled += 1))
            .size_full()
            .p(px(16.))
            .child(div().w(px(300.)).child(self.input.clone()))
    }
}

/// The window position of a point inside the field's text, `x` pixels from its left edge
/// (border 1 + padding 8 after the 16 px harness inset).
fn text_point(x: f32) -> gpui::Point<gpui::Pixels> {
    point(px(16. + 1. + 8. + x), px(16. + 14.))
}

fn setup(
    cx: &mut TestAppContext,
    build: impl FnOnce(TextInput) -> TextInput + 'static,
) -> (Entity<Harness>, Entity<TextInput>, &mut VisualTestContext) {
    init(cx);
    cx.update(|cx| {
        cx.bind_keys([
            KeyBinding::new("enter", HarnessConfirm, Some("Harness")),
            KeyBinding::new("escape", HarnessCancel, Some("Harness")),
        ]);
    });
    let (harness, cx) = cx.add_window_view(|window, cx| {
        let input = cx.new(|cx| build(TextInput::new(window, cx)));
        Harness {
            input,
            confirmed: 0,
            cancelled: 0,
        }
    });
    let input = harness.read_with(cx, |harness, _| harness.input.clone());
    cx.update(|window, cx| window.focus(&input.focus_handle(cx), cx));
    cx.run_until_parked();
    (harness, input, cx)
}

fn text(input: &Entity<TextInput>, cx: &mut VisualTestContext) -> String {
    input.read_with(cx, |input, _| input.text().to_owned())
}

fn selection(input: &Entity<TextInput>, cx: &mut VisualTestContext) -> std::ops::Range<usize> {
    input.read_with(cx, |input, _| input.selection())
}

#[gpui::test]
fn typing_and_deleting(cx: &mut TestAppContext) {
    let (_, input, cx) = setup(cx, |input| input);
    cx.simulate_input("fix the bug");
    assert_eq!(text(&input, cx), "fix the bug");
    cx.simulate_keystrokes("backspace backspace");
    assert_eq!(text(&input, cx), "fix the b");
    cx.simulate_keystrokes("home delete");
    assert_eq!(text(&input, cx), "ix the b");
    cx.simulate_keystrokes("end ctrl-backspace");
    assert_eq!(text(&input, cx), "ix the ");
    cx.simulate_keystrokes("home ctrl-delete");
    assert_eq!(text(&input, cx), " the ");
}

#[gpui::test]
fn shift_arrows_word_jumps_home_and_end_select(cx: &mut TestAppContext) {
    let (_, input, cx) = setup(cx, |input| input.with_text("push origin main"));
    cx.simulate_keystrokes("shift-left shift-left");
    assert_eq!(selection(&input, cx), 14..16);
    cx.simulate_keystrokes("ctrl-shift-left");
    assert_eq!(selection(&input, cx), 12..16);
    cx.simulate_keystrokes("left");
    assert_eq!(selection(&input, cx), 12..12, "left collapses to the start");
    cx.simulate_keystrokes("ctrl-left ctrl-left");
    assert_eq!(selection(&input, cx), 0..0);
    cx.simulate_keystrokes("ctrl-right");
    assert_eq!(selection(&input, cx), 4..4);
    cx.simulate_keystrokes("shift-end");
    assert_eq!(selection(&input, cx), 4..16);
    cx.simulate_keystrokes("shift-home");
    assert_eq!(
        selection(&input, cx),
        0..4,
        "the selection flips across its anchor"
    );
    cx.simulate_keystrokes("ctrl-a");
    assert_eq!(selection(&input, cx), 0..16);
    cx.simulate_input("x");
    assert_eq!(text(&input, cx), "x", "typing replaces the selection");
}

#[gpui::test]
fn copy_cut_and_paste_use_the_clipboard(cx: &mut TestAppContext) {
    let (_, input, cx) = setup(cx, |input| input.with_text("one two"));
    cx.simulate_keystrokes("ctrl-shift-left ctrl-c");
    assert_eq!(
        cx.read_from_clipboard()
            .and_then(|item| item.text())
            .as_deref(),
        Some("two")
    );
    cx.simulate_keystrokes("ctrl-x");
    assert_eq!(text(&input, cx), "one ");
    cx.simulate_keystrokes("home ctrl-v");
    assert_eq!(text(&input, cx), "twoone ");

    // Pasted line breaks become spaces in a single-line field.
    cx.write_to_clipboard(ClipboardItem::new_string("a\nb".to_owned()));
    cx.simulate_keystrokes("ctrl-v");
    assert_eq!(text(&input, cx), "twoa bone ");
}

#[gpui::test]
fn undo_and_redo_within_the_field(cx: &mut TestAppContext) {
    let (_, input, cx) = setup(cx, |input| input);
    cx.simulate_input("fix the bug");
    cx.simulate_keystrokes("ctrl-z");
    assert_eq!(text(&input, cx), "fix the ");
    cx.simulate_keystrokes("ctrl-z ctrl-z");
    assert_eq!(text(&input, cx), "");
    cx.simulate_keystrokes("ctrl-shift-z");
    assert_eq!(text(&input, cx), "fix ");
    cx.simulate_keystrokes("ctrl-y ctrl-y");
    assert_eq!(text(&input, cx), "fix the bug");
}

#[gpui::test]
fn input_method_composition_marks_then_commits(cx: &mut TestAppContext) {
    let (_, input, cx) = setup(cx, |input| input.with_text("A"));
    let events = record_events::<_, TextInputEvent>(&input, cx);
    input.update_in(cx, |input, window, cx| {
        input.replace_and_mark_text_in_range(None, "n", None, window, cx);
        input.replace_and_mark_text_in_range(None, "ni", Some(2..2), window, cx);
        assert_eq!(input.text(), "Ani");
        assert_eq!(input.marked_text_range(window, cx), Some(1..3));
        input.replace_text_in_range(None, "你", window, cx);
        assert_eq!(input.text(), "A你");
        assert_eq!(input.marked_text_range(window, cx), None);
        // UTF-16 offsets: "你" is one unit, the caret is after it.
        let selected = input
            .selected_text_range(false, window, cx)
            .map(|s| s.range);
        assert_eq!(selected, Some(2..2));
    });
    assert!(
        events
            .borrow()
            .iter()
            .all(|event| *event == TextInputEvent::Changed)
    );
    assert_eq!(events.borrow().len(), 3);
    cx.simulate_keystrokes("ctrl-z");
    assert_eq!(
        text(&input, cx),
        "A",
        "the whole composition is one undo step"
    );
}

#[gpui::test]
fn the_length_limit_cuts_typing_and_pasting(cx: &mut TestAppContext) {
    let (_, input, cx) = setup(cx, |input| input.max_chars(5));
    cx.simulate_input("abcdefg");
    assert_eq!(text(&input, cx), "abcde");
    cx.write_to_clipboard(ClipboardItem::new_string("xyz".to_owned()));
    cx.simulate_keystrokes("shift-left shift-left ctrl-v");
    assert_eq!(text(&input, cx), "abcxy");
}

#[gpui::test]
fn enter_and_escape_emit_events_and_reach_the_surrounding_context(cx: &mut TestAppContext) {
    let (harness, input, cx) = setup(cx, |input| input);
    let events = record_events::<_, TextInputEvent>(&input, cx);
    cx.simulate_keystrokes("enter escape");
    assert_eq!(
        *events.borrow(),
        [TextInputEvent::Confirmed, TextInputEvent::Cancelled]
    );
    let (confirmed, cancelled) = harness.read_with(cx, |h, _| (h.confirmed, h.cancelled));
    assert_eq!((confirmed, cancelled), (1, 1));
}

#[gpui::test]
fn programmatic_text_changes_are_silent_and_not_undoable(cx: &mut TestAppContext) {
    let (_, input, cx) = setup(cx, |input| input);
    let events = record_events::<_, TextInputEvent>(&input, cx);
    cx.simulate_input("draft");
    input.update(cx, |input, cx| input.set_text("reset", cx));
    assert_eq!(
        events.borrow().len(),
        5,
        "one Changed per typed letter, none for set_text"
    );
    cx.simulate_keystrokes("ctrl-z");
    assert_eq!(text(&input, cx), "reset");
}

#[gpui::test]
fn a_disabled_field_ignores_input_and_gives_up_focus(cx: &mut TestAppContext) {
    let (_, input, cx) = setup(cx, |input| input.with_text("locked"));
    input.update_in(cx, |input, window, cx| input.set_disabled(true, window, cx));
    let focused = cx.update(|window, cx| input.focus_handle(cx).is_focused(window));
    assert!(!focused);
    cx.update(|window, cx| window.focus(&input.focus_handle(cx), cx));
    cx.simulate_input("x");
    cx.simulate_keystrokes("backspace");
    assert_eq!(text(&input, cx), "locked");
}

#[gpui::test]
fn masked_fields_never_copy(cx: &mut TestAppContext) {
    let (_, input, cx) = setup(cx, TextInput::masked);
    cx.simulate_input("ghp_secret");
    cx.write_to_clipboard(ClipboardItem::new_string("before".to_owned()));
    cx.simulate_keystrokes("ctrl-a ctrl-c ctrl-x");
    assert_eq!(
        cx.read_from_clipboard()
            .and_then(|item| item.text())
            .as_deref(),
        Some("before")
    );
    assert_eq!(text(&input, cx), "ghp_secret");
    let debug = input.read_with(cx, |input, _| format!("{input:?}"));
    assert!(!debug.contains("secret"), "{debug}");
}

#[gpui::test]
fn mouse_clicks_place_select_and_extend(cx: &mut TestAppContext) {
    let (_, input, cx) = setup(cx, |input| input.with_text("alpha beta"));
    // Far right of the text: the caret goes to the end.
    cx.simulate_click(text_point(250.), Modifiers::none());
    assert_eq!(selection(&input, cx), 10..10);
    // Left edge: the start.
    cx.simulate_click(text_point(0.), Modifiers::none());
    assert_eq!(selection(&input, cx), 0..0);
    // Shift-click extends from the caret.
    cx.simulate_click(text_point(250.), Modifiers::shift());
    assert_eq!(selection(&input, cx), 0..10);

    // Double click selects the word under the pointer.
    cx.simulate_event(gpui::MouseDownEvent {
        button: MouseButton::Left,
        position: text_point(1.),
        modifiers: Modifiers::none(),
        click_count: 2,
        first_mouse: false,
    });
    cx.simulate_event(gpui::MouseUpEvent {
        button: MouseButton::Left,
        position: text_point(1.),
        modifiers: Modifiers::none(),
        click_count: 2,
    });
    assert_eq!(selection(&input, cx), 0..5);
}

#[gpui::test]
fn dragging_selects_and_writes_the_primary_selection(cx: &mut TestAppContext) {
    let (_, input, cx) = setup(cx, |input| input.with_text("alpha beta"));
    cx.simulate_mouse_down(text_point(250.), MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(text_point(0.), Some(MouseButton::Left), Modifiers::none());
    cx.simulate_mouse_up(text_point(0.), MouseButton::Left, Modifiers::none());
    assert_eq!(selection(&input, cx), 0..10);
    let primary = cx.update(|_, cx| cx.read_from_primary().and_then(|item| item.text()));
    assert_eq!(primary.as_deref(), Some("alpha beta"));
}

#[gpui::test]
fn focus_and_blur_are_reported(cx: &mut TestAppContext) {
    let (_, input, cx) = setup(cx, |input| input);
    // Focus events are reported only for the active window, when it draws its next frame.
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    let events = record_events::<_, TextInputEvent>(&input, cx);
    cx.update(|window, cx| {
        window.blur(cx);
        window.draw(cx).clear(cx);
        window.focus(&input.focus_handle(cx), cx);
        window.draw(cx).clear(cx);
    });
    assert_eq!(
        *events.borrow(),
        [TextInputEvent::Blurred, TextInputEvent::Focused]
    );
}
