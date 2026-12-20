//! A multi-line text field: the commit description and the pull
//! request body.
//!
//! It shares its editing rules with [`TextInput`](crate::TextInput) through [`EditBuffer`]
//! and the actions in [`crate::text_actions`], and adds wrapping, vertical caret movement,
//! line breaks and vertical scrolling past its maximum height.

use std::{ops::Range, rc::Rc};

use gpui::{
    App, AvailableSpace, Bounds, ClipboardItem, Context, CursorStyle, Element, ElementId,
    ElementInputHandler, Entity, EntityInputHandler, EventEmitter, FocusHandle, Focusable, Font,
    GlobalElementId, InspectorElementId, IntoElement, LayoutId, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, PaintQuad, Pixels, Point, Render, ScrollEvent, SharedString,
    Size, Style, TextAlign, TextRun, UTF16Selection, UnderlineStyle, Window, WrappedLine, div,
    fill, font, point, prelude::*, relative, size,
};
use lycoris_theme::{ActiveTheme, Theme, Typography, metrics};

use crate::{
    StyledExt, Surface,
    edit_buffer::{EditBuffer, LineMode},
    editing::{TextEditing, editing_actions},
    text_actions::{Down, Newline, SelectDown, SelectUp, Up},
    text_input::{FieldState, FocusOrigin, field_frame},
};

/// What a [`TextArea`] tells its owner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TextAreaEvent {
    /// The text changed through user input. Programmatic [`TextArea::set_text`] does not
    /// emit it.
    Changed,
    /// Ctrl+Enter was pressed: submit the form.
    Confirmed,
    /// Esc was pressed.
    Cancelled,
}

/// A multi-line text field that wraps at its width, grows from `min_rows` to `max_rows`
/// lines and then scrolls.
///
/// Enter inserts a line break; Ctrl+Enter emits [`TextAreaEvent::Confirmed`] (and still
/// reaches a surrounding dialog's bindings). Key bindings live in the `TextArea` key context.
pub struct TextArea {
    focus_handle: FocusHandle,
    buffer: EditBuffer,
    placeholder: SharedString,
    disabled: bool,
    error: Option<SharedString>,
    surface: Surface,
    focus: FocusOrigin,
    min_rows: usize,
    max_rows: usize,
    scroll_y: Pixels,
    /// The horizontal position ↑ and ↓ aim for, kept across consecutive vertical moves.
    goal_x: Option<Pixels>,
    last_layout: Option<Rc<AreaLayout>>,
    /// Small MRU cache of shaped layouts by [`ShapeStyle`], so Taffy's layout probes at
    /// intrinsic widths never evict the real viewport width's cache.
    shape_caches: Vec<ShapeCache>,
    /// Total logical lines shaped by this area (for perf guards).
    shaped_lines: usize,
    /// Logical line range painted in the last frame.
    drawn_lines: Range<usize>,
    /// Number of selection highlight quads painted in the last frame (for perf guards).
    drawn_selection_quads: usize,
    selecting: bool,
}

