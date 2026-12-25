//! How much is drawn, and how often: work the user cannot see is counted, not timed.

use std::cell::Cell;
use std::fmt::Write as _;
use std::rc::Rc;
use std::time::Duration;

use gpui::{
    AppContext as _, Context, Entity, IntoElement, Modifiers, Pixels, Render, ScrollDelta,
    ScrollEvent, TestAppContext, VisualTestContext, Window, div, point, px, size,
};
use lycoris_app::changes::Changes;
use lycoris_app::history::HistoryScreen;
use lycoris_app::releases::ReleasesScreen;
use lycoris_app::task_center::TaskIndicator;
use lycoris_app::{Screen, StatusSlot};
use lycoris_git::Progress;
use lycoris_state::{JobKind, TaskState};
use lycoris_store::{Settings, ThemeSetting};
use lycoris_testkit::TestRepo;
use lycoris_theme::ActiveTheme as _;
use serde_json::{Value, json};

use crate::blame::settle;
use crate::code::{release, releases_page, releases_screen};
use crate::pull_requests::ORIGIN;
use crate::release_editor::probe;
use crate::repositories::{open_app, sign_in, viewer};
use crate::support::{TestApp, app_state};
use crate::timeline_speed::deliver_frames;

/// An empty view that counts how often it is drawn. The status bar is part of every frame, so
/// one in it counts the frames of the whole window.
struct Counter(Rc<Cell<usize>>);

impl Render for Counter {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        self.0.set(self.0.get() + 1);
        div()
    }
}

/// Counts the frames the main window draws from now on.
fn count_frames(app: &TestApp, cx: &mut VisualTestContext) -> Rc<Cell<usize>> {
    let frames = Rc::new(Cell::new(0));
    let counter: Entity<Counter> = cx.new(|_| Counter(frames.clone()));
    app.shell.update(cx, |shell, cx| {
        shell.set_status_slot(StatusSlot::RateLimit, Some(counter.into()), cx);
    });
    cx.run_until_parked();
    frames.set(0);
    frames
}

