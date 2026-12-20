//! Dragging commits in History, with simulated mouse input and git as the oracle:
//! a drop between rows moves, a drop onto a row squashes, one Undo restores either, a drop
//! across a merge or onto pushed history is refused with its reason and runs no git, the
//! list scrolls at its edges and stops, Esc cancels, and nothing keeps running after.
//!
//! Drop places come from row index × row height, so the tests aim at rows the
//! same way: the rows area's top, the list's `py_1` inset, then 32 px per row.
//!
//! Git runs with the fixture's home, whose `.gitconfig` gets a `trace2.normalTarget`: every
//! git process the app starts writes a `start` line there, which is how the tests see that a
//! drag move or a refused drop starts none.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gpui::{
    Bounds, Entity, Modifiers, MouseButton, MouseMoveEvent, MouseUpEvent, Pixels, PlatformInput,
    Point, TestAppContext, VisualTestContext, point, px,
};
use lycoris_app::Screen;
use lycoris_app::history::{HistoryScreen, Show};
use lycoris_git::Oid;
use lycoris_testkit::TestRepo;

use crate::history::large_repository;
use crate::operations::last_toast;
use crate::support::TestApp;

/// Four commits on `main`, each adding a file: `c0` to `c3` (rows: c3, c2, c1, c0).
const FOUR: &str = "write a.txt zero
commit c0
write b.txt one
commit c1
write c.txt two
commit c2
write d.txt three
commit c3";

/// The list's `py_1` above the first row.
const INSET: f32 = 4.;
/// `metrics::HISTORY_ROW_HEIGHT`.
const ROW: f32 = 32.;

/// Shows the History screen and returns its view.
fn open(app: &TestApp, cx: &mut VisualTestContext) -> Entity<HistoryScreen> {
    cx.dispatch_action(Show);
    cx.run_until_parked();
    app.shell
        .read_with(cx, |shell, _| shell.screen_view(Screen::History))
        .expect("the screen was built")
        .downcast::<HistoryScreen>()
        .expect("a history screen")
}

/// `git log` subjects from HEAD down.
fn subjects(app: &TestApp) -> Vec<String> {
    app.repo()
        .git(&["log", "--format=%s"])
        .lines()
        .map(str::to_owned)
        .collect()
}

fn oid(app: &TestApp, rev: &str) -> Oid {
    app.repo().rev_parse(rev).parse().unwrap()
}

/// Where the rows are drawn, after a fresh frame.
fn rows_area(cx: &mut VisualTestContext) -> Bounds<Pixels> {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    cx.debug_bounds("history-rows-area")
        .expect("the history rows are drawn")
}

/// A point `fraction` of the way down row `row` (0 its top edge, 1 its bottom edge).
fn at_row(area: Bounds<Pixels>, row: usize, fraction: f32) -> Point<Pixels> {
    #[expect(clippy::cast_precision_loss, reason = "a handful of rows")]
    let rows = row as f32 + fraction;
    point(area.center().x, area.top() + px(INSET + ROW * rows))
}

/// The line above `row`: inside the top eighth of the row.
fn line_above(area: Bounds<Pixels>, row: usize) -> Point<Pixels> {
    at_row(area, row, 0.1)
}

/// The middle of `row`, where a drop squashes onto it.
fn onto(area: Bounds<Pixels>, row: usize) -> Point<Pixels> {
    at_row(area, row, 0.5)
}

/// Presses on `from` and moves past GPUI's drag threshold: the drag starts (no place yet).
fn start_drag(from: Point<Pixels>, cx: &mut VisualTestContext) {
    cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        from + point(px(0.), px(6.)),
        MouseButton::Left,
        Modifiers::none(),
    );
}

/// Moves the dragging pointer to `to`.
fn drag_to(to: Point<Pixels>, cx: &mut VisualTestContext) {
    cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::none());
}

/// Moves the dragging pointer to `to` and draws the frame, without running any task the move
/// left behind: what the user sees in that frame.
fn drag_frame(to: Point<Pixels>, cx: &mut VisualTestContext) {
    cx.update(|window, cx| {
        window.dispatch_event(
            PlatformInput::MouseMove(MouseMoveEvent {
                position: to,
                pressed_button: Some(MouseButton::Left),
                modifiers: Modifiers::none(),
            }),
            cx,
        );
    });
}

