//! Stutter in long conversations: what scrolling a long
//! timeline shapes, and how long its frames take.
//!
//! - **Guard:** scrolling back through rows already drawn shapes none of their text again:
//!   their lines are held across frames (`conversation::keep_shaped`). Counted with a text
//!   system that counts every line it shapes, so the guard is deterministic, not timed.
//! - **Measurement** (ignored, prints): every frame while T3 Code's #7152 opens and is
//!   scrolled through to its end and back, in 700 px steps, with the real text system. Run
//!   it at opt-level 2 for the budget (16 ms, 8.3 ms stretch):
//!   `CARGO_PROFILE_DEV_OPT_LEVEL=2 cargo test -p lycoris-app --test it -- --ignored
//!   --nocapture stutter_of_7152`.

use std::borrow::Cow;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use gpui::{
    AppContext as _, Bounds, DevicePixels, Entity, Font, FontId, FontMetrics, FontRun, GlyphId,
    LineLayout, Pixels, PlatformTextSystem, RenderGlyphParams, Size, TestAppContext,
    TestDispatcher, TextRenderingMode, VisualTestContext, Window, px, size,
};
use gpui_wgpu::CosmicTextSystem;
use lycoris_app::conversation::{Timeline, TimelineItems};
use lycoris_github::TimelineItem;
use parking_lot::Mutex;

use crate::timeline_speed::{Host, comment, repo, t3code_7152};

/// The real text system, counting the lines it shapes and timing shaping and glyph
/// rasterizing (the measurement splits each frame's time with it).
pub(crate) struct CountingText {
    inner: CosmicTextSystem,
    shaped: AtomicUsize,
    /// Every text shaped, in order.
    texts: Mutex<Vec<String>>,
    /// Nanoseconds spent shaping.
    shaping: AtomicU64,
    /// Nanoseconds spent rasterizing glyphs and finding their raster bounds (the bounds are
    /// most of it: about 0.1 ms per new glyph and subpixel position at opt-level 2).
    rasterizing: AtomicU64,
}

impl CountingText {
    pub(crate) fn new() -> Arc<CountingText> {
        Arc::new(CountingText {
            inner: CosmicTextSystem::new_without_system_fonts(lycoris_assets::UI_FONT_FAMILY),
            shaped: AtomicUsize::new(0),
            texts: Mutex::default(),
            shaping: AtomicU64::new(0),
            rasterizing: AtomicU64::new(0),
        })
    }

    pub(crate) fn shaped(&self) -> usize {
        self.shaped.load(Ordering::Relaxed)
    }

    /// The texts shaped since `count` were (see [`Self::shaped`]).
    pub(crate) fn shaped_since(&self, count: usize) -> Vec<String> {
        self.texts.lock().get(count..).unwrap_or_default().to_vec()
    }

    /// Milliseconds spent shaping and rasterizing so far.
    #[expect(
        clippy::cast_precision_loss,
        reason = "nanoseconds of one test run: far below f64's exact range"
    )]
    fn spent(&self) -> (f64, f64) {
        let ms = |nanos: &AtomicU64| nanos.load(Ordering::Relaxed) as f64 / 1e6;
        (ms(&self.shaping), ms(&self.rasterizing))
    }
}

/// Runs `f`, adding the nanoseconds it took to `total`.
fn timed<T>(total: &AtomicU64, f: impl FnOnce() -> T) -> T {
    let at = Instant::now();
    let value = f();
    let nanos = u64::try_from(at.elapsed().as_nanos()).unwrap_or(u64::MAX);
    total.fetch_add(nanos, Ordering::Relaxed);
    value
}

impl PlatformTextSystem for CountingText {
    fn add_fonts(&self, fonts: Vec<Cow<'static, [u8]>>) -> anyhow::Result<()> {
        self.inner.add_fonts(fonts)
    }

    fn all_font_names(&self) -> Vec<String> {
        self.inner.all_font_names()
    }

    fn font_id(&self, descriptor: &Font) -> anyhow::Result<FontId> {
        self.inner.font_id(descriptor)
    }

    fn font_metrics(&self, font_id: FontId) -> FontMetrics {
        self.inner.font_metrics(font_id)
    }

    fn typographic_bounds(
        &self,
        font_id: FontId,
        glyph_id: GlyphId,
    ) -> anyhow::Result<Bounds<f32>> {
        self.inner.typographic_bounds(font_id, glyph_id)
    }

    fn advance(&self, font_id: FontId, glyph_id: GlyphId) -> anyhow::Result<Size<f32>> {
        self.inner.advance(font_id, glyph_id)
    }

    fn glyph_for_char(&self, font_id: FontId, ch: char) -> Option<GlyphId> {
        self.inner.glyph_for_char(font_id, ch)
    }

