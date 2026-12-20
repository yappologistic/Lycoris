//! Animations too long to keep decoded, played from a ring of three frames.
//!
//! [`animated`] plays an animation GPUI holds whole. One over the limits of
//! [`images`](crate::markdown::images) (a screen recording of thousands of frames) is kept
//! encoded instead ([`Source`]), and [`image`] plays it by decoding just ahead of the frame
//! on screen:
//!
//! - **The first frame at once.** Every loop starts from the still the image was loaded
//!   with, which is also all that shows under reduced motion.
//! - **A ring of [`RING_FRAMES`].** The frame on screen and the two after it, each a
//!   one-frame `RenderImage`. A frame that has passed is dropped from every window's atlas
//!   and freed before the next is asked for.
//! - **Decoding ahead, off the UI thread.** One task per playing animation runs on the
//!   background executor and decodes a frame only when the player asks for one, so an
//!   animation that is not playing costs no work. After the last frame it starts over from
//!   the encoded bytes.
//! - **[`animated`]'s clock and rules.** Frames last as long as [`animated::played`] says;
//!   the window is redrawn once when the next frame is due, through the same one wake per
//!   window ([`animated::wake_at`]); nothing advances, decodes or wakes while the image is
//!   not visible, the window is inactive or the desktop asks for reduced motion.
//!
//! Unlike a whole animation, whose frame is a function of the time alone, a stream is
//! played in order from where it is: it cannot seek. An animation that comes back on screen
//! goes on from the frame it stopped at, and a frame that takes longer to decode than it
//! should have lasted holds the one before it on screen until it arrives.
//!
//! # Threading
//!
//! Painting runs on the UI thread and only swaps frames already decoded. Decoding and the
//! conversion to GPUI's pixel order run on the background executor.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::StreamExt as _;
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use gpui::{
    App, AppContext as _, Bounds, Corners, Global, Image, IntoElement, Pixels, RenderImage,
    Styled as _, Task, Window, WindowId, canvas,
};

use super::animated;
use crate::markdown::image_frames::{Frame, Frames, RING_FRAMES, Source};

/// How many frames are decoded ahead of the one on screen.
const AHEAD: usize = RING_FRAMES - 1;

/// The animation in `source` filling its box, playing as the module docs describe; `still`
/// is its first frame.
pub(crate) fn image(source: Arc<Source>, still: Arc<Image>, radius: Pixels) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, (), window, cx| paint(&source, &still, bounds, radius, window, cx),
    )
    .size_full()
}

fn paint(
    source: &Arc<Source>,
    still: &Arc<Image>,
    bounds: Bounds<Pixels>,
    radius: Pixels,
    window: &mut Window,
    cx: &mut App,
) {
    // Out of view nothing is asked of anyone: no frame, no decode (not the still's either),
    // no wake.
    let visible = window.content_mask().bounds.intersects(&bounds);
    if !visible {
        return;
    }
    let playing = window.is_window_active() && !cx.reduce_motion();
    let frame = if playing {
        play(source, window, cx)
    } else if cx.reduce_motion() {
        None
    } else {
        // Paused: the frame it stopped at.
        cx.try_global::<Players>()
            .and_then(|players| players.playing.get(&source.id())?.current.clone())
    };
    // No frame of the ring is on screen at the start of a loop: the still is. It may not
    // be decoded yet, and GPUI redraws when it is.
    let Some(data) = frame.or_else(|| still.clone().use_render_image(window, cx)) else {
        return;
    };
    // A failed paint (the atlas refused the tile) leaves the box empty; there is nothing
    // better to draw.
    let _ = window.paint_image(bounds, bounds, Corners::all(radius), data, 0, false);
}