/// A command may print ten times a second for hours. With the task list closed the status bar
/// shows only its name, so no line it prints draws a frame; the open list shows each one.
#[gpui::test]
fn what_a_command_prints_draws_nothing_while_the_task_list_is_closed(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit First", cx);
    let frames = count_frames(&app, cx);
    let tasks = app_state(cx, |state, _| state.tasks.clone());
    let id = tasks.update(cx, |tasks, cx| {
        tasks.start_external("Watch".into(), JobKind::Local, None, cx)
    });
    cx.run_until_parked();
    assert!(frames.get() > 0, "the status bar shows that it runs");
    assert!(cx.debug_bounds("task-indicator").is_some());

    let print = |line: usize, cx: &mut VisualTestContext| {
        tasks.update(cx, |tasks, cx| {
            tasks.external_output(id, format!("line {line}").into(), cx);
        });
        cx.run_until_parked();
    };
    frames.set(0);
    for line in 0..50 {
        print(line, cx);
    }
    assert_eq!(frames.get(), 0, "frames for 50 lines nobody sees");

    // What the status bar does show still redraws it, once for each new percentage.
    for done in [100, 101, 102, 200] {
        tasks.update(cx, |tasks, cx| {
            let progress = Progress {
                phase: "Copying".into(),
                done,
                total: Some(1000),
                bytes: None,
                finished: false,
            };
            tasks.external_progress(id, progress, cx);
        });
        cx.run_until_parked();
    }
    assert_eq!(frames.get(), 2, "10 % and 20 %");

    let indicator = app
        .shell
        .read_with(cx, |shell, _| shell.task_indicator().clone());
    indicator.update_in(cx, TaskIndicator::toggle);
    cx.run_until_parked();
    frames.set(0);
    print(50, cx);
    assert_eq!(frames.get(), 1, "the open list shows the new line");

    indicator.update_in(cx, TaskIndicator::toggle);
    tasks.update(cx, |tasks, cx| {
        tasks.finish_external(id, TaskState::Succeeded, None, cx);
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("task-indicator").is_none(),
        "nothing runs any more"
    );
}

/// `count` releases with notes of some length.
fn long_releases(count: usize) -> Vec<Value> {
    let notes =
        "Fixes a **bug** in `widgets` that a reader reported.\n\n- One\n- Two\n\n".repeat(12);
    (0..count)
        .map(|index| {
            let none = json!({ "totalCount": 0, "nodes": [] });
            release(&format!("v{index}"), "Widgets", Some(&notes), none)
        })
        .collect()
}

/// The Releases screen with `releases`, drawn until nothing moves.
fn releases_open(
    releases: Vec<Value>,
    cx: &mut TestAppContext,
) -> (TestApp, Entity<ReleasesScreen>, &mut VisualTestContext) {
    let repo = TestRepo::script("write a.txt one\ncommit First");
    repo.git(&["remote", "add", "origin", ORIGIN]);
    let exchanges = [
        viewer(),
        probe("W/\"r1\""),
        releases_page(None, releases, Some("C1")),
    ];
    let (app, _, cx) = open_app(Some(repo), &exchanges, None, cx);
    cx.simulate_resize(size(px(1280.), px(800.)));
    sign_in(cx);
    cx.run_until_parked();
    cx.dispatch_action(lycoris_app::releases::Show);
    settle(cx);
    deliver_frames(cx);
    let screen = releases_screen(&app, cx);
    drawn_by_a_frame(&screen, cx);
    (app, screen, cx)
}

/// How many releases one more frame draws.
fn drawn_by_a_frame(screen: &Entity<ReleasesScreen>, cx: &mut VisualTestContext) -> usize {
    let before = screen.read_with(cx, |screen, _| screen.releases_drawn());
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    screen.read_with(cx, |screen, _| screen.releases_drawn()) - before
}

/// Where the button under the last release is: it moves when the height of any release does.
fn list_end(cx: &mut VisualTestContext) -> Pixels {
    cx.debug_bounds("releases-older").expect("a button").top()
}

/// Hovering, scrolling and moving the cursor redraw the releases near the view, not every one
/// listed, and leaving the others out moves nothing.
#[gpui::test]
fn a_frame_draws_only_the_releases_near_the_view(cx: &mut TestAppContext) {
    let (_app, screen, cx) = releases_open(long_releases(20), cx);
    let drawn = drawn_by_a_frame(&screen, cx);
    assert!((1..=5).contains(&drawn), "{drawn} of 20 releases drawn");
    assert_eq!(deliver_frames(cx), 0, "a settled list asks for no frame");
    let end = list_end(cx);

    // Another width wraps the notes anew: every release is drawn once more, then few again.
    cx.simulate_resize(size(px(1000.), px(800.)));
    cx.run_until_parked();
    cx.simulate_resize(size(px(1280.), px(800.)));
    cx.run_until_parked();
    let before = screen.read_with(cx, |screen, _| screen.releases_drawn());
    deliver_frames(cx);
    let all = screen.read_with(cx, |screen, _| screen.releases_drawn()) - before;
    assert!(all >= 20, "a new width draws every release, not {all}");
    assert_eq!(list_end(cx), end, "the list is as long as it was");
    assert!(drawn_by_a_frame(&screen, cx) <= 5);
    assert_eq!(list_end(cx), end, "leaving releases out moves nothing");

    // The cursor jumps to releases that were not drawn.
    for (index, head) in [
        "release-head-0",
        "release-head-1",
        "release-head-2",
        "release-head-3",
    ]
    .into_iter()
    .enumerate()
    {
        cx.simulate_keystrokes("down");
        cx.run_until_parked();
        assert_eq!(
            screen.read_with(cx, |screen, _| screen.cursor()),
            Some(index)
        );
        let head = cx.debug_bounds(head).expect("the release under the cursor");
        assert!(head.top() > px(0.) && head.bottom() < px(200.), "{head:?}");
    }
    assert!(drawn_by_a_frame(&screen, cx) <= 5);
}

/// A window made taller at once, by more than the screenful kept drawn around the view, shows
/// releases down to its end and no blank place.
#[gpui::test]
fn a_taller_window_shows_releases_down_to_its_end(cx: &mut TestAppContext) {
    let (_app, screen, cx) = releases_open(long_releases(20), cx);
    cx.simulate_resize(size(px(1280.), px(400.)));
    cx.run_until_parked();
    deliver_frames(cx);
    drawn_by_a_frame(&screen, cx);
    cx.simulate_resize(size(px(1280.), px(3000.)));
    cx.run_until_parked();
    deliver_frames(cx);
    let bottom = (0..20)
        .map_while(|index| cx.debug_bounds(format!("release-{index}").leak()))
        .map(|release| release.bottom())
        .last()
        .expect("the first release is drawn");
    assert!(bottom >= px(2950.), "drawn down to {bottom} of 3000px");
}

/// Presses `key` until the cursor is on release `last`, and checks at every step that the
/// release under it is on screen.
fn walk_to(last: usize, key: &str, screen: &Entity<ReleasesScreen>, cx: &mut VisualTestContext) {
    while screen.read_with(cx, |screen, _| screen.cursor()) != Some(last) {
        let before = screen.read_with(cx, |screen, _| screen.cursor());
        cx.simulate_keystrokes(key);
        cx.run_until_parked();
        let cursor = screen.read_with(cx, |screen, _| screen.cursor());
        assert_ne!(cursor, before, "{key} moves the cursor");
        let index = cursor.expect("a key puts the cursor somewhere");
        let head = cx
            .debug_bounds(format!("release-head-{index}").leak())
            .unwrap_or_else(|| panic!("release {index} is not drawn"));
        assert!(
            head.top() > px(0.) && head.bottom() < px(800.),
            "release {index} is at {head:?}"
        );
    }
}

/// The arrow keys reach every release, also those no frame has drawn lately, and a section
/// opened in a release's notes is still open after a trip to the end of the list.
#[gpui::test]
fn the_keyboard_reaches_every_release_and_an_opened_section_stays_open(cx: &mut TestAppContext) {
    let mut releases = long_releases(20);
    let folded = "<details>\n<summary>More</summary>\n\n## Inside\n\nText.\n\n</details>";
    releases[0]["description"] = folded.into();
    let (_app, screen, cx) = releases_open(releases, cx);
    let notes = |cx: &mut VisualTestContext| {
        cx.debug_bounds("release-notes-0-document")
            .expect("the notes")
    };
    let closed = notes(cx);
    cx.simulate_click(closed.origin + point(px(6.), px(8.)), Modifiers::none());
    cx.run_until_parked();
    let open = notes(cx).size.height;
    assert!(open > closed.size.height, "a click opens it");

    walk_to(19, "down", &screen, cx);
    drawn_by_a_frame(&screen, cx);
    assert!(
        cx.debug_bounds("release-head-1").is_none(),
        "a plain release far from the view is left out"
    );
    assert!(
        cx.debug_bounds("release-head-0").is_some(),
        "the one with a section is not"
    );
    walk_to(0, "up", &screen, cx);
    assert_eq!(notes(cx).size.height, open, "still open");
}

/// Goes to `screen` and returns its view.
fn open_screen<V: 'static>(app: &TestApp, screen: Screen, cx: &mut VisualTestContext) -> Entity<V> {
    app.shell.update_in(cx, |shell, window, cx| {
        shell.navigate(screen, window, cx);
    });
    cx.run_until_parked();
    app.shell
        .read_with(cx, |shell, _| shell.screen_view(screen))
        .and_then(|view| view.downcast::<V>().ok())
        .expect("the screen was built")
}

