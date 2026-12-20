//! Popovers: the level-2 surface and the two ways to place one.
//!
//! A popover is drawn above everything else and kept inside the window. [`PopoverAnchor`]
//! attaches it to a trigger (selects, menu buttons) and moves it above the trigger when there
//! is no room below; [`popover_at`] places it at a point (context menus at the pointer). The
//! view that owns the trigger decides when the popover is open and closes it when the content
//! emits `DismissEvent`.

use gpui::{
    AnyElement, App, AvailableSpace, Bounds, Div, Element, ElementId, GlobalElementId,
    InspectorElementId, InteractiveElement as _, IntoElement, LayoutId, ParentElement, Pixels,
    Point, Refineable as _, RenderOnce, Size, StyleRefinement, Styled, Window, anchored, deferred,
    div, point, prelude::FluentBuilder as _,
};
use lycoris_theme::{ActiveTheme as _, Elevation, metrics};

/// Popovers draw above other deferred content such as tooltips' anchors.
const POPOVER_PRIORITY: usize = 1;

/// The inner padding of a [`PopoverSurface`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PopoverPadding {
    /// 4 px, for menus and lists, so item fills sit concentric inside the 8 px corners.
    #[default]
    List,
    /// 16 px, for small forms (create branch, stash).
    Form,
}

/// The box every popover, menu and select list draws in: `bg.raised`, radius 8 and the
/// level-2 shadow, with no outline. It swallows clicks so they never reach what lies
/// underneath.
#[derive(IntoElement)]
pub struct PopoverSurface {
    padding: PopoverPadding,
    base: Div,
}

impl PopoverSurface {
    /// An empty surface with list padding.
    pub fn new() -> Self {
        Self {
            padding: PopoverPadding::List,
            base: div(),
        }
    }

    /// Sets the inner padding.
    #[must_use]
    pub fn padding(mut self, padding: PopoverPadding) -> Self {
        self.padding = padding;
        self
    }
}

impl Default for PopoverSurface {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for PopoverSurface {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PopoverSurface")
            .field("padding", &self.padding)
            .finish_non_exhaustive()
    }
}

impl ParentElement for PopoverSurface {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.base.extend(elements);
    }
}

impl Styled for PopoverSurface {
    fn style(&mut self) -> &mut StyleRefinement {
        self.base.style()
    }
}

impl RenderOnce for PopoverSurface {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let mut base = self.base;
        // The surface's look first, then whatever the caller styled (a width) on top.
        let caller = base.style().clone();
        let mut look = div()
            .flex()
            .flex_col()
            .rounded(metrics::RADIUS_LG)
            // A raised fill and shadow lift it; no outline.
            .bg(colors.bg_raised)
            .shadow(Elevation::Level2.shadow(theme.appearance))
            .font_family(theme.typography.ui_family.clone())
            .text_color(colors.text_primary)
            .map(|surface| match self.padding {
                PopoverPadding::List => surface.p_1(),
                PopoverPadding::Form => surface.p_4(),
            });
        look.style().refine(&caller);
        *base.style() = look.style().clone();
        base.occlude()
    }
}

/// Where a [`PopoverAnchor`] places its popover relative to the trigger.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PopoverPlacement {
    /// Below the trigger, left edges aligned (selects, most menus).
    #[default]
    BelowStart,
    /// Below the trigger, right edges aligned (menus opened from the right end of a header).
    BelowEnd,
    /// To the right of the trigger, top edges aligned (submenus).
    RightStart,
}

impl PopoverPlacement {
    /// The trigger corner the popover attaches to, the popover corner placed there, and the
    /// gap between them.
    fn geometry(self) -> (gpui::Anchor, gpui::Anchor, Point<Pixels>) {
        use gpui::Anchor;
        let gap = metrics::POPOVER_OFFSET;
        match self {
            Self::BelowStart => (
                Anchor::BottomLeft,
                Anchor::TopLeft,
                point(Pixels::ZERO, gap),
            ),
            Self::BelowEnd => (
                Anchor::BottomRight,
                Anchor::TopRight,
                point(Pixels::ZERO, gap),
            ),
            // A submenu overlaps its menu's padding so its items line up with the row.
            Self::RightStart => (
                Anchor::TopRight,
                Anchor::TopLeft,
                point(Pixels::ZERO, -metrics::POPOVER_OFFSET),
            ),
        }
    }
}

/// Wraps a trigger and, while `popover` is set, draws it attached to the trigger.
///
/// The popover keeps an 8 px margin from the window edges and flips to the other side of the
/// trigger when it would not fit.
pub struct PopoverAnchor {
    trigger: AnyElement,
    popover: Option<AnyElement>,
    placement: PopoverPlacement,
    match_trigger_width: bool,
}

impl PopoverAnchor {
    /// Wraps `trigger`, with no popover open.
    pub fn new(trigger: impl IntoElement) -> Self {
        Self {
            trigger: trigger.into_any_element(),
            popover: None,
            placement: PopoverPlacement::BelowStart,
            match_trigger_width: false,
        }
    }

    /// Shows `popover` (usually a `Menu` entity or a [`PopoverSurface`]) when it is `Some`.
    #[must_use]
    pub fn popover(mut self, popover: Option<impl IntoElement>) -> Self {
        self.popover = popover.map(IntoElement::into_any_element);
        self
    }

    /// Makes the popover at least as wide as the trigger, as a select's list is.
    #[must_use]
    pub fn match_trigger_width(mut self) -> Self {
        self.match_trigger_width = true;
        self
    }

    /// Sets where the popover goes.
    #[must_use]
    pub fn placement(mut self, placement: PopoverPlacement) -> Self {
        self.placement = placement;
        self
    }
}

impl std::fmt::Debug for PopoverAnchor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PopoverAnchor")
            .field("open", &self.popover.is_some())
            .field("placement", &self.placement)
            .finish_non_exhaustive()
    }
}

impl Element for PopoverAnchor {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.trigger.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.trigger.prepaint(window, cx);
        let Some(popover) = self.popover.take() else {
            return;
        };
        // The trigger's bounds are known only now, so the popover is laid out here as its own
        // root and handed to the deferred pass, which draws it after everything else.
        let popover = if self.match_trigger_width {
            div()
                .flex()
                .flex_col()
                .min_w(bounds.size.width)
                .child(popover)
                .into_any_element()
        } else {
            popover
        };
        let (corner, anchor, offset) = self.placement.geometry();
        let mut element = anchored()
            .attach(bounds, corner)
            .anchor(anchor)
            .offset(offset)
            .snap_to_window_with_margin(metrics::POPOVER_WINDOW_MARGIN)
            .child(popover)
            .into_any_element();
        element.layout_as_root(
            Size {
                width: AvailableSpace::MinContent,
                height: AvailableSpace::MinContent,
            },
            window,
            cx,
        );
        window.defer_draw(element, Point::default(), POPOVER_PRIORITY, None);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        (): &mut (),
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.trigger.paint(window, cx);
    }
}

/// Draws `content` with its top-left corner at `position` (window coordinates), kept inside
/// the window: the placement of context menus, which open at the pointer.
pub fn popover_at(position: Point<Pixels>, content: impl IntoElement) -> impl IntoElement {
    deferred(
        anchored()
            .position(position)
            .snap_to_window_with_margin(metrics::POPOVER_WINDOW_MARGIN)
            .child(content),
    )
    .with_priority(POPOVER_PRIORITY)
}
