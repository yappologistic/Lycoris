//! Selecting text in the diff view: a press on a line row starts a selection, a drag moves
//! its head, Shift+press extends it, a double-press selects a word and a triple-press the
//! line. `Ctrl+C` copies the selected text without line numbers, markers or hunk headers
//! (see [`TextSelection`] for what a selection holds).
//!
//! Pointer positions map to text on the monospace cell grid of the row's code area
//! ([`Frame::code_area`](super::paint::Frame::code_area)). With wrapping on, a row's
//! continuation lines are taken to start every whole number of cells that fits the code
//! area; GPUI breaks wrapped lines at spaces when it can, so there a position can land a few
//! characters off on a continuation line.

use gpui::{ClipboardItem, Context, MouseDownEvent, Pixels, Point, Window};

use super::{DiffView, rows::Row};
use crate::code_text::{Selected, column_at_offset, columns_width, offset_at_cells};
use crate::text_actions::Copy;
use crate::text_selection::{TextPoint, TextSelection, TextSide};

impl DiffView {
    /// The text selection, if any text is selected.
    pub fn text_selection(&self) -> Option<&TextSelection> {
        self.text_selection
            .as_ref()
            .filter(|selection| !selection.is_empty())
    }

    /// The text `Ctrl+C` copies: the selected part of each line on the selection's side,
    /// joined with newlines. `None` while nothing is selected.
    pub fn selected_text(&self) -> Option<String> {
        let selection = self.text_selection()?;
        Some(selection.text(|row| self.side_text(row, selection.side())))
    }

    /// Selects the text from `from` to `to` on `side`, as a drag between them would. A
    /// selection never spans both sides of a split diff.
    pub fn select_text(
        &mut self,
        from: TextPoint,
        to: TextPoint,
        side: TextSide,
        cx: &mut Context<'_, Self>,
    ) {
        let line = self.side_text(to.row, side).unwrap_or_default().to_vec();
        let mut selection = TextSelection::at(from, side);
        selection.extend_to(to, &line);
        self.text_selection = Some(selection);
        cx.notify();
    }

    /// Where `point` on `side` is drawn, in window coordinates: the left edge of its
    /// character cell, at the middle of the row's first line. `None` for a row that is not
    /// laid out (scrolled far away) or shows no line on `side`.
    pub fn text_position(&self, point: TextPoint, side: TextSide) -> Option<Point<Pixels>> {
        let frame = self.frame.as_ref()?;
        let text = self.side_text(point.row, side)?;
        let bounds = self.list.bounds_for_item(point.row)?;
        let (left, _) = frame.code_area(bounds, side);
        let column = column_at_offset(text, frame.style.tab_width, point.offset);
        Some(Point {
            x: left + columns_width(frame.style.advance, column) - frame.scroll_x(),
            y: bounds.top() + frame.style.line_height / 2.,
        })
    }

    /// The line row `row` shows on `side`: a unified row's line, one side of a split row, a
    /// revealed context line (the same on both sides). `None` for rows without one there.
    pub(super) fn side_text(&self, row: usize, side: TextSide) -> Option<&[u8]> {
        let line = |hunk: usize, line: usize| {
            self.file
                .as_ref()?
                .hunks()
                .get(hunk)?
                .lines
                .get(line)
                .map(|line| line.text.as_slice())
        };
        match (*self.rows.get(row)?, side) {
            (Row::Line(id), TextSide::Unified) => line(id.hunk, id.line),
            (Row::Pair { hunk, old, .. }, TextSide::Old) => line(hunk, old?),
            (Row::Pair { hunk, new, .. }, TextSide::New) => line(hunk, new?),
            (Row::Context { gap, index }, _) => self
                .gaps
                .get(gap)?
                .lines
                .get(index)
                .map(|line| line.as_bytes()),
            _ => None,
        }
    }

