//! Sideways scrolling of the graph gutter: when the rows around the viewport need more
//! lanes than the gutter can show even at the narrowest pitch (`graph.rs`), it shows a
//! window of them, with a fade slot on each side that has lanes out of view.
//!
//! - A horizontal wheel or touchpad swipe over the gutter, or the wheel with Shift, moves
//!   the window by whole lanes. Vertical wheel movement without Shift keeps scrolling the
//!   list, and nothing is taken over when every lane fits.
//! - Selecting a commit (keys, click, a jump or a reveal) brings its lane into view at the
//!   next draw, so the keyboard alone reaches every lane.
//!
//! The window's first column is kept across refreshes and vertical scrolling; the gutter
//! clamps it to the lanes the rows on screen need. Paint only: nothing is laid out again
//! and nothing is read from git.
//!
//! # Threading
//!
//! UI thread.

use std::ops::Range;

use gpui::{Context, Pixels, ScrollEvent, Window};

use super::CommitList;
use crate::screens::history::graph::{self, GraphSpacing};

/// Where the gutter's window of lanes is.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct GraphScroll {
    /// The first column shown when not every lane fits.
    first: u16,
    /// Wheel movement not yet worth a whole lane (positive: towards later columns).
    pending: Pixels,
    /// Whether the cursor's lane is brought into view at the next draw.
    reveal: bool,
}

impl CommitList {
    /// How the gutter was spaced for the rows the last frame drew (tests).
    pub(crate) fn graph_spacing(&self) -> GraphSpacing {
        self.graph_spacing
    }

    /// Brings the cursor's lane into view once the next frame is drawn.
    pub(super) fn reveal_cursor_lane(&mut self) {
        self.graph_scroll.reveal = true;
    }

    /// How the gutter is spaced for the rows in `visible`: for the lanes the rows from half
    /// a screenful above to half a screenful below them need (so the gutter has widened
    /// before wider rows scroll in), measured per block of rows so it does not change row by
    /// row, fitted to the list's width and scrolled to the kept window of lanes.
    ///
    /// Changes nothing: `uniform_list` also renders the first row alone to measure it, so a
    /// call may not be for the rows on screen. [`CommitList::settle_graph`] keeps what the
    /// frame's last (visible) rows used.
    pub(super) fn graph_spacing_for(&self, visible: Range<usize>) -> GraphSpacing {
        let needed = self.log.graph_width_in(graph::rows_around(visible));
        GraphSpacing::fit(needed, self.width, self.graph_scroll.first)
    }

    /// Once a frame is drawn, with the rows it drew last: moves the window of lanes to the
    /// cursor's lane when that was asked for, and remembers the spacing (for the
    /// working-copy row and the wheel). Draws again only when either changed, so a frame
    /// whose rows fit the remembered spacing settles at once.
    pub(super) fn settle_graph(&mut self, drawn: &Range<usize>, cx: &mut Context<'_, Self>) {
        let needed = self.log.graph_width_in(graph::rows_around(drawn.clone()));
        let mut spacing = GraphSpacing::fit(needed, self.width, self.graph_scroll.first);
        if std::mem::take(&mut self.graph_scroll.reveal)
            && let Some(column) = self.cursor_row().map(|row| row.graph.column)
        {
            spacing = GraphSpacing::fit(needed, self.width, spacing.reveal(column));
            if spacing.scrolls() {
                self.graph_scroll.first = spacing.first();
            }
        }
        if spacing != self.graph_spacing {
            self.graph_spacing = spacing;
            cx.notify();
        }
    }

    /// The wheel moved over the gutter: moves the window of lanes when the movement is
    /// sideways (or Shift is held) and some lanes are out of view. Returns whether it was
    /// taken, so the list does not scroll with it.
    pub(super) fn graph_wheel(
        &mut self,
        event: &ScrollEvent,
        window: &Window,
        cx: &mut Context<'_, Self>,
    ) -> bool {
        let spacing = self.graph_spacing;
        if !spacing.scrolls() {
            return false;
        }
        let delta = event.delta.pixel_delta(window.line_height());
        let sideways = if event.modifiers.shift {
            if delta.x == Pixels::ZERO {
                delta.y
            } else {
                delta.x
            }
        } else if delta.x.abs() > delta.y.abs() {
            delta.x
        } else {
            return false;
        };
        // Content follows the fingers: a swipe to the left (a negative delta) shows the
        // columns further right. Whole lanes are taken from the pixels gathered so far; the
        // rest waits for the next event, and no more than the whole range is kept.
        let pitch = spacing.pitch();
        let last = spacing.last_first();
        let limit = pitch * (f32::from(last) + 1.);
        let mut pending = (self.graph_scroll.pending - sideways).clamp(Pixels::ZERO - limit, limit);
        let mut first = spacing.first();
        while pending >= pitch {
            pending -= pitch;
            first = first.saturating_add(1);
        }
        while pending <= Pixels::ZERO - pitch {
            pending += pitch;
            first = first.saturating_sub(1);
        }
        self.graph_scroll.pending = pending;
        let first = first.min(last);
        if first != spacing.first() {
            self.graph_scroll.first = first;
            cx.notify();
        }
        true
    }
}
