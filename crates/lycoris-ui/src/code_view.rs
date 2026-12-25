//! The code view: a read-only file with line numbers and syntax colours (blame and file
//! browsing, "Show full file").
//!
//! Like the diff view it draws only the rows in and near the viewport and highlights in the
//! background: the file shows at once in the plain text colour and takes its colours when
//! the highlighter finishes. Find works as in the diff view, with F3 and Shift+F3 bound in
//! the `CodeView` key context.
//!
//! Text can be selected with the pointer and copied with `Ctrl+C` (see `text`). A line
//! cursor moves with the arrow keys and follows a press (see `cursor`): it is the line the
//! owner's commands act on. An owner can add a column of its own cells left of the line
//! numbers (see `gutter`; blame's commit, author and age).

mod cursor;
mod gutter;
mod text;

pub(crate) use cursor::bindings;
pub use gutter::CodeGutter;

use std::{collections::HashMap, ops::Range, path::Path, sync::Arc};

use gpui::{
    AnyElement, App, Context, EventEmitter, FocusHandle, Focusable, InteractiveElement as _,
    IntoElement, ListAlignment, ListOffset, ListState, MouseButton, MouseDownEvent, MouseMoveEvent,
    ParentElement as _, Pixels, Render, ScrollDelta, ScrollEvent, SharedString, Styled as _, Task,
    Window, div, list, prelude::FluentBuilder as _,
};
use lycoris_syntax::{Language, Span, highlight_lines};
use lycoris_theme::{ActiveTheme as _, metrics};

use crate::{
    ScrollbarOverlay, StyledExt as _, TextSelection,
    code_text::{
        CodeStyle, LineRanges, code_advances, code_line, columns_width, drawn_width, line_matches,
        number_column_width,
    },
    diff_actions::{NextMatch, PreviousMatch},
    row_list::{RowHints, reveal_row},
};

/// Rows drawn beyond the viewport, above and below.
const OVERDRAW_ROWS: f32 = 10.;

/// What the code view tells its owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodeViewEvent {
    /// Find finished or moved; read [`CodeView::find_status`].
    FindChanged,
    /// The line cursor moved to another line; read [`CodeView::cursor_line`].
    CursorMoved,
}

/// The layout of one frame, computed in `render` for the row closures.
struct Frame {
    style: CodeStyle,
    gutter_width: Pixels,
    number_width: Pixels,
    code_width: Pixels,
}

/// A read-only file with syntax colours. See the module docs.
pub struct CodeView {
    focus_handle: FocusHandle,
    list: ListState,
    hints: RowHints,
    source: Arc<[u8]>,
    /// Byte range of each line in `source`, without its newline.
    lines: Vec<Range<usize>>,
    language: Option<Language>,
    spans: Vec<Vec<Span>>,
    highlight_task: Option<Task<()>>,
    tab_width: usize,
    ligatures: bool,
    widest: usize,
    query: SharedString,
    /// Matches as (line, byte range in the line).
    matches: Vec<(usize, Range<usize>)>,
    matches_by_line: HashMap<usize, Vec<usize>>,
    current_match: Option<usize>,
    find_task: Option<Task<()>>,
    /// A line to mark with the accent bar (go to line).
    marked: Option<usize>,
    /// The line cursor (see `cursor`).
    cursor: Option<usize>,
    /// The other end of a range of lines stretched from the cursor with Shift+Up/Down.
    anchor: Option<usize>,
    /// The owner's column left of the line numbers (see `gutter`).
    gutter: Option<CodeGutter>,
    /// Selected text (see `text`).
    text_selection: Option<TextSelection>,
    /// A press is being dragged to select text.
    text_dragging: bool,
    scroll_x: Pixels,
    frame: Option<Frame>,
    /// The rows the last frame drew.
    drawn: Range<usize>,
}

impl std::fmt::Debug for CodeView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CodeView")
            .field("language", &self.language)
            .field("lines", &self.lines.len())
            .field("matches", &self.matches.len())
            .finish_non_exhaustive()
    }
}

