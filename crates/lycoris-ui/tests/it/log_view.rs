//! `LogView` on GPUI's test platform: steps as sections, `##[group]` folds, find, the error
//! jump, marking a line and copying it or its link, keeping state across updates of the same
//! job, and the cost of a 100k-line log (first paint before the full parse, constant rows
//! while scrolling).

use std::fmt::Write as _;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    Entity, Focusable as _, KeyBinding, Modifiers, ScrollDelta, ScrollEvent, ScrollSource,
    TestAppContext, TouchPhase, VisualTestContext, point, px, size,
};
use lycoris_assets::IconName;
use lycoris_ui::log_view::{Find, NextError, SectionClock};
use lycoris_ui::{LogBody, LogContent, LogSection, LogView, StateTone};

use crate::support::init;

/// 2026-12-04T06:20:00Z, the time the test logs start at.
const BASE: i64 = 1_796_365_200;

/// A job log of `(seconds after BASE, text)` lines, timestamped like GitHub's.
fn log(lines: &[(i64, &str)]) -> Arc<[u8]> {
    let mut text = String::new();
    for (second, line) in lines {
        let minute = 20 + second / 60;
        let second = second % 60;
        writeln!(
            text,
            "2026-12-04T06:{minute:02}:{second:02}.0000000Z {line}"
        )
        .unwrap();
    }
    Arc::from(text.into_bytes())
}

fn section(number: u32, title: &str, started: i64, completed: i64, expanded: bool) -> LogSection {
    LogSection {
        number,
        title: title.to_owned().into(),
        icon: IconName::CircleCheck,
        tone: StateTone::Success,
        spinning: false,
        trailing: "1s".into(),
        empty_text: "No output.".into(),
        expanded,
        clock: SectionClock {
            started: Some(BASE + started),
            completed: Some(BASE + completed),
            skipped: false,
        },
    }
}

/// Three steps of a failed job: setup (0–1 s), checkout (2 s, a group), test (3–9 s, a group
/// holding a warning, then an error).
fn failed_job() -> LogContent {
    LogContent {
        key: 7,
        sections: vec![
            section(1, "Set up job", 0, 1, false),
            section(2, "Run actions/checkout@v5", 2, 2, false),
            section(3, "Run cargo test", 3, 9, true),
        ],
        body: LogBody::Whole(log(&[
            (0, "Current runner version: '2.330.0'"),
            (1, "Runner name: 'hosted'"),
            (2, "##[group]Run actions/checkout@v5"),
            (2, "with:"),
            (2, "##[endgroup]"),
            (3, "##[group]Compiling"),
            (4, "   Compiling widgets v0.1.0"),
            (5, "##[warning]unused variable: `x`"),
            (5, "##[endgroup]"),
            (6, "running 2 tests"),
            (8, "test spins ... FAILED"),
            (9, "##[error]Process completed with exit code 101."),
        ])),
        link_base: Some("https://github.com/ada/widgets/actions/runs/30/job/40".into()),
    }
}

/// A focused 1200×800 log view, with the application's Ctrl+F and Ctrl+E bound.
fn setup(cx: &mut TestAppContext) -> (Entity<LogView>, &mut VisualTestContext) {
    init(cx);
    cx.update(|cx| {
        cx.bind_keys([
            KeyBinding::new("ctrl-f", Find, Some("LogView")),
            KeyBinding::new("ctrl-e", NextError, Some("LogView")),
        ]);
    });
    let (view, cx) = cx.add_window_view(LogView::new);
    cx.simulate_resize(size(px(1200.), px(800.)));
    view.update_in(cx, |view, window, cx| {
        window.focus(&view.focus_handle(cx), cx);
    });
    (view, cx)
}

fn show(view: &Entity<LogView>, content: LogContent, cx: &mut VisualTestContext) {
    view.update(cx, |view, cx| view.show(content, cx));
    draw(cx);
}

/// Lets background work land and paints (twice when the paint asked for another frame).
fn draw(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    if cx.update(gpui::Window::simulate_next_frame) > 0 {
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
    }
}

fn visible(view: &Entity<LogView>, cx: &mut VisualTestContext) -> Vec<usize> {
    view.read_with(cx, |view, _| view.visible_lines())
}

fn click(selector: &'static str, cx: &mut VisualTestContext) {
    let bounds = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is drawn"));
    cx.simulate_click(bounds.center(), Modifiers::none());
    draw(cx);
}

fn clipboard(cx: &mut VisualTestContext) -> Option<String> {
    cx.read_from_clipboard().and_then(|item| item.text())
}

#[gpui::test]
fn steps_split_the_log_and_groups_start_folded(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    show(&view, failed_job(), cx);

    // Only the failed step is expanded; its groups show their titles only.
    assert_eq!(visible(&view, cx), [5, 9, 10, 11]);
    assert!(view.read_with(cx, |view, _| !view.is_expanded(0) && view.is_expanded(2)));

    // A click on the group's chevron opens it, and again folds it.
    click("log-fold-5", cx);
    assert_eq!(visible(&view, cx), [5, 6, 7, 9, 10, 11]);
    click("log-fold-5", cx);
    assert_eq!(visible(&view, cx), [5, 9, 10, 11]);

    // A click on a step header expands it.
    click("log-step-0", cx);
    assert_eq!(visible(&view, cx), [0, 1, 5, 9, 10, 11]);
}

