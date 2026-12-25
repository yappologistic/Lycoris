//! Overlay scrollbars.

use gpui::{
    Animation, AnimationExt as _, App, Context, DispatchPhase, ElementId, InteractiveElement as _,
    IntoElement, ListState, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    ParentElement as _, Pixels, RenderOnce, ScrollHandle, Styled as _, Task, Window, canvas, div,
    point, prelude::FluentBuilder as _,
};
use lycoris_theme::{ActiveTheme as _, metrics, motion};

use crate::Interaction;

/// What the scrollbar remembers between frames.
#[derive(Default)]
struct ScrollbarState {
    /// The scroll offset seen last frame, to notice scrolling.
    last_offset: Option<Pixels>,
    /// Bumped on every scroll, restarting the fade.
    scrolls: usize,
    /// Whether the last scroll was long enough ago for the bar to fade out.
    fading: bool,
    /// Starts the fade, and with it the next frame; replaced by the next scroll or the end of
    /// a drag.
    hold: Option<Task<()>>,
    /// A thumb drag in progress: the pointer's y and the thumb's top in the track when it
    /// started.
    drag: Option<(Pixels, Pixels)>,
}

impl ScrollbarState {
    /// Keeps the bar as it is for [`motion::SCROLLBAR_FADE`] from now, then lets it fade.
    /// Nothing moves until the fade starts, so nothing needs a frame.
    fn wait_to_fade(&mut self, cx: &mut Context<'_, Self>) {
        self.fading = false;
        self.hold = Some(cx.spawn(async move |state, cx| {
            let hold = cx.background_executor().timer(motion::SCROLLBAR_FADE);
            hold.await;
            state
                .update(cx, |state, cx| {
                    state.fading = true;
                    cx.notify();
                })
                .ok();
        }));
    }
}

/// The geometry of the thumb inside the track, all relative to the track's top.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Thumb {
    top: Pixels,
    length: Pixels,
}

/// Places a thumb for a viewport `viewport` long showing content scrolled `scrolled` of at
/// most `max`, in a track `track` long.
fn thumb(viewport: Pixels, scrolled: Pixels, max: Pixels, track: Pixels) -> Option<Thumb> {
    if max <= Pixels::ZERO || track <= Pixels::ZERO {
        return None;
    }
    let content = viewport + max;
    let length = (track * (viewport / content))
        .max(metrics::SCROLLBAR_MIN_THUMB)
        .min(track);
    let travel = track - length;
    let top = if travel > Pixels::ZERO {
        travel * (scrolled / max).clamp(0., 1.)
    } else {
        Pixels::ZERO
    };
    Some(Thumb { top, length })
}

/// What a scrollbar scrolls: an element's [`ScrollHandle`], or a [`ListState`] (whose
/// offsets use the same convention: `y` is negative once scrolled down).
#[derive(Clone)]
enum Source {
    Handle(ScrollHandle),
    List(ListState),
}

impl Source {
    fn bounds(&self) -> gpui::Bounds<Pixels> {
        match self {
            Source::Handle(handle) => handle.bounds(),
            Source::List(list) => list.viewport_bounds(),
        }
    }

    fn max(&self) -> Pixels {
        match self {
            Source::Handle(handle) => handle.max_offset().y,
            Source::List(list) => list.max_offset_for_scrollbar().y,
        }
    }

    /// How far the content is scrolled down (positive).
    fn scrolled(&self) -> Pixels {
        match self {
            Source::Handle(handle) => -handle.offset().y,
            Source::List(list) => -list.scroll_px_offset_for_scrollbar().y,
        }
    }

    fn scroll_to(&self, scrolled: Pixels) {
        match self {
            Source::Handle(handle) => handle.set_offset(point(handle.offset().x, -scrolled)),
            Source::List(list) => list.set_offset_from_scrollbar(point(Pixels::ZERO, -scrolled)),
        }
    }

    fn drag_started(&self) {
        if let Source::List(list) = self {
            list.scrollbar_drag_started();
        }
    }

    fn drag_ended(&self) {
        if let Source::List(list) = self {
            list.scrollbar_drag_ended();
        }
    }

