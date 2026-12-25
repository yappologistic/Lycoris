//! Transitions between two values, shared by the components.
//!
//! Two pieces cover what GPUI's one-shot `with_animation` cannot:
//!
//! - [`Eased`] is a number on its way to a target. Giving it a new target while it still moves
//!   continues from where it *is*, so an interrupted change never jumps. [`ease_to`] keeps one
//!   between frames for a component: call it while rendering with the value wanted now, draw
//!   the value it returns.
//! - [`HoverFill`] fades an element's hover fill in (80 ms) and drops it at once when the
//!   pointer leaves.
//!
//! Both ask the window for frames only while something moves: a settled value costs nothing,
//! and a window at rest draws nothing. Under `App::reduce_motion` the first frame already shows
//! the end. Only the element under the pointer keeps any state for its hover, however many rows
//! a list draws.

use std::time::{Duration, Instant};

use gpui::{
    A11ySubtreeBuilder, AnyElement, App, Bounds, Element, ElementId, Fill, GlobalElementId, Hitbox,
    Hsla, InspectorElementId, InteractiveElement, Interactivity, LayoutId, ParentElement, Pixels,
    Rgba, Role, StatefulInteractiveElement, StyleRefinement, Styled, Window, accesskit,
};
use lycoris_theme::motion;

/// A timing curve from [`lycoris_theme::motion`].
type Curve = fn(f32) -> f32;

/// A number on its way to a target (see the module docs). Pure arithmetic: the caller says what
/// time it is and asks for frames while [`Eased::is_settled`] is false.
#[derive(Clone, Copy, Debug)]
pub struct Eased {
    from: f32,
    target: f32,
    /// The current move; `None` while at rest on `target`.
    moving: Option<Move>,
}

#[derive(Clone, Copy, Debug)]
struct Move {
    started: Instant,
    duration: Duration,
    curve: Curve,
}

impl Eased {
    /// At rest on `value`.
    pub fn at(value: f32) -> Self {
        Self {
            from: value,
            target: value,
            moving: None,
        }
    }

    /// Where it is going.
    pub fn target(&self) -> f32 {
        self.target
    }

    /// Where it is at `now`.
    pub fn value(&self, now: Instant) -> f32 {
        let Some(moving) = self.moving.filter(|_| !self.is_settled(now)) else {
            return self.target;
        };
        let elapsed = now.saturating_duration_since(moving.started);
        let progress = (moving.curve)(elapsed.as_secs_f32() / moving.duration.as_secs_f32());
        self.from + (self.target - self.from) * progress
    }

    /// Heads for `target` from where it is at `now`, arriving after `duration` along `curve`.
    /// The same target again changes nothing.
    pub fn retarget(&mut self, target: f32, now: Instant, duration: Duration, curve: Curve) {
        #[expect(
            clippy::float_cmp,
            reason = "the same target given again, not a computed one"
        )]
        if target == self.target {
            return;
        }
        self.from = self.value(now);
        self.target = target;
        self.moving = Some(Move {
            started: now,
            duration,
            curve,
        });
    }

    /// Goes to `target` at once.
    pub fn jump(&mut self, target: f32) {
        *self = Self::at(target);
    }

    /// Whether it rests on its target at `now`.
    pub fn is_settled(&self, now: Instant) -> bool {
        self.moving
            .is_none_or(|moving| now.saturating_duration_since(moving.started) >= moving.duration)
    }
}

/// The value to draw in this frame for a transition named `id` that should be at `target`.
///
/// The first frame draws `target` itself: things do not animate because they appeared. When a
/// later frame passes another target, the value eases there over `duration` along `curve`, and
/// this asks for the frames that takes.
pub fn ease_to(
    id: impl Into<ElementId>,
    target: f32,
    duration: Duration,
    curve: Curve,
    window: &mut Window,
    cx: &mut App,
) -> f32 {
    ease_unless(id, target, |_, _| false, duration, curve, window, cx)
}

/// [`ease_to`], except that it goes to `target` at once when `jumps` says so of where the value
/// was heading and whether it has arrived there.
pub(crate) fn ease_unless(
    id: impl Into<ElementId>,
    target: f32,
    jumps: impl FnOnce(f32, bool) -> bool,
    duration: Duration,
    curve: Curve,
    window: &mut Window,
    cx: &mut App,
) -> f32 {
    let state = window.use_keyed_state(id, cx, |_, _| Eased::at(target));
    let now = cx.background_executor().now();
    let still = cx.reduce_motion();
    let (value, settled) = state.update(cx, |eased, _| {
        if still || jumps(eased.target(), eased.is_settled(now)) {
            eased.jump(target);
        } else {
            eased.retarget(target, now, duration, curve);
        }
        (eased.value(now), eased.is_settled(now))
    });
    if !settled {
        window.request_animation_frame();
    }
    value
}