impl EventEmitter<CodeViewEvent> for CodeView {}

impl Focusable for CodeView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl CodeView {
    /// An empty view.
    pub fn new(cx: &mut Context<'_, Self>) -> Self {
        let line_height = cx.theme().typography.code_md().line_height;
        Self {
            focus_handle: cx.focus_handle(),
            list: ListState::new(0, ListAlignment::Top, line_height * OVERDRAW_ROWS),
            hints: RowHints::default(),
            source: Arc::from(Vec::new()),
            lines: Vec::new(),
            language: None,
            spans: Vec::new(),
            highlight_task: None,
            tab_width: 4,
            ligatures: false,
            widest: 0,
            query: SharedString::default(),
            matches: Vec::new(),
            matches_by_line: HashMap::new(),
            current_match: None,
            find_task: None,
            marked: None,
            cursor: None,
            anchor: None,
            gutter: None,
            text_selection: None,
            text_dragging: false,
            scroll_x: Pixels::ZERO,
            frame: None,
            drawn: 0..0,
        }
    }

    /// Shows `source`, the contents of the file at `path` (which picks the language, or else
    /// the source's `#!` line). The view scrolls to the top; a find query stays and runs again.
    pub fn set_source(&mut self, path: &Path, source: Arc<[u8]>, cx: &mut Context<'_, Self>) {
        self.replace_source(path, source, cx);
        self.run_find(true, cx);
    }

    /// Everything of [`CodeView::set_source`] but the find.
    fn replace_source(&mut self, path: &Path, source: Arc<[u8]>, cx: &mut Context<'_, Self>) {
        self.language = Language::detect(path, &source);
        self.lines = line_ranges(&source);
        self.source = source;
        self.spans = Vec::new();
        self.marked = None;
        self.cursor = None;
        self.anchor = None;
        self.text_selection = None;
        self.scroll_x = Pixels::ZERO;
        self.widest = self.measure_widest();
        // The hint sizes rows not drawn yet, so the scrollbar spans the whole file at once.
        let line_height = cx.theme().typography.code_md().line_height;
        self.list
            .reset_with_uniform_height(self.lines.len(), line_height);
        self.start_highlighting(cx);
        cx.notify();
    }

    /// Shows another version of the file shown: like [`CodeView::set_source`], but the view
    /// stays where it is scrolled and the line cursor on its line, as far as the new version
    /// goes. The same bytes again change nothing.
    pub fn update_source(&mut self, path: &Path, source: Arc<[u8]>, cx: &mut Context<'_, Self>) {
        if source == self.source {
            return;
        }
        let top = self.list.logical_scroll_top();
        let cursor = self.cursor;
        let scroll_x = self.scroll_x;
        // A search that has not shown its first match yet still does.
        let searching = self.find_task.is_some();
        self.replace_source(path, source, cx);
        self.scroll_x = scroll_x;
        self.clamp_scroll_x();
        let last = self.lines.len().saturating_sub(1);
        self.cursor = cursor.map(|line| line.min(last));
        self.list.scroll_to(ListOffset {
            item_ix: top.item_ix.min(last),
            offset_in_item: top.offset_in_item,
        });
        self.run_find(searching, cx);
    }

    /// The number of lines.
    pub fn line_count(&self) -> usize {
        self.lines.len()
    }

    /// Columns per tab stop (at least 1).
    pub fn set_tab_width(&mut self, tab_width: usize, cx: &mut Context<'_, Self>) {
        self.tab_width = tab_width.max(1);
        self.widest = self.measure_widest();
        cx.notify();
    }

    /// Turns the code font's ligatures on or off (off by default).
    pub fn set_ligatures(&mut self, ligatures: bool, cx: &mut Context<'_, Self>) {
        self.ligatures = ligatures;
        cx.notify();
    }

    /// Scrolls 1-based line `line` into view, marks it with the accent bar and puts the line
    /// cursor on it.
    pub fn go_to_line(&mut self, line: usize, cx: &mut Context<'_, Self>) {
        let Some(index) = line
            .checked_sub(1)
            .filter(|&index| index < self.lines.len())
        else {
            return;
        };
        self.marked = Some(index);
        self.move_cursor(index, false, cx);
    }

