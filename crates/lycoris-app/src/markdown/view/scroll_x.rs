//! Sideways scrolling for Markdown content wider than the column: code blocks, tables and
//! display math, as GitHub scrolls them.
//!
//! [`scroller`] wraps the content in an element that scrolls only horizontally (a mouse
//! wheel's vertical turn keeps scrolling the page), and draws a thin thumb along its bottom
//! edge only while the content is wider than the column, so a clipped line never looks like
//! the end of the text. The thumb can be dragged; a press on its track jumps there.
//!
//! The thumb is drawn in the paint phase from the scroll handle's current numbers, so it is
//! right on the first frame, before anything else triggers a redraw.

use gpui::{
    AnyElement, App, Bounds, DispatchPhase, ElementId, HitboxBehavior, InteractiveElement as _,
    IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement as _,
    Pixels, ScrollHandle, StatefulInteractiveElement as _, Styled as _, Window, canvas, div, fill,
    point, size,
};
use lycoris_theme::{Colors, metrics};

/// Where a thumb drag started: the pointer's x and the scrolled distance.
type DragStart = Option<(Pixels, Pixels)>;

/// `content` in a horizontally scrolling element with a thumb when it overflows. `id` must
/// be unique in the window and stable across frames: the scroll position lives under it.
pub(super) fn scroller(
    id: ElementId,
    content: impl IntoElement,
    colors: &Colors,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let handle = window
        .use_keyed_state(ElementId::from((id.clone(), "scroll")), cx, |_, _| {
            ScrollHandle::new()
        })
        .read(cx)
        .clone();
    let drag = window.use_keyed_state(ElementId::from((id.clone(), "drag")), cx, |_, _| {
        DragStart::None
    });
    let thumb_color = colors.border_strong;
    let track_height = metrics::SCROLLBAR_THUMB + metrics::SCROLLBAR_INSET * 2.;
    let bar = {
        let handle = handle.clone();
        canvas(
            |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
            move |bounds, hitbox, window, cx| {
                let Some(thumb) = Thumb::measure(&handle, bounds) else {
                    return;
                };
                window.paint_quad(
                    fill(thumb.bounds(bounds), thumb_color).corner_radii(metrics::SCROLLBAR_THUMB),
                );
                let pressed = drag.clone();
                let pressing = handle.clone();
                window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble
                        || event.button != MouseButton::Left
                        || !hitbox.is_hovered(window)
                    {
                        return;
                    }
                    cx.stop_propagation();
                    let x = event.position.x - bounds.left() - metrics::SCROLLBAR_INSET;
                    let scrolled = if x >= thumb.left && x <= thumb.left + thumb.length {
                        thumb.scrolled
                    } else {
                        // Jump so the thumb centres on the pointer.
                        ((x - thumb.length / 2.) * thumb.ratio).clamp(Pixels::ZERO, thumb.max)
                    };
                    scroll_to(&pressing, scrolled);
                    pressed.update(cx, |drag, _| *drag = Some((event.position.x, scrolled)));
                    window.refresh();
                });
                if drag.read(cx).is_none() {
                    return;
                }
                let moving = drag.clone();
                let dragged = handle.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble {
                        return;
                    }
                    let Some((start_x, start)) = *moving.read(cx) else {
                        return;
                    };
                    let scrolled = (start + (event.position.x - start_x) * thumb.ratio)
                        .clamp(Pixels::ZERO, thumb.max);
                    scroll_to(&dragged, scrolled);
                    window.refresh();
                });
                let ending = drag;
                window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble {
                        ending.update(cx, |drag, _| *drag = None);
                    }
                });
            },
        )
        .absolute()
        .left_0()
        .right_0()
        .bottom_0()
        .h(track_height)
    };
    div()
        .relative()
        .min_w_0()
        .child(
            div()
                .id(id)
                .flex()
                .overflow_x_scroll()
                .restrict_scroll_to_axis()
                .track_scroll(&handle)
                // The content at its own width, never narrower than the column: the scroll
                // handle measures this child, so stretched to the column it would hide the
                // overflow.
                .child(div().flex_none().min_w_full().child(content)),
        )
        .child(bar)
        .into_any_element()
}

/// Scrolls `handle` so `scrolled` pixels of the content are left of the viewport.
fn scroll_to(handle: &ScrollHandle, scrolled: Pixels) {
    handle.set_offset(point(-scrolled, handle.offset().y));
}

/// The thumb's geometry, relative to the track's left end.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Thumb {
    left: Pixels,
    length: Pixels,
    /// Content pixels per pixel of thumb travel.
    ratio: f32,
    /// How far the content is scrolled, and at most.
    scrolled: Pixels,
    max: Pixels,
}

impl Thumb {
    /// The thumb for `handle` in a track along `bar`, or `None` when nothing overflows.
    fn measure(handle: &ScrollHandle, bar: Bounds<Pixels>) -> Option<Self> {
        let max = handle.max_offset().x;
        let viewport = handle.bounds().size.width;
        let scrolled = (-handle.offset().x).clamp(Pixels::ZERO, max.max(Pixels::ZERO));
        Self::new(
            viewport,
            scrolled,
            max,
            bar.size.width - metrics::SCROLLBAR_INSET * 2.,
        )
    }

    fn new(viewport: Pixels, scrolled: Pixels, max: Pixels, track: Pixels) -> Option<Self> {
        if max <= Pixels::ZERO || track <= Pixels::ZERO || viewport <= Pixels::ZERO {
            return None;
        }
        let length = (track * (viewport / (viewport + max)))
            .max(metrics::SCROLLBAR_MIN_THUMB)
            .min(track);
        let travel = track - length;
        let (left, ratio) = if travel > Pixels::ZERO {
            (travel * (scrolled / max).clamp(0., 1.), max / travel)
        } else {
            (Pixels::ZERO, 0.)
        };
        Some(Self {
            left,
            length,
            ratio,
            scrolled,
            max,
        })
    }

    /// The thumb's rectangle inside `bar`.
    fn bounds(self, bar: Bounds<Pixels>) -> Bounds<Pixels> {
        Bounds {
            origin: point(
                bar.left() + metrics::SCROLLBAR_INSET + self.left,
                bar.top() + metrics::SCROLLBAR_INSET,
            ),
            size: size(self.length, metrics::SCROLLBAR_THUMB),
        }
    }
}

#[cfg(test)]
mod tests {
    use gpui::px;

    use super::*;

    #[test]
    fn the_thumb_shows_the_visible_share_and_only_on_overflow() {
        let thumb = Thumb::new(px(300.), px(0.), px(300.), px(296.)).unwrap();
        assert_eq!(thumb.length, px(148.), "half the content is visible");
        assert_eq!(thumb.left, px(0.));
        let end = Thumb::new(px(300.), px(300.), px(300.), px(296.)).unwrap();
        assert_eq!(
            end.left,
            px(148.),
            "scrolled to the end, the thumb ends the track"
        );
        assert_eq!(Thumb::new(px(300.), px(0.), px(0.), px(296.)), None);
    }
}