    /// Takes the list's height as measured so far for the rest of the drag. GPUI keeps the
    /// height of the drag's start (an estimate for rows never drawn) but places an offset in
    /// the rows as measured: rows shorter than estimated left the bottom of the track scrolling
    /// nothing, taller ones left the end out of reach. Read again on each move, the height the
    /// thumb maps to is the one the offset lands in.
    fn measure_drag(&self) {
        if let Source::List(list) = self {
            list.scrollbar_drag_ended();
            list.scrollbar_drag_started();
        }
    }

    /// Scrolls to where a thumb `top` into a track of `travel` free pixels puts the content:
    /// the same fraction of `max`, and the very end (the last row's bottom, however tall it
    /// turns out) for a thumb at the bottom of the track.
    fn scroll_to_thumb(&self, top: Pixels, travel: Pixels, max: Pixels) {
        if travel <= Pixels::ZERO {
            return;
        }
        if top >= travel {
            match self {
                Source::Handle(_) => self.scroll_to(max),
                Source::List(list) => list.scroll_to_end(),
            }
        } else {
            self.scroll_to(max * (top / travel).clamp(0., 1.));
        }
    }
}

/// A vertical overlay scrollbar for a scrolling element driven by `handle`.
///
/// Put it after the scrolling element inside a `relative()` container the same size. The
/// 6 px `border.strong` thumb appears while scrolling and fades out 800 ms after; hovering
/// the bar widens it to 8 px over a `hover.panel` track. The thumb can be dragged, and a
/// press on the track jumps there. [`ScrollbarOverlay::persistent`] keeps the thumb shown at
/// rest, for a short list whose overflow nothing else shows. Content that fits draws no bar.
#[derive(IntoElement)]
pub struct ScrollbarOverlay {
    id: ElementId,
    handle: Source,
    interaction: Option<Interaction>,
    persistent: bool,
}

impl ScrollbarOverlay {
    /// A scrollbar for the element that uses `handle`.
    pub fn new(id: impl Into<ElementId>, handle: ScrollHandle) -> Self {
        Self {
            id: id.into(),
            handle: Source::Handle(handle),
            interaction: None,
            persistent: false,
        }
    }

    /// A scrollbar for a [`gpui::list`] driven by `state`.
    pub fn for_list(id: impl Into<ElementId>, state: ListState) -> Self {
        Self {
            id: id.into(),
            handle: Source::List(state),
            interaction: None,
            persistent: false,
        }
    }

    /// Forces a look: [`Interaction::Hovered`] shows the wide thumb over its track and any
    /// other value keeps the thumb visible.
    #[must_use]
    pub fn interaction(mut self, interaction: Option<Interaction>) -> Self {
        self.interaction = interaction;
        self
    }

    /// Keeps the thumb shown while the content overflows, instead of only while scrolling: for
    /// a short list in a panel (the conflicts) where nothing else says more rows follow.
    #[must_use]
    pub fn persistent(mut self) -> Self {
        self.persistent = true;
        self
    }
}

impl std::fmt::Debug for ScrollbarOverlay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScrollbarOverlay")
            .field("id", &self.id)
            .field("interaction", &self.interaction)
            .field("persistent", &self.persistent)
            .finish_non_exhaustive()
    }
}

impl RenderOnce for ScrollbarOverlay {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state =
            window.use_keyed_state(ElementId::from((self.id.clone(), "state")), cx, |_, _| {
                ScrollbarState::default()
            });
        let viewport = self.handle.bounds().size.height;
        let max = self.handle.max();
        let scrolled = self.handle.scrolled();
        let track = viewport - metrics::SCROLLBAR_INSET * 2.;
        let Some(geometry) = thumb(viewport, scrolled, max, track) else {
            return div().into_any_element();
        };
        let (scrolls, fading, drag) = state.update(cx, |state, cx| {
            if state.last_offset.is_some_and(|last| last != scrolled) {
                state.scrolls += 1;
                state.wait_to_fade(cx);
            }
            state.last_offset = Some(scrolled);
            (state.scrolls, state.fading, state.drag)
        });
        let colors = cx.theme().colors;
        let forced_hover = self.interaction == Some(Interaction::Hovered);
        let dragging = drag.is_some();
        let group = format!("lycoris-scrollbar-{}", self.id);
        let handle = self.handle.clone();

