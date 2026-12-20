//! Animated GIF and `WebP` images that play without redrawing the window every frame.
//!
//! GPUI's `img` animates by requesting a new frame on every frame while the image is laid
//! out, so one GIF redraws the whole window at the display's rate (60 to 165 times a
//! second) for as long as it is on screen. [`image`] instead paints the frame that is due at
//! the current time and asks the window to redraw once, when the next frame is due (a
//! GIF's frames last 20 to 100 ms or more): one wake-up per window covers every animation
//! in it ([`Wakes`]). Nothing is scheduled for an image that is not visible (outside the
//! window's content mask, or not painted at all because its row is scrolled out of a list),
//! nothing while the window is inactive, and nothing when the desktop asks for reduced
//! motion (the first frame stays).
//!
//! Every animation runs on one clock started the first time any is drawn, so frames are a
//! function of time alone. The only thing stored per image is its [`Timeline`] (when each
//! frame ends), built once per decoded image rather than on every paint, and found by
//! binary search. Frame delays follow browsers: a delay of 10 ms or less plays as 100 ms.
//!
//! # Threading
//!
//! Painting runs on the UI thread and only reads the decoded frames GPUI already holds;
//! decoding happens on GPUI's background executor the first time the image is drawn.
//!
//! An animation too long for GPUI to hold whole is played by [`stream`](super::stream), on
//! the same clock, frame lengths and wake.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    App, Bounds, Corners, Global, Image, ImageId, IntoElement, Pixels, RenderImage, Styled as _,
    Task, Window, WindowId, canvas,
};

/// The shortest frame browsers play; shorter delays (often written as 0) play at
/// [`SLOW_FRAME`].
const FASTEST_FRAME: Duration = Duration::from_millis(10);

/// What a too-short delay plays as.
const SLOW_FRAME: Duration = Duration::from_millis(100);

/// How many timelines are kept; past that they are forgotten together and built again
/// when next painted (decoded images come and go with the memory budget).
const MAX_TIMELINES: usize = 64;

/// An animated image filling its box, playing as the module docs describe.
pub(crate) fn image(image: Arc<Image>, radius: Pixels) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, (), window, cx| paint(&image, bounds, radius, window, cx),
    )
    .size_full()
}

fn paint(
    image: &Arc<Image>,
    bounds: Bounds<Pixels>,
    radius: Pixels,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(data) = image.clone().use_render_image(window, cx) else {
        return;
    };
    let now = cx.background_executor().now();
    let playing = data.frame_count() > 1 && window.is_window_active() && !cx.reduce_motion();
    let (frame, next) = if playing {
        let wakes = cx.default_global::<Wakes>();
        let epoch = *wakes.epoch.get_or_insert(now);
        wakes
            .timeline(&data)
            .frame_at(now.saturating_duration_since(epoch))
    } else {
        (0, None)
    };
    // A failed paint (the atlas refused the tile) leaves the box empty; there is nothing
    // better to draw.
    let _ = window.paint_image(bounds, bounds, Corners::all(radius), data, frame, false);
    let visible = window.content_mask().bounds.intersects(&bounds);
    if let Some(next) = next.filter(|_| visible) {
        wake_at(now + next, window, cx);
    }
}

/// How long a frame whose file says `delay` is shown: as browsers play it, a delay of
/// [`FASTEST_FRAME`] or less plays as [`SLOW_FRAME`].
pub(super) fn played(delay: Duration) -> Duration {
    if delay <= FASTEST_FRAME {
        SLOW_FRAME
    } else {
        delay
    }
}

/// When each frame of an animation ends, its delays played as browsers play them, from the
/// start of one loop.
#[derive(Debug)]
struct Timeline {
    ends: Vec<Duration>,
}

impl Timeline {
    fn new(delays: impl IntoIterator<Item = Duration>) -> Timeline {
        let mut end = Duration::ZERO;
        let ends = delays
            .into_iter()
            .map(|delay| {
                end = end.saturating_add(played(delay));
                end
            })
            .collect();
        Timeline { ends }
    }

