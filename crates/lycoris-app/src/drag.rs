//! Dragging rows within a list: one model shared by History, the rebase
//! editor and the repository switcher, over GPUI's `on_drag` / `on_drag_move` / `on_drop`.
//!
//! Drag is never the only way: every drop does what a key already does, through the
//! same edit. The pieces:
//!
//! - [`DraggedRows`] is the value GPUI carries while the pointer moves: which list the rows
//!   came from, which rows, a label for the [`DragGhost`] that follows the pointer, and the
//!   list's generation (a drop on rows that were reloaded since does nothing).
//! - [`ListDrag`] lives in the list's view. Each pointer move over the list goes to
//!   [`ListDrag::track`], which finds the [`DropPlace`] (a line between two rows, or onto a
//!   row) from the pointer's height alone: **row index × row height**, never an element's
//!   bounds, because a virtualized list draws only some rows and `uniform_list` measures its
//!   first row alone before the visible range.
//! - In the band at the list's top and bottom edge the list scrolls by itself
//!   ([`autoscroll`]): a timer that runs only while the pointer stays in the band and the drag
//!   lasts, and is dropped with the drag.
//! - The list draws the place from memory in the frame of the move: [`drop_line`] between rows,
//!   the row's own "onto" fill, and [`drop_hint`] with what the drop would do or why it is
//!   refused.
//! - Esc cancels: [`Cancel`], bound in the [`DRAGGING`] key context the list adds while rows
//!   are dragged over it ([`ListDrag::cancel`]). Releasing the pointer outside the list, or
//!   anywhere GPUI ends the drag, ends it too: the list ends its [`ListDrag`] when it draws
//!   with no drag active (GPUI redraws the window when a drag ends).
//!
//! # Threading
//!
//! UI thread only. Moves do arithmetic on what the view holds; nothing reads git or the disk
//! during a drag (speed rule 6: hover and drag never wait).

mod actions;
mod autoscroll;
mod ghost;
mod indicator;

pub(crate) use actions::Cancel;

pub(crate) use autoscroll::{autoscroll, edge_step};
pub(crate) use ghost::DragGhost;
pub(crate) use indicator::{drop_hint, drop_line};

use std::ops::Range;

use gpui::{
    App, AppContext as _, Bounds, CursorStyle, EntityId, KeyContext, Pixels, Point, SharedString,
    Task, Window,
};

/// What a drag carries: rows of one list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DraggedRows {
    /// The view the rows belong to; another list ignores the drag.
    pub(crate) source: EntityId,
    /// The rows dragged (the selection when the grabbed row is in it, else that row).
    pub(crate) rows: Range<usize>,
    /// The list's generation when the drag started; the rows mean nothing after a reload.
    pub(crate) generation: u64,
    /// What the ghost says: a summary, a name, or "3 commits".
    pub(crate) label: SharedString,
}

impl DraggedRows {
    /// The ghost view for this drag, as GPUI's `on_drag` constructor wants it.
    pub(crate) fn ghost(
        dragged: &DraggedRows,
        _: Point<Pixels>,
        _: &mut Window,
        cx: &mut App,
    ) -> gpui::Entity<DragGhost> {
        let label = dragged.label.clone();
        cx.new(|_| DragGhost::new(label))
    }
}

/// Where a drop would land.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DropPlace {
    /// On the line just above row `n` (`n` = the row count: below the last row).
    Before(usize),
    /// Onto row `n` (squash in History and the rebase editor).
    Onto(usize),
}

impl DropPlace {
    /// The row whose top edge the indicator follows: the line's row, or the row dropped onto.
    pub(crate) fn row(self) -> usize {
        match self {
            DropPlace::Before(row) | DropPlace::Onto(row) => row,
        }
    }
}

/// The place for a pointer `content_y` below the top of the first row, in a list of `rows`
/// rows `row_height` high. With `onto`, the middle half of a row is "onto" it and its outer
/// quarters are the lines above and below; without, each half picks the nearer line. Above
/// the first row is the line before it; below the last, the line after it.
pub(crate) fn place_at(
    content_y: Pixels,
    row_height: Pixels,
    rows: usize,
    onto: bool,
) -> Option<DropPlace> {
    if rows == 0 || row_height <= Pixels::ZERO {
        return None;
    }
    if content_y < Pixels::ZERO {
        return Some(DropPlace::Before(0));
    }
    let position = content_y / row_height;
    // Truncation is the row index; the cast saturates for absurd heights.
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "position is non-negative here; saturating to usize is the intent"
    )]
    let row = position.floor() as usize;
    if row >= rows {
        return Some(DropPlace::Before(rows));
    }
    #[expect(
        clippy::cast_precision_loss,
        reason = "row counts stay far below f32's exact integer range in practice"
    )]
    let fraction = position - row as f32;
    Some(match (onto, fraction) {
        (true, f) if f < 0.25 => DropPlace::Before(row),
        (true, f) if f > 0.75 => DropPlace::Before(row + 1),
        (true, _) => DropPlace::Onto(row),
        (false, f) if f < 0.5 => DropPlace::Before(row),
        (false, _) => DropPlace::Before(row + 1),
    })
}