/// Moves `source`'s player to the frame due now, asks for the frames after it, and
/// arranges the redraw for the next one. Returns the frame to paint, `None` for the first.
fn play(source: &Arc<Source>, window: &mut Window, cx: &mut App) -> Option<Arc<RenderImage>> {
    let now = cx.background_executor().now();
    let id = source.id();
    let started = cx
        .try_global::<Players>()
        .is_some_and(|players| players.playing.contains_key(&id));
    if !started {
        let player = Player::start(source.clone(), cx);
        cx.default_global::<Players>().playing.insert(id, player);
    }
    let player = cx.default_global::<Players>().playing.get_mut(&id)?;
    let (passed, until) = player.advance(now, source.first_delay());
    player.want_ahead();
    let frame = player.current.clone();
    let due = now < until;
    if !due {
        // The frame due is still being decoded: its arrival redraws this window.
        let window = window.window_handle().window_id();
        if !player.starved.contains(&window) {
            player.starved.push(window);
        }
        #[cfg(test)]
        {
            player.stalls += 1;
        }
    }
    free(passed, cx);
    if due {
        animated::wake_at(until, window, cx);
    }
    frame
}

/// Whether `source` has a player: something painted it on screen while it could play.
#[cfg(test)]
pub(crate) fn playing(source: &Source, cx: &App) -> bool {
    cx.try_global::<Players>()
        .is_some_and(|players| players.playing.contains_key(&source.id()))
}

/// Drops frames that have passed from every window's atlas, once the update in progress is
/// done: another place showing the same animation may have painted one a moment ago, and a
/// window being drawn or updated is out of the app's reach until then.
fn free(passed: Vec<Arc<RenderImage>>, cx: &mut App) {
    if passed.is_empty() {
        return;
    }
    cx.defer(move |cx| {
        for frame in passed {
            cx.drop_image(frame, None);
        }
    });
}

/// Stops playing `source` and frees its ring: its image was evicted.
pub(crate) fn forget(source: &Source, cx: &mut App) {
    if cx.try_global::<Players>().is_none() {
        return;
    }
    let Some(player) = cx.default_global::<Players>().playing.remove(&source.id()) else {
        return;
    };
    let ahead = player.ready.into_iter().filter_map(|step| match step {
        Step::Frame { image, .. } => Some(image),
        Step::First => None,
    });
    free(player.current.into_iter().chain(ahead).collect(), cx);
}

/// The animations being played, by [`Source::id`].
#[derive(Default)]
struct Players {
    playing: HashMap<u64, Player>,
}

impl Global for Players {}

/// What comes next in an animation.
enum Step {
    /// The first frame again: the loop ended. The still draws it.
    First,
    /// A decoded frame and how long the file says it is shown.
    Frame {
        image: Arc<RenderImage>,
        delay: Duration,
    },
}

/// One animation's place and its ring.
struct Player {
    /// The frame on screen; `None` while it is the first one.
    current: Option<Arc<RenderImage>>,
    /// When the frame on screen ends; `None` until the animation first plays.
    until: Option<Instant>,
    /// What was decoded ahead, in order.
    ready: VecDeque<Step>,
    /// Frames asked of the decoder that have not arrived.
    wanted: usize,
    /// Asks the decoder for one more frame.
    want: UnboundedSender<()>,
    /// Windows that painted while the frame due was still being decoded.
    starved: Vec<WindowId>,
    /// How many paints found the frame due still being decoded.
    #[cfg(test)]
    stalls: usize,
    _decoding: Task<()>,
    _receiving: Task<()>,
}

impl Player {
    /// A player at the first frame, with its decoder waiting to be asked.
    fn start(source: Arc<Source>, cx: &mut App) -> Player {
        let id = source.id();
        let (want, wants) = unbounded();
        let (decoded, mut arrivals) = unbounded();
        let decoding = cx.background_spawn(decode(source, wants, decoded));
        let receiving = cx.spawn(async move |cx| {
            while let Some(step) = arrivals.next().await {
                cx.update(|cx| arrived(id, step, cx));
            }
        });
        Player {
            current: None,
            until: None,
            ready: VecDeque::new(),
            wanted: 0,
            want,
            starved: Vec::new(),
            #[cfg(test)]
            stalls: 0,
            _decoding: decoding,
            _receiving: receiving,
        }
    }

