//! Saved replies in the composer: read once per account per run at idle after the first
//! focus, listed from memory by Ctrl+., filtered by typing, inserted at the caret by Enter
//! as one undo step; Ctrl+. on a composer scrolled out of view scrolls it back first.
//! GitHub answers from `lycoris-github`'s `saved_replies` fixture.

use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

use gpui::{Entity, TestAppContext, VisualTestContext};
use lycoris_app::conversation::Composer;
use lycoris_app::conversation::saved_reply_picker::READ_DELAY;
use lycoris_github::ReplayTransport;

use crate::drafts::{launch_serving, open_composer};
use crate::support::Dirs;

/// The row of the fixture's "Duplicate" reply.
const DUPLICATE: &str = "saved-reply-SR_kwDOAAAAAc4AAAAC";
/// The row of the fixture's "Thanks, merged" reply.
const THANKS: &str = "saved-reply-SR_kwDOAAAAAc4AAAAE";

/// The fixture's first answer: three saved replies.
fn three_replies() -> String {
    let fixture: serde_json::Value = serde_json::from_str(include_str!(
        "../../../lycoris-github/tests/fixtures/saved_replies.json"
    ))
    .unwrap();
    fixture["exchanges"][0].to_string()
}

/// How many times the saved replies were asked for.
fn reads(transport: &ReplayTransport) -> usize {
    transport
        .requests()
        .iter()
        .filter_map(|request| {
            serde_json::from_slice::<serde_json::Value>(request.body_bytes()).ok()
        })
        .filter(|body| body["operationName"] == "SavedReplies")
        .count()
}

fn press(cx: &mut VisualTestContext, keys: &str) {
    cx.simulate_keystrokes(keys);
    cx.run_until_parked();
}

fn type_text(cx: &mut VisualTestContext, text: &str) {
    cx.simulate_input(text);
    cx.run_until_parked();
}

fn state(composer: &Entity<Composer>, cx: &mut VisualTestContext) -> (String, Range<usize>) {
    composer.read_with(cx, |composer, cx| {
        (composer.text(cx).to_owned(), composer.selection(cx))
    })
}

/// Makes the window the active one, as a window the user works in is (the test platform
/// opens windows inactive, and an inactive window sends no focus events).
fn activate(cx: &mut VisualTestContext) {
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
}

fn idle(cx: &mut VisualTestContext) {
    cx.executor()
        .advance_clock(READ_DELAY + Duration::from_millis(50));
    cx.run_until_parked();
}

/// The app signed in as ada, GitHub answering one saved replies read, and a focused
/// composer.
fn open(
    cx: &mut TestAppContext,
) -> (
    Entity<Composer>,
    Arc<ReplayTransport>,
    &mut VisualTestContext,
) {
    let dirs = Dirs::new();
    // Focused in the active window, the composer also asks who can be mentioned in
    // ada/widgets: nobody.
    let nobody = crate::pull_requests::graphql(
        "AssignableUsers",
        serde_json::json!({ "owner": "ada", "name": "widgets", "search": "" }),
        serde_json::json!({ "repository": { "assignableUsers": { "nodes": [] } } }),
    );
    let (_shell, transport, cx) = launch_serving(&dirs, None, true, &[three_replies(), nobody], cx);
    let (composer, _, cx) = open_composer(cx);
    activate(cx);
    (composer, transport, cx)
}

