//! Splitters between resizable panes.

use std::{fmt, rc::Rc};

use gpui::{
    App, Axis, ClickEvent, CursorStyle, DispatchPhase, ElementId, InteractiveElement as _,
    IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement as _,
    Pixels, Point, RenderOnce, StatefulInteractiveElement as _, Styled as _, Window, canvas, div,
    prelude::FluentBuilder as _,
};
use lycoris_theme::{ActiveTheme as _, metrics};

use crate::Interaction;

type ResizeHandler = Rc<dyn Fn(Pixels, &mut Window, &mut App) + 'static>;
type ResetHandler = Rc<dyn Fn(&mut Window, &mut App) + 'static>;

/// A drag in progress: where it started and how big the pane was then.
#[derive(Clone, Copy, Default)]
struct Drag {
    from: Option<(Pixels, Pixels)>,
}

/// A 1 px `border.subtle` line between two panes with a 6 px hit area centred on it. It
/// turns `border.strong` on hover and while dragging, shows the resize cursor, and reports
/// the pane's new size, clamped to its range, as the pointer moves. A double-click asks for
/// the default size.
///
/// The splitter resizes one pane: the pane before it (left or above) by default, or the
/// pane after it with [`Splitter::resizes_following`]. The owner stores the size and
/// persists it per screen. [`Splitter::nudge`] computes a keyboard resize within the same
/// limits.
#[derive(IntoElement)]
pub struct Splitter {
    id: ElementId,
    axis: Axis,
    size: Pixels,
    min: Pixels,
    max: Pixels,
    following: bool,
    interaction: Option<Interaction>,
    on_resize: Option<ResizeHandler>,
    on_reset: Option<ResetHandler>,
}

impl Splitter {
    /// A splitter between panes laid out along `axis` (a vertical line for
    /// [`Axis::Horizontal`]), resizing a pane that is now `size` long.
    pub fn new(id: impl Into<ElementId>, axis: Axis, size: Pixels) -> Self {
        Self {
            id: id.into(),
            axis,
            size,
            min: Pixels::ZERO,
            max: Pixels::MAX,
            following: false,
            interaction: None,
            on_resize: None,
            on_reset: None,
        }
    }

    /// Keeps the pane between `min` and `max`.
    #[must_use]
    pub fn range(mut self, min: Pixels, max: Pixels) -> Self {
        self.min = min;
        self.max = max.max(min);
        self
    }

    /// Resizes the pane after the splitter (right or below) instead of the one before it.
    #[must_use]
    pub fn resizes_following(mut self) -> Self {
        self.following = true;
        self
    }

    /// Forces an interaction look ([`Interaction::Hovered`] shows the dragging colour).
    #[must_use]
    pub fn interaction(mut self, interaction: Option<Interaction>) -> Self {
        self.interaction = interaction;
        self
    }

    /// Runs `handler` with the pane's new size while it is dragged.
    #[must_use]
    pub fn on_resize(mut self, handler: impl Fn(Pixels, &mut Window, &mut App) + 'static) -> Self {
        self.on_resize = Some(Rc::new(handler));
        self
    }

    /// Runs `handler` on a double-click, to restore the default size.
    #[must_use]
    pub fn on_reset(mut self, handler: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_reset = Some(Rc::new(handler));
        self
    }

    /// The pane's size after growing it by `delta` (shrinking it when negative), kept within
    /// [`Splitter::range`]: the keyboard counterpart of a drag (Ctrl+9 / Ctrl+8 step by
    /// `metrics::PANE_RESIZE_STEP`). `delta` always grows the pane this splitter resizes,
    /// whichever side of the splitter it is on. The owner stores the result as it stores a
    /// size from [`Splitter::on_resize`].
    #[must_use]
    pub fn nudge(&self, delta: Pixels) -> Pixels {
        (self.size + delta).clamp(self.min, self.max)
    }
}

impl fmt::Debug for Splitter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Splitter")
            .field("id", &self.id)
            .field("axis", &self.axis)
            .field("size", &self.size)
            .field("min", &self.min)
            .field("max", &self.max)
            .finish_non_exhaustive()
    }
}

