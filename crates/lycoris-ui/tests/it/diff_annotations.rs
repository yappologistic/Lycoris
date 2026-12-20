//! `DiffView` annotations on GPUI's test platform: blocks between lines (placed, measured,
//! remeasured), the long-diff behaviour they must not break (50,000 lines with 200 blocks
//! scroll without a layout jump), and line ranges picked on the numbers. Markers are drawn
//! and checked in colour on the screenshot page (`screens/diff_annotations.rs`).

use std::{fmt::Write as _, sync::Arc, time::Instant};

use gpui::{
    AppContext as _, Bounds, Context, Entity, InteractiveElement as _, IntoElement, Modifiers,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, Render, ScrollDelta,
    ScrollEvent, ScrollSource, Styled as _, TestAppContext, TouchPhase, VisualTestContext, Window,
    div, point, px, size,
};
use lycoris_diff::{FileDiff, parse};
use lycoris_ui::{
    Annotation, AnnotationId, DiffLayout, DiffView, DiffViewEvent, LineRef, MarkerTone,
};

use crate::support::{init, record_events};

/// A block standing in for a review thread: a box of a set height the test can change.
struct Note {
    id: AnnotationId,
    height: Pixels,
}

impl Render for Note {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        let id = self.id;
        div()
            .debug_selector(move || format!("note-{id}"))
            .w_full()
            .h(self.height)
    }
}

/// One hunk:
///
/// ```text
/// row 0  @@ −10,5 +10,5 @@
/// row 1    fn fetch() {          old 10  new 10
/// row 2  −     let a = 1;        old 11
/// row 3  −     let b = 2;        old 12
/// row 4  −     let c = 3;        old 13
/// row 5  +     let a = 10;               new 11
/// row 6  +     let b = 20;               new 12
/// row 7  +     let c = 30;               new 13
/// row 8    }                     old 14  new 14
/// ```
const SMALL: &str = "diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n\
@@ -10,5 +10,5 @@ impl Fetcher\n fn fetch() {\n-    let a = 1;\n-    let b = 2;\n-    let c = 3;\n\
+    let a = 10;\n+    let b = 20;\n+    let c = 30;\n }\n";

fn file(diff: &str) -> Arc<FileDiff> {
    Arc::new(parse(diff.as_bytes()).files.remove(0))
}

/// Lets background work land and paints, then delivers the next frame if the paint asked
/// for one and paints again.
fn draw(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    if cx.update(Window::simulate_next_frame) > 0 {
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
    }
}

/// A 1200×800 diff view showing `diff`, painted once.
fn setup<'a>(
    cx: &'a mut TestAppContext,
    diff: &str,
) -> (Entity<DiffView>, &'a mut VisualTestContext) {
    init(cx);
    let (view, cx) = cx.add_window_view(|_, cx| DiffView::new(cx));
    cx.simulate_resize(size(px(1200.), px(800.)));
    let diff = file(diff);
    view.update_in(cx, |view, window, cx| {
        view.set_file(diff, cx);
        window.focus(&gpui::Focusable::focus_handle(view, cx), cx);
    });
    draw(cx);
    (view, cx)
}

fn note(cx: &mut VisualTestContext, id: AnnotationId, height: f32) -> Entity<Note> {
    cx.update(|_, cx| {
        cx.new(|_| Note {
            id,
            height: px(height),
        })
    })
}

fn line_bounds(
    view: &Entity<DiffView>,
    cx: &mut VisualTestContext,
    line: LineRef,
) -> Bounds<Pixels> {
    view.read_with(cx, |view, _| view.line_bounds(line))
        .unwrap_or_else(|| panic!("{line:?} is not laid out"))
}

fn block_bounds(
    view: &Entity<DiffView>,
    cx: &mut VisualTestContext,
    id: AnnotationId,
) -> Bounds<Pixels> {
    view.read_with(cx, |view, _| view.annotation_bounds(id))
        .unwrap_or_else(|| panic!("block {id} is not laid out"))
}

