//! The conversation timeline's scrollbar: shown at rest while the timeline overflows, its
//! thumb drags the timeline and a press on its track pages there, it spans about the whole
//! timeline before the rows are drawn (their heights estimated), and a drag frame lays out
//! only the rows it shows (nothing ahead of them, no row it does not draw).

use std::sync::Arc;

use gpui::{
    AppContext as _, Bounds, Entity, HeadlessAppContext, Modifiers, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, PlatformInput, Point, TestAppContext, VisualTestContext,
    point, px, size,
};
use lycoris_app::conversation::{Timeline, TimelineItems};
use lycoris_github::TimelineItem;
use lycoris_store::{Paths, Settings, ThemeSetting};
use lycoris_theme::{ActiveTheme as _, Assets, Colors, metrics};

use crate::screens::{can_render, matches, pixel, save};
use crate::support::test_services;
use crate::timeline_speed::{Host, comment, repo};
use crate::timeline_stutter::{CountingText, app_with, body, settle, timeline_of};

/// A timeline of `count` comments with bot-review-like bodies, in a 1000 × 900 window.
fn long_timeline(
    count: usize,
    app: &mut TestAppContext,
) -> (Entity<Timeline>, &mut VisualTestContext) {
    let items = (0..count)
        .map(|index| TimelineItem::Comment(comment(&format!("IC_{index}"), &body(index))))
        .collect();
    let (timeline, cx) = timeline_of(comment("PR_1", &body(1000)), items, 1000., app);
    cx.run_until_parked();
    settle(cx);
    (timeline, cx)
}

/// Dispatches `input` and draws the frame it dirtied, as a window's input and then its vsync
/// would.
fn send(cx: &mut VisualTestContext, input: PlatformInput) {
    cx.update(|window, cx| {
        window.dispatch_event(input, cx);
    });
}

fn press(cx: &mut VisualTestContext, at: Point<Pixels>) {
    send(
        cx,
        PlatformInput::MouseDown(MouseDownEvent {
            button: MouseButton::Left,
            position: at,
            modifiers: Modifiers::default(),
            click_count: 1,
            first_mouse: false,
        }),
    );
}

fn drag_to(cx: &mut VisualTestContext, at: Point<Pixels>) {
    send(
        cx,
        PlatformInput::MouseMove(MouseMoveEvent {
            position: at,
            pressed_button: Some(MouseButton::Left),
            modifiers: Modifiers::default(),
        }),
    );
}

fn release(cx: &mut VisualTestContext, at: Point<Pixels>) {
    send(
        cx,
        PlatformInput::MouseUp(MouseUpEvent {
            button: MouseButton::Left,
            position: at,
            modifiers: Modifiers::default(),
            click_count: 1,
        }),
    );
}

/// The scrollbar's bounds: it is drawn before any scroll.
fn scrollbar(cx: &mut VisualTestContext) -> Bounds<Pixels> {
    cx.debug_bounds("timeline-scrollbar")
        .expect("a timeline taller than its window draws a scrollbar, before any scroll")
}

fn offset(timeline: &Entity<Timeline>, cx: &mut VisualTestContext) -> Pixels {
    timeline.read_with(cx, |timeline, _| timeline.scroll_offset())
}

fn extent(timeline: &Entity<Timeline>, cx: &mut VisualTestContext) -> Pixels {
    timeline.read_with(cx, |timeline, _| timeline.scroll_extent())
}

#[test]
fn the_thumb_drags_the_timeline_and_a_press_on_the_track_pages_there() {
    let (mut app, _) = app_with(CountingText::new());
    let (timeline, cx) = long_timeline(60, &mut app);
    let bar = scrollbar(cx);
    assert_eq!(
        offset(&timeline, cx),
        px(0.),
        "the timeline opens at its top"
    );

    // The thumb sits at the top of the track: grab it and pull it down.
    let x = bar.center().x;
    let grab = point(x, bar.top() + metrics::SCROLLBAR_INSET + px(4.));
    press(cx, grab);
    let mut last = px(0.);
    for step in 1..=10_u8 {
        drag_to(cx, point(x, grab.y + px(20. * f32::from(step))));
        let now = offset(&timeline, cx);
        assert!(
            now > last,
            "step {step}: the timeline follows the thumb down ({now:?})"
        );
        last = now;
    }
    release(cx, point(x, grab.y + px(200.)));
    assert!(
        last < extent(&timeline, cx) / 2.,
        "200 px of thumb travel is not the whole timeline ({last:?})"
    );

    // A press near the bottom of the track: the thumb jumps under it, near the end.
    let near_end = point(x, bar.bottom() - metrics::SCROLLBAR_INSET - px(2.));
    press(cx, near_end);
    release(cx, near_end);
    let (paged, all) = (offset(&timeline, cx), extent(&timeline, cx));
    assert!(
        paged > all * 0.8,
        "the press pages to the end ({paged:?} of {all:?})"
    );
}