/// Releases the button at `at` without running any task the drop started.
fn release_now(at: Point<Pixels>, cx: &mut VisualTestContext) {
    cx.update(|window, cx| {
        window.dispatch_event(
            PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left,
                position: at,
                modifiers: Modifiers::none(),
                click_count: 1,
            }),
            cx,
        );
    });
}

/// Releases the button at `at` and lets everything it started finish.
fn release(at: Point<Pixels>, cx: &mut VisualTestContext) {
    cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
}

fn press(keys: &str, cx: &mut VisualTestContext) {
    cx.simulate_keystrokes(keys);
    cx.run_until_parked();
}

/// Makes every git process run with `repo`'s home log its start to a file, and returns the
/// file. The app runs git with that home.
fn trace_git(repo: &TestRepo) -> PathBuf {
    let log = repo.home().join("git-trace.log");
    let config = repo.home().join(".gitconfig");
    let mut text = std::fs::read_to_string(&config).unwrap();
    let _ = write!(text, "[trace2]\n\tnormalTarget = {}\n", log.display());
    std::fs::write(&config, text).unwrap();
    log
}

/// How many git processes have started since [`trace_git`].
fn git_started(log: &Path) -> usize {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .filter(|line| line.contains(" start "))
        .count()
}

#[gpui::test]
fn dropping_between_rows_moves_the_commit_and_one_undo_restores(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(FOUR, cx);
    let history = open(&app, cx);
    let before = app.repo().rev_parse("HEAD");
    let c3 = oid(&app, "HEAD");
    let area = rows_area(cx);

    // c3 (row 0) goes below c2: the line above row 2.
    start_drag(onto(area, 0), cx);
    drag_to(line_above(area, 2), cx);
    assert_eq!(
        history.read_with(cx, HistoryScreen::drop_target),
        Some((2, false))
    );
    assert_eq!(history.read_with(cx, HistoryScreen::drop_refusal), None);
    release_now(line_above(area, 2), cx);

    // The drop's frame shows the new order; git has not run yet.
    let shown = history.read_with(cx, HistoryScreen::shown_commits);
    assert_eq!(
        shown,
        [
            oid(&app, "HEAD~1"),
            c3,
            oid(&app, "HEAD~2"),
            oid(&app, "HEAD~3")
        ],
        "the new order is drawn at once"
    );
    assert_eq!(
        app.repo().rev_parse("HEAD"),
        before,
        "the rewrite runs as a job"
    );
    assert_eq!(history.read_with(cx, HistoryScreen::drop_target), None);

    cx.run_until_parked();
    assert_eq!(subjects(&app), ["c2", "c3", "c1", "c0"]);
    let moved = history.read_with(cx, HistoryScreen::selected_commits);
    assert_eq!(
        moved,
        [oid(&app, "HEAD~1")],
        "the moved commit stays selected"
    );
    assert_eq!(
        history.read_with(cx, HistoryScreen::shown_commits),
        history.read_with(cx, HistoryScreen::loaded_commits),
        "the rewritten history replaced the preview"
    );

    press("ctrl-z", cx);
    assert_eq!(app.repo().rev_parse("HEAD"), before, "one Undo restores it");
    assert_eq!(subjects(&app), ["c3", "c2", "c1", "c0"]);
}

#[gpui::test]
fn dragging_a_commit_up_moves_it_above_the_row(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(FOUR, cx);
    let _history = open(&app, cx);
    let area = rows_area(cx);

    // c1 (row 2) goes above c3: the line above row 0.
    start_drag(onto(area, 2), cx);
    drag_to(line_above(area, 0), cx);
    release(line_above(area, 0), cx);

    assert_eq!(subjects(&app), ["c1", "c3", "c2", "c0"]);
}