#[gpui::test]
fn blocks_sit_below_their_lines_and_take_their_side_in_split(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx, SMALL);
    let rows_before = view.read_with(cx, |view, _| view.row_count());
    let added = note(cx, 1, 50.);
    let removed = note(cx, 2, 30.);
    let nowhere = note(cx, 3, 30.);
    view.update(cx, |view, cx| {
        view.set_annotations(
            vec![
                Annotation::block(1, LineRef::new(12), added),
                Annotation::block(2, LineRef::old(11), removed),
                Annotation::marker(4, LineRef::new(13), MarkerTone::Danger),
                Annotation::block(3, LineRef::new(99), nowhere),
            ],
            cx,
        );
    });
    draw(cx);
    view.read_with(cx, |view, _| {
        assert_eq!(view.row_count(), rows_before + 2, "two blocks placed");
        assert_eq!(
            view.unplaced_annotations(),
            [3],
            "line 99 is not in the diff"
        );
    });

    // The block row starts where its line ends, and the next line starts where it ends.
    let line = line_bounds(&view, cx, LineRef::new(12));
    let block = block_bounds(&view, cx, 1);
    assert_eq!(block.top(), line.bottom());
    assert_eq!(
        line_bounds(&view, cx, LineRef::new(13)).top(),
        block.bottom()
    );
    let inner = cx
        .debug_bounds("note-1")
        .expect("the block's view is drawn");
    assert_eq!(inner.size.height, px(50.));
    assert!(
        block.size.height > inner.size.height,
        "the row pads its block"
    );
    // Old line 11 is the first removed line: its block follows it.
    assert_eq!(
        block_bounds(&view, cx, 2).top(),
        line_bounds(&view, cx, LineRef::old(11)).bottom()
    );

    // Split layout: each block in its side's half.
    view.update(cx, |view, cx| view.set_layout(DiffLayout::Split, cx));
    draw(cx);
    let middle = px(600.);
    let old_note = cx.debug_bounds("note-2").expect("old-side block drawn");
    let new_note = cx.debug_bounds("note-1").expect("new-side block drawn");
    assert!(old_note.right() <= middle, "old block {old_note:?}");
    assert!(new_note.left() >= middle, "new block {new_note:?}");
}

#[gpui::test]
fn a_block_that_changes_height_is_measured_again(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx, SMALL);
    let block = note(cx, 1, 40.);
    view.update(cx, |view, cx| {
        view.set_annotations(
            vec![Annotation::block(1, LineRef::new(11), block.clone())],
            cx,
        );
    });
    draw(cx);
    let before = block_bounds(&view, cx, 1);
    block.update(cx, |note, cx| {
        note.height = px(120.);
        cx.notify();
    });
    draw(cx);
    let after = block_bounds(&view, cx, 1);
    assert_eq!(after.size.height - before.size.height, px(80.));
    assert_eq!(
        line_bounds(&view, cx, LineRef::new(12)).top(),
        after.bottom()
    );

    // Replacing the block's view under the same id measures the new one.
    let small = note(cx, 1, 10.);
    view.update(cx, |view, cx| {
        view.set_annotations(vec![Annotation::block(1, LineRef::new(11), small)], cx);
    });
    draw(cx);
    assert_eq!(
        block_bounds(&view, cx, 1).size.height - before.size.height,
        px(-30.)
    );
}

#[gpui::test]
fn a_block_that_grew_off_screen_does_not_jump_when_scrolled_back_to(cx: &mut TestAppContext) {
    let diff = file(&big_diff(400));
    init(cx);
    let (view, cx) = cx.add_window_view(|_, cx| DiffView::new(cx));
    cx.simulate_resize(size(px(1200.), px(800.)));
    view.update(cx, |view, cx| view.set_file(diff, cx));
    draw(cx);
    let block = note(cx, 1, 40.);
    view.update(cx, |view, cx| {
        view.set_annotations(
            vec![Annotation::block(1, LineRef::new(50), block.clone())],
            cx,
        );
    });
    draw(cx);
    // Measured on screen, then scrolled just above the viewport (into the list's overdraw,
    // where it keeps the height it was measured at).
    scroll(cx, 1_100.);
    assert!(view.read_with(cx, |view, _| view.line_bounds(LineRef::new(50)).is_none()));
    block.update(cx, |note, cx| {
        note.height = px(140.);
        cx.notify();
    });
    draw(cx);
    // Back up in small steps: each moves the content by exactly the step.
    let (mut tracked, mut top) = visible_line(&view, cx, 80);
    for _ in 0..30 {
        scroll(cx, -20.);
        let now = line_bounds(&view, cx, LineRef::new(tracked)).top();
        assert!(
            (now - top - px(20.)).abs() < px(0.5),
            "line {tracked} moved from {top:?} to {now:?} on a 20 px scroll"
        );
        if now > px(600.) {
            (tracked, top) = visible_line(&view, cx, tracked - 10);
        } else {
            top = now;
        }
    }
    assert_eq!(
        cx.debug_bounds("note-1").map(|bounds| bounds.size.height),
        Some(px(140.)),
        "the block is back on screen at its new height"
    );
}