/// Moves the pointer down `rows` rows from (`x`, `y`), one frame each.
fn hover_down(x: f32, y: f32, rows: usize, cx: &mut VisualTestContext) {
    let row = cx.update(|_, cx| cx.theme().density().list_row_height());
    for index in 0..rows {
        let at = point(px(x), px(y) + row * index);
        cx.simulate_mouse_move(at, None, Modifiers::none());
        cx.run_until_parked();
    }
}

/// The diff is the costliest part of a frame, so a frame about the list beside it draws the
/// diff's last frame again; a change to the diff, its settings or the theme renders it.
#[gpui::test]
fn a_frame_about_the_file_list_does_not_draw_the_diff_again(cx: &mut TestAppContext) {
    let mut script = "write a.txt a\ncommit First\n".to_owned();
    for index in 0..20 {
        writeln!(script, "write f{index:02}.txt one\\ntwo").unwrap();
    }
    let (app, cx) = TestApp::with_repo(&script, cx);
    cx.simulate_resize(size(px(1440.), px(900.)));
    let changes = open_screen::<Changes>(&app, Screen::Changes, cx);
    cx.simulate_keystrokes("down");
    cx.run_until_parked();
    let pane = changes.read_with(cx, |changes, _| changes.diff_pane().clone());
    let diff = pane.read_with(cx, |pane, _| pane.view().clone());
    let drawn = |cx: &mut VisualTestContext| diff.read_with(cx, |diff, _| diff.times_drawn());
    assert!(drawn(cx) > 0, "the diff is on screen");

    // The first move after a key redraws the whole window: focus rings give way to hover.
    hover_down(400., 180., 1, cx);
    let frames = count_frames(&app, cx);
    let before = drawn(cx);
    hover_down(400., 200., 8, cx);
    assert!(frames.get() >= 8, "each row lights up: {}", frames.get());
    assert_eq!(
        drawn(cx) - before,
        0,
        "diffs drawn for {} frames",
        frames.get()
    );

    for (what, change) in [
        (
            "the theme",
            (|settings| settings.appearance.theme = ThemeSetting::Light) as fn(&mut Settings),
        ),
        ("the code size", |settings| {
            settings.appearance.code_size += 1.;
        }),
        ("line wrapping", |settings| {
            settings.diff.wrap = !settings.diff.wrap;
        }),
    ] {
        let before = drawn(cx);
        let settings = app_state(cx, |state, _| state.settings.clone());
        settings.update(cx, |settings, cx| settings.update(change, cx));
        cx.run_until_parked();
        assert!(drawn(cx) > before, "{what} redraws the diff");
    }
}