    fn glyph_raster_bounds(
        &self,
        params: &RenderGlyphParams,
    ) -> anyhow::Result<Bounds<DevicePixels>> {
        timed(&self.rasterizing, || self.inner.glyph_raster_bounds(params))
    }

    fn rasterize_glyph(
        &self,
        params: &RenderGlyphParams,
        raster_bounds: Bounds<DevicePixels>,
    ) -> anyhow::Result<(Size<DevicePixels>, Vec<u8>)> {
        timed(&self.rasterizing, || {
            self.inner.rasterize_glyph(params, raster_bounds)
        })
    }

    fn layout_line(&self, text: &str, font_size: Pixels, runs: &[FontRun]) -> LineLayout {
        self.shaped.fetch_add(1, Ordering::Relaxed);
        self.texts.lock().push(text.to_owned());
        timed(&self.shaping, || {
            self.inner.layout_line(text, font_size, runs)
        })
    }

    fn recommended_rendering_mode(&self, font_id: FontId, font_size: Pixels) -> TextRenderingMode {
        self.inner.recommended_rendering_mode(font_id, font_size)
    }
}

/// An app drawing with `text`, on a test dispatcher the caller can drive by hand.
pub(crate) fn app_with(text: Arc<CountingText>) -> (TestAppContext, TestDispatcher) {
    let dispatcher = TestDispatcher::new(0);
    let app = TestAppContext::build_with_text_system(dispatcher.clone(), None, text);
    (app, dispatcher)
}

/// A timeline of `description` and `items` in a `width` × 900 window, its bodies parsed.
pub(crate) fn timeline_of(
    description: lycoris_github::Comment,
    items: Vec<TimelineItem>,
    width: f32,
    app: &mut TestAppContext,
) -> (Entity<Timeline>, &mut VisualTestContext) {
    app.update(|cx| crate::support::init_app(None, cx));
    let (host, cx) = app.add_window_view(|window, cx| Host {
        timeline: cx.new(|cx| Timeline::new(repo(), window, cx)),
    });
    cx.simulate_resize(size(px(width), px(900.)));
    let timeline = host.read_with(cx, |host, _| host.timeline.clone());
    timeline.update(cx, |timeline, cx| {
        timeline.set_content(description, TimelineItems::owned(items), cx);
    });
    (timeline, cx)
}

/// Scrolls the timeline by `dy` (negative: down) with a wheel event and draws the frame it
/// dirtied, in one update, as a window's input and then its vsync would.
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
}

/// Whether the timeline is scrolled to its end (`down`) or its top: its last row's bottom,
/// or its first row's top, is drawn inside the 900 px window.
fn at_edge(timeline: &Entity<Timeline>, cx: &mut VisualTestContext, down: bool) -> bool {
    let row = if down {
        timeline.read_with(cx, |timeline, _| timeline.shown_row_count()) - 1
    } else {
        0
    };
    // Debug selectors are looked up by `&'static str`; a test leaks a few short names.
    let selector: &'static str = format!("timeline-row-{row}").leak();
    cx.debug_bounds(selector).is_some_and(|bounds| {
        if down {
            bounds.bottom() <= px(901.)
        } else {
            bounds.top() >= px(-1.)
        }
    })
}

/// A body with the blocks bot reviews are made of: a heading, paragraphs with inline styles
/// and links, a list, a code block and a table.
pub(crate) fn body(index: usize) -> String {
    format!(
        "### Finding {index}\n\n\
         Paragraph {index}: the **handler** keeps `state` across calls, see \
         [the docs](https://example.com/docs/{index}) and the note below.\n\n\
         - first point of {index}\n- second point, with *emphasis*\n\n\
         ```rust\nfn handler_{index}(state: &mut State) -> Result<()> {{\n    \
         state.apply()?;\n    Ok(())\n}}\n```\n\n\
         | File | Lines |\n|---|---|\n| src/handler_{index}.rs | {index} |\n"
    )
}

#[test]
fn scrolling_back_through_drawn_rows_shapes_none_of_their_text() {
    let text = CountingText::new();
    let (mut app, _) = app_with(text.clone());
    let items = (0..40)
        .map(|index| TimelineItem::Comment(comment(&format!("IC_{index}"), &body(index))))
        .collect();
    let (timeline, cx) = timeline_of(comment("PR_1", &body(1000)), items, 1000., &mut app);
    cx.run_until_parked();

    // Down to the end: every row is measured and drawn once.
    let mut steps = 0;
    while !at_edge(&timeline, cx, true) {
        scroll(cx, -700.);
        steps += 1;
        assert!(steps < 100, "the timeline ends");
    }
    assert!(
        steps > 5,
        "the timeline is several screens long ({steps} steps)"
    );

    // Back to the top, every row having been drawn before: nothing is shaped again.
    let shaped_before = text.shaped();
    for _ in 0..steps {
        scroll(cx, 700.);
    }
    assert!(at_edge(&timeline, cx, false), "back at the top");
    assert_eq!(
        text.shaped_since(shaped_before),
        Vec::<String>::new(),
        "rows drawn before keep their shaped lines"
    );
}

