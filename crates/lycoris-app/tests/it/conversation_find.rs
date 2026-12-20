//! Find in a conversation: `Ctrl+F` in a pull request and in an issue opens a field
//! above the timeline; matches are marked, Enter and Shift+Enter walk them (also to rows far
//! off screen), Esc closes.
//!
//! - **Guard:** a query draws no row that a still frame would not, shapes none of the
//!   timeline's text again and leaves the scroll position alone when its match is in view.
//!   Counted with the text system of `timeline_stutter`, so it is deterministic, not timed.
//! - **Measurement** (ignored, prints): the time from a keystroke to the frame that marks
//!   its matches in a 500-comment timeline, and the frames of a step to a match 400 rows
//!   away. Run it at opt-level 2 for the budget (frames within 8.3 ms):
//!   `CARGO_PROFILE_DEV_OPT_LEVEL=2 cargo test -p lycoris-app --test it -- --ignored
//!   --nocapture find_in_500_comments`.

use std::time::Instant;

use gpui::{Bounds, Entity, Pixels, TestAppContext, VisualTestContext, px};
use lycoris_app::Screen;
use lycoris_app::conversation::Timeline;
use lycoris_app::issues::IssuesScreen;
use lycoris_app::pull_request_list::{DetailTab, PullRequestsScreen};
use lycoris_github::TimelineItem;

use crate::links::{issue_12, signed_in_over_widgets};
use crate::pull_request_detail::{conversation, open, signed_in};
use crate::support::TestApp;
use crate::timeline_speed::{comment, deliver_frames};
use crate::timeline_stutter::{CountingText, app_with, timeline_of};

/// Comments holding the words searched for.
const EVERY: usize = 50;
const FIRST: usize = 7;

/// #1347's conversation, and what its Commits tab (Alt+2) reads: lycoris-github's
/// `pull_commits.json`.
fn conversation_and_commits() -> Vec<String> {
    let commits: serde_json::Value = serde_json::from_str(include_str!(
        "../../../lycoris-github/tests/fixtures/pull_commits.json"
    ))
    .unwrap();
    let mut all = conversation();
    all.extend(
        commits["exchanges"]
            .as_array()
            .unwrap()
            .iter()
            .map(ToString::to_string),
    );
    all
}

/// 500 comments. Every 50th from the 8th says "Retry-After" twice (in two cases); each has
/// its number, so one comment can be searched for.
fn comments() -> Vec<TimelineItem> {
    (0..500)
        .map(|index| {
            let body = if index % EVERY == FIRST {
                format!(
                    "Comment {index}: the `Retry-After` header is ignored.\n\n\
                     - wait for retry-after before the next fetch\n- then try again"
                )
            } else {
                format!("Comment {index}: nothing to see here, only a line of text.")
            };
            TimelineItem::Comment(comment(&format!("IC_{index}"), &body))
        })
        .collect()
}

/// The 500 comments under a description that names the header once, every body parsed.
fn long_timeline(app: &mut TestAppContext) -> (Entity<Timeline>, &mut VisualTestContext) {
    let description = comment("PR_1", "Honour Retry-After when GitHub sends it.");
    let (timeline, cx) = timeline_of(description, comments(), 1000., app);
    cx.run_until_parked();
    frames(cx);
    assert_eq!(
        timeline.read_with(cx, |timeline, _| timeline.shown_row_count()),
        501,
        "every body is parsed"
    );
    (timeline, cx)
}

/// Delivers frames until nothing asks for another (a step settles in a few).
fn frames(cx: &mut VisualTestContext) {
    for _ in 0..8 {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        if deliver_frames(cx) == 0 {
            break;
        }
    }
}

fn open_find(timeline: &Entity<Timeline>, cx: &mut VisualTestContext) {
    timeline.update_in(cx, Timeline::open_find);
    cx.run_until_parked();
    frames(cx);
}

fn type_query(query: &str, cx: &mut VisualTestContext) {
    cx.simulate_input(query);
    cx.run_until_parked();
    frames(cx);
}

fn press(keys: &str, cx: &mut VisualTestContext) {
    cx.simulate_keystrokes(keys);
    cx.run_until_parked();
    frames(cx);
}

fn status(timeline: &Entity<Timeline>, cx: &mut VisualTestContext) -> Option<(usize, usize)> {
    timeline.read_with(cx, |timeline, _| timeline.find_status())
}

/// Where the current match was painted, and the viewport it must be in.
fn current(
    timeline: &Entity<Timeline>,
    cx: &mut VisualTestContext,
) -> (Option<Bounds<Pixels>>, Bounds<Pixels>) {
    timeline.read_with(cx, |timeline, _| {
        (timeline.find_current_bounds(), timeline.viewport_bounds())
    })
}