#[gpui::test]
fn a_group_holding_an_error_starts_open_and_stays_folded_once_folded(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    let content = |lines: &[(i64, &str)]| LogContent {
        key: 9,
        sections: vec![section(1, "Run cargo test", 0, 9, true)],
        body: LogBody::PerSection(vec![Some(log(lines))]),
        link_base: None,
    };
    let failed = [
        (0, "##[group]Run cargo test"),
        (1, "test spins ... FAILED"),
        (2, "##[error]Process completed with exit code 101."),
    ];
    show(&view, content(&failed), cx);
    assert_eq!(visible(&view, cx), [0, 1, 2]);

    // Folded by the user, it stays folded when more of the same log arrives.
    click("log-fold-0", cx);
    assert_eq!(visible(&view, cx), [0]);
    let mut more = failed.to_vec();
    more.push((3, "Post job cleanup."));
    show(&view, content(&more), cx);
    assert_eq!(visible(&view, cx), [0]);
}

#[gpui::test]
fn ctrl_e_jumps_to_the_error_and_ctrl_f_finds_in_folded_lines(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    show(&view, failed_job(), cx);
    assert_eq!(view.read_with(cx, |view, _| view.errors().to_vec()), [11]);
    assert_eq!(view.read_with(cx, |view, _| view.warnings().to_vec()), [7]);

    cx.simulate_keystrokes("ctrl-e");
    draw(cx);
    assert_eq!(view.read_with(cx, |view, _| view.marked()), Some(11));

    // Find searches folded lines too, and stepping to a match opens its group.
    cx.simulate_keystrokes("ctrl-f");
    draw(cx);
    cx.simulate_input("compiling");
    draw(cx);
    // Find waits for typing to pause.
    assert_eq!(
        view.read_with(cx, |view, _| view.find_status()),
        Some((0, 0))
    );
    cx.executor()
        .advance_clock(lycoris_ui::log_view::FIND_DELAY);
    draw(cx);
    assert_eq!(
        view.read_with(cx, |view, _| view.find_status()),
        Some((1, 2))
    );
    cx.simulate_keystrokes("enter");
    draw(cx);
    assert_eq!(
        view.read_with(cx, |view, _| view.find_status()),
        Some((2, 2))
    );
    assert!(visible(&view, cx).contains(&6), "the match's group opened");
    cx.simulate_keystrokes("shift-enter");
    draw(cx);
    assert_eq!(
        view.read_with(cx, |view, _| view.find_status()),
        Some((1, 2))
    );

    // Esc closes find and clears the matches.
    cx.simulate_keystrokes("escape");
    draw(cx);
    assert_eq!(view.read_with(cx, |view, _| view.find_status()), None);
}

#[gpui::test]
fn a_marked_line_copies_its_text_and_link(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    show(&view, failed_job(), cx);

    click("log-line-number-10", cx);
    assert_eq!(view.read_with(cx, |view, _| view.marked()), Some(10));
    cx.simulate_keystrokes("ctrl-c");
    assert_eq!(clipboard(cx).as_deref(), Some("test spins ... FAILED"));

    // Step 3 starts at line 5, so line 10 is its 6th line.
    click("log-copy-link", cx);
    assert_eq!(
        clipboard(cx).as_deref(),
        Some("https://github.com/ada/widgets/actions/runs/30/job/40#step:3:6")
    );
}

#[gpui::test]
fn the_timestamps_toggle_shows_the_time_column(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    show(&view, failed_job(), cx);
    assert!(!view.read_with(cx, |view, _| view.timestamps()));
    click("log-timestamps", cx);
    assert!(view.read_with(cx, |view, _| view.timestamps()));
}