/// How a list lays out its rows, for [`ListDrag::track`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct RowLayout {
    /// Every row's height (density-aware: the list passes what it draws with).
    pub(crate) row_height: Pixels,
    /// How many rows there are.
    pub(crate) rows: usize,
    /// The space between the list's top edge and its first row (its top padding).
    pub(crate) inset_top: Pixels,
    /// How far the content is scrolled down, zero at the top.
    pub(crate) scroll_top: Pixels,
    /// Whether a row can be dropped onto.
    pub(crate) onto: bool,
}

/// Where the pointer was over the list at the last move, kept so autoscroll can place again
/// as the rows scroll under a still pointer.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Pointer {
    /// Its height inside the list's bounds.
    y: Pixels,
    /// The list's height.
    height: Pixels,
}

/// A drag in progress over one list, kept in the list's view (module docs).
#[derive(Default)]
pub(crate) struct ListDrag {
    pointer: Option<Pointer>,
    place: Option<DropPlace>,
    /// The autoscroll timer, only while the pointer is in an edge band.
    autoscroll: Option<Task<()>>,
}

impl std::fmt::Debug for ListDrag {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ListDrag")
            .field("place", &self.place)
            .field("autoscroll", &self.autoscroll.is_some())
            .finish_non_exhaustive()
    }
}

impl ListDrag {
    /// Where the drop would land, while the pointer is over the list.
    pub(crate) fn place(&self) -> Option<DropPlace> {
        self.place
    }

    /// Whether the autoscroll timer is running.
    pub(crate) fn is_autoscrolling(&self) -> bool {
        self.autoscroll.is_some()
    }

    /// Follows a pointer move: `pointer` in window coordinates over a list drawn in `bounds`.
    /// Outside the bounds there is no place and no autoscroll. Returns whether the place
    /// changed (the list redraws its indicator then).
    pub(crate) fn track(
        &mut self,
        pointer: Point<Pixels>,
        bounds: Bounds<Pixels>,
        layout: RowLayout,
    ) -> bool {
        let before = self.place;
        if bounds.contains(&pointer) {
            self.pointer = Some(Pointer {
                y: pointer.y - bounds.top(),
                height: bounds.size.height,
            });
        } else {
            self.pointer = None;
        }
        self.place_again(layout);
        self.place != before
    }

    /// Places again for the last pointer, after the rows scrolled under it.
    pub(crate) fn place_again(&mut self, layout: RowLayout) {
        self.place = self.pointer.and_then(|pointer| {
            place_at(
                pointer.y - layout.inset_top + layout.scroll_top,
                layout.row_height,
                layout.rows,
                layout.onto,
            )
        });
    }

    /// The pointer's height inside the list's drawn bounds, while it is over them: for a
    /// list whose rows differ in height and which places the drop itself.
    pub(crate) fn pointer_y(&self) -> Option<Pixels> {
        self.pointer.map(|pointer| pointer.y)
    }

    /// How far the list should scroll at the next tick: negative up, positive down, zero
    /// outside the edge bands.
    pub(crate) fn step(&self) -> Pixels {
        self.pointer
            .map_or(Pixels::ZERO, |pointer| edge_step(pointer.y, pointer.height))
    }

    /// Whether a timer should start: the pointer is in a band and none runs.
    pub(crate) fn wants_autoscroll(&self) -> bool {
        self.autoscroll.is_none() && self.step() != Pixels::ZERO
    }

    /// Keeps the autoscroll timer started for this drag.
    pub(crate) fn set_autoscroll(&mut self, task: Task<()>) {
        self.autoscroll = Some(task);
    }

    /// The timer's tick found nothing to do (the pointer left the band, or the drag ended):
    /// it is let go and finishes on its own.
    pub(crate) fn autoscroll_finished(&mut self) {
        if let Some(task) = self.autoscroll.take() {
            task.detach();
        }
    }

    /// Ends the drag: no place, no timer. Returns whether anything was showing.
    pub(crate) fn end(&mut self) -> bool {
        let showing = self.place.is_some() || self.pointer.is_some() || self.autoscroll.is_some();
        self.place = None;
        self.pointer = None;
        self.autoscroll = None;
        showing
    }