/// Focusing the composer sends nothing in that frame; the one read goes out at idle. Ctrl+.
/// then lists the replies from memory, typing narrows them, Enter inserts the highlighted
/// one at the caret (one undo step), and a second open or a second composer asks nothing.
#[gpui::test]
fn replies_are_read_once_at_idle_and_the_picker_inserts_at_the_caret(cx: &mut TestAppContext) {
    let (composer, transport, cx) = open(cx);
    assert_eq!(reads(&transport), 0, "nothing in the frame of the focus");
    idle(cx);
    assert_eq!(reads(&transport), 1);

    type_text(cx, "see: ");
    press(cx, "ctrl-.");
    assert!(cx.debug_bounds(DUPLICATE).is_some(), "listed from memory");
    assert!(cx.debug_bounds(THANKS).is_some());

    type_text(cx, "dup");
    assert!(cx.debug_bounds(DUPLICATE).is_some());
    assert!(cx.debug_bounds(THANKS).is_none(), "narrowed by typing");
    press(cx, "enter");
    assert!(cx.debug_bounds(DUPLICATE).is_none(), "the picker closed");
    assert_eq!(
        state(&composer, cx),
        ("see: Duplicate of #".to_owned(), 19..19)
    );

    // The focus is back in the text, and the inserted reply is one undo step.
    type_text(cx, "7");
    assert_eq!(state(&composer, cx).0, "see: Duplicate of #7");
    press(cx, "ctrl-z ctrl-z");
    assert_eq!(state(&composer, cx), ("see: ".to_owned(), 5..5));

    // Down moves the highlight; Esc closes without inserting.
    press(cx, "ctrl-. down down enter");
    assert_eq!(
        state(&composer, cx).0,
        "see: Thank you, this is merged and will be in the next release."
    );
    press(cx, "ctrl-. escape");
    assert!(cx.debug_bounds(DUPLICATE).is_none());
    type_text(cx, "!");
    assert!(
        state(&composer, cx).0.ends_with("release.!"),
        "Esc returns to the text"
    );

    // Another composer of the same account: its focus and its idle time ask nothing.
    let (_second, _, cx) = open_composer(cx);
    activate(cx);
    idle(cx);
    press(cx, "ctrl-.");
    assert!(cx.debug_bounds(DUPLICATE).is_some());
    assert_eq!(reads(&transport), 1, "one read per account per run");
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// Opened before the idle read, the picker asks at once, and the idle read that was still
/// waiting then has nothing left to do.
#[gpui::test]
fn the_picker_opened_early_reads_at_once_and_idle_does_not_read_again(cx: &mut TestAppContext) {
    let (composer, transport, cx) = open(cx);
    press(cx, "ctrl-.");
    assert_eq!(reads(&transport), 1);
    assert!(cx.debug_bounds(DUPLICATE).is_some());

    idle(cx);
    press(cx, "enter");
    assert!(state(&composer, cx).0.starts_with("Thanks for the report."));
    assert_eq!(reads(&transport), 1);
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// Where `selector` was drawn in the last frame.
fn drawn(selector: &'static str, cx: &mut VisualTestContext) -> gpui::Bounds<gpui::Pixels> {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    cx.debug_bounds(selector)
        .unwrap_or_else(|| panic!("`{selector}` is drawn"))
}

/// Ctrl+. with the composer scrolled out of view. At the smallest window the issue's
/// metadata column is under the composer, so the end of the conversation is that
/// column and the composer is above the viewport. The picker is drawn anchored to the
/// composer, so Ctrl+. first scrolls the composer into view: the composer and the picker's
/// rows are inside the timeline, never clamped to the top of the window.
#[gpui::test]
fn ctrl_dot_brings_a_composer_scrolled_out_of_view_back_before_the_picker_shows(
    cx: &mut TestAppContext,
) {
    use crate::issues::{detail, detail_probe, open_page, probe, row, widgets};
    use gpui::Focusable as _;
    use lycoris_app::conversation::Timeline;
    use lycoris_app::issues::IssuesScreen;

    let exchanges = [
        crate::repositories::viewer(),
        crate::pull_requests::get(
            "https://api.github.com/notifications?all=true&is_done=false&per_page=50",
            serde_json::json!([]),
        ),
        probe(),
        open_page(&[row(12, "The widget stops spinning")], true),
        detail_probe(12),
        detail(12, "The widget stops spinning", "OPEN", None),
        crate::pull_requests::no_collaborators(),
        three_replies(),
    ];
    let (app, transport, cx) = crate::repositories::open_app(Some(widgets()), &exchanges, None, cx);
    crate::repositories::sign_in(cx);
    cx.run_until_parked();
    cx.simulate_resize(gpui::size(gpui::px(800.), gpui::px(500.)));
    cx.run_until_parked();
    press(cx, "ctrl-4");
    press(cx, "enter");
    let detail = app.shell.read_with(cx, |shell, cx| {
        shell
            .screen_view(lycoris_app::Screen::Issues)
            .and_then(|view| view.downcast::<IssuesScreen>().ok())
            .and_then(|screen| screen.read(cx).detail().cloned())
            .expect("an issue is shown")
    });
    // Two draws: a page that finds its measured width calls for the other layout draws once
    // more.
    drawn("issue-timeline", cx);
    drawn("issue-timeline", cx);
    assert!(
        detail.read_with(cx, |detail, _| detail.is_stacked()),
        "the smallest window stacks the column under the composer"
    );
    let (composer, timeline) = detail.read_with(cx, |detail, _| {
        (detail.composer().clone(), detail.timeline().clone())
    });
    timeline.update(cx, Timeline::scroll_to_end);
    cx.update(|window, cx| composer.focus_handle(cx).focus(window, cx));
    activate(cx);
    let list = drawn("issue-timeline", cx);
    let before = drawn("composer", cx);
    assert!(
        before.top() < list.top(),
        "the setup: the composer is scrolled above the timeline's viewport ({before:?} in {list:?})"
    );

    press(cx, "ctrl-.");
    crate::timeline_speed::deliver_frames(cx);
    let list = drawn("issue-timeline", cx);
    let after = drawn("composer", cx);
    let slack = gpui::px(1.);
    assert!(
        after.top() >= list.top() - slack && after.bottom() <= list.bottom() + slack,
        "the composer is in view: {after:?} in {list:?}"
    );
    let reply = drawn(DUPLICATE, cx);
    assert!(
        reply.top() >= list.top() && reply.bottom() <= list.bottom(),
        "the picker's rows are over the timeline, not at the window's top: {reply:?} in {list:?}"
    );
    assert!(
        !timeline.read_with(cx, |timeline, _| timeline.reveal_pending()),
        "the reveal finished"
    );
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}
