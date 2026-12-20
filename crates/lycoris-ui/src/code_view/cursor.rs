//! The code view's line cursor: the line keyboard commands act on (blame's "this line's
//! commit", a permalink's line), moved with the arrow keys, Page Up/Down, Home and End or by
//! a press, and stretched to a range of lines with Shift+Up/Down.
//!
//! The cursor is a whole line; selecting part of a line's text stays the pointer's job
//! (`text`). The keys are bound in the `CodeView` context ([`bindings`]) to the diff view's
//! cursor actions, so one user binding moves both views.

use std::ops::RangeInclusive;

use gpui::{Context, KeyBinding, Pixels, Window};

use super::{CodeView, CodeViewEvent};
use crate::diff_actions::{
    CursorDown, CursorFirst, CursorLast, CursorUp, ExtendDown, ExtendUp, PageDown, PageUp,
};
use crate::row_list::reveal_row;

/// The default cursor bindings in the `CodeView` context.
pub(crate) fn bindings() -> Vec<KeyBinding> {
    let context = Some("CodeView");
    vec![
        KeyBinding::new("down", CursorDown, context),
        KeyBinding::new("up", CursorUp, context),
        KeyBinding::new("pagedown", PageDown, context),
        KeyBinding::new("pageup", PageUp, context),
        KeyBinding::new("home", CursorFirst, context),
        KeyBinding::new("end", CursorLast, context),
        KeyBinding::new("shift-down", ExtendDown, context),
        KeyBinding::new("shift-up", ExtendUp, context),
    ]
}

impl CodeView {
    /// The line the cursor is on (0-based), once the user or the owner has placed it.
    pub fn cursor_line(&self) -> Option<usize> {
        self.cursor
    }

    /// The lines commands act on (0-based, both ends included): the range stretched with
    /// Shift+Up/Down, else the lines a text selection touches, else the cursor's line.
    pub fn selected_lines(&self) -> Option<RangeInclusive<usize>> {
        if let (Some(cursor), Some(anchor)) = (self.cursor, self.anchor) {
            return Some(cursor.min(anchor)..=cursor.max(anchor));
        }
        if let Some(selection) = self.text_selection() {
            let (start, end) = selection.ordered();
            let last = self.lines.len().checked_sub(1)?;
            // A selection ending at the very start of a line does not include that line.
            let end_row = if end.offset == 0 && end.row > start.row {
                end.row - 1
            } else {
                end.row
            };
            return Some(start.row.min(last)..=end_row.min(last));
        }
        self.cursor.map(|cursor| cursor..=cursor)
    }

    /// The range of lines stretched with Shift+Up/Down, when there is one: what rows draw
    /// as selected.
    pub(super) fn selected_range(&self) -> Option<RangeInclusive<usize>> {
        let (cursor, anchor) = (self.cursor?, self.anchor?);
        Some(cursor.min(anchor)..=cursor.max(anchor))
    }

    /// Puts the cursor on 0-based line `row` (clamped to the file) and scrolls it into view.
    pub fn set_cursor(&mut self, row: usize, cx: &mut Context<'_, Self>) {
        self.move_cursor(row, false, cx);
    }

    /// Moves the cursor to `row`, keeping the range's other end when `extend`.
    pub(super) fn move_cursor(&mut self, row: usize, extend: bool, cx: &mut Context<'_, Self>) {
        let Some(last) = self.lines.len().checked_sub(1) else {
            return;
        };
        let row = row.min(last);
        self.anchor = if extend {
            self.anchor.or(self.cursor).or(Some(row))
        } else {
            None
        };
        if !extend {
            self.text_selection = None;
        }
        let moved = self.cursor != Some(row);
        self.cursor = Some(row);
        reveal_row(&self.list, row);
        if moved {
            cx.emit(CodeViewEvent::CursorMoved);
        }
        cx.notify();
    }

    /// A press on `row`: the cursor follows the pointer (Shift keeps the range's start).
    pub(super) fn press_cursor(&mut self, row: usize, extend: bool, cx: &mut Context<'_, Self>) {
        let Some(last) = self.lines.len().checked_sub(1) else {
            return;
        };
        let row = row.min(last);
        self.anchor = if extend {
            self.anchor.or(self.cursor)
        } else {
            None
        };
        if self.cursor != Some(row) {
            self.cursor = Some(row);
            cx.emit(CodeViewEvent::CursorMoved);
        }
    }

    /// The line a relative move starts from: the cursor, else the first row on screen.
    fn cursor_origin(&self) -> usize {
        self.cursor
            .unwrap_or_else(|| self.list.logical_scroll_top().item_ix)
    }

    /// How many rows a page is: the viewport's height in lines, at least one.
    fn page_rows(&self) -> usize {
        let line_height = self
            .frame
            .as_ref()
            .map_or(Pixels::ZERO, |frame| frame.style.line_height);
        if line_height <= Pixels::ZERO {
            return 1;
        }
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a viewport holds a small, non-negative number of rows"
        )]
        let rows = (self.list.viewport_bounds().size.height / line_height).floor() as usize;
        // One row stays in view for context.
        rows.saturating_sub(1).max(1)
    }

    pub(super) fn cursor_down(
        &mut self,
        _: &CursorDown,
        _: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        // The first key press puts the cursor on the first row in view.
        let row = match self.cursor {
            Some(cursor) => cursor + 1,
            None => self.cursor_origin(),
        };
        self.move_cursor(row, false, cx);
    }

    pub(super) fn cursor_up(&mut self, _: &CursorUp, _: &mut Window, cx: &mut Context<'_, Self>) {
        let row = match self.cursor {
            Some(cursor) => cursor.saturating_sub(1),
            None => self.cursor_origin(),
        };
        self.move_cursor(row, false, cx);
    }

    pub(super) fn page_down(&mut self, _: &PageDown, _: &mut Window, cx: &mut Context<'_, Self>) {
        let row = self.cursor_origin() + self.page_rows();
        self.move_cursor(row, false, cx);
    }

    pub(super) fn page_up(&mut self, _: &PageUp, _: &mut Window, cx: &mut Context<'_, Self>) {
        let row = self.cursor_origin().saturating_sub(self.page_rows());
        self.move_cursor(row, false, cx);
    }

    pub(super) fn cursor_first(
        &mut self,
        _: &CursorFirst,
        _: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.move_cursor(0, false, cx);
    }

    pub(super) fn cursor_last(
        &mut self,
        _: &CursorLast,
        _: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.move_cursor(usize::MAX, false, cx);
    }

    pub(super) fn extend_down(
        &mut self,
        _: &ExtendDown,
        _: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let row = self.cursor_origin() + usize::from(self.cursor.is_some());
        self.move_cursor(row, true, cx);
    }

    pub(super) fn extend_up(&mut self, _: &ExtendUp, _: &mut Window, cx: &mut Context<'_, Self>) {
        let row = self
            .cursor_origin()
            .saturating_sub(usize::from(self.cursor.is_some()));
        self.move_cursor(row, true, cx);
    }
}