    /// Esc during a drag ([`Cancel`]): stops GPUI's drag and ends this one; nothing drops.
    pub(crate) fn cancel(&mut self, window: &mut Window, cx: &mut App) {
        cx.stop_active_drag(window);
        self.end();
    }
}

/// The key context identifier a list adds to its own while rows are dragged over it, so
/// [`Cancel`]'s Esc applies there and then only.
pub(crate) const DRAGGING: &str = "Dragging";

/// A list's key context: `name`, plus [`DRAGGING`] while rows are dragged over it.
pub(crate) fn key_context(name: &'static str, dragging: bool) -> KeyContext {
    let mut context = KeyContext::default();
    context.add(name);
    if dragging {
        context.add(DRAGGING);
    }
    context
}

/// Shows the closed hand while rows are dragged (04: `grabbing`).
pub(crate) fn show_grabbing(window: &mut Window, cx: &mut App) {
    if cx.active_drag_cursor_style() != Some(CursorStyle::ClosedHand) {
        cx.set_active_drag_cursor_style(CursorStyle::ClosedHand, window);
    }
}

#[cfg(test)]
mod tests {
    use gpui::{point, px, size};

    use super::*;

    const ROW: Pixels = px(32.);

    #[test]
    fn a_row_splits_into_line_onto_line_when_it_can_be_dropped_onto() {
        let at = |y: f32| place_at(px(y), ROW, 10, true);
        assert_eq!(at(0.), Some(DropPlace::Before(0)));
        assert_eq!(at(7.), Some(DropPlace::Before(0)));
        assert_eq!(at(9.), Some(DropPlace::Onto(0)));
        assert_eq!(at(23.), Some(DropPlace::Onto(0)));
        assert_eq!(at(25.), Some(DropPlace::Before(1)));
        assert_eq!(at(32. * 4. + 16.), Some(DropPlace::Onto(4)));
    }

    #[test]
    fn without_onto_each_half_picks_the_nearer_line() {
        let at = |y: f32| place_at(px(y), ROW, 3, false);
        assert_eq!(at(15.), Some(DropPlace::Before(0)));
        assert_eq!(at(17.), Some(DropPlace::Before(1)));
        assert_eq!(at(32. * 2. + 20.), Some(DropPlace::Before(3)));
    }

    #[test]
    fn above_and_below_the_rows_are_the_outer_lines() {
        assert_eq!(place_at(px(-5.), ROW, 3, true), Some(DropPlace::Before(0)));
        assert_eq!(place_at(px(500.), ROW, 3, true), Some(DropPlace::Before(3)));
        assert_eq!(place_at(px(5.), ROW, 0, true), None);
    }

    #[test]
    fn tracking_uses_the_scroll_offset_and_forgets_the_pointer_outside() {
        let bounds = Bounds::new(point(px(0.), px(100.)), size(px(300.), px(320.)));
        let layout = RowLayout {
            row_height: ROW,
            rows: 1_000,
            inset_top: px(4.),
            scroll_top: px(32. * 50.),
            onto: false,
        };
        let mut drag = ListDrag::default();

        // 4 px inset, then 3 rows and 10 px below the first visible row, which is row 50.
        assert!(drag.track(point(px(10.), px(210.)), bounds, layout));
        assert_eq!(drag.place(), Some(DropPlace::Before(53)));
        assert!(
            !drag.track(point(px(20.), px(211.)), bounds, layout),
            "same place"
        );
        assert_eq!(drag.step(), Pixels::ZERO, "outside the edge bands");

        assert!(drag.track(point(px(10.), px(50.)), bounds, layout));
        assert_eq!(drag.place(), None);
        assert_eq!(drag.step(), Pixels::ZERO);
    }

    #[test]
    fn the_edge_bands_scroll_and_the_middle_does_not() {
        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(300.), px(400.)));
        let layout = RowLayout {
            row_height: ROW,
            rows: 100,
            inset_top: px(0.),
            scroll_top: px(0.),
            onto: false,
        };
        let mut drag = ListDrag::default();

        drag.track(point(px(5.), px(399.)), bounds, layout);
        assert!(drag.step() > Pixels::ZERO, "the bottom band scrolls down");
        assert!(drag.wants_autoscroll());
        drag.track(point(px(5.), px(200.)), bounds, layout);
        assert_eq!(drag.step(), Pixels::ZERO);
        assert!(!drag.wants_autoscroll());
        drag.track(point(px(5.), px(1.)), bounds, layout);
        assert!(drag.step() < Pixels::ZERO, "the top band scrolls up");
        assert!(drag.end());
        assert!(!drag.end(), "nothing left to end");
    }
}