        let thumb_bar = div()
            .absolute()
            .top(metrics::SCROLLBAR_INSET + geometry.top)
            .h(geometry.length)
            .right(metrics::SCROLLBAR_INSET)
            .w(if forced_hover || dragging {
                metrics::SCROLLBAR_THUMB_HOVER
            } else {
                metrics::SCROLLBAR_THUMB
            })
            .rounded_full()
            .bg(colors.border_strong)
            .group_hover(group.clone(), |style| {
                style.w(metrics::SCROLLBAR_THUMB_HOVER)
            });

        let selector = self.id.to_string();
        let bar = div()
            .id(self.id.clone())
            .debug_selector(move || selector)
            .group(group)
            .absolute()
            .top_0()
            .bottom_0()
            .right_0()
            .w(metrics::SCROLLBAR_THUMB_HOVER + metrics::SCROLLBAR_INSET * 2.)
            .when(forced_hover || dragging, |bar| bar.bg(colors.hover_panel))
            .hover(move |style| style.bg(colors.hover_panel).opacity(1.))
            .on_mouse_down(MouseButton::Left, {
                let state = state.clone();
                let handle = handle.clone();
                move |event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    let bounds = handle.bounds();
                    let y = event.position.y - bounds.top() - metrics::SCROLLBAR_INSET;
                    let on_thumb = y >= geometry.top && y <= geometry.top + geometry.length;
                    let travel = track - geometry.length;
                    handle.drag_started();
                    let top = if on_thumb {
                        geometry.top
                    } else {
                        // Jump so the thumb centres on the pointer.
                        let top = (y - geometry.length / 2.).clamp(Pixels::ZERO, travel);
                        handle.scroll_to_thumb(top, travel, max);
                        top
                    };
                    state.update(cx, |state, cx| {
                        state.drag = Some((event.position.y, top));
                        cx.notify();
                    });
                }
            })
            .child(thumb_bar);

        let tracker = dragging.then(|| {
            let state = state.clone();
            let handle = handle.clone();
            canvas(
                |_, _, _| (),
                move |_, (), window, _| {
                    let moving = state.clone();
                    let source = handle.clone();
                    window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                        if phase != DispatchPhase::Bubble {
                            return;
                        }
                        let Some((start_y, start_top)) = moving.read(cx).drag else {
                            return;
                        };
                        // The thumb follows the pointer; the content goes to the same fraction
                        // of the height measured so far.
                        handle.measure_drag();
                        let max = handle.max();
                        let viewport = handle.bounds().size.height;
                        let track = viewport - metrics::SCROLLBAR_INSET * 2.;
                        let Some(now) = thumb(viewport, handle.scrolled(), max, track) else {
                            return;
                        };
                        let travel = track - now.length;
                        let top =
                            (start_top + event.position.y - start_y).clamp(Pixels::ZERO, travel);
                        handle.scroll_to_thumb(top, travel, max);
                        window.refresh();
                    });
                    let ending = state.clone();
                    window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                        if phase == DispatchPhase::Bubble {
                            source.drag_ended();
                            ending.update(cx, |state, cx| {
                                state.drag = None;
                                state.wait_to_fade(cx);
                                cx.notify();
                            });
                        }
                    });
                },
            )
            .absolute()
            .size_0()
        });
        let bar = bar.children(tracker);

        if self.interaction.is_some() || dragging || self.persistent {
            return bar.into_any_element();
        }
        // Visible while scrolling, then fades: fully opaque for `SCROLLBAR_FADE`, then out over
        // `SCROLLBAR_FADE_OUT`. Before the first scroll it stays hidden until hovered.
        if scrolls == 0 {
            return bar.opacity(0.).into_any_element();
        }
        if !fading {
            return bar.into_any_element();
        }
        bar.with_animation(
            ElementId::from((self.id, format!("fade-{scrolls}"))),
            Animation::new(motion::SCROLLBAR_FADE_OUT),
            |bar, delta| bar.opacity(1. - delta),
        )
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use gpui::{
        Modifiers, Render, ScrollDelta, ScrollEvent, StatefulInteractiveElement as _,
        TestAppContext, VisualTestContext, px, size,
    };

    use super::*;

    #[test]
    fn the_thumb_is_proportional_and_travels_the_track() {
        let at_top = thumb(px(100.), px(0.), px(300.), px(96.)).unwrap();
        assert_eq!(at_top.length, px(24.));
        assert_eq!(at_top.top, px(0.));
        let at_bottom = thumb(px(100.), px(300.), px(300.), px(96.)).unwrap();
        assert_eq!(at_bottom.top, px(72.));
    }

    #[test]
    fn long_content_keeps_the_minimum_thumb_and_short_content_has_none() {
        let long = thumb(px(100.), px(0.), px(100_000.), px(96.)).unwrap();
        assert_eq!(long.length, metrics::SCROLLBAR_MIN_THUMB);
        assert_eq!(thumb(px(100.), px(0.), px(0.), px(96.)), None);
    }

    /// Rows that scroll, with the bar over them; counts its frames.
    struct Rows {
        handle: ScrollHandle,
        frames: usize,
    }

    impl Render for Rows {
        fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
            self.frames += 1;
            let rows = div()
                .id("rows")
                .size_full()
                .overflow_y_scroll()
                .track_scroll(&self.handle)
                .children((0..100).map(|_| div().h(px(20.)).flex_none()));
            div()
                .relative()
                .size_full()
                .child(rows)
                .child(ScrollbarOverlay::new("bar", self.handle.clone()))
        }
    }

    /// After a scroll the bar stays as it is for 800 ms, then fades out over 200 ms. Only the
    /// fade moves, so only the fade needs frames.
    #[gpui::test]
    fn the_bar_asks_for_frames_only_while_it_fades(cx: &mut TestAppContext) {
        cx.update(crate::init);
        let (view, cx) = cx.add_window_view(|_, _| Rows {
            handle: ScrollHandle::new(),
            frames: 0,
        });
        cx.simulate_resize(size(px(200.), px(200.)));
        cx.run_until_parked();
        // Milliseconds of 60 Hz frames, and how many of those frames were drawn.
        let run = |ms: u64, cx: &mut VisualTestContext| {
            let before = view.read_with(cx, |rows, _| rows.frames);
            for _ in 0..ms / 16 {
                cx.executor().advance_clock(Duration::from_millis(16));
                cx.update(Window::simulate_next_frame);
                cx.run_until_parked();
            }
            view.read_with(cx, |rows, _| rows.frames) - before
        };
        assert_eq!(run(160, cx), 0, "at rest");
        for _ in 0..3 {
            cx.simulate_event(ScrollEvent {
                position: point(px(50.), px(50.)),
                delta: ScrollDelta::Pixels(point(px(0.), px(-30.))),
                ..Default::default()
            });
            assert!(run(400, cx) <= 1, "the next scroll starts the wait again");
        }
        assert!(run(320, cx) <= 1, "the bar only waits to fade");
        let fading = run(320, cx);
        assert!((8..=16).contains(&fading), "{fading} frames of the fade");
        assert_eq!(run(1_600, cx), 0, "gone");

        // A thumb held still for longer than the wait: the wait starts when it is let go.
        let thumb = cx.debug_bounds("bar").unwrap().origin + point(px(6.), px(8.));
        cx.simulate_mouse_down(thumb, MouseButton::Left, Modifiers::default());
        let beside = thumb + point(px(-100.), px(20.));
        cx.simulate_mouse_move(beside, MouseButton::Left, Modifiers::default());
        run(1_600, cx);
        cx.simulate_mouse_up(beside, MouseButton::Left, Modifiers::default());
        assert!(run(640, cx) <= 1, "the bar waits after a drag too");
        let fading = run(480, cx);
        assert!((8..=16).contains(&fading), "{fading} frames of the fade");
    }
}
