//! [`LazyRow`]: a row of a scrolled column that is built only when it is in view.
//!
//! GPUI's `uniform_list` draws only the rows in view when every row has the same height. A
//! column that also holds something of another height (a header, a row opened into a block)
//! scrolls as a `div` with `overflow_y_scroll`, which builds, lays out and shapes every child on
//! every frame. A `LazyRow` takes its place in that layout from its height alone, and asks for
//! its contents once the frame knows where it is. So the scroll handle keeps a place for every
//! row, and a frame costs the rows in view.

use std::fmt;
use std::panic::Location;

use gpui::{
    AnyElement, App, AvailableSpace, Bounds, Element, ElementId, GlobalElementId,
    InspectorElementId, IntoElement, LayoutId, ParentElement as _, Pixels, Style, Styled as _,
    Window, div, relative,
};

type Build = Box<dyn FnOnce(&mut Window, &mut App) -> Option<AnyElement>>;

/// A full-width child of a fixed height, built when some of it is in view (module docs).
pub struct LazyRow {
    height: Pixels,
    build: Option<Build>,
}

impl fmt::Debug for LazyRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LazyRow")
            .field("height", &self.height)
            .finish_non_exhaustive()
    }
}

impl LazyRow {
    /// A row `height` high with what `build` returns, which must be of that height; `None` leaves
    /// its place empty. `build` runs while the frame is laid out, so it may update entities, the
    /// drawn view included.
    pub fn new<E: IntoElement>(
        height: Pixels,
        build: impl FnOnce(&mut Window, &mut App) -> Option<E> + 'static,
    ) -> Self {
        LazyRow {
            height,
            build: Some(Box::new(move |window, cx| {
                build(window, cx).map(IntoElement::into_any_element)
            })),
        }
    }
}

impl Element for LazyRow {
    type RequestLayoutState = ();
    type PrepaintState = Option<AnyElement>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = self.height.into();
        style.flex_shrink = 0.;
        (window.request_layout(style, None, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Option<AnyElement> {
        if !bounds.intersects(&window.content_mask().bounds) {
            return None;
        }
        let row = self.build.take()?(window, cx)?;
        // Inside a block, as in the column: laid out alone, a flex row is as wide as its content.
        let mut row = div().w_full().child(row).into_any_element();
        let size = row.layout_as_root(bounds.size.map(AvailableSpace::Definite), window, cx);
        debug_assert!(
            (size.height - self.height).abs() < Pixels::from(1_f32),
            "a row {:?} high was given the place of one {:?} high",
            size.height,
            self.height
        );
        row.prepaint_at(bounds.origin, window, cx);
        Some(row)
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        (): &mut (),
        row: &mut Option<AnyElement>,
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(row) = row {
            row.paint(window, cx);
        }
    }
}