    /// Moves to the frame due at `now`, as far as frames are decoded. Returns the frames
    /// that passed and when the frame now on screen ends; that is not after `now` when the
    /// next frame is due but not decoded yet.
    ///
    /// A frame shown late by less than its own length ends on time all the same, so the
    /// animation keeps its pace; later than that (the animation was paused, or decoding
    /// fell behind) it is shown for its whole length from now, and nothing is skipped.
    fn advance(&mut self, now: Instant, first_delay: Duration) -> (Vec<Arc<RenderImage>>, Instant) {
        let mut passed = Vec::new();
        let mut until = self
            .until
            .unwrap_or_else(|| now + animated::played(first_delay));
        while now >= until {
            let Some(step) = self.ready.pop_front() else {
                break;
            };
            let delay = match step {
                Step::First => {
                    passed.extend(self.current.take());
                    first_delay
                }
                Step::Frame { image, delay } => {
                    passed.extend(self.current.replace(image));
                    delay
                }
            };
            let delay = animated::played(delay);
            let late = now.saturating_duration_since(until);
            until = if late >= delay {
                now + delay
            } else {
                until + delay
            };
        }
        self.until = Some(until);
        (passed, until)
    }

    /// Asks the decoder for frames until [`AHEAD`] are decoded or on their way.
    fn want_ahead(&mut self) {
        let decoded = self
            .ready
            .iter()
            .filter(|step| matches!(step, Step::Frame { .. }))
            .count();
        for _ in decoded + self.wanted..AHEAD {
            // The decoder is gone when the animation has nothing after its first frame.
            if self.want.unbounded_send(()).is_ok() {
                self.wanted += 1;
            }
        }
    }
}

/// Takes a decoded step into its player's ring, and redraws the windows waiting for it.
fn arrived(id: u64, step: Step, cx: &mut App) {
    let Some(player) = cx.default_global::<Players>().playing.get_mut(&id) else {
        return;
    };
    if matches!(step, Step::Frame { .. }) {
        player.wanted = player.wanted.saturating_sub(1);
    }
    player.ready.push_back(step);
    let starved = std::mem::take(&mut player.starved);
    for window in cx.windows() {
        if starved.contains(&window.window_id()) {
            window.update(cx, |_, window, _| window.refresh()).ok();
        }
    }
}

/// Decodes `source` in order, one frame for each ask in `wants`, over and over: after the
/// last frame it sends [`Step::First`] and starts again from the encoded bytes. The first
/// frame of each pass is decoded (the next one draws over it) but not sent. Ends when the
/// player is dropped, or when a pass has nothing after its first frame.
async fn decode(
    source: Arc<Source>,
    mut wants: UnboundedReceiver<()>,
    decoded: UnboundedSender<Step>,
) {
    let mut pass: Option<Frames> = None;
    // How many frames of this pass were decoded.
    let mut read = 0_usize;
    while wants.next().await.is_some() {
        let frame = loop {
            if pass.is_none() {
                pass = source.frames();
                read = 0;
            }
            let Some(frames) = &mut pass else {
                return;
            };
            match frames.next_frame() {
                Some(frame) => {
                    read += 1;
                    if read > 1 {
                        break frame;
                    }
                }
                None if read > 1 => {
                    pass = None;
                    if decoded.unbounded_send(Step::First).is_err() {
                        return;
                    }
                }
                None => return,
            }
        };
        let step = Step::Frame {
            delay: frame.delay,
            image: render_image(frame),
        };
        if decoded.unbounded_send(step).is_err() {
            return;
        }
    }
}