/// A block drawn in the interface font: four interface sizes tall, like a thread's text.
struct UiNote;

impl Render for UiNote {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let size = lycoris_theme::ActiveTheme::theme(&**cx).typography.ui_size;
        div().w_full().h(px(size * 4.))
    }
}

/// A 400-line diff with an interface-font block every 40 lines, scrolled to its end.
fn ui_blocks_at_the_end(cx: &mut TestAppContext) -> (Entity<DiffView>, &mut VisualTestContext) {
    let diff = file(&big_diff(400));
    let (view, cx) = cx.add_window_view(|_, cx| DiffView::new(cx));
    cx.simulate_resize(size(px(1200.), px(800.)));
    view.update(cx, |view, cx| view.set_file(diff, cx));
    draw(cx);
    let blocks = (0..10_u64)
        .map(|k| {
            let entity = cx.update(|_, cx| cx.new(|_| UiNote));
            let line = u32::try_from(40 * k + 5).unwrap();
            Annotation::block(k, LineRef::new(line), entity)
        })
        .collect();
    view.update(cx, |view, cx| view.set_annotations(blocks, cx));
    draw(cx);
    view.update(cx, |view, cx| {
        view.go_to_line(400, cx);
    });
    draw(cx);
    (view, cx)
}

/// Installs the default theme with the interface size `ui_size`.
fn install_ui_size(cx: &mut gpui::App, ui_size: f32) {
    let mut theme = lycoris_theme::ActiveTheme::theme(cx).clone();
    theme.typography.ui_size = ui_size;
    cx.set_global(theme);
}

/// After a change of the interface size, no block off
/// screen keeps the height it was measured at with the old size. The view swept every block
/// at 13 px (52 px blocks) and sits at the end; at 16 px the blocks off screen count one line
/// each until drawn again, as in a view just opened, instead of 52 px. Before the fix the
/// diff grew (the blocks on screen grew to 64 px, the others kept 52).
#[gpui::test]
fn a_new_interface_size_lets_go_of_block_heights_measured_at_the_old_one(app: &mut TestAppContext) {
    init(app);
    app.update(|cx| install_ui_size(cx, 13.));
    let (view, cx) = ui_blocks_at_the_end(app);
    for line in (1..=400).step_by(20) {
        view.update(cx, |view, cx| {
            view.go_to_line(line, cx);
        });
        draw(cx);
    }
    view.update(cx, |view, cx| {
        view.go_to_line(400, cx);
    });
    draw(cx);
    let swept = view.read_with(cx, |view, _| view.content_height());
    cx.update(|window, cx| {
        install_ui_size(cx, 16.);
        window.refresh();
    });
    draw(cx);
    let after = view.read_with(cx, |view, _| view.content_height());
    let line = cx.update(|_, cx| {
        lycoris_theme::ActiveTheme::theme(cx)
            .typography
            .code_md()
            .line_height
    });
    // At least seven of the ten blocks are far above the viewport; each lets go of
    // 52 px − one line. The one or two on screen grow by 12 px each.
    let let_go = (px(52.) - line) * 7. - px(24.);
    assert!(
        after <= swept - let_go,
        "swept at 13 px {swept:?}, at 16 px {after:?}: off-screen blocks kept their old heights"
    );
}

/// A new file of `lines` lines in one hunk.
fn big_diff(lines: usize) -> String {
    let mut diff = format!(
        "diff --git a/big.rs b/big.rs\nnew file mode 100644\n--- /dev/null\n+++ b/big.rs\n@@ -0,0 +1,{lines} @@\n"
    );
    for line in 0..lines {
        writeln!(diff, "+    let value_{line} = compute({line}, \"text\");").unwrap();
    }
    diff
}