#[gpui::test]
fn step_logs_then_more_steps_keep_what_the_user_opened(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    let running = |second_step: Option<Arc<[u8]>>| LogContent {
        key: 7,
        sections: vec![
            section(1, "Set up job", 0, 1, true),
            section(2, "Run tests", 2, 9, true),
        ],
        body: LogBody::PerSection(vec![
            Some(log(&[
                (0, "##[group]Runner"),
                (0, "hosted"),
                (0, "##[endgroup]"),
            ])),
            second_step,
        ]),
        link_base: None,
    };
    show(&view, running(None), cx);
    assert_eq!(visible(&view, cx), [0]);
    click("log-fold-0", cx);
    assert_eq!(visible(&view, cx), [0, 1]);

    // The second step finished: its log arrives, the open group stays open.
    show(&view, running(Some(log(&[(3, "ok")]))), cx);
    assert_eq!(visible(&view, cx), [0, 1, 3]);

    // Another job starts afresh.
    let mut other = running(None);
    other.key = 8;
    show(&view, other, cx);
    assert_eq!(visible(&view, cx), [0]);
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

/// A 100,000-line log in one step, coloured and grouped like a build log: a group of 1,000
/// lines at a time, with one error in each.
fn big_log() -> LogContent {
    let mut lines = Vec::with_capacity(100_000);
    for index in 0..100_000_i64 {
        let line = match index % 1_000 {
            0 => "##[group]Compiling a crate".to_owned(),
            999 => "##[endgroup]".to_owned(),
            500 => format!("##[error]\u{1b}[1;31mline {index} failed\u{1b}[0m"),
            _ => format!("\u{1b}[32m   Compiling\u{1b}[0m crate-{index} v0.1.0"),
        };
        lines.push((index / 2_000, line));
    }
    let refs: Vec<(i64, &str)> = lines
        .iter()
        .map(|(at, text)| (*at, text.as_str()))
        .collect();
    LogContent {
        key: 1,
        sections: vec![section(1, "Build", 0, 50, true)],
        body: LogBody::Whole(log(&refs)),
        link_base: None,
    }
}

#[gpui::test]
fn a_hundred_thousand_lines_paint_before_the_full_parse(cx: &mut TestAppContext) {
    let content = big_log();
    let (view, cx) = setup(cx);
    let started = Instant::now();
    view.update(cx, |view, cx| view.show(content, cx));
    // Run tasks one at a time until the first screen is in, then paint.
    while view.read_with(cx, |view, _| view.document().is_empty()) {
        assert!(cx.executor().tick(), "the first screen arrives");
    }
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let first_paint = started.elapsed();
    let (lines, loading) = view.read_with(cx, |view, _| (view.document().len(), view.is_loading()));
    println!("first paint of a 100,000-line log: {first_paint:?} ({lines} lines parsed)");
    assert!(loading, "the first paint came before the full parse");
    assert!(lines < 100_000, "only the first screen was parsed: {lines}");
    // The diff view's budget (100 ms in release builds); debug builds are slower.
    let budget = if cfg!(debug_assertions) { 1_000 } else { 100 };
    assert!(
        first_paint.as_millis() <= budget,
        "first paint took {first_paint:?}"
    );

    let started = Instant::now();
    draw(cx);
    println!("full parse and paint: {:?}", started.elapsed());
    assert_eq!(view.read_with(cx, |view, _| view.document().len()), 100_000);
    assert_eq!(view.read_with(cx, |view, _| view.errors().len()), 100);

    // Every group holds an error, so every group starts open: all 100k lines are rows.
    assert!(view.read_with(cx, |view, _| view.row_count()) > 99_000);
    let rows = |cx: &mut VisualTestContext| view.read_with(cx, |view, _| view.drawn_rows());
    let at_top = rows(cx);
    assert!((30..=80).contains(&at_top.len()), "drew rows {at_top:?}");
    let mut slowest = Duration::ZERO;
    let mut previous = at_top.clone();
    for _ in 0..10 {
        let started = Instant::now();
        scroll(cx, 5_000.);
        slowest = slowest.max(started.elapsed());
        let drawn = rows(cx);
        assert!(
            drawn.start > previous.start,
            "scrolled from {previous:?} to {drawn:?}"
        );
        assert!(drawn.len() <= at_top.len() + 15, "drew rows {drawn:?}");
        previous = drawn;
    }
    println!("slowest scroll frame over 100,000 lines: {slowest:?}");
    // The speed budget asks for no frame over 8.3 ms while scrolling, on a display in a release
    // build; this headless test platform only bounds the work per frame.
    let frame_budget = if cfg!(debug_assertions) { 250 } else { 25 };
    assert!(
        slowest.as_millis() <= frame_budget,
        "a scroll frame took {slowest:?}"
    );

    // Ctrl+E reaches the first error: marked and drawn.
    cx.simulate_keystrokes("ctrl-e");
    draw(cx);
    assert_eq!(view.read_with(cx, |view, _| view.marked()), Some(500));
    let drawn = rows(cx);
    assert!(drawn.contains(&501), "the error's row is drawn: {drawn:?}");
}

/// Find stops at 10,000 matches and says so ("10,000+"), however many the log has, so a
/// one-letter query in a huge log costs no more than a precise one.
#[gpui::test]
fn find_stops_at_ten_thousand_matches(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    let line = "e".repeat(40);
    let lines: Vec<(i64, &str)> = (0..300).map(|_| (1, line.as_str())).collect();
    let content = LogContent {
        key: 11,
        sections: vec![section(1, "Run cargo test", 0, 9, true)],
        body: LogBody::Whole(log(&lines)),
        link_base: None,
    };
    show(&view, content, cx);
    view.update(cx, |view, cx| view.set_query("e", cx));
    draw(cx);
    assert_eq!(
        view.read_with(cx, |view, _| (view.find_status(), view.find_capped())),
        (Some((1, lycoris_ui::log_view::MAX_FIND_MATCHES)), true)
    );
    view.update(cx, |view, cx| view.set_query("eeeeeeeeeeeeeeeeeeee", cx));
    draw(cx);
    assert_eq!(
        view.read_with(cx, |view, _| (view.find_status(), view.find_capped())),
        (Some((1, 600)), false)
    );
}