/// What moves inside the diff still moves although its frames are reused: the scrollbar fades
/// out in a frame each, and afterwards the diff is left alone again.
#[gpui::test]
fn the_scrollbar_of_a_diff_fades_although_its_frames_are_reused(cx: &mut TestAppContext) {
    let lines = "line\\n".repeat(400);
    let (app, cx) = TestApp::with_repo(
        &format!("write a.txt a\ncommit First\nwrite b.txt {lines}\n"),
        cx,
    );
    cx.simulate_resize(size(px(1440.), px(900.)));
    let changes = open_screen::<Changes>(&app, Screen::Changes, cx);
    cx.simulate_keystrokes("down");
    cx.run_until_parked();
    let pane = changes.read_with(cx, |changes, _| changes.diff_pane().clone());
    let diff = pane.read_with(cx, |pane, _| pane.view().clone());
    // Frames of a 60 Hz display for `ms`, and how many of them drew the diff.
    let run = |ms: u64, cx: &mut VisualTestContext| {
        let before = diff.read_with(cx, |diff, _| diff.times_drawn());
        for _ in 0..ms / 16 {
            cx.executor().advance_clock(Duration::from_millis(16));
            cx.update(Window::simulate_next_frame);
            cx.run_until_parked();
        }
        diff.read_with(cx, |diff, _| diff.times_drawn()) - before
    };
    run(1_600, cx);
    let rows = diff.read_with(cx, |diff, _| diff.drawn_rows());
    cx.simulate_event(ScrollEvent {
        position: point(px(1_000.), px(500.)),
        delta: ScrollDelta::Pixels(point(px(0.), px(-300.))),
        ..Default::default()
    });
    cx.run_until_parked();
    let scrolled = diff.read_with(cx, |diff, _| diff.drawn_rows());
    assert!(scrolled.start > rows.start, "{rows:?} then {scrolled:?}");
    assert!(run(640, cx) <= 1, "the bar only waits to fade");
    let fading = run(480, cx);
    assert!((8..=16).contains(&fading), "{fading} frames of the fade");
    assert_eq!(run(800, cx), 0, "gone");
}