    /// The frame due `elapsed` into the animation, and how long until the next one (`None`
    /// for a still image).
    fn frame_at(&self, elapsed: Duration) -> (usize, Option<Duration>) {
        let total = self.ends.last().copied().unwrap_or_default();
        if self.ends.len() < 2 || total.is_zero() {
            return (0, None);
        }
        let into = Duration::from_nanos(
            u64::try_from(elapsed.as_nanos() % total.as_nanos()).unwrap_or_default(),
        );
        let index = self.ends.partition_point(|end| *end <= into);
        match self.ends.get(index) {
            Some(end) => (index, Some(end.saturating_sub(into))),
            None => (0, self.ends.first().copied()),
        }
    }
}

/// The frame due `elapsed` into an animation with `delays`, and how long until the next one
/// (`None` for a still image).
#[cfg(test)]
fn frame_at(delays: &[Duration], elapsed: Duration) -> (usize, Option<Duration>) {
    Timeline::new(delays.iter().copied()).frame_at(elapsed)
}

/// The animation clock, each decoded animation's timeline, and the one pending redraw of
/// each window.
#[derive(Default)]
pub(super) struct Wakes {
    /// When the first animation was drawn: every animation's time 0.
    epoch: Option<Instant>,
    /// The timelines of the animations painted lately, by decoded image.
    timelines: HashMap<ImageId, Arc<Timeline>>,
    /// Each window's next redraw and the task that waits for it.
    pending: HashMap<WindowId, (Instant, Task<()>)>,
    /// How many redraws were ever scheduled.
    #[cfg(test)]
    scheduled: usize,
}

impl Global for Wakes {}

impl Wakes {
    /// The timeline of a decoded animation, built the first time it is painted.
    fn timeline(&mut self, data: &RenderImage) -> Arc<Timeline> {
        if let Some(timeline) = self.timelines.get(&data.id) {
            return timeline.clone();
        }
        if self.timelines.len() >= MAX_TIMELINES {
            self.timelines.clear();
        }
        let timeline = Arc::new(Timeline::new(
            (0..data.frame_count()).map(|index| Duration::from(data.delay(index))),
        ));
        self.timelines.insert(data.id, timeline.clone());
        timeline
    }

    /// When the window's next redraw is due, if one is pending.
    #[cfg(test)]
    pub(super) fn pending(&self, window: WindowId) -> Option<Instant> {
        self.pending.get(&window).map(|(at, _)| *at)
    }

    /// How many redraws were ever scheduled, in every window.
    #[cfg(test)]
    pub(super) fn scheduled(&self) -> usize {
        self.scheduled
    }
}