/// Scrolls the view by `pixels` (positive is down) with the wheel and paints, returning how
/// long the paint took.
fn scroll(cx: &mut VisualTestContext, pixels: f32) -> std::time::Duration {
    cx.simulate_event(ScrollEvent {
        position: point(px(600.), px(400.)),
        delta: ScrollDelta::Pixels(point(px(0.), px(-pixels))),
        modifiers: Modifiers::none(),
        touch_phase: TouchPhase::Moved,
        source: ScrollSource::default(),
    });
    timed_draw(cx)
}

/// Paints like [`draw`], returning how long the first paint took.
fn timed_draw(cx: &mut VisualTestContext) -> std::time::Duration {
    cx.run_until_parked();
    let started = Instant::now();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let took = started.elapsed();
    if cx.update(Window::simulate_next_frame) > 0 {
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
    }
    took
}

/// A new-side line wholly inside the 800 px viewport, searched near `near`.
fn visible_line(view: &Entity<DiffView>, cx: &mut VisualTestContext, near: u32) -> (u32, Pixels) {
    view.read_with(cx, |view, _| {
        (near.saturating_sub(60)..near + 60)
            .filter_map(|line| Some((line, view.line_bounds(LineRef::new(line))?)))
            .find(|(_, bounds)| bounds.top() >= px(100.) && bounds.bottom() <= px(700.))
            .map(|(line, bounds)| (line, bounds.top()))
    })
    .unwrap_or_else(|| panic!("no line near {near} is on screen"))
}

/// The block every 250 lines of the big diff: id `k` below new line `250 k + 125`, between
/// 40 and 200 px tall.
fn big_blocks(cx: &mut VisualTestContext, count: u64) -> Vec<(Entity<Note>, Annotation)> {
    (0..count)
        .map(|k| {
            #[expect(clippy::cast_precision_loss, reason = "small numbers")]
            let height = 40. + (k % 5) as f32 * 40.;
            let entity = note(cx, k, height);
            let line = u32::try_from(250 * k + 125).unwrap();
            let annotation = Annotation::block(k, LineRef::new(line), entity.clone())
                .with_marker(MarkerTone::Accent);
            (entity, annotation)
        })
        .collect()
}