#[track_caller]
fn assert_current_in_view(timeline: &Entity<Timeline>, cx: &mut VisualTestContext) {
    let (painted, viewport) = current(timeline, cx);
    let painted = painted.expect("the current match is painted");
    assert!(
        painted.top() >= viewport.top() && painted.bottom() <= viewport.bottom(),
        "the current match {painted:?} is inside the viewport {viewport:?}"
    );
    assert!(painted.size.width > px(20.), "it covers the word");
}

fn row_drawn(row: usize, cx: &mut VisualTestContext) -> bool {
    let selector: &'static str = format!("timeline-row-{row}").leak();
    cx.debug_bounds(selector).is_some()
}

#[gpui::test]
fn find_marks_every_match_of_500_comments_and_walks_them(cx: &mut TestAppContext) {
    let (timeline, cx) = long_timeline(cx);
    open_find(&timeline, cx);
    assert!(cx.debug_bounds("conversation-find").is_some());
    assert_eq!(status(&timeline, cx), None, "nothing is searched for yet");

    // One in the description, two in each of ten comments; case does not matter.
    type_query("retry-after", cx);
    assert_eq!(status(&timeline, cx), Some((1, 21)));
    assert_current_in_view(&timeline, cx);
    let painted = timeline.read_with(cx, |timeline, _| timeline.find_marks_painted());
    assert_eq!(
        painted, 3,
        "the matches of the rows in view are marked: the description's and comment 7's two"
    );

    // Enter walks down, to rows far below the viewport that were never measured.
    press("enter", cx);
    press("enter", cx);
    assert_eq!(status(&timeline, cx), Some((3, 21)));
    assert_current_in_view(&timeline, cx);
    press("enter", cx);
    assert_eq!(status(&timeline, cx), Some((4, 21)));
    assert!(row_drawn(58, cx), "comment 57 is its 58th row");
    assert_current_in_view(&timeline, cx);
    for _ in 0..12 {
        press("enter", cx);
    }
    assert_eq!(status(&timeline, cx), Some((16, 21)));
    assert!(row_drawn(358, cx));
    assert_current_in_view(&timeline, cx);

    // Shift+Enter walks up, and both wrap around the ends.
    press("shift-enter", cx);
    assert_eq!(status(&timeline, cx), Some((15, 21)));
    assert_current_in_view(&timeline, cx);
    for _ in 0..6 {
        press("enter", cx);
    }
    assert_eq!(status(&timeline, cx), Some((21, 21)));
    assert!(row_drawn(458, cx));
    press("enter", cx);
    assert_eq!(status(&timeline, cx), Some((1, 21)), "around to the first");
    assert!(row_drawn(0, cx));
    assert_current_in_view(&timeline, cx);
    press("shift-enter", cx);
    assert_eq!(
        status(&timeline, cx),
        Some((21, 21)),
        "and back to the last"
    );
    assert_current_in_view(&timeline, cx);

    // A query with no match says so and marks nothing.
    press("ctrl-a", cx);
    type_query("no such words", cx);
    assert_eq!(status(&timeline, cx), Some((0, 0)));
    assert_eq!(
        timeline.read_with(cx, |timeline, _| timeline.find_marks_painted()),
        0
    );

    // Esc closes the field and clears the marks.
    press("ctrl-a", cx);
    type_query("retry", cx);
    assert!(timeline.read_with(cx, |timeline, _| timeline.find_marks_painted()) > 0);
    press("escape", cx);
    assert!(!timeline.read_with(cx, |timeline, _| timeline.find_is_open()));
    assert!(cx.debug_bounds("conversation-find").is_none());
    assert_eq!(
        timeline.read_with(cx, |timeline, _| timeline.find_marks_painted()),
        0
    );
}

/// Scrolls the timeline by `dy` (negative: down) with a wheel event.
fn scroll(cx: &mut VisualTestContext, dy: f32) {
    cx.update(|window, cx| {
        window.dispatch_event(
            gpui::PlatformInput::Scroll(gpui::ScrollEvent {
                position: gpui::point(px(500.), px(450.)),
                delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(dy))),
                ..Default::default()
            }),
            cx,
        );
    });
    cx.run_until_parked();
}

/// The first row drawn wholly inside the viewport.
fn row_in_view(timeline: &Entity<Timeline>, cx: &mut VisualTestContext) -> usize {
    let viewport = timeline.read_with(cx, |timeline, _| timeline.viewport_bounds());
    (0..501)
        .find(|row| {
            let selector: &'static str = format!("timeline-row-{row}").leak();
            cx.debug_bounds(selector).is_some_and(|bounds| {
                bounds.top() >= viewport.top() && bounds.bottom() <= viewport.bottom()
            })
        })
        .expect("a row is in view")
}