/// How far into the fade the first frame under the pointer already is: one frame at 120 Hz.
/// The frame that answers the pointer shows the fill growing, not the row as it was.
const HOVER_LEAD: Duration = Duration::from_millis(8);

/// How much of a hover fill shows `elapsed` after the pointer arrived, and whether it is all
/// of it.
fn hover_progress(elapsed: Duration) -> (f32, bool) {
    let elapsed = elapsed + HOVER_LEAD;
    if elapsed >= motion::HOVER_IN {
        return (1.0, true);
    }
    let progress = elapsed.as_secs_f32() / motion::HOVER_IN.as_secs_f32();
    (motion::ease_out(progress), false)
}

/// `amount` of the way from the fill at rest (none: whatever lies behind) to `hover`.
fn mix(rest: Option<Hsla>, hover: Hsla, amount: f32) -> Hsla {
    let Some(rest) = rest.filter(|rest| rest.a > 0.0) else {
        return hover.opacity(amount);
    };
    if amount >= 1.0 {
        return hover;
    }
    let (from, to) = (Rgba::from(rest), Rgba::from(hover));
    // Weighted by alpha, so a translucent fill does not tint the blend with a colour it
    // hardly shows.
    let alpha = from.a + (to.a - from.a) * amount;
    if alpha <= 0.0 {
        return hover.opacity(0.0);
    }
    let channel = |from_channel: f32, to_channel: f32| {
        (from_channel * from.a * (1.0 - amount) + to_channel * to.a * amount) / alpha
    };
    Rgba {
        r: channel(from.r, to.r),
        g: channel(from.g, to.g),
        b: channel(from.b, to.b),
        a: alpha,
    }
    .into()
}

/// Gives an element with an id a hover fill that fades in.
///
/// Use it in place of `.hover(|style| style.bg(..))` on everything the pointer passes over.
/// The fill grows out of the element's own background, so a filled button brightens and a bare
/// row's fill appears; `.active(..)` still wins while pressed. Leaving is instant, so a pointer
/// sweeping over a list leaves no trail.
pub trait HoverFill:
    Element<PrepaintState = Option<Hitbox>> + StatefulInteractiveElement + Styled
{
    /// Fades `fill` in while the pointer is over the element. `None` (a selected or disabled
    /// row) shows no hover.
    #[must_use]
    fn hover_fill(self, fill: impl Into<Option<Hsla>>) -> HoverFilled<Self> {
        self.hover_fill_with(fill, |style| style)
    }

    /// [`HoverFill::hover_fill`], and `style` applied at once with it (a brighter label).
    #[must_use]
    fn hover_fill_with(
        self,
        fill: impl Into<Option<Hsla>>,
        style: impl FnOnce(StyleRefinement) -> StyleRefinement,
    ) -> HoverFilled<Self> {
        let fill = fill.into();
        HoverFilled {
            // GPUI redraws an element when the pointer enters or leaves it only if it has a
            // hover style.
            element: if fill.is_some() {
                self.hover(style)
            } else {
                self
            },
            fill,
        }
    }
}

impl<E> HoverFill for E where
    E: Element<PrepaintState = Option<Hitbox>> + StatefulInteractiveElement + Styled
{
}

/// An element whose hover fill fades in: made by [`HoverFill::hover_fill`]. It *is* the element
/// it wraps (the same id, layout and children), with its background decided while painting,
/// when the element knows whether the pointer is over it.
#[derive(Debug)]
pub struct HoverFilled<E> {
    element: E,
    fill: Option<Hsla>,
}

/// When the pointer arrived over the element. Lives only while it stays: a frame that draws the
/// element without the pointer over it does not keep the state.
struct HoveredSince(Instant);

impl<E: HoverFill> Element for HoverFilled<E> {
    type RequestLayoutState = E::RequestLayoutState;
    type PrepaintState = E::PrepaintState;

    fn id(&self) -> Option<ElementId> {
        Element::id(&self.element)
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        Element::source_location(&self.element)
    }

    fn a11y_role(&self) -> Option<Role> {
        Element::a11y_role(&self.element)
    }

    fn write_a11y_info(&self, node: &mut accesskit::Node) {
        Element::write_a11y_info(&self.element, node);
    }

    fn a11y_synthetic_children(
        &mut self,
        prepaint: &mut Self::PrepaintState,
        builder: &mut A11ySubtreeBuilder<'_>,
    ) {
        Element::a11y_synthetic_children(&mut self.element, prepaint, builder);
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        self.element.request_layout(id, inspector_id, window, cx)
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        self.element
            .prepaint(id, inspector_id, bounds, request_layout, window, cx)
    }

    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        // The conditions GPUI applies a hover style under.
        let hovered = !cx.has_active_drag()
            && !window.last_input_was_touch()
            && prepaint
                .as_ref()
                .is_some_and(|hitbox| hitbox.is_hovered(window));
        if hovered && let (Some(fill), Some(id)) = (self.fill, id) {
            let now = cx.background_executor().now();
            let amount = if cx.reduce_motion() {
                1.0
            } else {
                window.with_element_state(id, |since: Option<HoveredSince>, window| {
                    let since = since.unwrap_or(HoveredSince(now));
                    let (amount, settled) = hover_progress(now.saturating_duration_since(since.0));
                    if !settled {
                        window.request_animation_frame();
                    }
                    (amount, since)
                })
            };
            let style = self.element.style();
            let rest = style
                .background
                .as_ref()
                .and_then(Fill::color)
                .and_then(|background| background.as_solid());
            style.background = Some(mix(rest, fill, amount).into());
        }
        self.element.paint(
            id,
            inspector_id,
            bounds,
            request_layout,
            prepaint,
            window,
            cx,
        );
    }
}