    /// Finds `query` (case-insensitive for ASCII) in the background;
    /// [`CodeViewEvent::FindChanged`] follows and the first match scrolls into view.
    pub fn find(&mut self, query: impl Into<SharedString>, cx: &mut Context<'_, Self>) {
        self.query = query.into();
        self.run_find(true, cx);
    }

    /// The current match and the number of matches, or `None` without a query.
    pub fn find_status(&self) -> Option<(usize, usize)> {
        if self.query.is_empty() {
            return None;
        }
        Some((
            self.current_match.map_or(0, |current| current + 1),
            self.matches.len(),
        ))
    }

    /// Moves to the next match, wrapping around.
    pub fn find_next(&mut self, cx: &mut Context<'_, Self>) {
        self.step_match(true, cx);
    }

    /// Moves to the previous match, wrapping around.
    pub fn find_previous(&mut self, cx: &mut Context<'_, Self>) {
        self.step_match(false, cx);
    }

    /// The rows the last frame drew; their number stays constant while scrolling.
    pub fn drawn_rows(&self) -> Range<usize> {
        self.drawn.clone()
    }

    fn line(&self, index: usize) -> &[u8] {
        self.lines
            .get(index)
            .and_then(|range| self.source.get(range.clone()))
            .unwrap_or_default()
    }

    fn measure_widest(&self) -> usize {
        (0..self.lines.len())
            .map(|index| drawn_width(self.line(index), self.tab_width))
            .max()
            .unwrap_or(0)
    }

    fn start_highlighting(&mut self, cx: &mut Context<'_, Self>) {
        self.highlight_task = None;
        let Some(language) = self.language else {
            return;
        };
        let source = self.source.clone();
        let lines = self.lines.clone();
        self.highlight_task = Some(cx.spawn(async move |this, cx| {
            let spans = cx
                .background_executor()
                .spawn(async move {
                    let texts: Vec<&[u8]> = lines
                        .iter()
                        .map(|range| source.get(range.clone()).unwrap_or_default())
                        .collect();
                    highlight_lines(language, &texts)
                })
                .await;
            this.update(cx, |this, cx| {
                this.spans = spans;
                this.highlight_task = None;
                cx.notify();
            })
            .ok();
        }));
    }