/// The speed guard: a query whose match is in view draws only what a still frame draws,
/// shapes no text of the timeline again and does not scroll.
#[test]
fn a_query_draws_no_extra_row_shapes_no_row_text_and_keeps_the_scroll_position() {
    let text = CountingText::new();
    let (mut app, _) = app_with(text.clone());
    let (timeline, cx) = long_timeline(&mut app);
    for _ in 0..12 {
        scroll(cx, -700.);
    }
    open_find(&timeline, cx);
    frames(cx);
    // Row `n` is comment `n - 1`.
    let row = row_in_view(&timeline, cx);
    let counts = |cx: &mut VisualTestContext| {
        timeline.read_with(cx, |timeline, _| {
            (timeline.rows_drawn(), timeline.scroll_offset())
        })
    };

    // What one still frame draws.
    let (before_still, _) = counts(cx);
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let (after_still, offset) = counts(cx);
    let still = after_still - before_still;
    assert!(still > 0 && still < 40, "a screen of rows: {still}");

    let shaped = text.shaped();
    cx.simulate_input(&format!("comment {}:", row - 1));
    cx.run_until_parked();
    let (after_typing, _) = counts(cx);
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let (after_frame, offset_after) = counts(cx);

    assert_eq!(status(&timeline, cx), Some((1, 1)));
    assert_eq!(
        timeline.read_with(cx, |timeline, _| timeline.find_marks_painted()),
        1
    );
    assert_eq!(
        offset_after, offset,
        "the match is in view: nothing scrolls"
    );
    assert_eq!(
        after_frame - after_typing,
        still,
        "a frame with marks draws the rows a still frame draws"
    );
    let row_texts: Vec<String> = text
        .shaped_since(shaped)
        .into_iter()
        .filter(|text| text.contains("nothing to see") || text.contains("Retry-After"))
        .collect();
    assert_eq!(
        row_texts,
        Vec::<String>::new(),
        "no text of a row is shaped again"
    );
}

#[test]
#[ignore = "a measurement: prints the times of a query and of a step in 500 comments"]
fn find_in_500_comments() {
    let text = CountingText::new();
    let (mut app, _) = app_with(text);
    let (timeline, cx) = long_timeline(&mut app);
    open_find(&timeline, cx);

    let ms = |at: Instant| at.elapsed().as_secs_f64() * 1e3;
    let at = Instant::now();
    cx.simulate_input("r");
    cx.run_until_parked();
    let matched = ms(at);
    let at = Instant::now();
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let first_frame = ms(at);
    println!(
        "query `r` over 501 bodies: {:?} matches; keystroke to matches applied {matched:.2} ms \
         (matching is on the background executor), first frame with marks {first_frame:.2} ms",
        status(&timeline, cx).map(|(_, total)| total)
    );
    cx.simulate_input("etry-after");
    cx.run_until_parked();
    frames(cx);
    // To the last match, 450 rows down, then every frame until it has settled.
    let before = timeline.read_with(cx, |timeline, _| timeline.rows_drawn());
    cx.simulate_keystrokes("shift-enter");
    let mut worst = 0f64;
    let mut count = 0;
    for _ in 0..8 {
        let at = Instant::now();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let waiting = deliver_frames(cx);
        worst = worst.max(ms(at));
        count += 1;
        if waiting == 0 {
            break;
        }
    }
    let drawn = timeline.read_with(cx, |timeline, _| timeline.rows_drawn()) - before;
    println!(
        "step to the last match (row 458): settled in {count} rounds of frames, worst round \
         {worst:.2} ms (three frames each), {drawn} rows drawn in all"
    );
    assert_current_in_view(&timeline, cx);
}

// ---------------------------------------------------------------------------------------
// In the app

fn pulls(app: &TestApp, cx: &mut VisualTestContext) -> Entity<PullRequestsScreen> {
    app.shell
        .read_with(cx, |shell, _| shell.screen_view(Screen::PullRequests))
        .and_then(|view| view.downcast::<PullRequestsScreen>().ok())
        .expect("the Pull requests screen")
}

fn pull_timeline(app: &TestApp, cx: &mut VisualTestContext) -> Entity<Timeline> {
    let screen = pulls(app, cx);
    screen.read_with(cx, |screen, cx| {
        let detail = screen.detail().expect("a pull request shows");
        detail.read(cx).timeline().clone()
    })
}