#[gpui::test]
fn dropping_onto_a_row_squashes_into_it_and_one_undo_restores(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(FOUR, cx);
    let history = open(&app, cx);
    let before = app.repo().rev_parse("HEAD");
    let area = rows_area(cx);

    // c3 onto c1: the squash editor opens with both messages, c1's first.
    start_drag(onto(area, 0), cx);
    drag_to(onto(area, 2), cx);
    assert_eq!(
        history.read_with(cx, HistoryScreen::drop_target),
        Some((2, true))
    );
    release(onto(area, 2), cx);
    assert!(history.read_with(cx, HistoryScreen::is_editing_message));
    assert_eq!(
        app.repo().rev_parse("HEAD"),
        before,
        "nothing runs before the message"
    );

    press("ctrl-enter", cx);
    assert_eq!(subjects(&app), ["c2", "c1", "c0"]);
    let message = app.repo().git(&["log", "-1", "--format=%B", "HEAD~1"]);
    assert!(
        message.starts_with("c1") && message.contains("c3"),
        "c1's message, then c3's: {message:?}"
    );
    assert!(
        app.repo().path().join("d.txt").exists(),
        "c3's change is kept"
    );
    assert_eq!(
        app.repo()
            .git(&["show", "--format=", "--name-only", "HEAD~1"])
            .trim(),
        "b.txt\nd.txt",
        "the squashed commit holds both changes"
    );

    press("ctrl-z", cx);
    assert_eq!(app.repo().rev_parse("HEAD"), before, "one Undo restores it");
}

#[gpui::test]
fn a_drop_across_a_merge_is_refused_with_its_reason_and_runs_no_git(cx: &mut TestAppContext) {
    let repo = TestRepo::script(
        "write a.txt zero
         commit c0
         write b.txt one
         commit c1
         branch topic
         switch topic
         write t.txt topic
         commit on topic
         switch main
         write m.txt main
         commit on main
         merge --no-ff topic
         write z.txt last
         commit after",
    );
    let trace = trace_git(&repo);
    let (app, cx) = TestApp::with(repo, cx);
    let history = open(&app, cx);
    let before = app.repo().rev_parse("HEAD");
    let area = rows_area(cx);
    let started = git_started(&trace);

    // "after" (row 0) below the merge (row 1): the line above row 2.
    start_drag(onto(area, 0), cx);
    drag_to(line_above(area, 2), cx);
    assert_eq!(
        history.read_with(cx, HistoryScreen::drop_refusal),
        Some("Can't move commits across a merge")
    );
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("drag-drop-hint Can't move commits across a merge")
            .is_some(),
        "the reason shows at the drop line"
    );
    assert!(cx.debug_bounds("drag-drop-line refused").is_some());
    release(line_above(area, 2), cx);

    // Counted before the test's own git below.
    assert_eq!(
        git_started(&trace),
        started,
        "no git ran for the drag or the drop"
    );
    assert_eq!(app.repo().rev_parse("HEAD"), before, "nothing changed");
    assert!(
        last_toast(cx).is_none(),
        "the reason showed while dragging; no toast"
    );
    assert_eq!(
        history.read_with(cx, HistoryScreen::shown_commits),
        history.read_with(cx, HistoryScreen::loaded_commits),
        "the list is as it was"
    );
}

#[gpui::test]
fn a_drop_onto_pushed_history_is_refused_with_its_reason(cx: &mut TestAppContext) {
    let origin = TestRepo::script(FOUR);
    let repo = TestRepo::clone_of(&origin);
    std::fs::write(repo.path().join("e.txt"), "local\n").unwrap();
    repo.git(&["add", "e.txt"]);
    repo.git(&["commit", "-m", "local"]);
    let (app, cx) = TestApp::with(repo, cx);
    let history = open(&app, cx);
    let before = app.repo().rev_parse("HEAD");
    let area = rows_area(cx);

    // The unpushed "local" (row 0) below c2 (row 2) would rewrite the pushed c3 and c2.
    start_drag(onto(area, 0), cx);
    drag_to(line_above(area, 3), cx);
    let refusal = history.read_with(cx, HistoryScreen::drop_refusal);
    release(line_above(area, 3), cx);

    assert_eq!(
        refusal,
        Some("Pushed commits aren't rewritten by dragging; use the menu, which asks first")
    );
    assert_eq!(app.repo().rev_parse("HEAD"), before, "nothing changed");
    assert!(app.shell.read_with(cx, |shell, _| shell.dialog().is_none()));
}