    /// Finds the query's matches in the background, then scrolls to the first one below the
    /// top row when `reveal` is set.
    fn run_find(&mut self, reveal: bool, cx: &mut Context<'_, Self>) {
        self.find_task = None;
        self.matches.clear();
        self.matches_by_line.clear();
        self.current_match = None;
        if self.query.is_empty() {
            cx.emit(CodeViewEvent::FindChanged);
            cx.notify();
            return;
        }
        let query = self.query.clone();
        let source = self.source.clone();
        let lines = self.lines.clone();
        self.find_task = Some(cx.spawn(async move |this, cx| {
            let matches = cx
                .background_executor()
                .spawn(async move {
                    lines
                        .iter()
                        .enumerate()
                        .flat_map(|(index, range)| {
                            let text = source.get(range.clone()).unwrap_or_default();
                            line_matches(text, query.as_bytes())
                                .into_iter()
                                .map(move |found| (index, found))
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            this.update(cx, |this, cx| {
                let mut by_line: HashMap<usize, Vec<usize>> = HashMap::new();
                for (index, (line, _)) in matches.iter().enumerate() {
                    by_line.entry(*line).or_default().push(index);
                }
                let top = this.list.logical_scroll_top().item_ix;
                this.current_match = matches
                    .iter()
                    .position(|(line, _)| *line >= top)
                    .or_else(|| (!matches.is_empty()).then_some(0));
                this.matches = matches;
                this.matches_by_line = by_line;
                this.find_task = None;
                if reveal {
                    this.reveal_current_match();
                }
                cx.emit(CodeViewEvent::FindChanged);
                cx.notify();
            })
            .ok();
        }));
    }

    fn step_match(&mut self, forward: bool, cx: &mut Context<'_, Self>) {
        let count = self.matches.len();
        if count == 0 {
            return;
        }
        self.current_match = Some(match self.current_match {
            Some(current) if forward => (current + 1) % count,
            Some(current) => (current + count - 1) % count,
            None if forward => 0,
            None => count - 1,
        });
        self.reveal_current_match();
        cx.emit(CodeViewEvent::FindChanged);
        cx.notify();
    }

    fn reveal_current_match(&mut self) {
        let Some((line, range)) = self
            .current_match
            .and_then(|index| self.matches.get(index))
            .cloned()
        else {
            return;
        };
        reveal_row(&self.list, line);
        if let Some(frame) = &self.frame {
            let text = self.line(line);
            let start = drawn_width(text.get(..range.start).unwrap_or_default(), self.tab_width);
            let end = drawn_width(text.get(..range.end).unwrap_or_default(), self.tab_width);
            let left = columns_width(frame.style.advance, start);
            let right = columns_width(frame.style.advance, end);
            if left < self.scroll_x || right > self.scroll_x + frame.code_width {
                self.scroll_x = (left - frame.code_width / 3.).max(Pixels::ZERO);
                self.clamp_scroll_x();
            }
        }
    }

    fn clamp_scroll_x(&mut self) {
        let Some(frame) = &self.frame else {
            return;
        };
        let content = columns_width(frame.style.advance, self.widest) + metrics::DIFF_CODE_PADDING;
        let max = (content - frame.code_width).max(Pixels::ZERO);
        self.scroll_x = self.scroll_x.clamp(Pixels::ZERO, max);
    }

    fn scroll(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<'_, Self>) {
        let line_height = self
            .frame
            .as_ref()
            .map_or(Pixels::ZERO, |frame| frame.style.line_height);
        let delta = match event.delta {
            ScrollDelta::Pixels(delta) => delta.x,
            ScrollDelta::Lines(delta) => line_height * delta.x,
        };
        if delta == Pixels::ZERO {
            return;
        }
        let before = self.scroll_x;
        self.scroll_x -= delta;
        self.clamp_scroll_x();
        if self.scroll_x != before {
            cx.notify();
        }
    }

    fn render_row(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        self.drawn = if self.drawn.is_empty() {
            index..index + 1
        } else {
            self.drawn.start.min(index)..self.drawn.end.max(index + 1)
        };
        // The owner's cell is built first: it may read application state through `cx`.
        let gutter = self
            .gutter
            .clone()
            .map(|gutter| (gutter.width, (gutter.render)(index, window, cx)));
        let Some(frame) = &self.frame else {
            return div().into_any_element();
        };
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = &theme.typography;
        let in_range = self
            .selected_range()
            .is_some_and(|range| range.contains(&index));
        let finds: Vec<(Range<usize>, bool)> =
            self.matches_by_line.get(&index).map_or_default(|indices| {
                indices
                    .iter()
                    .filter_map(|&found| {
                        self.matches
                            .get(found)
                            .map(|(_, range)| (range.clone(), self.current_match == Some(found)))
                    })
                    .collect()
            });
        let ranges = LineRanges {
            syntax: self.spans.get(index).map_or(&[][..], Vec::as_slice),
            words: &[],
            finds: &finds,
            selection: self.selection_in(index),
        };
        let number = SharedString::from((index + 1).to_string());
        div()
            .relative()
            .flex()
            .w_full()
            .h(frame.style.line_height)
            .when(in_range, |row| row.bg(colors.sel_panel))
            .children(gutter.map(|(width, cell)| {
                div()
                    .flex_none()
                    .w(width)
                    .h_full()
                    .overflow_hidden()
                    .child(cell)
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.text_down(index, event, window, cx);
                }),
            )
            .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                if event.pressed_button == Some(MouseButton::Left) {
                    this.text_drag(index, event.position, cx);
                }
            }))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .justify_end()
                    .w(frame.number_width)
                    .h_full()
                    .pr(metrics::DIFF_LINE_NUMBER_PADDING)
                    .font_family(typography.code_family.clone())
                    .type_style(typography.code_line_number())
                    .text_color(colors.text_tertiary)
                    .child(number),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_hidden()
                    .pl(metrics::DIFF_LINE_NUMBER_PADDING)
                    .pr(metrics::DIFF_CODE_PADDING)
                    .font_family(typography.code_family.clone())
                    .type_style(typography.code_md())
                    .text_color(colors.syn_text)
                    .child(div().relative().left(-self.scroll_x).child(code_line(
                        self.line(index),
                        ranges,
                        None,
                        &frame.style,
                    ))),
            )
            .when(
                self.marked == Some(index) || self.cursor == Some(index),
                |row| {
                    row.child(
                        div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        // Beside the line number, right of the owner's gutter.
                        .left(frame.gutter_width)
                        .w(metrics::DIFF_CURSOR_BAR)
                        .bg(colors.accent_solid),
                    )
                },
            )
            .into_any_element()
    }
}