#[gpui::test]
fn fifty_thousand_lines_with_200_blocks_scroll_without_a_layout_jump(cx: &mut TestAppContext) {
    let diff = file(&big_diff(50_000));
    init(cx);
    let (view, cx) = cx.add_window_view(|_, cx| DiffView::new(cx));
    cx.simulate_resize(size(px(1200.), px(800.)));
    view.update(cx, |view, cx| {
        view.set_file(diff, cx);
        view.load_collapsed(cx);
    });
    let first_paint = timed_draw(cx);
    println!("first paint of 50,000 lines: {first_paint:?}");
    // The paint alone lays out only what is in view (9 ms in a debug build when measured):
    // one 60 Hz frame in release, debug builds several times slower.
    let budget = if cfg!(debug_assertions) { 100 } else { 16 };
    assert!(
        first_paint.as_millis() <= budget,
        "first paint took {first_paint:?}"
    );
    let plain = view.read_with(cx, |view, _| view.row_count());
    let blocks = big_blocks(cx, 200);
    let annotations: Vec<Annotation> = blocks.iter().map(|(_, a)| a.clone()).collect();
    let started = Instant::now();
    view.update(cx, |view, cx| view.set_annotations(annotations.clone(), cx));
    println!(
        "placing 200 blocks in 50,000 lines: {:?}",
        started.elapsed()
    );
    // The frames after an annotation change lay out only what is in view, like any other.
    let mut slowest = timed_draw(cx);
    let total = view.read_with(cx, |view, _| view.row_count());
    assert_eq!(total, plain + 200, "one row per block");

    // Down in large steps: what is drawn stays the viewport's worth, and frames stay cheap.
    let at_top = view.read_with(cx, |view, _| view.drawn_rows()).len();
    for _ in 0..20 {
        slowest = slowest.max(scroll(cx, 5_000.));
        let drawn = view.read_with(cx, |view, _| view.drawn_rows());
        assert!(drawn.len() <= at_top + 15, "drew rows {drawn:?}");
    }

    // Jump to block 100's line, then wheel up in small steps through more than one block:
    // every step moves the content by exactly the step, though the blocks above were never
    // measured before (the overdraw measures each before it scrolls into view).
    view.update(cx, |view, cx| assert!(view.reveal_annotation(100, cx)));
    draw(cx);
    let (mut tracked, mut top) = visible_line(&view, cx, 25_125);
    let mut crossed = 0;
    for _ in 0..200 {
        slowest = slowest.max(scroll(cx, -60.));
        let now = line_bounds(&view, cx, LineRef::new(tracked)).top();
        assert!(
            (now - top - px(60.)).abs() < px(0.5),
            "line {tracked} moved from {top:?} to {now:?} on a 60 px scroll"
        );
        if now > px(600.) {
            (tracked, top) = visible_line(&view, cx, tracked - 20);
            crossed += 1;
        } else {
            top = now;
        }
    }
    assert!(crossed >= 10, "the walk went far enough up to cross blocks");
    let crossed_blocks = view.read_with(cx, |view, _| {
        (95..100)
            .filter(|&id| view.annotation_bounds(id).is_some())
            .count()
    });
    assert!(
        crossed_blocks >= 1 || tracked < 24_000,
        "scrolled through at least one block"
    );
    // Every block grows (above, in and below the viewport): the line on screen stays put.
    let (anchor, anchor_top) = visible_line(&view, cx, tracked);
    for (entity, _) in &blocks {
        entity.update(cx, |note, cx| {
            note.height += px(100.);
            cx.notify();
        });
    }
    slowest = slowest.max(timed_draw(cx));
    assert_eq!(
        line_bounds(&view, cx, LineRef::new(anchor)).top(),
        anchor_top,
        "growing blocks moved line {anchor}"
    );

    // Blocks come and go above the viewport, and one below: the line stays put.
    let mut changed: Vec<Annotation> = annotations
        .iter()
        .filter(|a| !(10..20).contains(&a.id()))
        .cloned()
        .collect();
    for k in 0..10_u64 {
        let line = u32::try_from(250 * k + 200).unwrap();
        changed.push(Annotation::block(
            1_000 + k,
            LineRef::new(line),
            note(cx, 1_000 + k, 80.),
        ));
    }
    changed.push(Annotation::block(
        2_000,
        LineRef::new(49_990),
        note(cx, 2_000, 80.),
    ));
    view.update(cx, |view, cx| view.set_annotations(changed, cx));
    slowest = slowest.max(timed_draw(cx));
    assert_eq!(view.read_with(cx, |view, _| view.row_count()), total + 1);
    assert_eq!(
        line_bounds(&view, cx, LineRef::new(anchor)).top(),
        anchor_top,
        "splicing blocks moved line {anchor}"
    );

    println!("slowest frame over 50,000 lines with 200 blocks: {slowest:?}");
    // The speed budget asks for 8.3 ms per frame in a release build; debug builds are several times
    // slower. The headless platform draws no pixels, so this bounds the view's own work.
    let budget = if cfg!(debug_assertions) { 50.0 } else { 8.3 };
    assert!(
        slowest.as_secs_f64() * 1_000. <= budget,
        "a frame took {slowest:?}"
    );
}

/// Where the number column of `side` is in the row of `line`: inside the old column at the
/// left, or inside the new column after it (the columns are at least 44 px wide).
fn number_at(
    view: &Entity<DiffView>,
    cx: &mut VisualTestContext,
    line: LineRef,
    old_column: bool,
) -> Point<Pixels> {
    let bounds = line_bounds(view, cx, line);
    let x = if old_column { px(10.) } else { px(60.) };
    point(bounds.left() + x, bounds.center().y)
}

fn press(cx: &mut VisualTestContext, at: Point<Pixels>, shift: bool) {
    let modifiers = if shift {
        Modifiers::shift()
    } else {
        Modifiers::none()
    };
    cx.simulate_event(MouseDownEvent {
        button: MouseButton::Left,
        position: at,
        modifiers,
        click_count: 1,
        first_mouse: false,
    });
}

fn release(cx: &mut VisualTestContext, at: Point<Pixels>) {
    cx.simulate_event(MouseUpEvent {
        button: MouseButton::Left,
        position: at,
        modifiers: Modifiers::none(),
        click_count: 1,
    });
    draw(cx);
}