impl TextArea {
    /// An empty text area, three to ten lines high.
    pub fn new(cx: &mut Context<'_, Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle().tab_stop(true),
            buffer: EditBuffer::new(LineMode::Multi),
            placeholder: SharedString::default(),
            disabled: false,
            error: None,
            surface: Surface::Panel,
            focus: FocusOrigin::default(),
            min_rows: 3,
            max_rows: 10,
            scroll_y: Pixels::ZERO,
            goal_x: None,
            last_layout: None,
            shape_caches: Vec::new(),
            shaped_lines: 0,
            drawn_lines: 0..0,
            drawn_selection_quads: 0,
            selecting: false,
        }
    }

    /// Sets the placeholder.
    #[must_use]
    pub fn placeholder(mut self, placeholder: impl Into<SharedString>) -> Self {
        self.placeholder = placeholder.into();
        self
    }

    /// Sets the initial text, with the caret at its end.
    #[must_use]
    pub fn with_text(mut self, text: &str) -> Self {
        self.buffer.set_text(text);
        self
    }

    /// Sets the surface the area sits on, which picks its fill (the sheet by default).
    #[must_use]
    pub fn surface(mut self, surface: Surface) -> Self {
        self.surface = surface;
        self
    }

    /// Sets how many lines tall the area is when empty and how tall it grows before it
    /// scrolls.
    #[must_use]
    pub fn rows(mut self, min: usize, max: usize) -> Self {
        self.min_rows = min.max(1);
        self.max_rows = max.max(self.min_rows);
        self
    }

    /// The text, with `\n` line breaks.
    pub fn text(&self) -> &str {
        self.buffer.text()
    }

    /// The selected byte range of [`Self::text`].
    pub fn selection(&self) -> Range<usize> {
        self.buffer.selection()
    }

    /// Total number of logical lines shaped so far across frames.
    pub fn shaped_lines(&self) -> usize {
        self.shaped_lines
    }

    /// Range of logical lines painted in the last frame.
    pub fn drawn_lines(&self) -> Range<usize> {
        self.drawn_lines.clone()
    }

    /// Number of selection highlight quads painted in the last frame.
    pub fn drawn_selection_quads(&self) -> usize {
        self.drawn_selection_quads
    }

    /// The layout of the last paint, one entry per logical line: its byte start, top and
    /// height, then the shaped line with its glyphs, wrap points and decorations (the IME
    /// underline among them), all written with `Debug`. Two areas that show the same text,
    /// marked range and width at the same size give equal lists, so a test can hold the
    /// cached, incrementally reshaped layout to a freshly built one.
    pub fn laid_out_lines(&self) -> Vec<String> {
        self.last_layout.as_ref().map_or_else(Vec::new, |layout| {
            layout
                .lines
                .iter()
                .map(|laid| {
                    format!(
                        "{} {:?} {:?} {:?}",
                        laid.start, laid.top, laid.height, laid.line
                    )
                })
                .collect()
        })
    }

    /// Replaces the text without emitting [`TextAreaEvent::Changed`] and clears the undo
    /// history.
    pub fn set_text(&mut self, text: &str, cx: &mut Context<'_, Self>) {
        self.buffer.set_text(text);
        cx.notify();
    }

    /// An edit made by a command instead of typed: replaces the byte `range` of
    /// [`Self::text`] with `text`, then selects `selection` (byte offsets of the new text).
    ///
    /// One undo step, whatever was typed just before, and [`TextAreaEvent::Changed`] is
    /// emitted when the text changed. Offsets are clamped to the text and to `char`
    /// boundaries. Does nothing while disabled.
    ///
    /// ```ignore
    /// // Wrap the selection in bold markers and keep it selected.
    /// let selection = area.selection();
    /// let bold = format!("**{}**", &area.text()[selection.clone()]);
    /// area.replace_range(selection.clone(), &bold, selection.start + 2..selection.end + 2, window, cx);
    /// ```
    pub fn replace_range(
        &mut self,
        range: Range<usize>,
        text: &str,
        selection: Range<usize>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.edit(window, cx, |b| b.replace_range(range, text, selection));
    }

    /// Selects the whole text, so typing replaces it.
    pub fn select_all(&mut self, cx: &mut Context<'_, Self>) {
        self.buffer.select_all();
        cx.notify();
    }

    /// Shows `error` below the area with a `danger` border, or clears it.
    pub fn set_error(&mut self, error: Option<SharedString>, cx: &mut Context<'_, Self>) {
        self.error = error;
        cx.notify();
    }

    /// Enables or disables the area.
    pub fn set_disabled(
        &mut self,
        disabled: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.disabled = disabled;
        self.focus_handle = self.focus_handle.clone().tab_stop(!disabled);
        if disabled && self.focus_handle.is_focused(window) {
            window.blur(cx);
        }
        cx.notify();
    }

    fn on_up(&mut self, _: &Up, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.move_vertically(-1.0, false, window, cx);
    }

    fn on_down(&mut self, _: &Down, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.move_vertically(1.0, false, window, cx);
    }

    fn on_select_up(&mut self, _: &SelectUp, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.move_vertically(-1.0, true, window, cx);
    }

    fn on_select_down(&mut self, _: &SelectDown, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.move_vertically(1.0, true, window, cx);
    }

    fn on_newline(&mut self, _: &Newline, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.edit(window, cx, |b| b.replace(None, "\n"));
    }

    /// Moves the caret one visual row up (`rows` = −1) or down (+1), aiming for the column
    /// the previous vertical move started from. Past the first or last row it goes to the
    /// start or end of the text.
    fn move_vertically(
        &mut self,
        rows: f32,
        extend: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(layout) = self.last_layout.clone() else {
            return;
        };
        let caret = layout.position_for_offset(self.buffer.cursor());
        let goal_x = *self.goal_x.get_or_insert(caret.x);
        let target_y = caret.y + layout.line_height * rows + layout.line_height / 2.;
        let target = if target_y < Pixels::ZERO {
            0
        } else if target_y >= layout.height() {
            self.buffer.text().len()
        } else {
            layout.offset_for_position(point(goal_x, target_y))
        };
        if extend {
            self.buffer.select_to(target);
        } else {
            self.buffer.move_to(target);
        }
        self.selection_changed(window, cx);
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.disabled {
            return;
        }
        window.focus(&self.focus_handle, cx);
        let offset = self.offset_for_window_position(event.position);
        match event.click_count {
            1 if event.modifiers.shift => self.buffer.select_to(offset),
            1 => self.buffer.move_to(offset),
            2 => self.buffer.select_range(self.buffer.word_range_at(offset)),
            _ => self.buffer.select_all(),
        }
        self.goal_x = None;
        self.selecting = true;
        self.selection_changed(window, cx);
    }

    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.selecting && event.pressed_button == Some(MouseButton::Left) {
            let offset = self.offset_for_window_position(event.position);
            self.buffer.select_to(offset);
            self.selection_changed(window, cx);
        }
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<'_, Self>) {
        if !self.selecting {
            return;
        }
        self.selecting = false;
        if !self.buffer.selection().is_empty() {
            cx.write_to_primary(ClipboardItem::new_string(
                self.buffer.selected_text().to_owned(),
            ));
        }
    }

    fn on_scroll(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(layout) = self.last_layout.as_ref() else {
            return;
        };
        let delta = event.delta.pixel_delta(layout.line_height).y;
        let max = (layout.height() - layout.bounds.size.height).max(Pixels::ZERO);
        let scroll = (self.scroll_y - delta).clamp(Pixels::ZERO, max);
        if scroll != self.scroll_y {
            self.scroll_y = scroll;
            cx.stop_propagation();
            cx.notify();
        }
    }

    fn after_edit(&mut self, before_version: u64, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.buffer.version() != before_version {
            window.notify_text_input_changed(&self.focus_handle);
            cx.emit(TextAreaEvent::Changed);
        }
        self.selection_changed(window, cx);
    }

    fn selection_changed(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify();
    }

    fn offset_for_window_position(&self, position: Point<Pixels>) -> usize {
        let Some(layout) = self.last_layout.as_ref() else {
            return self.buffer.text().len();
        };
        let local = position - layout.bounds.origin + point(Pixels::ZERO, self.scroll_y);
        layout.offset_for_position(local)
    }
}