    /// What row `row` draws of the selection on `side`, whose line is `text`.
    pub(super) fn selection_in(&self, row: usize, side: TextSide, text: &[u8]) -> Option<Selected> {
        let text = text.strip_suffix(b"\r").unwrap_or(text);
        self.text_selection()?
            .range_in(row, side, text.len())
            .map(Selected::new)
    }

    /// The side of row `row` under `x`: the only side in unified layout, else the half of
    /// the split row the pointer is in.
    pub(super) fn side_at(&self, row: usize, x: Pixels) -> TextSide {
        let Some(frame) = &self.frame else {
            return TextSide::Unified;
        };
        if frame.layout() == super::DiffLayout::Unified {
            return TextSide::Unified;
        }
        match self.list.bounds_for_item(row) {
            Some(bounds) if x >= super::paint::Frame::split_middle(bounds) => TextSide::New,
            _ => TextSide::Old,
        }
    }

    /// The text point under `position` in row `row` on `side` (see the module docs).
    fn point_at(&self, row: usize, side: TextSide, position: Point<Pixels>) -> TextPoint {
        let offset = (|| {
            let frame = self.frame.as_ref()?;
            let text = self.side_text(row, side)?;
            let bounds = self.list.bounds_for_item(row)?;
            let (left, width) = frame.code_area(bounds, side);
            let advance = frame.style.advance;
            if advance <= Pixels::ZERO {
                return None;
            }
            let cells = if frame.style.wrap {
                let per_line = (width / advance).floor().max(1.);
                let visual = ((position.y - bounds.top()) / frame.style.line_height)
                    .floor()
                    .max(0.);
                let within = ((position.x - left) / advance).clamp(0., per_line);
                visual * per_line + within
            } else {
                (position.x - left + frame.scroll_x()) / advance
            };
            Some(offset_at_cells(text, frame.style.tab_width, cells))
        })();
        TextPoint {
            row,
            offset: offset.unwrap_or(0),
        }
    }

    /// A press on line row `row`: starts, extends or replaces the text selection (see the
    /// module docs).
    pub(super) fn text_down(
        &mut self,
        row: usize,
        event: &MouseDownEvent,
        cx: &mut Context<'_, Self>,
    ) {
        let extending = event.modifiers.shift && self.text_selection.is_some();
        let side = match (&self.text_selection, extending) {
            (Some(selection), true) => selection.side(),
            _ => self.side_at(row, event.position.x),
        };
        let point = self.point_at(row, side, event.position);
        let text = self.side_text(row, side).unwrap_or_default().to_vec();
        let selection = TextSelection::press(
            self.text_selection.take(),
            point,
            side,
            &text,
            event.click_count,
            extending,
        );
        self.text_selection = Some(selection);
        self.text_dragging = true;
        cx.notify();
    }

    /// A drag over row `row`: moves the head of the selection being made there.
    pub(super) fn text_drag(
        &mut self,
        row: usize,
        position: Point<Pixels>,
        cx: &mut Context<'_, Self>,
    ) {
        if !self.text_dragging {
            return;
        }
        let Some(side) = self.text_selection.as_ref().map(TextSelection::side) else {
            return;
        };
        let point = self.point_at(row, side, position);
        let text = self.side_text(row, side).unwrap_or_default().to_vec();
        if let Some(selection) = &mut self.text_selection {
            selection.extend_to(point, &text);
            cx.notify();
        }
    }

    /// The press ended: the drag stops, and a press that selected nothing leaves no
    /// selection.
    pub(super) fn text_up(&mut self) {
        self.text_dragging = false;
        if self
            .text_selection
            .as_ref()
            .is_some_and(TextSelection::is_empty)
        {
            self.text_selection = None;
        }
    }

    /// `Ctrl+C`: copies the selected text, or passes the key on when nothing is selected.
    pub(super) fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<'_, Self>) {
        match self.selected_text() {
            Some(text) => cx.write_to_clipboard(ClipboardItem::new_string(text)),
            None => cx.propagate(),
        }
    }
}