fn drag_to(cx: &mut VisualTestContext, at: Point<Pixels>) {
    cx.simulate_event(MouseMoveEvent {
        position: at,
        pressed_button: Some(MouseButton::Left),
        modifiers: Modifiers::none(),
    });
}

fn picked(start: LineRef, end: LineRef) -> DiffViewEvent {
    DiffViewEvent::LinesSelected { start, end }
}

#[gpui::test]
fn dragging_over_line_numbers_picks_a_range_within_the_hunk(cx: &mut TestAppContext) {
    let two_hunks = format!("{SMALL}@@ -40,2 +40,2 @@ fn next\n-old\n+new\n context\n");
    let (view, cx) = setup(cx, &two_hunks);
    view.update(cx, |view, cx| view.set_range_selection(true, cx));
    draw(cx);
    let events = record_events::<_, DiffViewEvent>(&view, cx);

    // New 11 to new 13 on the new column.
    let from = number_at(&view, cx, LineRef::new(11), false);
    press(cx, from, false);
    let to = number_at(&view, cx, LineRef::new(13), false);
    drag_to(cx, to);
    release(cx, to);
    assert_eq!(
        *events.borrow(),
        [picked(LineRef::new(11), LineRef::new(13))]
    );
    view.read_with(cx, |view, _| {
        assert_eq!(
            view.line_range(),
            Some((LineRef::new(11), LineRef::new(13)))
        );
        assert!(
            view.text_selection().is_none(),
            "the numbers do not select text"
        );
    });

    // From a removed line to an added line: the start is on the old side.
    events.borrow_mut().clear();
    let from = number_at(&view, cx, LineRef::old(12), true);
    press(cx, from, false);
    let to = number_at(&view, cx, LineRef::new(12), false);
    drag_to(cx, to);
    release(cx, to);
    assert_eq!(
        *events.borrow(),
        [picked(LineRef::old(12), LineRef::new(12))]
    );

    // A drag into the next hunk stops at this hunk's last line (the closing brace).
    events.borrow_mut().clear();
    let from = number_at(&view, cx, LineRef::new(13), false);
    press(cx, from, false);
    let into_next = number_at(&view, cx, LineRef::new(40), false);
    drag_to(cx, into_next);
    release(cx, into_next);
    assert_eq!(
        *events.borrow(),
        [picked(LineRef::new(13), LineRef::new(14))]
    );

    // Shift+press extends the last range; a click on a context line's old number picks it
    // on the old side.
    events.borrow_mut().clear();
    let shift_to = number_at(&view, cx, LineRef::new(11), false);
    press(cx, shift_to, true);
    release(cx, shift_to);
    assert_eq!(
        *events.borrow(),
        [picked(LineRef::new(11), LineRef::new(13))]
    );
    events.borrow_mut().clear();
    let context = number_at(&view, cx, LineRef::old(10), true);
    press(cx, context, false);
    release(cx, context);
    assert_eq!(
        *events.borrow(),
        [picked(LineRef::old(10), LineRef::old(10))]
    );

    view.update(cx, DiffView::clear_line_range);
    assert_eq!(view.read_with(cx, |view, _| view.line_range()), None);
}

#[gpui::test]
fn shift_arrows_extend_a_range_and_the_keyboard_picks_it(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx, SMALL);
    view.update(cx, |view, cx| view.set_range_selection(true, cx));
    draw(cx);
    let events = record_events::<_, DiffViewEvent>(&view, cx);
    // Down to row 5 (new 11), then two lines further with Shift.
    cx.simulate_keystrokes("down down down down down shift-down shift-down");
    draw(cx);
    view.update(cx, |view, cx| assert!(view.select_cursor_lines(cx)));
    assert_eq!(
        *events.borrow(),
        [picked(LineRef::new(11), LineRef::new(13))]
    );

    // Without range selection the keyboard still picks the cursor's line.
    events.borrow_mut().clear();
    view.update(cx, |view, cx| {
        view.set_range_selection(false, cx);
    });
    cx.simulate_keystrokes("up");
    draw(cx);
    view.update(cx, |view, cx| assert!(view.select_cursor_lines(cx)));
    assert_eq!(
        *events.borrow(),
        [picked(LineRef::new(12), LineRef::new(12))],
        "a single line from the cursor"
    );
}