#[test]
fn rows_below_the_screen_are_shaped_before_they_scroll_in_and_then_nothing_wakes() {
    let text = CountingText::new();
    let (mut app, _) = app_with(text.clone());
    let items = (0..40)
        .map(|index| TimelineItem::Comment(comment(&format!("IC_{index}"), &body(index))))
        .collect();
    let (timeline, cx) = timeline_of(comment("PR_1", &body(1000)), items, 1000., &mut app);
    cx.run_until_parked();
    let frames = settle(cx);
    assert!(
        frames > 0,
        "the rows below were laid out in frames of their own"
    );
    let ahead = timeline.read_with(cx, |timeline, _| timeline.rows_laid_out_ahead());
    assert!(ahead > 0, "rows below the screen were laid out ahead");
    assert_eq!(
        cx.update(Window::simulate_next_frame),
        0,
        "once they are, nothing asks for a frame"
    );

    // A screen down: every row coming into view was laid out ahead.
    let rows_before = timeline.read_with(cx, |timeline, _| timeline.rows_drawn());
    let shaped_before = text.shaped();
    let ahead_before = timeline.read_with(cx, |timeline, _| timeline.rows_laid_out_ahead());
    scroll(cx, -700.);
    assert!(
        timeline.read_with(cx, |timeline, _| timeline.rows_drawn()) > rows_before,
        "the step drew rows"
    );
    assert_eq!(
        timeline.read_with(cx, |timeline, _| timeline.rows_laid_out_ahead()),
        ahead_before,
        "the scroll's own frame lays out nothing ahead: it has work of its own"
    );
    assert_eq!(
        text.shaped_since(shaped_before),
        Vec::<String>::new(),
        "rows laid out ahead scroll in without shaping"
    );
    settle(cx);
    assert_eq!(
        cx.update(Window::simulate_next_frame),
        0,
        "after the step, nothing asks for a frame once the new rows are laid out"
    );
}