/// A commit's message, signature, files and diff arrive one after the other, each in a frame of
/// its own; the commit list beside them is drawn for the selection, not for each.
#[gpui::test]
fn a_commit_arriving_in_parts_does_not_draw_the_commit_list_for_each(cx: &mut TestAppContext) {
    let mut commits = String::new();
    for index in 0..30 {
        writeln!(commits, "write a.txt {index}\ncommit Commit {index}").unwrap();
    }
    let (app, cx) = TestApp::with_repo(&commits, cx);
    cx.simulate_resize(size(px(1440.), px(900.)));
    let history = open_screen::<HistoryScreen>(&app, Screen::History, cx);
    let drawn = |cx: &mut VisualTestContext| history.read_with(cx, HistoryScreen::list_times_drawn);
    let frames = count_frames(&app, cx);
    let before = drawn(cx);
    cx.simulate_keystrokes("down");
    cx.run_until_parked();
    let lists = drawn(cx) - before;
    println!("{lists} of {} frames drew the commit list", frames.get());
    assert!(lists >= 1, "the selection moved");
    assert!(
        lists < frames.get(),
        "{lists} of {} frames drew the commit list",
        frames.get()
    );

    hover_down(1_000., 280., 1, cx);
    let before = drawn(cx);
    hover_down(1_000., 300., 8, cx);
    assert_eq!(drawn(cx), before, "the pointer over the commit's files");
}

/// Lets the clock run again when the test ends, whatever its outcome.
struct Pinned;

impl Drop for Pinned {
    fn drop(&mut self) {
        lycoris_app::clock::pin(None);
    }
}

/// The commit list draws its last frame again until it is told of a change, and a clock tells
/// nobody. It looks at the clock itself, and an idle window still draws nothing.
#[gpui::test]
fn the_ages_in_the_commit_list_go_on_while_nothing_else_happens(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit First", cx);
    let committed: i64 = app
        .repo()
        .git(&["log", "-1", "--format=%at"])
        .trim()
        .parse()
        .unwrap();
    let _pinned = Pinned;
    lycoris_app::clock::pin(Some(committed + 20));
    let history = open_screen::<HistoryScreen>(&app, Screen::History, cx);
    let frames = count_frames(&app, cx);
    let ages =
        |cx: &mut VisualTestContext| history.read_with(cx, HistoryScreen::list_times_written);
    let half_a_minute = |cx: &mut VisualTestContext| {
        cx.executor().advance_clock(Duration::from_secs(30));
        cx.run_until_parked();
    };
    assert_eq!(ages(cx), ["now"]);
    for (later, age, drawn) in [
        (50, "now", 0),
        (80, "1m", 1),
        (110, "1m", 0),
        (140, "2m", 1),
    ] {
        frames.set(0);
        lycoris_app::clock::pin(Some(committed + later));
        half_a_minute(cx);
        assert_eq!(ages(cx), [age], "{later} seconds after the commit");
        assert_eq!(frames.get(), drawn, "{later} seconds after the commit");
    }

    // On another screen the list is not drawn, and does not ask for frames either.
    app.shell.update_in(cx, |shell, window, cx| {
        shell.navigate(Screen::Changes, window, cx);
    });
    cx.run_until_parked();
    half_a_minute(cx);
    lycoris_app::clock::pin(Some(committed + 7_200));
    half_a_minute(cx);
    frames.set(0);
    half_a_minute(cx);
    assert_eq!(frames.get(), 0);
}