impl EventEmitter<TextAreaEvent> for TextArea {}

impl TextEditing for TextArea {
    fn buffer(&self) -> &EditBuffer {
        &self.buffer
    }

    fn can_copy(&self) -> bool {
        true
    }

    fn is_editable(&self) -> bool {
        !self.disabled
    }

    fn edit<R>(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
        op: impl FnOnce(&mut EditBuffer) -> R,
    ) {
        if self.disabled {
            return;
        }
        let before_version = self.buffer.version();
        op(&mut self.buffer);
        self.goal_x = None;
        self.after_edit(before_version, window, cx);
    }

    fn navigate(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
        op: impl FnOnce(&mut EditBuffer),
    ) {
        op(&mut self.buffer);
        self.goal_x = None;
        self.selection_changed(window, cx);
    }

    fn home(&self, offset: usize) -> usize {
        self.buffer.line_start(offset)
    }

    fn end(&self, offset: usize) -> usize {
        self.buffer.line_end(offset)
    }

    fn confirm(&mut self, cx: &mut Context<'_, Self>) {
        cx.emit(TextAreaEvent::Confirmed);
        cx.propagate();
    }

    fn cancel(&mut self, cx: &mut Context<'_, Self>) {
        cx.emit(TextAreaEvent::Cancelled);
        cx.propagate();
    }
}

impl Focusable for TextArea {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl std::fmt::Debug for TextArea {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TextArea")
            .field("text", &self.buffer.text())
            .field("selection", &self.buffer.selection())
            .field("disabled", &self.disabled)
            .finish_non_exhaustive()
    }
}