#[test]
fn the_scrollbar_spans_about_the_whole_timeline_before_its_rows_are_drawn() {
    let (mut app, _) = app_with(CountingText::new());
    let (timeline, cx) = long_timeline(60, &mut app);
    let estimated = extent(&timeline, cx);

    // Wheel to the end: every row is drawn and measured.
    let bar = scrollbar(cx);
    let near_end = point(
        bar.center().x,
        bar.bottom() - metrics::SCROLLBAR_INSET - px(2.),
    );
    for _ in 0..200 {
        send(
            cx,
            PlatformInput::Scroll(gpui::ScrollEvent {
                position: point(px(500.), px(450.)),
                delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-700.))),
                ..Default::default()
            }),
        );
        if offset(&timeline, cx) >= extent(&timeline, cx) - px(1.) {
            break;
        }
    }
    let measured = extent(&timeline, cx);
    let ratio = estimated / measured;
    assert!(
        (0.6..=1.6).contains(&ratio),
        "the estimate before any row was drawn ({estimated:?}) is near the measured height \
         ({measured:?}): the thumb does not shrink and jump as rows are drawn"
    );
    // The thumb still works at the end.
    press(cx, near_end);
    release(cx, near_end);
}

#[test]
fn a_thumb_drag_lays_out_only_the_rows_each_frame_shows() {
    let (mut app, _) = app_with(CountingText::new());
    let (timeline, cx) = long_timeline(120, &mut app);
    let rows = timeline.read_with(cx, |timeline, _| timeline.shown_row_count());
    let bar = scrollbar(cx);
    let x = bar.center().x;
    let grab = point(x, bar.top() + metrics::SCROLLBAR_INSET + px(2.));
    press(cx, grab);
    // 30 drag frames over most of the track: each jumps far into rows not drawn yet.
    let travel = (bar.size.height - px(60.)) / 30.;
    let mut drawn_in_all = 0;
    let start = offset(&timeline, cx);
    let grabbed_extent = extent(&timeline, cx);
    let mut moved = 0;
    for step in 1..=30_u8 {
        let (drawn_before, ahead_before) = timeline.read_with(cx, |timeline, _| {
            (timeline.rows_drawn(), timeline.rows_laid_out_ahead())
        });
        let offset_before = offset(&timeline, cx);
        drag_to(cx, point(x, grab.y + travel * f32::from(step)));
        // Without this the counts below could hold for a drag that scrolled nothing
        // (a hollow guard): the timeline moves down with the thumb, never back up.
        let now = offset(&timeline, cx);
        assert!(
            now >= offset_before,
            "frame {step} scrolled back up ({offset_before:?} -> {now:?})"
        );
        moved += usize::from(now > offset_before);
        let (drawn, ahead) = timeline.read_with(cx, |timeline, _| {
            (
                timeline.rows_drawn() - drawn_before,
                timeline.rows_laid_out_ahead() - ahead_before,
            )
        });
        assert!(drawn > 0, "frame {step} drew the rows the drag reached");
        assert!(
            drawn <= 16,
            "frame {step} lays out only the rows in view and its overdraw, not {drawn}"
        );
        assert_eq!(
            ahead, 0,
            "frame {step}: a drag frame lays out nothing ahead (it has work of its own)"
        );
        drawn_in_all += drawn;
    }
    release(cx, point(x, grab.y + travel * 30.));
    assert!(
        moved >= 20,
        "only {moved} of 30 drag frames scrolled the timeline"
    );
    assert!(
        offset(&timeline, cx) - start > grabbed_extent / 2.,
        "the drag went most of the way down: {start:?} -> {:?} of {grabbed_extent:?}",
        offset(&timeline, cx)
    );
    assert!(
        drawn_in_all < rows * 4,
        "the drag drew {drawn_in_all} rows for a timeline of {rows}"
    );
}

