//! Bringing the composer into view ([`Timeline::reveal_composer`]).
//!
//! The composer is the bottom of the timeline's footer. On a page too narrow for the
//! metadata column, that column sits under the footer in the same row
//! ([`Timeline::set_footer_below`]). The end of the timeline is then the column, and
//! [`Timeline::scroll_to_end`] can leave the composer above the viewport. Anything drawn
//! anchored to the composer, such as the saved-reply picker (Ctrl+.), would then be clamped
//! to the top of the window.
//!
//! So the footer row records two things while it is laid out: where the row starts, and
//! where the footer part ends (both through [`FooterExtent`]'s watchers). A reveal first
//! scrolls to the end, which always draws the footer row because it is the last row. It
//! then waits for a fresh measurement and scrolls so the footer's bottom edge (the
//! composer's) sits [`REVEAL_MARGIN`] rem above the bottom of the viewport. If the footer is
//! shorter than that, the footer's top goes to the top of the viewport instead. The
//! measurement is taken after the request, so the result is never based on an older
//! layout. This costs at most two extra frames, and only after a request: a settled page
//! asks for no frame.
//!
//! Without a column under the footer, the end of the timeline is the composer's end, and the
//! scroll to the end is the whole reveal.
//!
//! A part of the footer can ask for itself too ([`Timeline::reveal_footer_part`]): a pull
//! request's merge box when its confirmation opens. It hands in its bounds from the last
//! frame; with the row's top from the same frame that gives its place in the row, whatever
//! the scroll was.

use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    App, Bounds, Context, Entity, EntityId, IntoElement, ListOffset, Pixels, Styled as _, Window,
    canvas,
};

use super::Timeline;
use crate::conversation::Composer;
use crate::conversation::composer::RevealComposer;

/// The space left under the composer after a reveal, in rem.
const REVEAL_MARGIN: f32 = 1.;

/// What the footer row measured in its last layout, and whether a reveal is waiting for it.
/// Clones share the same cells.
#[derive(Debug, Clone, Default)]
pub(super) struct FooterExtent {
    /// The row's top edge in window coordinates, in the frame it was last laid out.
    row_top: Rc<Cell<Option<Pixels>>>,
    /// The footer part's bottom edge, measured from the row's top. `None` until the footer
    /// is laid out after the latest reveal request.
    bottom: Rc<Cell<Option<Pixels>>>,
    /// A reveal waits for `bottom`.
    pending: Rc<Cell<bool>>,
}

impl FooterExtent {
    /// An empty element that fills the footer row and records where the row starts. Mount
    /// it as the row's first child, so it is laid out before [`Self::footer_watcher`].
    pub(super) fn row_watcher(&self) -> impl IntoElement {
        let row_top = self.row_top.clone();
        canvas(
            move |bounds: Bounds<Pixels>, _: &mut Window, _: &mut App| {
                row_top.set(Some(bounds.top()));
            },
            |_, (), _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }

    /// An empty element that fills the footer part and records where it ends, measured from
    /// the row's top. If a reveal is waiting, it asks `timeline` to draw again on the next
    /// frame, so the reveal can use the new measurement. Mount it inside a `relative`
    /// wrapper around the footer.
    pub(super) fn footer_watcher(&self, timeline: EntityId) -> impl IntoElement {
        let extent = self.clone();
        canvas(
            move |bounds: Bounds<Pixels>, window: &mut Window, _: &mut App| {
                let Some(row_top) = extent.row_top.get() else {
                    return;
                };
                extent.bottom.set(Some(bounds.bottom() - row_top));
                if extent.pending.get() {
                    window.on_next_frame(move |_, cx| cx.notify(timeline));
                }
            },
            |_, (), _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }
}

impl Timeline {
    /// Scrolls the composer at the end of the conversation into view, even when the
    /// metadata column is drawn under it (module docs). This is the first step for anything
    /// drawn anchored to the composer.
    pub fn reveal_composer(&mut self, cx: &mut Context<'_, Self>) {
        self.scroll_to_end(cx);
        self.footer_extent.bottom.set(None);
        self.footer_extent.pending.set(true);
    }

    /// Scrolls so `part`, a piece of the footer drawn in the last frame (window coordinates),
    /// is in view: nothing when it already is; else its bottom edge `REVEAL_MARGIN` rem
    /// above the bottom of the viewport. A part taller than the viewport keeps its bottom
    /// (where a confirmation's buttons are) in view.
    pub fn reveal_footer_part(
        &mut self,
        part: Bounds<Pixels>,
        window: &Window,
        cx: &mut Context<'_, Self>,
    ) {
        let viewport = self.list.viewport_bounds();
        let Some(row_top) = self.footer_extent.row_top.get() else {
            return;
        };
        if !self.footer_shown || viewport.size.height <= Pixels::ZERO {
            return;
        }
        if part.top() >= viewport.top() && part.bottom() <= viewport.bottom() {
            return;
        }
        let margin = window.rem_size() * REVEAL_MARGIN;
        let bottom = part.bottom() - row_top;
        self.list.scroll_to(ListOffset {
            item_ix: self.shown_rows.len(),
            offset_in_item: (bottom + margin - viewport.size.height).max(Pixels::ZERO),
        });
        self.end_pending = false;
        self.footer_extent.pending.set(false);
        cx.notify();
    }

    /// Whether a reveal is still waiting for the footer's measurement, for the tests.
    pub fn reveal_pending(&self) -> bool {
        self.footer_extent.pending.get()
    }

    /// Finishes a waiting reveal once the footer was measured after the request. Called at
    /// the start of every render; without a waiting reveal it does nothing.
    pub(super) fn settle_reveal(&mut self, window: &Window) {
        let extent = &self.footer_extent;
        if !extent.pending.get() || !self.footer_shown {
            return;
        }
        if self.footer_below.is_none() {
            // The end of the timeline is the composer's end: the scroll to the end was it.
            extent.pending.set(false);
            return;
        }
        let Some(bottom) = extent.bottom.get() else {
            return;
        };
        let viewport = self.list.viewport_bounds().size.height;
        if viewport <= Pixels::ZERO {
            return;
        }
        let margin = window.rem_size() * REVEAL_MARGIN;
        let offset = (bottom + margin - viewport).max(Pixels::ZERO);
        self.list.scroll_to(ListOffset {
            item_ix: self.shown_rows.len(),
            offset_in_item: offset,
        });
        self.end_pending = false;
        extent.pending.set(false);
    }

    /// Follows [`RevealComposer`] from the composer a quote reply writes into, the footer's
    /// composer. Called whenever either one changes.
    pub(super) fn watch_composer(&mut self, cx: &mut Context<'_, Self>) {
        self.composer_reveal = self.quote_target().map(|composer: Entity<Composer>| {
            cx.subscribe(&composer, |this, _, _: &RevealComposer, cx| {
                this.reveal_composer(cx);
            })
        });
    }
}