impl EntityInputHandler for TextArea {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<'_, Self>,
    ) -> Option<String> {
        let range = self.buffer.range_from_utf16(&range_utf16);
        actual_range.replace(self.buffer.range_to_utf16(&range));
        self.buffer.text().get(range).map(str::to_owned)
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _: &mut Window,
        _: &mut Context<'_, Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.buffer.range_to_utf16(&self.buffer.selection()),
            reversed: self.buffer.is_reversed(),
        })
    }

    fn set_selected_text_range(
        &mut self,
        range_utf16: Range<usize>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let range = self.buffer.range_from_utf16(&range_utf16);
        self.buffer.select_range(range);
        self.selection_changed(window, cx);
    }

    fn text_length_utf16(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> Option<usize> {
        Some(self.buffer.len_utf16())
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<'_, Self>) -> Option<Range<usize>> {
        self.buffer
            .marked()
            .map(|range| self.buffer.range_to_utf16(&range))
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.buffer.unmark();
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let range = range_utf16.map(|range| self.buffer.range_from_utf16(&range));
        self.edit(window, cx, |b| b.replace(range, text));
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let range = range_utf16.map(|range| self.buffer.range_from_utf16(&range));
        let selected = new_selected_range_utf16
            .map(|range| utf16_to_utf8(text, range.start)..utf16_to_utf8(text, range.end));
        self.edit(window, cx, |b| b.replace_and_mark(range, text, selected));
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<'_, Self>,
    ) -> Option<Bounds<Pixels>> {
        let layout = self.last_layout.as_ref()?;
        let range = self.buffer.range_from_utf16(&range_utf16);
        let start = layout.position_for_offset(range.start);
        let origin = layout.bounds.origin + start - point(Pixels::ZERO, self.scroll_y);
        Some(Bounds::new(
            origin,
            size(metrics::CARET_WIDTH, layout.line_height),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<'_, Self>,
    ) -> Option<usize> {
        self.last_layout.as_ref()?.bounds.localize(&point)?;
        Some(
            self.buffer
                .offset_to_utf16(self.offset_for_window_position(point)),
        )
    }
}

/// Converts a UTF-16 offset inside `text` to a UTF-8 one.
fn utf16_to_utf8(text: &str, units: usize) -> usize {
    let mut utf16 = 0;
    let mut utf8 = 0;
    for ch in text.chars() {
        if utf16 >= units {
            break;
        }
        utf16 += ch.len_utf16();
        utf8 += ch.len_utf8();
    }
    utf8
}

impl Render for TextArea {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let area = editing_actions(
            div()
                .id("text-area")
                .key_context("TextArea")
                .track_focus(&self.focus_handle),
            cx,
        )
        .on_action(cx.listener(Self::on_up))
        .on_action(cx.listener(Self::on_down))
        .on_action(cx.listener(Self::on_select_up))
        .on_action(cx.listener(Self::on_select_down))
        .on_action(cx.listener(Self::on_newline))
        .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
        .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
        .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
        .on_mouse_move(cx.listener(Self::on_mouse_move))
        .on_scroll(cx.listener(Self::on_scroll));
        let theme = cx.theme();
        let colors = theme.colors;
        let focused = self.focus_handle.is_focused(window);
        let focus_visible = self
            .focus
            .observe(focused, window.last_input_was_keyboard());
        let area = field_frame(
            area.flex()
                .w_full()
                .overflow_hidden()
                .when(!self.disabled, |area| area.cursor(CursorStyle::IBeam))
                .child(AreaText { area: cx.entity() }),
            &colors,
            FieldState {
                focus_visible,
                invalid: self.error.is_some(),
                multiline: true,
                surface: self.surface,
            },
        );
        div()
            .flex()
            .flex_col()
            .gap_1p5()
            .w_full()
            .child(area)
            .when_some(self.error.clone(), |column, error| {
                column.child(
                    div()
                        .type_style(theme.typography.sm())
                        .text_color(colors.danger)
                        .child(error),
                )
            })
    }
}

/// One shaped logical line and where it sits.
struct LaidLine {
    /// Byte offset of the line's first character in the text.
    start: usize,
    /// Top of the line's first row, relative to the text origin.
    top: Pixels,
    /// Visual height of this logical line (at least `line_height`).
    height: Pixels,
    line: Rc<WrappedLine>,
}

/// The style parameters that determine line shaping and wrapping.
#[derive(Clone, PartialEq)]
struct ShapeStyle {
    width: Pixels,
    color: gpui::Hsla,
    family: SharedString,
    font_size: Pixels,
    line_height: Pixels,
    weight: gpui::FontWeight,
    is_placeholder: bool,
}

/// One cached logical line, reused across frames and incremental edits when its text,
/// line-local IME marked range and [`ShapeStyle`] are unchanged.
struct CachedLine {
    text: String,
    marked: Option<Range<usize>>,
    line: Rc<WrappedLine>,
    height: Pixels,
}

/// Cached shaped lines for a [`TextArea`], shared between `request_layout` and `prepaint` and
/// across frames.
struct ShapeCache {
    style: ShapeStyle,
    /// Buffer text version when `style.is_placeholder` is false, allowing O(1) cache hit
    /// checks on large buffers without comparing the entire text.
    source_version: Option<u64>,
    source_text: String,
    source_marked: Option<Range<usize>>,
    cached: Vec<CachedLine>,
    laid: Rc<Vec<LaidLine>>,
    height: Pixels,
}

/// The shaped text of the last paint, for hit-testing, vertical movement and the input
/// method.
struct AreaLayout {
    lines: Rc<Vec<LaidLine>>,
    line_height: Pixels,
    height: Pixels,
    bounds: Bounds<Pixels>,
}

impl AreaLayout {
    /// The full height of the text.
    fn height(&self) -> Pixels {
        self.height
    }

    /// The top-left corner of the caret at `offset`, relative to the text origin.
    fn position_for_offset(&self, offset: usize) -> Point<Pixels> {
        let idx = self.lines.partition_point(|line| line.start <= offset);
        let Some(line) = idx.checked_sub(1).and_then(|i| self.lines.get(i)) else {
            return Point::default();
        };
        let index = (offset - line.start).min(line.line.len());
        line.line
            .position_for_index(index, self.line_height)
            .map_or(point(Pixels::ZERO, line.top), |position| {
                position + point(Pixels::ZERO, line.top)
            })
    }

    /// The text offset closest to `position` (relative to the text origin).
    fn offset_for_position(&self, position: Point<Pixels>) -> usize {
        let Some(first) = self.lines.first() else {
            return 0;
        };
        let idx = self.lines.partition_point(|line| line.top <= position.y);
        let line = idx
            .checked_sub(1)
            .and_then(|i| self.lines.get(i))
            .unwrap_or(first);
        let local = point(
            position.x.max(Pixels::ZERO),
            (position.y - line.top).max(Pixels::ZERO),
        );
        let height = line.line.size(self.line_height).height;
        let local = point(local.x, local.y.min(height - metrics::HAIRLINE));
        let index = match line
            .line
            .closest_index_for_position(local, self.line_height)
        {
            Ok(index) | Err(index) => index,
        };
        line.start + index
    }
}

/// The interface font at `type.md`.
fn area_font(theme: &Theme) -> (Font, Pixels, Pixels) {
    let style = theme.typography.md();
    let mut font = font(theme.typography.ui_family.clone());
    font.features = Typography::ui_features();
    font.weight = style.weight;
    (font, style.size, style.line_height)
}

/// Shapes one logical line at `width`, underlining `line_marked` when present.
fn shape_one_line(
    source: &str,
    line_marked: Option<&Range<usize>>,
    font: &Font,
    font_size: Pixels,
    line_height: Pixels,
    color: gpui::Hsla,
    width: Pixels,
    window: &mut Window,
) -> CachedLine {
    let base = TextRun {
        len: source.len(),
        font: font.clone(),
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let runs = match line_marked {
        Some(marked) => {
            let underline = UnderlineStyle {
                color: Some(color),
                thickness: metrics::HAIRLINE,
                wavy: false,
            };
            [
                TextRun {
                    len: marked.start,
                    ..base.clone()
                },
                TextRun {
                    len: marked.end - marked.start,
                    underline: Some(underline),
                    ..base.clone()
                },
                TextRun {
                    len: source.len() - marked.end,
                    ..base
                },
            ]
            .into_iter()
            .filter(|run| run.len > 0)
            .collect()
        }
        None => vec![base],
    };
    let shaped = window
        .text_system()
        .shape_text(
            SharedString::from(source.to_owned()),
            font_size,
            &runs,
            Some(width),
            None,
        )
        .ok()
        .and_then(|mut shaped| shaped.pop())
        .unwrap_or_default();
    let height = shaped.size(line_height).height.max(line_height);
    CachedLine {
        text: source.to_owned(),
        marked: line_marked.cloned(),
        line: Rc::new(shaped),
        height,
    }
}

/// Maximum number of distinct [`ShapeStyle`] entries kept (e.g. viewport width + Taffy
/// intrinsic-width probes).
const MAX_SHAPE_CACHES: usize = 3;

/// Parameters for one [`TextArea`] shaping call.
struct ShapeRequest<'a> {
    text: &'a str,
    version: Option<u64>,
    color: gpui::Hsla,
    marked: Option<&'a Range<usize>>,
    width: Pixels,
    is_placeholder: bool,
}

/// Returns the cached or incrementally updated shaped lines for `req`, adding the count of
/// newly shaped logical lines to `shaped_count`.
fn shape_cached(
    caches: &mut Vec<ShapeCache>,
    shaped_count: &mut usize,
    req: &ShapeRequest<'_>,
    window: &mut Window,
    theme: &Theme,
) -> (Rc<Vec<LaidLine>>, Pixels) {
    let ShapeRequest {
        text,
        version,
        color,
        marked,
        width,
        is_placeholder,
    } = *req;
    let (font, font_size, line_height) = area_font(theme);
    let style = ShapeStyle {
        width,
        color,
        family: theme.typography.ui_family.clone(),
        font_size,
        line_height,
        weight: font.weight,
        is_placeholder,
    };

    if let Some(pos) = caches.iter().position(|c| c.style == style)
        && let Some(existing) = caches.get(pos)
        && existing.source_marked.as_ref() == marked
        && match (existing.source_version, version) {
            (Some(a), Some(b)) => a == b,
            _ => existing.source_text == text,
        }
    {
        let result = (Rc::clone(&existing.laid), existing.height);
        if pos != 0 {
            let entry = caches.remove(pos);
            caches.insert(0, entry);
        }
        return result;
    }

    // Collect logical lines with their byte starts and line-local marked slices.
    let mut specs: Vec<(&str, Option<Range<usize>>, usize)> = Vec::new();
    let mut start = 0;
    for source in text.split('\n') {
        let end = start + source.len();
        let line_marked = marked.and_then(|m| {
            (m.start < end && m.end > start)
                .then(|| (m.start.max(start) - start)..(m.end.min(end) - start))
        });
        specs.push((source, line_marked, start));
        start = end + 1;
    }

    let existing = caches
        .iter()
        .position(|c| c.style == style)
        .map(|pos| caches.remove(pos));

    let mut new_cached: Vec<CachedLine> = Vec::with_capacity(specs.len());
    if let Some(mut existing) = existing {
        let old = &mut existing.cached;
        let old_len = old.len();
        let new_len = specs.len();

        let prefix = old
            .iter()
            .zip(specs.iter())
            .take_while(|(prev, (src, m, _))| prev.text == *src && prev.marked == *m)
            .count();

        let max_suffix = old_len.min(new_len).saturating_sub(prefix);
        let suffix = old
            .iter()
            .rev()
            .zip(specs.iter().rev())
            .take(max_suffix)
            .take_while(|(prev, (src, m, _))| prev.text == *src && prev.marked == *m)
            .count();

        let mut drain = old.drain(..);
        for _ in 0..prefix {
            if let Some(reused) = drain.next() {
                new_cached.push(reused);
            }
        }
        let middle_old = old_len - prefix - suffix;
        for _ in 0..middle_old {
            let _ = drain.next();
        }
        if let Some(middle) = specs.get(prefix..new_len - suffix) {
            for (src, m, _) in middle {
                *shaped_count += 1;
                new_cached.push(shape_one_line(
                    src,
                    m.as_ref(),
                    &font,
                    font_size,
                    line_height,
                    color,
                    width,
                    window,
                ));
            }
        }
        for reused in drain {
            new_cached.push(reused);
        }
    } else {
        for (src, m, _) in &specs {
            *shaped_count += 1;
            new_cached.push(shape_one_line(
                src,
                m.as_ref(),
                &font,
                font_size,
                line_height,
                color,
                width,
                window,
            ));
        }
    }

    let mut laid = Vec::with_capacity(new_cached.len());
    let mut top = Pixels::ZERO;
    for (entry, &(_, _, line_start)) in new_cached.iter().zip(specs.iter()) {
        laid.push(LaidLine {
            start: line_start,
            top,
            height: entry.height,
            line: Rc::clone(&entry.line),
        });
        top += entry.height;
    }
    let total_height = laid
        .last()
        .map_or(line_height, |last| last.top + last.height);
    let laid = Rc::new(laid);
    caches.insert(
        0,
        ShapeCache {
            style,
            source_version: version,
            source_text: if version.is_some() {
                String::new()
            } else {
                text.to_owned()
            },
            source_marked: marked.cloned(),
            cached: new_cached,
            laid: Rc::clone(&laid),
            height: total_height,
        },
    );
    caches.truncate(MAX_SHAPE_CACHES);
    (laid, total_height)
}

/// The element that sizes, shapes, scrolls and paints the area's text, selection and caret.
struct AreaText {
    area: Entity<TextArea>,
}

/// What prepaint computed for paint.
struct AreaPaint {
    layout: Rc<AreaLayout>,
    selection: Vec<PaintQuad>,
    caret: Option<PaintQuad>,
    scroll_y: Pixels,
}

impl Element for AreaText {
    type RequestLayoutState = ();
    type PrepaintState = AreaPaint;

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
        _: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.flex_grow = 1.;
        let area = self.area.clone();
        let layout = window.request_measured_layout(style, move |known, available, window, cx| {
            let width = known.width.unwrap_or(match available.width {
                AvailableSpace::Definite(width) => width,
                AvailableSpace::MinContent | AvailableSpace::MaxContent => metrics::HELP_TEXT_WIDTH,
            });
            let theme = cx.theme().clone();
            let line_height = theme.typography.md().line_height;
            let (content, min_rows, max_rows) = area.update(cx, |area, _| {
                let (min_rows, max_rows) = (area.min_rows, area.max_rows);
                let text = area.buffer.text();
                if text.is_empty() {
                    return (line_height, min_rows, max_rows);
                }
                // Each logical line is at least `line_height` tall, so more than `max_rows`
                // logical lines are guaranteed to clamp to `max` without shaping at probe
                // widths.
                if text.split('\n').nth(max_rows).is_some() {
                    #[expect(clippy::cast_precision_loss, reason = "row counts are small")]
                    return (line_height * max_rows as f32, min_rows, max_rows);
                }
                let color = if area.disabled {
                    theme.colors.text_disabled
                } else {
                    theme.colors.text_primary
                };
                let marked = area.buffer.marked();
                let version = Some(area.buffer.version());
                let (_, content) = shape_cached(
                    &mut area.shape_caches,
                    &mut area.shaped_lines,
                    &ShapeRequest {
                        text,
                        version,
                        color,
                        marked: marked.as_ref(),
                        width,
                        is_placeholder: false,
                    },
                    window,
                    &theme,
                );
                (content, min_rows, max_rows)
            });
            #[expect(clippy::cast_precision_loss, reason = "row counts are small")]
            let (min, max) = (line_height * min_rows as f32, line_height * max_rows as f32);
            Size {
                width,
                height: content.clamp(min, max),
            }
        });
        (layout, ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> AreaPaint {
        let theme = cx.theme().clone();
        let colors = theme.colors;
        let line_height = theme.typography.md().line_height;
        let (lines, height, focused, empty, disabled, selection, cursor, scroll_y) =
            self.area.update(cx, |area, _| {
                let focused = area.focus_handle.is_focused(window);
                let empty = area.buffer.text().is_empty();
                let (lines, height) = if empty {
                    shape_cached(
                        &mut area.shape_caches,
                        &mut area.shaped_lines,
                        &ShapeRequest {
                            text: &area.placeholder,
                            version: None,
                            color: colors.text_tertiary,
                            marked: None,
                            width: bounds.size.width,
                            is_placeholder: true,
                        },
                        window,
                        &theme,
                    )
                } else {
                    let color = if area.disabled {
                        colors.text_disabled
                    } else {
                        colors.text_primary
                    };
                    let marked = area.buffer.marked();
                    let version = Some(area.buffer.version());
                    shape_cached(
                        &mut area.shape_caches,
                        &mut area.shaped_lines,
                        &ShapeRequest {
                            text: area.buffer.text(),
                            version,
                            color,
                            marked: marked.as_ref(),
                            width: bounds.size.width,
                            is_placeholder: false,
                        },
                        window,
                        &theme,
                    )
                };
                let (selection, cursor) = if empty {
                    (0..0, 0)
                } else {
                    (area.buffer.selection(), area.buffer.cursor())
                };
                (
                    lines,
                    height,
                    focused,
                    empty,
                    area.disabled,
                    selection,
                    cursor,
                    area.scroll_y,
                )
            });
        let layout = AreaLayout {
            lines,
            line_height,
            height,
            bounds,
        };
        let caret = layout.position_for_offset(cursor);

        // Keep the caret's row inside the visible height.
        let visible = bounds.size.height;
        let mut scroll_y = scroll_y;
        if caret.y + line_height - scroll_y > visible {
            scroll_y = caret.y + line_height - visible;
        }
        if caret.y < scroll_y {
            scroll_y = caret.y;
        }
        scroll_y = scroll_y.clamp(Pixels::ZERO, (layout.height() - visible).max(Pixels::ZERO));

        let origin = bounds.origin - point(Pixels::ZERO, scroll_y);
        let selection_quads = if focused && !selection.is_empty() {
            selection_rects(
                &layout,
                selection.clone(),
                bounds.size.width,
                scroll_y,
                scroll_y + visible,
            )
            .into_iter()
            .map(|rect| {
                fill(
                    Bounds::new(origin + rect.origin, rect.size),
                    colors.text_selection,
                )
            })
            .collect()
        } else {
            Vec::new()
        };
        let caret_quad = (focused && (empty || selection.is_empty()) && !disabled).then(|| {
            fill(
                Bounds::new(origin + caret, size(metrics::CARET_WIDTH, line_height)),
                colors.text_primary,
            )
        });
        AreaPaint {
            layout: Rc::new(layout),
            selection: selection_quads,
            caret: caret_quad,
            scroll_y,
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        (): &mut (),
        prepaint: &mut AreaPaint,
        window: &mut Window,
        cx: &mut App,
    ) {
        let (focus_handle, disabled) = {
            let area = self.area.read(cx);
            (area.focus_handle.clone(), area.disabled)
        };
        if !disabled {
            window.handle_input(
                &focus_handle,
                ElementInputHandler::new(bounds, self.area.clone()),
                cx,
            );
        }
        let line_height = prepaint.layout.line_height;
        let origin = bounds.origin - point(Pixels::ZERO, prepaint.scroll_y);
        let view_top = prepaint.scroll_y;
        let view_bottom = prepaint.scroll_y + bounds.size.height;
        let lines = &prepaint.layout.lines;
        let first = lines.partition_point(|line| line.top + line.height < view_top);
        let mut last = first;
        let selection_quads = prepaint.selection.len();
        window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
            for quad in prepaint.selection.drain(..) {
                window.paint_quad(quad);
            }
            for line in lines.get(first..).unwrap_or_default() {
                if line.top > view_bottom {
                    break;
                }
                last += 1;
                let line_origin = origin + point(Pixels::ZERO, line.top);
                if let Err(error) =
                    line.line
                        .paint(line_origin, line_height, TextAlign::Left, None, window, cx)
                {
                    debug_assert!(false, "painting a text area failed: {error}");
                }
            }
            if let Some(caret) = prepaint.caret.take() {
                window.paint_quad(caret);
            }
        });

        let layout = prepaint.layout.clone();
        let scroll_y = prepaint.scroll_y;
        self.area.update(cx, |area, _| {
            area.last_layout = Some(layout);
            area.scroll_y = scroll_y;
            area.drawn_lines = first..last;
            area.drawn_selection_quads = selection_quads;
        });
    }
}

/// The rectangles (relative to the text origin) that highlight `selection` within the
/// visible vertical band `view_top..view_bottom`: one per visible visual row the selection
/// touches, the last ending at the selection's end and the others at the full width.
fn selection_rects(
    layout: &AreaLayout,
    selection: Range<usize>,
    width: Pixels,
    view_top: Pixels,
    view_bottom: Pixels,
) -> Vec<Bounds<Pixels>> {
    let line_height = layout.line_height;
    if line_height <= Pixels::ZERO {
        return Vec::new();
    }
    let start = layout.position_for_offset(selection.start);
    let end = layout.position_for_offset(selection.end);
    if end.y < start.y || end.y + line_height < view_top || start.y > view_bottom {
        return Vec::new();
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "row indices are non-negative and far below usize::MAX"
    )]
    let total_rows = ((end.y - start.y) / line_height).round().max(0.) as usize;
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "row indices are non-negative and far below usize::MAX"
    )]
    let first_row = if view_top > start.y + line_height {
        (((view_top - start.y) / line_height).floor().max(0.) as usize).min(total_rows)
    } else {
        0
    };
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "row indices are non-negative and far below usize::MAX"
    )]
    let last_row = if view_bottom >= start.y {
        (((view_bottom - start.y) / line_height).ceil().max(0.) as usize).min(total_rows)
    } else {
        0
    };
    let mut rects = Vec::with_capacity(last_row.saturating_sub(first_row) + 1);
    for row in first_row..=last_row {
        #[expect(clippy::cast_precision_loss, reason = "row index fits in f32")]
        let row_top = if row == total_rows {
            end.y
        } else {
            start.y + line_height * row as f32
        };
        if row_top > view_bottom {
            break;
        }
        let left = if row == 0 { start.x } else { Pixels::ZERO };
        let right = if row == total_rows { end.x } else { width };
        if right > left {
            rects.push(Bounds::new(
                point(left, row_top),
                size(right - left, line_height),
            ));
        }
    }
    rects
}
