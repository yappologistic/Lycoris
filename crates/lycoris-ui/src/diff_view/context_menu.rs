//! Asking for the diff's context menu: a right click on a line or a hunk header, or Shift+F10
//! (the Menu key) on the line under the line cursor
//! ([`DiffView::context_menu_from_keyboard`]).
//!
//! The view has no menu of its own: what a line or a hunk can do (staging, discarding, a
//! review comment, opening the file) belongs to the screen that hosts it. A right click moves
//! the line cursor to the row under the pointer, so the host's "at this line" commands act
//! on the line clicked, takes the keyboard focus (the menu gives it back when it closes) and
//! sends [`DiffViewEvent::ContextMenu`]; the host reads where to open the menu from
//! [`DiffView::context_position`]. Selected text is left alone, so the menu can copy it.
//!
//! Rows that are not part of the diff's text ask for nothing: a notice, the expand
//! affordance, raw content and an annotation's block, which answers its own clicks.

use gpui::{Context, MouseDownEvent, Pixels, Point, Window, point};
use lycoris_diff::LineId;
use lycoris_theme::metrics;

use super::{DiffView, DiffViewEvent, rows::Row};
use crate::text_selection::TextSide;

/// The last right click that asked for the menu.
#[derive(Clone, Copy, Debug)]
pub(super) struct ContextClick {
    /// The pointer, in window coordinates.
    position: Point<Pixels>,
    /// The row under it.
    row: usize,
    /// The side of the row under it (a split diff shows two).
    side: TextSide,
}

impl DiffView {
    /// Where the pointer was when the context menu was last asked for
    /// ([`DiffViewEvent::ContextMenu`]), in window coordinates: the menu's top-left corner.
    pub fn context_position(&self) -> Option<Point<Pixels>> {
        self.context_click.map(|click| click.position)
    }

    /// The text of the line the context menu was last asked on, without its marker or
    /// number: the side under the pointer in a split diff, the other side when that one is
    /// empty there. `None` for a hunk header, or when the diff changed since.
    pub fn context_line_text(&self) -> Option<String> {
        let click = self.context_click?;
        let other = match click.side {
            TextSide::Old => TextSide::New,
            TextSide::New => TextSide::Old,
            TextSide::Unified => TextSide::Unified,
        };
        self.side_text(click.row, click.side)
            .or_else(|| self.side_text(click.row, other))
            .map(|text| String::from_utf8_lossy(text).into_owned())
    }

    /// Shift+F10 or the Menu key on a focused diff: asks for the context menu of the line
    /// under the line cursor, as a right click there would ([`DiffViewEvent::ContextMenu`]),
    /// opening below that row. Returns `false`, asking nothing, when the cursor is on no line
    /// or hunk header of the diff, or its row is not drawn.
    pub fn context_menu_from_keyboard(&mut self, cx: &mut Context<'_, Self>) -> bool {
        let Some(row) = self.cursor else {
            return false;
        };
        let Some(bounds) = self.list.bounds_for_item(row) else {
            return false;
        };
        let (line, hunk, side) = match self.rows.get(row).copied() {
            Some(Row::Hunk(hunk)) => (None, Some(hunk), TextSide::Unified),
            Some(Row::Line(id)) => (Some(id), Some(id.hunk), TextSide::Unified),
            Some(Row::Pair { hunk, old, new }) => {
                let side = if new.is_some() {
                    TextSide::New
                } else {
                    TextSide::Old
                };
                let line = new.or(old).map(|line| LineId { hunk, line });
                (line, Some(hunk), side)
            }
            Some(
                Row::Context { .. }
                | Row::Notice(_)
                | Row::TrailingExpand
                | Row::Raw(_)
                | Row::Block(_),
            )
            | None => return false,
        };
        self.context_click = Some(ContextClick {
            position: point(
                bounds.left() + metrics::KEYBOARD_MENU_INSET,
                bounds.bottom(),
            ),
            row,
            side,
        });
        cx.emit(DiffViewEvent::ContextMenu { line, hunk });
        cx.notify();
        true
    }

    /// A press of the right button at `event.position`: see the module docs.
    pub(super) fn context_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(row) = self.row_at(event.position) else {
            return;
        };
        let side = self.side_at(row, event.position.x);
        let (line, hunk, cursor) = match self.rows.get(row).copied() {
            // A header's commands are its hunk's; the cursor goes to the hunk's first line.
            Some(Row::Hunk(hunk)) => (None, Some(hunk), self.next_line_row(row, true)),
            Some(Row::Line(id)) => (Some(id), Some(id.hunk), Some(row)),
            Some(Row::Pair { hunk, old, new }) => {
                let line = match side {
                    TextSide::Old => old.or(new),
                    TextSide::New | TextSide::Unified => new.or(old),
                };
                (
                    line.map(|line| LineId { hunk, line }),
                    Some(hunk),
                    Some(row),
                )
            }
            // Revealed context is not part of the diff: it can be copied, nothing more.
            Some(Row::Context { .. }) => (None, None, Some(row)),
            Some(Row::Notice(_) | Row::TrailingExpand | Row::Raw(_) | Row::Block(_)) | None => {
                return;
            }
        };
        window.focus(&self.focus_handle, cx);
        if cursor.is_some() {
            self.cursor = cursor;
            self.anchor = None;
        }
        self.context_click = Some(ContextClick {
            position: event.position,
            row,
            side,
        });
        cx.emit(DiffViewEvent::ContextMenu { line, hunk });
        cx.notify();
    }

    /// The row drawn at `position` (window coordinates), among the rows laid out from the
    /// top of the viewport down.
    fn row_at(&self, position: Point<Pixels>) -> Option<usize> {
        let first = self.list.logical_scroll_top().item_ix;
        (first..self.rows.len())
            .map_while(|row| self.list.bounds_for_item(row).map(|bounds| (row, bounds)))
            .find(|(_, bounds)| bounds.contains(&position))
            .map(|(row, _)| row)
    }
}