/// A decoded frame as GPUI paints one: a `RenderImage` of one frame.
fn render_image(frame: Frame) -> Arc<RenderImage> {
    Arc::new(RenderImage::new([image::Frame::new(frame.pixels)]))
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Weak;

    use gpui::{ImageFormat, ParentElement as _, TestAppContext, VisualTestContext, div, px};
    use image::AnimationDecoder as _;

    use super::*;
    use crate::markdown::image_frames::tests::{Patch, exchanged, gif_of, whole};
    use crate::markdown::images;

    fn ms(millis: u64) -> Duration {
        Duration::from_millis(millis)
    }

    /// A GIF of `frames` frames on a `width` × `height` screen, each shown `delay`
    /// hundredths of a second: frame k draws one more pixel than frame k - 1, so no two
    /// frames of a loop are alike. The pixels are orange, or black when `black`.
    pub(crate) fn counting_gif(
        width: u16,
        height: u16,
        frames: u16,
        delay: u16,
        black: bool,
    ) -> Vec<u8> {
        gif_of(
            width,
            height,
            (0..frames).map(|index| Patch {
                left: index % width,
                top: index / width,
                width: 1,
                height: 1,
                pixels: vec![u8::from(!black)],
                dispose: gif::DisposalMethod::Keep,
                transparent: None,
                delay,
                interlaced: false,
            }),
        )
    }

    /// The source of `bytes` and the still of its first frame, however short it is.
    pub(crate) fn stream(bytes: &[u8]) -> (Arc<Source>, Arc<Image>) {
        let frame = crate::markdown::image_size::image_size(ImageFormat::Gif, bytes).unwrap();
        let source = Source::open(ImageFormat::Gif, bytes, frame).expect("an animation");
        let first = image::load_from_memory_with_format(bytes, image::ImageFormat::Gif).unwrap();
        let mut png = Vec::new();
        first
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        (
            Arc::new(source),
            Arc::new(Image::from_bytes(ImageFormat::Png, png)),
        )
    }

    /// `image`'s decode of `bytes`, frame by frame, as it gives them: RGBA.
    fn decoded(bytes: &[u8]) -> impl Iterator<Item = image::RgbaImage> + '_ {
        image::codecs::gif::GifDecoder::new(std::io::Cursor::new(bytes))
            .unwrap()
            .into_frames()
            .map(|frame| frame.unwrap().into_buffer())
    }

    /// `image`'s decode of `bytes`, frame by frame, in GPUI's pixel order.
    fn reference(bytes: &[u8]) -> impl Iterator<Item = Vec<u8>> + '_ {
        decoded(bytes).map(|frame| exchanged(frame).into_raw())
    }

    /// Streams side by side in a 200 × 200 window that clips them, `offset` from its top.
    struct Streams {
        streams: Vec<(Arc<Source>, Arc<Image>)>,
        offset: Pixels,
    }

    impl gpui::Render for Streams {
        fn render(&mut self, _: &mut Window, _: &mut gpui::Context<'_, Self>) -> impl IntoElement {
            div().relative().size(px(200.)).overflow_hidden().child(
                div()
                    .absolute()
                    .top(self.offset)
                    .flex()
                    .gap_2()
                    .children(self.streams.iter().map(|(source, still)| {
                        div()
                            .size(px(40.))
                            .child(image(source.clone(), still.clone(), px(0.)))
                    })),
            )
        }
    }

    fn show(
        streams: Vec<(Arc<Source>, Arc<Image>)>,
        offset: Pixels,
        cx: &mut TestAppContext,
    ) -> (gpui::Entity<Streams>, &mut VisualTestContext) {
        let (view, cx) = cx.add_window_view(|_, _| Streams { streams, offset });
        cx.update(|window, _| window.activate_window());
        // The first frame decodes the still on the background executor; the next draws it.
        redraw(cx);
        redraw(cx);
        (view, cx)
    }

    fn redraw(cx: &mut VisualTestContext) {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }

    /// The next step of the clock: the wake due then redraws the window.
    fn tick(delay: Duration, cx: &mut VisualTestContext) {
        cx.executor().advance_clock(delay);
        cx.run_until_parked();
    }

    /// What a player holds.
    struct Held {
        current: Option<Arc<RenderImage>>,
        ahead: Vec<Arc<RenderImage>>,
        wanted: usize,
        stalls: usize,
    }

    fn held(source: &Source, cx: &mut VisualTestContext) -> Option<Held> {
        cx.update(|_, cx| {
            let player = cx.try_global::<Players>()?.playing.get(&source.id())?;
            Some(Held {
                current: player.current.clone(),
                ahead: player
                    .ready
                    .iter()
                    .filter_map(|step| match step {
                        Step::Frame { image, .. } => Some(image.clone()),
                        Step::First => None,
                    })
                    .collect(),
                wanted: player.wanted,
                stalls: player.stalls,
            })
        })
    }

    fn pending(cx: &mut VisualTestContext) -> Option<Instant> {
        cx.update(|window, cx| {
            let id = window.window_handle().window_id();
            cx.try_global::<animated::Wakes>()
                .and_then(|wakes| wakes.pending(id))
        })
    }

    fn scheduled(cx: &mut VisualTestContext) -> usize {
        cx.update(|_, cx| {
            cx.try_global::<animated::Wakes>()
                .map_or(0, animated::Wakes::scheduled)
        })
    }

    fn in_atlas(frame: &Arc<RenderImage>, cx: &mut VisualTestContext) -> bool {
        cx.update(|window, _| window.has_image_atlas_entry(frame))
    }

    /// A long animation: 2,500 frames of 320 × 240 (768 MB decoded) are an image the
    /// checks hand over as a stream; frame k is on screen at its due time and is the frame a
    /// whole decode gives; never more than three frames are alive, the passed one is out of
    /// the atlas, and after the last frame the animation starts over.
    #[gpui::test]
    fn a_long_animation_plays_every_frame_from_a_ring_of_three(cx: &mut TestAppContext) {
        const FRAMES: u16 = 2_500;
        // Black pixels on nothing: the same bytes in RGBA and in GPUI's order, so the
        // reference needs no pass over 2,500 pictures (the next test checks the order).
        let bytes = counting_gif(320, 240, FRAMES, 2, true);
        let (picture, counted) = images::checked(&bytes, 1.0).expect("it is shown");
        let source = picture.stream.clone().expect("too long to keep: streamed");
        assert_eq!(picture.frames, 1, "everything else draws the still");
        assert_eq!(counted, source.held_bytes());
        assert!(counted < images::MAX_DECODED_BYTES);

        let (_, cx) = show(vec![(source.clone(), picture.image)], px(0.), cx);
        let start = held(&source, cx).expect("on screen, so playing");
        assert!(start.current.is_none(), "the still is the first frame");
        assert_eq!(
            start.ahead.len(),
            AHEAD,
            "the next frames are decoded ahead"
        );
        drop(start);

        let mut alive: Vec<Weak<RenderImage>> = Vec::new();
        let mut before: Option<Arc<RenderImage>> = None;
        for lap in 0..2 {
            let mut expected = decoded(&bytes).skip(1).map(image::RgbaImage::into_raw);
            let frames = if lap == 0 { usize::from(FRAMES) } else { 3 };
            for index in 1..frames {
                tick(ms(20), cx);
                let now = held(&source, cx).expect("still playing");
                let current = now
                    .current
                    .clone()
                    .unwrap_or_else(|| panic!("lap {lap}: frame {index} is not on screen"));
                assert!(
                    current.as_bytes(0) == expected.next().as_deref(),
                    "lap {lap}: the frame on screen at {index} is not frame {index}"
                );
                assert_eq!(now.stalls, 0, "frame {index} was decoded before it was due");
                assert!(in_atlas(&current, cx), "frame {index} is drawn");
                if let Some(passed) = before.replace(current) {
                    assert!(!in_atlas(&passed, cx), "frame {} is freed", index - 1);
                }
                for frame in now.current.iter().chain(&now.ahead) {
                    if !alive.iter().any(|seen| seen.as_ptr() == Arc::as_ptr(frame)) {
                        alive.push(Arc::downgrade(frame));
                    }
                }
                drop(now);
                let kept = before.take();
                let passed = kept.as_ref().map(Arc::downgrade);
                drop(kept);
                alive.retain(|frame| frame.strong_count() > 0);
                assert!(
                    alive.len() <= RING_FRAMES,
                    "{} frames are alive at frame {index}",
                    alive.len()
                );
                before = passed.and_then(|frame| frame.upgrade());
            }
            if lap > 0 {
                break;
            }
            // After the last frame the first is due again: the still, and no frame of the
            // ring on screen. The second lap then plays the same frames from the start.
            tick(ms(20), cx);
            let wrapped = held(&source, cx).expect("still playing");
            assert!(wrapped.current.is_none(), "it starts over");
            assert_eq!(wrapped.stalls, 0);
            if let Some(last) = before.take() {
                assert!(!in_atlas(&last, cx), "the last frame is freed");
            }
        }
    }

    /// Speed: 200 frames of 50 ms on the fake clock, and no paint ever finds the frame due
    /// missing, because each was asked for while the one before it was on screen.
    #[gpui::test]
    fn frames_are_decoded_before_they_are_due(cx: &mut TestAppContext) {
        let bytes = counting_gif(64, 48, 210, 5, false);
        let (source, still) = stream(&bytes);
        let (_, cx) = show(vec![(source.clone(), still)], px(0.), cx);
        let mut expected = reference(&bytes).skip(1);
        for index in 1..=200 {
            tick(ms(50), cx);
            let now = held(&source, cx).expect("playing");
            assert_eq!(now.stalls, 0, "frame {index} was not ready when it was due");
            assert!(
                now.current.as_ref().and_then(|frame| frame.as_bytes(0))
                    == expected.next().as_deref(),
                "frame {index} is on screen at its time"
            );
            assert_eq!(
                now.ahead.len() + now.wanted,
                AHEAD,
                "the ring is kept full, and no fuller"
            );
        }
    }

    /// Off screen an animation starts nothing; scrolled out while it plays, it decodes
    /// nothing more and wakes nothing, and it goes on from its frame when it is back.
    #[gpui::test]
    fn out_of_view_nothing_is_decoded_and_nothing_wakes(cx: &mut TestAppContext) {
        let bytes = counting_gif(64, 48, 40, 5, false);
        let (source, still) = stream(&bytes);
        let (view, cx) = show(vec![(source.clone(), still)], px(1_000.), cx);
        tick(ms(500), cx);
        redraw(cx);
        assert!(held(&source, cx).is_none(), "no decoder was started");
        assert_eq!(pending(cx), None, "nothing wakes for it");
        assert_eq!(scheduled(cx), 0);

        view.update(cx, |view, cx| {
            view.offset = px(0.);
            cx.notify();
        });
        cx.run_until_parked();
        tick(ms(50), cx);
        tick(ms(50), cx);
        let playing = held(&source, cx).expect("on screen, so playing");
        let on_screen = playing.current.clone().expect("its third frame");
        assert!(pending(cx).is_some(), "it asks for its next frame");

        view.update(cx, |view, cx| {
            view.offset = px(1_000.);
            cx.notify();
        });
        cx.run_until_parked();
        let wakes = scheduled(cx);
        tick(ms(500), cx);
        redraw(cx);
        let paused = held(&source, cx).expect("its place is kept");
        assert!(
            paused
                .current
                .as_ref()
                .is_some_and(|frame| Arc::ptr_eq(frame, &on_screen)),
            "it stays on its frame"
        );
        assert_eq!(paused.wanted, 0, "nothing is being decoded");
        assert_eq!(paused.ahead.len(), playing.ahead.len());
        assert!(
            paused
                .ahead
                .iter()
                .zip(&playing.ahead)
                .all(|(now, then)| Arc::ptr_eq(now, then)),
            "nothing more was decoded"
        );
        assert_eq!(
            pending(cx),
            None,
            "nothing wakes for an animation out of view"
        );
        assert_eq!(scheduled(cx), wakes, "no wake was scheduled meanwhile");

        // Back on screen it goes on from where it was, one frame at a time.
        view.update(cx, |view, cx| {
            view.offset = px(0.);
            cx.notify();
        });
        cx.run_until_parked();
        let resumed = held(&source, cx).expect("playing again");
        assert!(
            resumed
                .current
                .as_ref()
                .zip(playing.ahead.first())
                .is_some_and(|(now, next)| Arc::ptr_eq(now, next)),
            "the next frame, not one further on"
        );
    }

    /// Three animations in a window are one redraw per frame: one wake, not three.
    #[gpui::test]
    fn three_animations_share_one_wake_per_window(cx: &mut TestAppContext) {
        let streams: Vec<_> = (0..3_u16)
            .map(|index| stream(&counting_gif(32, 24 + index, 60, 5, false)))
            .collect();
        let sources: Vec<_> = streams.iter().map(|(source, _)| source.clone()).collect();
        let (_, cx) = show(streams, px(0.), cx);
        let before = scheduled(cx);
        for _ in 0..20 {
            tick(ms(50), cx);
        }
        assert_eq!(
            scheduled(cx) - before,
            20,
            "one wake for each frame, shared by the three"
        );
        for source in &sources {
            let now = held(source, cx).expect("playing");
            assert!(now.current.is_some());
            assert_eq!(now.stalls, 0);
        }
    }

    /// An inactive window keeps the frame it was on and wakes nothing.
    #[gpui::test]
    fn an_inactive_window_holds_its_frame(cx: &mut TestAppContext) {
        let bytes = counting_gif(64, 48, 40, 5, false);
        let (source, still) = stream(&bytes);
        let (_, cx) = show(vec![(source.clone(), still)], px(0.), cx);
        tick(ms(50), cx);
        let on_screen = held(&source, cx).and_then(|held| held.current).unwrap();
        cx.deactivate_window();
        cx.run_until_parked();
        let wakes = scheduled(cx);
        tick(ms(500), cx);
        redraw(cx);
        let paused = held(&source, cx).unwrap();
        assert!(
            paused
                .current
                .is_some_and(|frame| Arc::ptr_eq(&frame, &on_screen))
        );
        assert_eq!(scheduled(cx), wakes, "nothing wakes an inactive window");
    }

    /// A file with nothing after its first frame shows the still and asks for nothing.
    #[gpui::test]
    fn one_frame_is_only_the_still(cx: &mut TestAppContext) {
        let bytes = gif_of(8, 8, [whole(8, 8, 1)]);
        let (source, still) = stream(&bytes);
        let (_, cx) = show(vec![(source.clone(), still)], px(0.), cx);
        tick(ms(500), cx);
        let now = held(&source, cx).unwrap();
        assert!(now.current.is_none() && now.ahead.is_empty());
        assert_eq!(pending(cx), None);
    }

    /// Evicting the image stops its decoder and frees what the ring held.
    #[gpui::test]
    fn forgetting_a_stream_frees_its_ring(cx: &mut TestAppContext) {
        let bytes = counting_gif(64, 48, 40, 5, false);
        let (source, still) = stream(&bytes);
        let (_, cx) = show(vec![(source.clone(), still)], px(0.), cx);
        tick(ms(50), cx);
        let now = held(&source, cx).unwrap();
        let current = now.current.clone().unwrap();
        let frames: Vec<_> = now
            .current
            .iter()
            .chain(&now.ahead)
            .map(Arc::downgrade)
            .collect();
        assert_eq!(frames.len(), RING_FRAMES);
        drop(now);
        assert!(in_atlas(&current, cx));

        cx.update(|_, cx| forget(&source, cx));
        cx.run_until_parked();

        assert!(!in_atlas(&current, cx), "its tile is dropped");
        drop(current);
        assert!(held(&source, cx).is_none());
        assert!(
            frames.iter().all(|frame| frame.strong_count() == 0),
            "every frame of the ring is freed"
        );
    }
}