#[gpui::test]
fn esc_cancels_a_drag_and_nothing_drops(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(FOUR, cx);
    let history = open(&app, cx);
    let before = app.repo().rev_parse("HEAD");
    let area = rows_area(cx);

    start_drag(onto(area, 0), cx);
    drag_to(line_above(area, 3), cx);
    assert!(history.read_with(cx, HistoryScreen::drop_target).is_some());
    press("escape", cx);
    assert_eq!(history.read_with(cx, HistoryScreen::drop_target), None);
    release(line_above(area, 3), cx);

    assert_eq!(app.repo().rev_parse("HEAD"), before, "nothing dropped");
    assert!(
        app.shell
            .read_with(cx, |shell, _| shell.screen() == Screen::History),
        "Esc cancelled the drag, not the screen"
    );
}

/// Ticks of the autoscroll timer (16 ms each).
fn autoscroll_ticks(ticks: u32, cx: &mut VisualTestContext) {
    for _ in 0..ticks {
        cx.executor().advance_clock(Duration::from_millis(16));
        cx.run_until_parked();
    }
}

#[gpui::test]
fn dragging_to_the_bottom_edge_of_a_long_list_scrolls_and_leaving_it_stops(
    cx: &mut TestAppContext,
) {
    let (app, cx) = TestApp::with(large_repository(10_000), cx);
    let history = open(&app, cx);
    let area = rows_area(cx);
    let bottom_band = point(area.center().x, area.bottom() - px(4.));

    start_drag(onto(area, 0), cx);
    drag_to(bottom_band, cx);
    assert!(history.read_with(cx, HistoryScreen::is_drag_autoscrolling));
    autoscroll_ticks(10, cx);
    let scrolled = history.read_with(cx, HistoryScreen::list_scroll_top);
    assert!(scrolled > px(100.), "ten ticks scroll down: {scrolled:?}");
    let (row, _) = history
        .read_with(cx, HistoryScreen::drop_target)
        .expect("a place under the pointer");
    assert!(
        row > 10,
        "the place follows the rows scrolling under the pointer: {row}"
    );

    // Back to the middle: the next tick stops the timer and the list stays.
    drag_to(area.center(), cx);
    autoscroll_ticks(1, cx);
    assert!(!history.read_with(cx, HistoryScreen::is_drag_autoscrolling));
    let stopped = history.read_with(cx, HistoryScreen::list_scroll_top);
    autoscroll_ticks(10, cx);
    assert_eq!(
        history.read_with(cx, HistoryScreen::list_scroll_top),
        stopped
    );

    press("escape", cx);
    release(area.center(), cx);
}

/// Counts the frames the window draws: a status-bar slot view the shell draws in every frame.
struct FrameProbe(std::rc::Rc<std::cell::Cell<usize>>);

impl gpui::Render for FrameProbe {
    fn render(
        &mut self,
        _: &mut gpui::Window,
        _: &mut gpui::Context<'_, Self>,
    ) -> impl gpui::IntoElement {
        self.0.set(self.0.get() + 1);
        gpui::div()
    }
}

/// Puts a [`FrameProbe`] in the status bar and returns its count.
fn count_frames(app: &TestApp, cx: &mut VisualTestContext) -> std::rc::Rc<std::cell::Cell<usize>> {
    let frames = std::rc::Rc::new(std::cell::Cell::new(0));
    let probe =
        cx.update(|_, cx| gpui::AppContext::new(cx, |_| FrameProbe(std::rc::Rc::clone(&frames))));
    app.shell.update(cx, |shell, cx| {
        shell.set_status_slot(lycoris_app::StatusSlot::RateLimit, Some(probe.into()), cx);
    });
    cx.run_until_parked();
    frames
}

/// The autoscroll timer goes with the drop. Dropped while it runs, nothing ticks after:
/// the window draws no frame and the list does not move while the app idles.
#[gpui::test]
fn after_a_drop_no_timer_runs_and_the_idle_window_draws_nothing(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with(large_repository(10_000), cx);
    let history = open(&app, cx);
    let frames = count_frames(&app, cx);
    let area = rows_area(cx);
    let bottom_band = point(area.center().x, area.bottom() - px(4.));

    start_drag(onto(area, 0), cx);
    drag_to(bottom_band, cx);
    assert!(history.read_with(cx, HistoryScreen::is_drag_autoscrolling));
    release_now(bottom_band, cx);

    assert!(
        !history.read_with(cx, HistoryScreen::is_drag_autoscrolling),
        "the drop stops the timer"
    );
    cx.run_until_parked();
    let scrolled = history.read_with(cx, HistoryScreen::list_scroll_top);
    frames.set(0);
    autoscroll_ticks(60, cx);
    assert_eq!(
        frames.get(),
        0,
        "an idle window draws no frame after the drop"
    );
    assert_eq!(
        history.read_with(cx, HistoryScreen::list_scroll_top),
        scrolled
    );
}

