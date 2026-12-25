//! How much is drawn, and how often: work the user cannot see is counted, not timed.

use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    AppContext as _, Context, Entity, IntoElement, Modifiers, Pixels, Render, TestAppContext,
    VisualTestContext, Window, div, point, px, size,
};
use lycoris_app::StatusSlot;
use lycoris_app::releases::ReleasesScreen;
use lycoris_app::task_center::TaskIndicator;
use lycoris_git::Progress;
use lycoris_state::{JobKind, TaskState};
use lycoris_testkit::TestRepo;
use serde_json::{Value, json};

use crate::blame::settle;
use crate::code::{release, releases_page, releases_screen};
use crate::pull_requests::ORIGIN;
use crate::release_editor::probe;
use crate::repositories::{open_app, sign_in, viewer};
use crate::support::{TestApp, app_state};
use crate::timeline_speed::deliver_frames;

/// An empty view that counts how often it is drawn. No view is cached, so one in the status
/// bar counts the frames of the whole window.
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