/// The coordinate of `position` along `axis`.
fn along(axis: Axis, position: Point<Pixels>) -> Pixels {
    match axis {
        Axis::Horizontal => position.x,
        Axis::Vertical => position.y,
    }
}

impl RenderOnce for Splitter {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let drag =
            window.use_keyed_state(ElementId::from((self.id.clone(), "drag")), cx, |_, _| {
                Drag::default()
            });
        let dragging = drag.read(cx).from.is_some();
        let colors = cx.theme().colors;
        let strong = dragging || self.interaction == Some(Interaction::Hovered);
        let line = if strong {
            colors.border_strong
        } else {
            colors.border_subtle
        };
        let cursor = match self.axis {
            Axis::Horizontal => CursorStyle::ResizeColumn,
            Axis::Vertical => CursorStyle::ResizeRow,
        };
        // The hit area overhangs the 1 px line equally on both sides.
        let overhang = (metrics::SPLITTER_HIT_AREA - metrics::HAIRLINE) / 2.;
        let axis = self.axis;
        let (size, min, max, following) = (self.size, self.min, self.max, self.following);
        let group = format!("lycoris-splitter-{}", self.id);

        let visible_line = div()
            .absolute()
            .bg(line)
            .group_hover(group.clone(), move |style| style.bg(colors.border_strong))
            .map(|visible| match axis {
                Axis::Horizontal => visible
                    .top_0()
                    .bottom_0()
                    .left(overhang)
                    .w(metrics::HAIRLINE),
                Axis::Vertical => visible
                    .left_0()
                    .right_0()
                    .top(overhang)
                    .h(metrics::HAIRLINE),
            });
        let hit_area = div()
            .id(ElementId::from((self.id.clone(), "hit")))
            .group(group)
            .absolute()
            .cursor(cursor)
            .map(|hit| match axis {
                Axis::Horizontal => hit
                    .top_0()
                    .bottom_0()
                    .left(-overhang)
                    .w(metrics::SPLITTER_HIT_AREA),
                Axis::Vertical => hit
                    .left_0()
                    .right_0()
                    .top(-overhang)
                    .h(metrics::SPLITTER_HIT_AREA),
            })
            .on_mouse_down(MouseButton::Left, {
                let drag = drag.clone();
                move |event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    let start = along(axis, event.position);
                    drag.update(cx, |drag, cx| {
                        drag.from = Some((start, size));
                        cx.notify();
                    });
                }
            })
            .child(visible_line)
            .when_some(self.on_reset, |hit, reset| {
                hit.on_click(move |event: &ClickEvent, window, cx| {
                    if event.click_count() == 2 {
                        reset(window, cx);
                    }
                })
            });

        // While dragging, the pointer is followed anywhere in the window, not only over the
        // hit area, and the resize cursor stays on.
        let tracker = dragging.then(|| {
            let drag = drag.clone();
            let on_resize = self.on_resize.clone();
            canvas(
                |_, _, _| (),
                move |_, (), window, _| {
                    window.set_window_cursor_style(cursor);
                    let moving = drag.clone();
                    window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                        if phase != DispatchPhase::Bubble {
                            return;
                        }
                        let Some((start, start_size)) = moving.read(cx).from else {
                            return;
                        };
                        let delta = along(axis, event.position) - start;
                        let delta = if following { -delta } else { delta };
                        let next = (start_size + delta).clamp(min, max);
                        if let Some(handler) = on_resize.as_ref() {
                            handler(next, window, cx);
                        }
                    });
                    let ending = drag.clone();
                    window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                        if phase == DispatchPhase::Bubble {
                            ending.update(cx, |drag, cx| {
                                drag.from = None;
                                cx.notify();
                            });
                        }
                    });
                },
            )
            .absolute()
            .size_0()
        });

        div()
            .id(self.id)
            .relative()
            .flex_none()
            .map(|split| match axis {
                Axis::Horizontal => split.w(metrics::HAIRLINE).h_full(),
                Axis::Vertical => split.h(metrics::HAIRLINE).w_full(),
            })
            .child(hit_area)
            .children(tracker)
    }
}
