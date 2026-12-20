//! Selecting text in the code view, as in the diff view: a press starts a selection, a drag
//! moves its head, Shift+press extends it, a double-press selects a word and a triple-press
//! the line; `Ctrl+C` copies the selected lines without their numbers. Pointer positions map
//! to text on the monospace cell grid of the code column.

use gpui::{ClipboardItem, Context, MouseDownEvent, Pixels, Point, Window};
use lycoris_theme::metrics;

use super::CodeView;
use crate::code_text::{Selected, column_at_offset, columns_width, offset_at_cells};
use crate::text_actions::Copy;
use crate::text_selection::{TextPoint, TextSelection, TextSide};

impl CodeView {
    /// The text selection, if any text is selected. Its rows are 0-based line indices.
    pub fn text_selection(&self) -> Option<&TextSelection> {
        self.text_selection
            .as_ref()
            .filter(|selection| !selection.is_empty())
    }

    /// The text `Ctrl+C` copies: the selected part of each line, joined with newlines.
    /// `None` while nothing is selected.
    pub fn selected_text(&self) -> Option<String> {
        let selection = self.text_selection()?;
        Some(selection.text(|row| (row < self.lines.len()).then(|| self.line(row))))
    }

    /// Where `point` is drawn, in window coordinates: the left edge of its character cell,
    /// at the middle of its row. `None` for a row that is not laid out.
    pub fn text_position(&self, point: TextPoint) -> Option<Point<Pixels>> {
        let frame = self.frame.as_ref()?;
        let bounds = self.list.bounds_for_item(point.row)?;
        let column = column_at_offset(self.line(point.row), frame.style.tab_width, point.offset);
        Some(Point {
            x: self.code_left(bounds.left()) + columns_width(frame.style.advance, column)
                - self.scroll_x,
            y: bounds.top() + frame.style.line_height / 2.,
        })
    }

    /// What row `row` draws of the selection.
    pub(super) fn selection_in(&self, row: usize) -> Option<Selected> {
        let text = self.line(row);
        let text = text.strip_suffix(b"\r").unwrap_or(text);
        self.text_selection()?
            .range_in(row, TextSide::Unified, text.len())
            .map(Selected::new)
    }

    /// The left edge of the code column in a row whose left edge is `row_left`.
    fn code_left(&self, row_left: Pixels) -> Pixels {
        let columns = self.frame.as_ref().map_or(Pixels::ZERO, |frame| {
            frame.gutter_width + frame.number_width
        });
        row_left + columns + metrics::DIFF_LINE_NUMBER_PADDING
    }

    /// The text point under `position` in row `row`.
    fn point_at(&self, row: usize, position: Point<Pixels>) -> TextPoint {
        let offset = (|| {
            let frame = self.frame.as_ref()?;
            let bounds = self.list.bounds_for_item(row)?;
            let advance = frame.style.advance;
            if advance <= Pixels::ZERO {
                return None;
            }
            let cells = (position.x - self.code_left(bounds.left()) + self.scroll_x) / advance;
            Some(offset_at_cells(
                self.line(row),
                frame.style.tab_width,
                cells,
            ))
        })();
        TextPoint {
            row,
            offset: offset.unwrap_or(0),
        }
    }

    /// A press on row `row`: starts, extends or replaces the selection.
    pub(super) fn text_down(
        &mut self,
        row: usize,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        window.focus(&self.focus_handle, cx);
        self.press_cursor(row, event.modifiers.shift, cx);
        let extending = event.modifiers.shift && self.text_selection.is_some();
        let point = self.point_at(row, event.position);
        let line = self.line(row).to_vec();
        self.text_selection = Some(TextSelection::press(
            self.text_selection.take(),
            point,
            TextSide::Unified,
            &line,
            event.click_count,
            extending,
        ));
        self.text_dragging = true;
        cx.notify();
    }

    /// A drag over row `row`: moves the head of the selection being made.
    pub(super) fn text_drag(
        &mut self,
        row: usize,
        position: Point<Pixels>,
        cx: &mut Context<'_, Self>,
    ) {
        if !self.text_dragging {
            return;
        }
        let point = self.point_at(row, position);
        let line = self.line(row).to_vec();
        if let Some(selection) = &mut self.text_selection {
            selection.extend_to(point, &line);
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