/// F1's lead (the drag stalled at 79 % for its last frames): the whole track scrolls the
/// timeline. GPUI keeps the height of the drag's start for the thumb, an estimate for rows
/// never drawn, while the offset lands in the rows as measured; these turn out shorter, so
/// mapped to the estimate the content reached its end with the thumb at 79 % of the track and
/// the rest of the track scrolled nothing. Every frame of the pointer moving down the track
/// now scrolls further, and the bottom of the track is the end of the timeline.
#[test]
fn a_thumb_dragged_to_the_bottom_of_its_track_reaches_the_end() {
    let (mut app, _) = app_with(CountingText::new());
    let (timeline, cx) = long_timeline(120, &mut app);
    let bar = scrollbar(cx);
    let x = bar.center().x;
    let grab = point(x, bar.top() + metrics::SCROLLBAR_INSET + px(2.));
    press(cx, grab);
    let bottom = bar.bottom() + px(40.);
    let mut last = offset(&timeline, cx);
    // Well above the track's end, whatever the thumb's length.
    let inside = bar.bottom() - px(100.);
    for step in 1..=30_u8 {
        let y = grab.y + (bottom - grab.y) * (f32::from(step) / 30.);
        drag_to(cx, point(x, y));
        let now = offset(&timeline, cx);
        if y <= inside {
            assert!(
                now > last,
                "frame {step}: the pointer moved down the track to {y:?} and the timeline \
                 stayed at {now:?}"
            );
        } else {
            assert!(
                now >= last,
                "frame {step} scrolled back up ({last:?} -> {now:?})"
            );
        }
        last = now;
    }
    release(cx, point(x, bottom));
    cx.run_until_parked();
    let (at, end) = (offset(&timeline, cx), extent(&timeline, cx));
    assert!(
        at >= end - px(1.),
        "the thumb at the bottom of its track shows the end of the timeline ({at:?} of {end:?})"
    );
}

/// Renders a timeline of 60 comments in a `width` × `height` window through the headless
/// GPU renderer, in dark, and returns the image and the colours.
fn render_timeline(width: u16, height: u16) -> (image::RgbaImage, Colors) {
    let text_system = Arc::new(gpui_wgpu::CosmicTextSystem::new_without_system_fonts(
        lycoris_assets::UI_FONT_FAMILY,
    ));
    let mut cx = HeadlessAppContext::with_platform(text_system, Arc::new(Assets), || {
        gpui_platform::current_headless_renderer()
    });
    let root = tempfile::tempdir().unwrap();
    let paths = Paths::under(root.path());
    let mut settings = Settings::default();
    settings.appearance.theme = ThemeSetting::Dark;
    lycoris_store::save_settings(&paths, &settings).unwrap();
    cx.update(|cx| {
        let services = test_services(Some(paths), None, cx);
        lycoris_app::init(services, cx);
    });
    let window = cx
        .open_window(
            size(px(f32::from(width)), px(f32::from(height))),
            |window, cx| {
                let timeline = cx.new(|cx| Timeline::new(repo(), window, cx));
                let items = (0..60)
                    .map(|index| {
                        TimelineItem::Comment(comment(&format!("IC_{index}"), &body(index)))
                    })
                    .collect();
                timeline.update(cx, |timeline, cx| {
                    timeline.set_content(
                        comment("PR_1", &body(1000)),
                        TimelineItems::owned(items),
                        cx,
                    );
                });
                cx.new(|_| Host { timeline })
            },
        )
        .unwrap();
    cx.allow_parking();
    cx.simulate_window_scale_factor_change(window.into(), 1.0);
    cx.run_until_parked();
    cx.update_window(window.into(), |_, window, _| window.refresh())
        .unwrap();
    cx.run_until_parked();
    let image = cx
        .capture_screenshot(window.into())
        .expect("headless render");
    let colors = cx.update(|cx| cx.theme().colors);
    (image, colors)
}

#[test]
fn the_thumb_shows_at_rest_at_the_laptop_and_the_minimum_window_size() {
    if !can_render() {
        return;
    }
    for (name, (width, height)) in [("1280", (1280, 800)), ("min", (800, 500))] {
        let (image, colors) = render_timeline(width, height);
        save(&format!("timeline-scrollbar-{name}-dark"), &image);
        // The 6 px thumb, 2 px in from the right edge, at the top of the track.
        let x = width - 2 - 3;
        let y = 2 + 6;
        assert!(
            matches(pixel(&image, x, y), colors.border_strong),
            "{name}: the thumb shows at rest at ({x}, {y}): {:?}",
            pixel(&image, x, y)
        );
        // Beside it, the timeline's background: the bar is a thumb, not a stripe.
        assert!(
            !matches(pixel(&image, x, height - 4), colors.border_strong),
            "{name}: the thumb is shorter than the track"
        );
    }
}