/// Formats frame times over 1 ms as one line.
fn show(took: &[f64]) -> String {
    took.iter()
        .filter(|ms| **ms > 1.)
        .map(|ms| format!("{ms:.1}"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// The slowest, the median, and how many are over 16 and over 8.3 ms.
fn summary(took: &[f64]) -> String {
    let mut sorted = took.to_vec();
    sorted.sort_by(f64::total_cmp);
    let max = sorted.last().copied().unwrap_or_default();
    let median = sorted.get(sorted.len() / 2).copied().unwrap_or_default();
    let over = |budget: f64| took.iter().filter(|ms| **ms > budget).count();
    format!(
        "{} frames: max {max:.1} ms, median {median:.1} ms, {} over 16 ms, {} over 8.3 ms",
        took.len(),
        over(16.),
        over(8.3)
    )
}

/// Scrolls by `dy` until the timeline stops moving, timing each step's frame (and any
/// foreground task it left), and returns the times.
fn scroll_through(
    timeline: &Entity<Timeline>,
    text: &CountingText,
    dispatcher: &TestDispatcher,
    cx: &mut VisualTestContext,
    dy: f32,
) -> Vec<f64> {
    let mut took = Vec::new();
    for step in 0..400 {
        let rows_before = timeline.read_with(cx, |timeline, _| timeline.rows_drawn());
        let shaped_before = text.shaped();
        let (shaping_before, rasterizing_before) = text.spent();
        let at = Instant::now();
        scroll(cx, dy);
        let ms = at.elapsed().as_secs_f64() * 1000.;
        let rows = timeline.read_with(cx, |timeline, _| timeline.rows_drawn()) - rows_before;
        let shaped = text.shaped() - shaped_before;
        let (shaping, rasterizing) = text.spent();
        let (shaping, rasterizing) = (shaping - shaping_before, rasterizing - rasterizing_before);
        let (mut after, _) = drain(dispatcher);
        let ahead_before = timeline.read_with(cx, |timeline, _| timeline.rows_laid_out_ahead());
        let idle = idle_frames(cx, dispatcher);
        let ahead =
            timeline.read_with(cx, |timeline, _| timeline.rows_laid_out_ahead()) - ahead_before;
        println!(
            "  step {step}: {ms:.1} ms ({rows} rows, {shaped} lines shaped in {shaping:.1} ms, \
             glyph rasters and bounds {rasterizing:.1} ms){}; idle frames {} ({ahead} rows ahead)",
            if after.is_empty() {
                String::new()
            } else {
                format!(", then {}", show(&after))
            },
            idle.iter()
                .map(|ms| format!("{ms:.1}"))
                .collect::<Vec<_>>()
                .join(" ")
        );
        took.push(ms);
        took.append(&mut after);
        took.extend(idle);
        if at_edge(timeline, cx, dy < 0.) {
            break;
        }
    }
    took
}

/// A frame at 60 Hz.
const FRAME: Duration = Duration::from_micros(16_667);

/// The most frames a display delivers between two 700 px scroll steps in the measurement:
/// about 67 ms at 60 Hz, a fast wheel or fling.
const IDLE_FRAMES: usize = 4;

/// Delivers the frames a display would between two scroll steps (at most [`IDLE_FRAMES`],
/// fewer when nothing waits for one) and returns how long each took, its drawing included.
fn idle_frames(cx: &mut VisualTestContext, dispatcher: &TestDispatcher) -> Vec<f64> {
    let mut took = Vec::new();
    for _ in 0..IDLE_FRAMES {
        cx.executor().advance_clock(FRAME);
        let at = Instant::now();
        let waiting = cx.update(Window::simulate_next_frame);
        drain(dispatcher);
        if waiting == 0 {
            break;
        }
        took.push(at.elapsed().as_secs_f64() * 1000.);
    }
    took
}

/// Delivers frames until nothing waits for one (the clock moving a frame each time, so
/// animations such as the scrollbar's fade end), and returns how many were delivered.
pub(crate) fn settle(cx: &mut VisualTestContext) -> usize {
    let mut frames = 0;
    loop {
        cx.executor().advance_clock(FRAME);
        if cx.update(Window::simulate_next_frame) == 0 {
            break;
        }
        cx.run_until_parked();
        frames += 1;
        assert!(frames < 1000, "the timeline settles");
    }
    cx.run_until_parked();
    frames
}

/// Runs the foreground until parked, timing each foreground task (an update and the frame
/// it draws) and the background tasks together, in ms.
fn drain(dispatcher: &TestDispatcher) -> (Vec<f64>, f64) {
    let scheduler = dispatcher.scheduler().clone();
    let mut foreground = Vec::new();
    let mut background = 0.;
    loop {
        let (waiting, in_background) = scheduler.pending_task_counts();
        let at = Instant::now();
        if in_background > 0 {
            scheduler.tick_background_only();
            background += at.elapsed().as_secs_f64() * 1000.;
            continue;
        }
        if !scheduler.tick() {
            break;
        }
        if waiting > 0 {
            foreground.push(at.elapsed().as_secs_f64() * 1000.);
        }
    }
    (foreground, background)
}

/// Every frame while #7152 opens and is scrolled to its end and back in 700 px steps, then
/// down again; prints them with a summary per phase. With `read_first`, every frame asked
/// for after the first screen is delivered (and measured) before the first scroll.
fn measure_7152(read_first: bool) {
    let text = CountingText::new();
    let (mut app, dispatcher) = app_with(text.clone());
    let (description, items) = t3code_7152();
    let (timeline, cx) = timeline_of(description, items, 1000., &mut app);
    let mut opening = Vec::new();
    let (tasks, parsing) = drain(&dispatcher);
    println!("the bodies parsed off the UI thread in {parsing:.0} ms");
    opening.extend(tasks);
    opening.extend(idle_frames(cx, &dispatcher));
    if read_first {
        // The top read before the first scroll: the frames asked for until nothing asks.
        loop {
            cx.executor().advance_clock(FRAME);
            let at = Instant::now();
            if cx.update(Window::simulate_next_frame) == 0 {
                break;
            }
            drain(&dispatcher);
            opening.push(at.elapsed().as_secs_f64() * 1000.);
            assert!(opening.len() < 1000, "the timeline settles");
        }
    }
    println!("opening, tasks over 1 ms: {}", show(&opening));
    let (shaping, rasterizing) = text.spent();
    println!(
        "opening: {}; {} lines shaped in {shaping:.1} ms, glyph rasters and bounds {rasterizing:.1} ms",
        summary(&opening),
        text.shaped()
    );
    let rows = timeline.read_with(cx, |timeline, _| timeline.row_count());
    println!("{rows} rows");
    for (phase, dy) in [("down", -700.), ("up", 700.), ("down again", -700.)] {
        println!("{phase}:");
        let took = scroll_through(&timeline, &text, &dispatcher, cx, dy);
        println!("{phase}: {}", summary(&took));
    }
}

/// [`measure_7152`] scrolled right after the first screen (four frames between steps).
#[test]
#[ignore = "measurement: frame times of #7152's timeline; prints them"]
fn stutter_of_7152() {
    measure_7152(false);
}

/// [`measure_7152`] with the top read first: every frame asked for after the first screen
/// is delivered before the first scroll.
#[test]
#[ignore = "measurement: frame times of #7152's timeline; prints them"]
fn stutter_of_7152_read_first() {
    measure_7152(true);
}