/// Redraws the window at `at`, unless a redraw is already due no later: the one wake of a
/// window, shared by every animation in it ([`stream`](super::stream)'s too).
pub(super) fn wake_at(at: Instant, window: &mut Window, cx: &mut App) {
    let id = window.window_handle().window_id();
    let wakes = cx.default_global::<Wakes>();
    if wakes.pending.get(&id).is_some_and(|(due, _)| *due <= at) {
        return;
    }
    let delay = at.saturating_duration_since(cx.background_executor().now());
    let task = window.spawn(cx, async move |cx| {
        cx.background_executor().timer(delay).await;
        cx.update(|window, cx| {
            cx.default_global::<Wakes>().pending.remove(&id);
            window.refresh();
        })
        .ok();
    });
    let wakes = cx.default_global::<Wakes>();
    wakes.pending.insert(id, (at, task));
    #[cfg(test)]
    {
        wakes.scheduled += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(millis: u64) -> Duration {
        Duration::from_millis(millis)
    }

    #[test]
    fn the_frame_due_follows_the_delays_and_loops() {
        let delays = [ms(100), ms(50), ms(200)];
        assert_eq!(frame_at(&delays, ms(0)), (0, Some(ms(100))));
        assert_eq!(frame_at(&delays, ms(120)), (1, Some(ms(30))));
        assert_eq!(frame_at(&delays, ms(150)), (2, Some(ms(200))));
        assert_eq!(
            frame_at(&delays, ms(350 + 10)),
            (0, Some(ms(90))),
            "it loops"
        );
    }

    #[test]
    fn too_short_delays_play_as_browsers_play_them_and_stills_never_wake() {
        assert_eq!(frame_at(&[ms(0), ms(0)], ms(150)), (1, Some(ms(50))));
        assert_eq!(frame_at(&[ms(10), ms(20)], ms(105)), (1, Some(ms(15))));
        assert_eq!(frame_at(&[ms(100)], ms(500)), (0, None));
        assert_eq!(frame_at(&[], ms(500)), (0, None));
    }

    #[test]
    fn long_animations_find_their_frame_by_search() {
        let timeline = Timeline::new(std::iter::repeat_n(ms(20), 2_000));
        assert_eq!(timeline.frame_at(ms(0)), (0, Some(ms(20))));
        assert_eq!(timeline.frame_at(ms(19)), (0, Some(ms(1))));
        assert_eq!(timeline.frame_at(ms(20)), (1, Some(ms(20))));
        assert_eq!(timeline.frame_at(ms(39_990)), (1_999, Some(ms(10))));
        assert_eq!(timeline.frame_at(ms(40_000)), (0, Some(ms(20))), "it loops");
    }

    /// A 1 × 1 GIF of two frames, black then white, each shown for 100 ms, looping.
    fn two_frame_gif() -> Arc<Image> {
        let mut bytes = b"GIF89a\x01\x00\x01\x00\x80\x00\x00\x00\x00\x00\xff\xff\xff".to_vec();
        bytes.extend_from_slice(b"\x21\xff\x0bNETSCAPE2.0\x03\x01\x00\x00\x00");
        // Each frame: a 100 ms delay, a 1 × 1 image, and its one pixel's colour index as
        // LZW codes (clear, index, end) of three bits.
        for pixel in [0x44_u8, 0x4c] {
            bytes.extend_from_slice(b"\x21\xf9\x04\x00\x0a\x00\x00\x00");
            bytes.extend_from_slice(b"\x2c\x00\x00\x00\x00\x01\x00\x01\x00\x00");
            bytes.extend_from_slice(&[0x02, 0x02, pixel, 0x01, 0x00]);
        }
        bytes.push(0x3b);
        Arc::new(Image::from_bytes(gpui::ImageFormat::Gif, bytes))
    }

    /// Two animations in a 200 × 200 window that clips them, `offset` from its top.
    struct Animations {
        gif: Arc<Image>,
        offset: Pixels,
    }

    impl gpui::Render for Animations {
        fn render(&mut self, _: &mut Window, _: &mut gpui::Context<'_, Self>) -> impl IntoElement {
            use gpui::{ParentElement as _, div, px};
            div().relative().size(px(200.)).overflow_hidden().child(
                div()
                    .absolute()
                    .top(self.offset)
                    .flex()
                    .gap_2()
                    .child(div().size(px(40.)).child(image(self.gif.clone(), px(0.))))
                    .child(div().size(px(40.)).child(image(self.gif.clone(), px(0.)))),
            )
        }
    }

    fn pending(cx: &mut gpui::VisualTestContext) -> Option<Instant> {
        cx.update(|window, cx| {
            let id = window.window_handle().window_id();
            cx.try_global::<Wakes>().and_then(|wakes| wakes.pending(id))
        })
    }

    fn redraw(cx: &mut gpui::VisualTestContext) {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }

    #[gpui::test]
    fn animations_wake_their_window_once_per_frame_and_only_while_visible(
        cx: &mut gpui::TestAppContext,
    ) {
        let gif = two_frame_gif();
        let (view, cx) = cx.add_window_view(|_, _| Animations {
            gif,
            offset: gpui::px(0.),
        });
        cx.update(|window, _| window.activate_window());
        // The first frame decodes the GIF on the background executor; the next draws it.
        redraw(cx);
        redraw(cx);
        let first = pending(cx).expect("a visible animation asks for its next frame");
        let now = cx.update(|_, cx| cx.background_executor().now());
        assert!(
            first > now && first <= now + ms(100),
            "the wake is due when the next frame is, within 100 ms"
        );
        cx.executor().advance_clock(ms(100));
        cx.run_until_parked();
        let second = pending(cx).expect("it keeps playing");
        assert!(second > first, "one wake at a time, for the next frame");

        // Scrolled out of the clipping parent, the animations stop asking.
        view.update(cx, |view, cx| {
            view.offset = gpui::px(1_000.);
            cx.notify();
        });
        cx.executor().advance_clock(ms(200));
        cx.run_until_parked();
        assert_eq!(
            pending(cx),
            None,
            "nothing wakes for an animation out of view"
        );
    }
}