#[gpui::test]
fn ctrl_f_finds_in_a_pull_requests_conversation_and_esc_returns_to_it(cx: &mut TestAppContext) {
    let (app, _transport, cx) = signed_in(conversation_and_commits(), cx);
    open(cx);
    let timeline = pull_timeline(&app, cx);
    assert!(!timeline.read_with(cx, |timeline, _| timeline.find_is_open()));

    press("ctrl-f", cx);
    assert!(timeline.read_with(cx, |timeline, _| timeline.find_is_open()));
    assert!(cx.debug_bounds("conversation-find").is_some());
    // The description names the header twice, in code spans.
    type_query("RETRY-after", cx);
    let (at, total) = status(&timeline, cx).expect("the search finished");
    assert_eq!(at, 1);
    assert!(total >= 2, "both mentions in the description: {total}");
    assert_current_in_view(&timeline, cx);

    // Esc closes the field; the pull request has the focus again, so its keys work.
    press("escape", cx);
    assert!(!timeline.read_with(cx, |timeline, _| timeline.find_is_open()));
    let screen = pulls(&app, cx);
    assert!(screen.read_with(cx, |screen, _| screen.detail().is_some()));
    press("alt-2", cx);
    let tab = screen.read_with(cx, |screen, cx| {
        screen.detail().map(|detail| detail.read(cx).tab())
    });
    assert_eq!(tab, Some(DetailTab::Commits));

    // Another tab has no conversation to search.
    press("ctrl-f", cx);
    assert!(!timeline.read_with(cx, |timeline, _| timeline.find_is_open()));
}

#[gpui::test]
fn ctrl_f_finds_in_an_issues_conversation(cx: &mut TestAppContext) {
    // The Issues screen's list and issue 12. The Pull requests screen never shows.
    let rest = issue_12();
    let (app, _transport, cx) = signed_in_over_widgets(rest, cx);
    press("ctrl-4", cx);
    press("enter", cx);
    let screen = app
        .shell
        .read_with(cx, |shell, _| shell.screen_view(Screen::Issues))
        .and_then(|view| view.downcast::<IssuesScreen>().ok())
        .expect("the Issues screen");
    let timeline = screen.read_with(cx, |screen, cx| {
        let detail = screen.detail().expect("issue 12 shows");
        detail.read(cx).timeline().clone()
    });

    press("ctrl-f", cx);
    assert!(timeline.read_with(cx, |timeline, _| timeline.find_is_open()));
    // grace's comment: "It happens on every second start."
    type_query("every second", cx);
    assert_eq!(status(&timeline, cx), Some((1, 1)));
    assert_current_in_view(&timeline, cx);
    press("escape", cx);
    assert!(!timeline.read_with(cx, |timeline, _| timeline.find_is_open()));
}

/// What the palette lists for what was typed.
fn palette_titles(app: &TestApp, cx: &mut VisualTestContext) -> Vec<String> {
    app.shell.read_with(cx, |shell, cx| {
        let palette = shell.palette().expect("the palette is open");
        let titles = palette.read(cx).titles(cx);
        titles.iter().map(ToString::to_string).collect()
    })
}

/// The palette asks every command whether it can run while the shell is being updated, when
/// the shell cannot be read: "Find in conversation" answers from what was noted earlier.
#[gpui::test]
fn the_palette_offers_find_while_a_conversation_shows_and_only_then(cx: &mut TestAppContext) {
    let (app, _transport, cx) = signed_in(conversation_and_commits(), cx);
    // The list shows no conversation.
    press("ctrl-k", cx);
    cx.simulate_input("find in conv");
    cx.run_until_parked();
    assert!(!palette_titles(&app, cx).contains(&"Find in conversation".to_owned()));
    press("escape", cx);

    open(cx);
    let timeline = pull_timeline(&app, cx);
    press("ctrl-k", cx);
    cx.simulate_input("find in conv");
    cx.run_until_parked();
    assert_eq!(palette_titles(&app, cx), ["Find in conversation"]);
    // Running it opens the field.
    press("enter", cx);
    assert!(timeline.read_with(cx, |timeline, _| timeline.find_is_open()));
    press("escape", cx);
    assert!(!timeline.read_with(cx, |timeline, _| timeline.find_is_open()));

    // The Commits tab has no conversation.
    press("alt-2", cx);
    press("ctrl-k", cx);
    cx.simulate_input("find in conv");
    cx.run_until_parked();
    assert!(!palette_titles(&app, cx).contains(&"Find in conversation".to_owned()));
    press("escape", cx);

    // Back on the Conversation tab it is offered again.
    press("alt-1", cx);
    press("ctrl-k", cx);
    cx.simulate_input("find in conv");
    cx.run_until_parked();
    assert_eq!(palette_titles(&app, cx), ["Find in conversation"]);
}