impl<E: ParentElement> ParentElement for HoverFilled<E> {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.element.extend(elements);
    }
}

impl<E: Styled> Styled for HoverFilled<E> {
    fn style(&mut self) -> &mut StyleRefinement {
        self.element.style()
    }
}

impl<E: InteractiveElement> InteractiveElement for HoverFilled<E> {
    fn interactivity(&mut self) -> &mut Interactivity {
        self.element.interactivity()
    }
}

impl<E: StatefulInteractiveElement> StatefulInteractiveElement for HoverFilled<E> {}

#[cfg(test)]
mod tests {
    use super::*;

    const MOVE: Duration = Duration::from_millis(100);

    fn ms(value: u64) -> Duration {
        Duration::from_millis(value)
    }

    fn close(left: f32, right: f32) -> bool {
        (left - right).abs() < 1e-3
    }

    #[test]
    fn a_value_eases_from_rest_to_its_target_and_stays() {
        let start = Instant::now();
        let mut eased = Eased::at(0.0);
        assert!(eased.is_settled(start));
        eased.retarget(10.0, start, MOVE, motion::ease_out);
        assert!(close(eased.value(start), 0.0));
        let middle = eased.value(start + ms(30));
        assert!(middle > 5.0 && middle < 10.0, "{middle}");
        assert!(!eased.is_settled(start + ms(99)));
        assert!(eased.is_settled(start + ms(100)));
        assert!(close(eased.value(start + ms(100)), 10.0));
    }

    #[test]
    fn a_new_target_on_the_way_continues_from_where_the_value_is() {
        let start = Instant::now();
        let mut eased = Eased::at(0.0);
        eased.retarget(10.0, start, MOVE, motion::ease_out);
        // Turned round again and again, at any moment: the value never jumps, and never
        // leaves the range it moves in.
        let mut now = start;
        for (step, target) in [0.0, 10.0, 0.0, 4.0, 10.0].into_iter().enumerate() {
            now += ms(7 + 9 * u64::try_from(step).unwrap());
            let before = eased.value(now);
            eased.retarget(target, now, MOVE, motion::ease_out);
            let after = eased.value(now);
            assert!(close(before, after), "jumped from {before} to {after}");
            assert!((0.0..=10.0).contains(&after));
        }
        assert!(close(eased.value(now + MOVE), 10.0));
    }

    #[test]
    fn the_same_target_again_does_not_restart_the_move() {
        let start = Instant::now();
        let mut eased = Eased::at(0.0);
        eased.retarget(1.0, start, MOVE, motion::ease_out);
        eased.retarget(1.0, start + ms(90), MOVE, motion::ease_out);
        assert!(eased.is_settled(start + ms(100)));
    }

    #[test]
    fn a_hover_fill_shows_in_its_first_frame_and_is_full_in_time() {
        let (first, settled) = hover_progress(Duration::ZERO);
        assert!(first > 0.2 && first < 0.8, "{first}");
        assert!(!settled);
        let mut previous = first;
        for elapsed in 1..motion::HOVER_IN.as_millis() {
            let (amount, _) = hover_progress(ms(u64::try_from(elapsed).unwrap()));
            assert!(amount >= previous);
            previous = amount;
        }
        assert_eq!(hover_progress(motion::HOVER_IN), (1.0, true));
    }

    #[test]
    fn a_fill_blends_from_the_background_it_covers() {
        let grey = |level: f32| -> Hsla {
            Rgba {
                r: level,
                g: level,
                b: level,
                a: 1.0,
            }
            .into()
        };
        let (rest, hover) = (grey(0.2), grey(0.4));
        let half = Rgba::from(mix(Some(rest), hover, 0.5));
        assert!(close(half.r, 0.3) && close(half.a, 1.0), "{half:?}");
        assert_eq!(mix(Some(rest), hover, 1.0), hover);
        assert!(close(Rgba::from(mix(Some(rest), hover, 0.0)).r, 0.2));
        // Over nothing the fill itself grows more opaque and keeps its colour.
        let bare = Rgba::from(mix(None, hover, 0.5));
        assert!(close(bare.r, 0.4) && close(bare.a, 0.5), "{bare:?}");
    }
}