impl Render for CodeView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let (advance, digit) = code_advances(window, &typography, self.ligatures);
        let number_width =
            number_column_width(digit, u32::try_from(self.lines.len()).unwrap_or(u32::MAX));
        let mut viewport = self.list.viewport_bounds().size.width;
        if viewport <= Pixels::ZERO {
            viewport = window.viewport_size().width;
        }
        let gutter_width = self.gutter_width();
        self.frame = Some(Frame {
            style: CodeStyle::new(
                &typography,
                &colors,
                advance,
                self.tab_width,
                self.ligatures,
                false,
            ),
            gutter_width,
            number_width,
            code_width: (viewport
                - gutter_width
                - number_width
                - metrics::DIFF_LINE_NUMBER_PADDING)
                .max(Pixels::ZERO),
        });
        self.clamp_scroll_x();
        self.hints
            .sync(&self.list, typography.code_md().line_height);
        self.drawn = 0..0;
        div()
            .id("code-view")
            .key_context("CodeView")
            .track_focus(&self.focus_handle)
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(colors.bg_panel)
            .on_scroll(cx.listener(Self::scroll))
            .on_action(cx.listener(|this, _: &NextMatch, _, cx| this.find_next(cx)))
            .on_action(cx.listener(|this, _: &PreviousMatch, _, cx| this.find_previous(cx)))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::cursor_down))
            .on_action(cx.listener(Self::cursor_up))
            .on_action(cx.listener(Self::page_down))
            .on_action(cx.listener(Self::page_up))
            .on_action(cx.listener(Self::cursor_first))
            .on_action(cx.listener(Self::cursor_last))
            .on_action(cx.listener(Self::extend_down))
            .on_action(cx.listener(Self::extend_up))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.text_up()),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.text_up()),
            )
            .child(
                list(
                    self.list.clone(),
                    cx.processor(|this, index: usize, window, cx| {
                        this.render_row(index, window, cx)
                    }),
                )
                .size_full(),
            )
            .child(self.hints.watcher(&self.list, cx.entity_id()))
            .child(ScrollbarOverlay::for_list(
                "code-scrollbar",
                self.list.clone(),
            ))
    }
}

/// The byte range of every line of `source`, without newlines. A final newline does not
/// start another line; an empty source has no lines.
fn line_ranges(source: &[u8]) -> Vec<Range<usize>> {
    let mut lines = Vec::new();
    let mut start = 0;
    for (index, &byte) in source.iter().enumerate() {
        if byte == b'\n' {
            lines.push(start..index);
            start = index + 1;
        }
    }
    if start < source.len() {
        lines.push(start..source.len());
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_split_at_newlines_without_a_trailing_empty_line() {
        assert_eq!(line_ranges(b"a\nbc\n"), [0..1, 2..4]);
        assert_eq!(line_ranges(b"a\n\nb"), [0..1, 2..2, 3..4]);
        assert_eq!(line_ranges(b""), Vec::<Range<usize>>::new());
    }
}