/// A drag move over a 100k-commit history runs no git and is drawn within the
/// frame budget (8.3 ms in an optimized build; debug builds get the headroom the other frame
/// guards give them).
#[gpui::test]
fn drag_moves_over_a_100k_history_run_no_git_and_fit_the_frame_budget(cx: &mut TestAppContext) {
    let repo = large_repository(100_000);
    let trace = trace_git(&repo);
    let (app, cx) = TestApp::with(repo, cx);
    let history = open(&app, cx);
    let area = rows_area(cx);
    let started = git_started(&trace);
    // Git also runs in process: any read of the repository installs a new snapshot.
    let model = crate::support::active_model(cx).expect("a repository is open");
    let snapshot = model.read_with(cx, |model, _| model.snapshot().cloned());

    start_drag(onto(area, 0), cx);
    let mut took = Vec::new();
    // Down the rows and back, a few pixels at a time, as a pointer moves, staying out of the
    // edge bands.
    let steps = (0..120).chain((0..120).rev());
    for step in steps {
        #[expect(clippy::cast_precision_loss, reason = "a few hundred steps")]
        let y = area.top() + px(48. + 3. * step as f32);
        let to = point(area.center().x, y.min(area.bottom() - px(48.)));
        let begun = Instant::now();
        drag_frame(to, cx);
        took.push(begun.elapsed());
    }
    // Whatever the moves started runs before git is counted.
    cx.run_until_parked();
    let place = history.read_with(cx, HistoryScreen::drop_target);
    assert_eq!(git_started(&trace), started, "a drag move runs no git");
    let unread = model.read_with(cx, |model, _| match (model.snapshot(), snapshot.as_ref()) {
        (Some(now), Some(before)) => std::sync::Arc::ptr_eq(now, before),
        (now, before) => now.is_none() && before.is_none(),
    });
    assert!(unread, "a drag move reads nothing from the repository");
    press("escape", cx);
    cx.simulate_mouse_up(area.center(), MouseButton::Left, Modifiers::none());
    cx.run_until_parked();

    assert!(place.is_some(), "the drag was over the rows");
    took.sort();
    let slowest = took.last().copied().unwrap_or_default();
    let median = took[took.len() / 2];
    eprintln!("drag frames over 100k commits: median {median:?}, slowest {slowest:?}");
    let budget = if cfg!(debug_assertions) {
        Duration::from_millis(50)
    } else {
        Duration::from_micros(8_300)
    };
    assert!(
        median <= budget,
        "drag frames: median {median:?}, slowest {slowest:?}"
    );
    assert!(
        slowest <= budget * 2,
        "drag frames: median {median:?}, slowest {slowest:?}"
    );
}

/// The plan list's rows are `metrics::ROW_HEIGHT` each, from the list's top.
const EDITOR_ROW: f32 = 28.;

/// Opens the rebase editor above `base` (a revision) and returns it.
fn open_editor(
    app: &TestApp,
    base: &str,
    cx: &mut VisualTestContext,
) -> Entity<lycoris_app::rebase_editor::RebaseEditor> {
    cx.dispatch_action(lycoris_app::rebase_editor::Open {
        base: lycoris_app::rebase_editor::EditBase::Above(app.repo().rev_parse(base)),
    });
    cx.run_until_parked();
    crate::operations::dialog::<lycoris_app::rebase_editor::RebaseEditor>(app, cx)
        .expect("the rebase editor opens")
}

/// A point `fraction` of the way down the editor's screen row `row`.
fn at_editor_row(cx: &mut VisualTestContext, row: usize, fraction: f32) -> Point<Pixels> {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let list = cx
        .debug_bounds("rebase-list")
        .expect("the plan list is drawn");
    #[expect(clippy::cast_precision_loss, reason = "a handful of rows")]
    let rows = row as f32 + fraction;
    point(list.center().x, list.top() + px(EDITOR_ROW * rows))
}

