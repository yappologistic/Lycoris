//! What tells the hover card where the pointer is: a text's links, watched as the pointer
//! moves over the text.
//!
//! GPUI's own report of the hovered character goes quiet once the pointer has left a text
//! and comes back to the same character, so the text is watched here instead.

use std::ops::Range;
use std::rc::Rc;

use gpui::{
    AnyElement, App, Bounds, DispatchPhase, Element, ElementId, GlobalElementId, Hitbox,
    HitboxBehavior, InspectorElementId, IntoElement as _, LayoutId, MouseMoveEvent, Pixels,
    SharedString, TextLayout, Window,
};

/// `element`, the text laid out as `layout`, telling the hover card when the pointer is on
/// one of `links` (a byte range of the text and the address it opens).
pub(crate) fn anchored(
    element: AnyElement,
    layout: &TextLayout,
    links: Rc<[(Range<usize>, SharedString)]>,
) -> AnyElement {
    if links.is_empty() {
        return element;
    }
    Anchors {
        element,
        layout: layout.clone(),
        links,
    }
    .into_any_element()
}

/// A text element whose links show hover cards.
struct Anchors {
    element: AnyElement,
    layout: TextLayout,
    links: Rc<[(Range<usize>, SharedString)]>,
}

impl Element for Anchors {
    type RequestLayoutState = ();
    type PrepaintState = Hitbox;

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
        (self.element.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Hitbox {
        self.element.prepaint(window, cx);
        // Says whether the pointer is on the text itself, not on something drawn over it.
        window.insert_hitbox(bounds, HitboxBehavior::Normal)
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        (): &mut (),
        hitbox: &mut Hitbox,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.element.paint(window, cx);
        let hitbox = hitbox.clone();
        let layout = self.layout.clone();
        let links = self.links.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
            // Off the text the card's own watch ends the hover.
            if phase != DispatchPhase::Bubble || !hitbox.is_hovered(window) {
                return;
            }
            let link = layout
                .index_for_position(event.position)
                .ok()
                .and_then(|index| links.iter().find(|(range, _)| range.contains(&index)));
            match link {
                Some((range, url)) => super::point_at(url, range, &layout, cx),
                None => super::leave(cx),
            }
        });
    }
}
