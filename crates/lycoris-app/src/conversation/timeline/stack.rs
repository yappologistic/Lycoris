//! [`MetaPlacement`]: where a conversation page draws its metadata column. Beside the
//! timeline, or, on a page too narrow for both ([`metrics::CONVERSATION_STACK_WIDTH`]),
//! under the composer inside the timeline's scroll, as [`Timeline::set_footer_below`].
//!
//! A host keeps one, calls [`MetaPlacement::place`] at the start of its render and mounts
//! [`MetaPlacement::watcher`] in its page column (`conversation::page_column()`, made
//! `relative`):
//!
//! ```text
//! let stacked = self.placement.place(&self.timeline, &self.meta.clone().into(), window, cx);
//! // …the page column (.relative()): the timeline, the metadata column only when
//! //    !stacked, then self.placement.watcher(cx.entity_id())
//! ```
//!
//! The page measures its own width while it is laid out and keeps it for the next frame. A
//! page drawn for the first time has no width yet; it guesses from the window (the shell's
//! sidebar or rail, the sheet margins and the page padding), so a small window draws the
//! stacked page in its first frame. When the measured width disagrees with the layout just
//! drawn, the page draws once more, on the next frame; a window that is not being resized
//! draws no extra frame.

use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    AnyView, App, Bounds, Entity, EntityId, IntoElement, Pixels, Styled as _, Window, canvas,
};
use lycoris_theme::metrics;

use super::Timeline;

/// Where a conversation page's metadata column goes (module docs).
#[derive(Debug, Default)]
pub(crate) struct MetaPlacement {
    width: PageWidth,
    stacked: bool,
}

impl MetaPlacement {
    /// Decides this frame's layout and, when it changed, moves `meta` under `timeline`'s
    /// footer or takes it out again (measuring only the footer's row). Returns whether the
    /// column is under the timeline.
    pub(crate) fn place(
        &mut self,
        timeline: &Entity<Timeline>,
        meta: &AnyView,
        window: &Window,
        cx: &mut App,
    ) -> bool {
        let stacked = self.width.stacked(window);
        if stacked != self.stacked {
            self.stacked = stacked;
            let below = stacked.then(|| meta.clone());
            timeline.update(cx, |timeline, cx| timeline.set_footer_below(below, cx));
        }
        stacked
    }

    /// Whether the column is under the timeline.
    pub(crate) fn stacked(&self) -> bool {
        self.stacked
    }

    /// The element that measures the page (see [`PageWidth::watcher`]); `view` is the host.
    pub(crate) fn watcher(&self, view: EntityId) -> impl IntoElement {
        self.width.watcher(self.stacked, view)
    }
}

/// Whether a page `width` wide (its column, less the side padding) stacks its metadata
/// column under the timeline.
pub(crate) fn stacks(width: Pixels) -> bool {
    width < metrics::CONVERSATION_STACK_WIDTH
}

/// A conversation page's last measured width, shared with the element that measures it.
#[derive(Debug, Clone, Default)]
struct PageWidth {
    measured: Rc<Cell<Option<Pixels>>>,
}

impl PageWidth {
    /// Whether the page stacks: by the width measured in the last frame, else by the guess
    /// from the window's width (module docs).
    fn stacked(&self, window: &Window) -> bool {
        stacks(
            self.measured
                .get()
                .unwrap_or_else(|| guess(window.viewport_size().width, window.rem_size())),
        )
    }

    /// An empty element filling the page column that records the page's width (the
    /// column less its side padding) as it is laid out and, when that width calls for the
    /// other layout than `stacked` (the one just drawn), asks `view` to draw again on the
    /// next frame. Mount it as a child of the page column, made `relative`.
    fn watcher(&self, stacked: bool, view: EntityId) -> impl IntoElement {
        let measured = self.measured.clone();
        canvas(
            move |bounds: Bounds<Pixels>, window: &mut Window, _: &mut App| {
                let width = bounds.size.width - padding(window.rem_size());
                if width <= Pixels::ZERO {
                    return;
                }
                measured.set(Some(width));
                if stacks(width) != stacked {
                    window.on_next_frame(move |_, cx| cx.notify(view));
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

/// The page width a window `viewport` wide leaves with `rem` as the root font size: less
/// the shell's sidebar (its rail below the rail breakpoint), the sheet's margins and the
/// page column's side padding.
fn guess(viewport: Pixels, rem: Pixels) -> Pixels {
    let sidebar = if viewport < metrics::SIDEBAR_RAIL_BREAKPOINT {
        metrics::SIDEBAR_RAIL_WIDTH
    } else {
        metrics::SIDEBAR_WIDTH
    };
    viewport - sidebar - metrics::SHEET_MARGIN * 2. - padding(rem)
}

/// The page column's side padding, both sides, with `rem` as the root font size
/// (`page_column`'s `px_6`: 1.5 rem a side).
fn padding(rem: Pixels) -> Pixels {
    rem * 3.
}

#[cfg(test)]
mod tests {
    use gpui::px;

    use super::*;

    #[test]
    fn the_smallest_window_stacks_and_a_wide_one_does_not() {
        // 800 wide: rail 48, margins 16, padding 48 leave 688, under the 752 the column
        // needs beside the timeline.
        let rem = px(16.);
        assert_eq!(guess(px(800.), rem), px(688.));
        assert!(stacks(guess(px(800.), rem)));
        assert!(!stacks(guess(px(1280.), rem)));
        assert!(stacks(px(751.)) && !stacks(px(752.)));
    }
}