/// Drags the editor's screen row `from` to `to` (a fraction into a row) and drops it.
fn editor_drag(from: usize, to: (usize, f32), cx: &mut VisualTestContext) {
    let start = at_editor_row(cx, from, 0.5);
    let end = at_editor_row(cx, to.0, to.1);
    start_drag(start, cx);
    drag_to(end, cx);
    release(end, cx);
}

#[gpui::test]
fn a_rebase_editor_drag_plans_what_the_keys_plan(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(FOUR, cx);
    let _history = open(&app, cx);

    // Keys: c1 (row 0) down twice.
    let editor = open_editor(&app, "HEAD~3", cx);
    press("alt-down alt-down", cx);
    let keyed = editor.read_with(cx, |editor, _| editor.plan().clone());
    press("escape", cx);

    // Drag: c1 to the line under the last row.
    let editor = open_editor(&app, "HEAD~3", cx);
    editor_drag(0, (2, 0.9), cx);
    let dragged = editor.read_with(cx, |editor, _| editor.plan().clone());
    assert_eq!(dragged, keyed, "the same plan");
    assert_eq!(
        editor.read_with(cx, |editor, _| editor.selected()),
        2,
        "the moved commit stays selected"
    );
    let summaries: Vec<String> = dragged
        .items
        .iter()
        .map(|item| item.summary.to_string())
        .collect();
    assert_eq!(summaries, ["c2", "c3", "c1"]);

    // A drop onto the row above plans what S plans on the row.
    press("escape", cx);
    let editor = open_editor(&app, "HEAD~3", cx);
    press("down down s", cx);
    let keyed = editor.read_with(cx, |editor, _| editor.plan().clone());
    press("escape", cx);
    let editor = open_editor(&app, "HEAD~3", cx);
    editor_drag(2, (1, 0.5), cx);
    assert_eq!(
        editor.read_with(cx, |editor, _| editor.plan().clone()),
        keyed
    );

    // Started, the dragged plan rewrites the branch.
    press("ctrl-enter", cx);
    assert_eq!(subjects(&app), ["c2", "c1", "c0"]);
}

#[gpui::test]
fn esc_cancels_a_rebase_editor_drag_and_keeps_the_dialog(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(FOUR, cx);
    let _history = open(&app, cx);
    let editor = open_editor(&app, "HEAD~3", cx);
    let before = editor.read_with(cx, |editor, _| editor.plan().clone());

    start_drag(at_editor_row(cx, 0, 0.5), cx);
    drag_to(at_editor_row(cx, 2, 0.9), cx);
    assert_eq!(
        editor.read_with(cx, |editor, _| editor.drop_target()),
        Some((3, false))
    );
    press("escape", cx);
    assert_eq!(editor.read_with(cx, |editor, _| editor.drop_target()), None);
    release(at_editor_row(cx, 2, 0.9), cx);

    assert!(
        crate::operations::dialog::<lycoris_app::rebase_editor::RebaseEditor>(&app, cx).is_some(),
        "Esc cancelled the drag, not the dialog"
    );
    assert_eq!(
        editor.read_with(cx, |editor, _| editor.plan().clone()),
        before
    );
}

/// A commit row at Compact density (`Density::commit_row_height`).
const COMPACT_ROW: f32 = 28.;

/// Drop places follow the density in force: at Compact the rows are shorter, and a drop on
/// the line above row 3 as drawn there lands there (at the default 32 px it would be the
/// middle of row 2, a squash).
#[gpui::test]
fn at_compact_density_a_drop_lands_on_the_line_drawn_there(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(FOUR, cx);
    let history = open(&app, cx);
    cx.update(|_, cx| {
        let settings = lycoris_app::AppState::global(cx).settings.clone();
        settings.update(cx, |settings, cx| {
            settings.update(
                |settings| settings.appearance.density = lycoris_store::DensitySetting::Compact,
                cx,
            );
        });
    });
    cx.run_until_parked();
    let area = rows_area(cx);
    let at = |row: f32| point(area.center().x, area.top() + px(INSET + COMPACT_ROW * row));

    // c3 (row 0) goes below c1: the line above row 3.
    start_drag(at(0.5), cx);
    drag_to(at(3.1), cx);
    assert_eq!(
        history.read_with(cx, HistoryScreen::drop_target),
        Some((3, false))
    );
    release(at(3.1), cx);
    assert_eq!(subjects(&app), ["c2", "c1", "c3", "c0"]);
}
