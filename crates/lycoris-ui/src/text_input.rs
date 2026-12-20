//! A single-line text field.
//!
//! Grown from GPUI's Apache-2.0 `examples/input.rs`: the same `EntityInputHandler` plumbing
//! for the platform input method, with the editing rules moved into [`EditBuffer`] (graphemes,
//! word jumps, undo, length limit) and the design system's look and states added.

use std::ops::Range;

use gpui::{
    App, Bounds, BoxShadow, ClipboardItem, Context, CursorStyle, Element, ElementId,
    ElementInputHandler, Entity, EntityInputHandler, EventEmitter, FocusHandle, Focusable,
    GlobalElementId, InspectorElementId, IntoElement, LayoutId, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, PaintQuad, Pixels, Point, Render, ShapedLine, SharedString,
    Style, Subscription, TextAlign, TextRun, UTF16Selection, UnderlineStyle, Window, div, fill,
    point, prelude::*, relative, size,
};
use lycoris_assets::IconName;
use lycoris_theme::{ActiveTheme, Colors, TypeStyle, metrics};

use crate::{
    Icon, StyledExt, Surface,
    edit_buffer::{EditBuffer, LineMode},
    editing::{TextEditing, editing_actions},
};

/// The glyph shown for each character of a masked field.
const MASK: char = '\u{2022}';

/// What a [`TextInput`] tells its owner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TextInputEvent {
    /// The text changed through user input (typing, paste, cut, undo, the input method).
    /// Programmatic [`TextInput::set_text`] does not emit it.
    Changed,
    /// Enter was pressed.
    Confirmed,
    /// Esc was pressed.
    Cancelled,
    /// The field gained focus.
    Focused,
    /// The field lost focus.
    Blurred,
}

/// How a field draws its frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FieldStyle {
    /// The standard 28 px field: filled a step off its surface with no outline, radius 6,
    /// and an accent ring only when the keyboard focused it (see `field_frame`).
    #[default]
    Boxed,
    /// Text only, for a field that sits inside a larger surface which draws its own frame
    /// (the command palette's input row).
    Borderless,
}

/// A single-line text field with selection, word movement, clipboard, undo and input-method
/// composition.
///
/// Create it with `cx.new(|cx| TextInput::new(window, cx).placeholder("Summary"))` and render
/// the entity. Read the text with [`TextInput::text`]; subscribe to [`TextInputEvent`] for
/// changes and Enter/Esc. Key bindings live in the `TextInput` key context
/// (see [`crate::text_actions`]).
pub struct TextInput {
    focus_handle: FocusHandle,
    buffer: EditBuffer,
    placeholder: SharedString,
    style: FieldStyle,
    leading_icon: Option<IconName>,
    masked: bool,
    disabled: bool,
    error: Option<SharedString>,
    surface: Surface,
    /// The text size and weight; `type.md` unless set ([`TextInput::text_style`]).
    text_style: Option<TypeStyle>,
    focus: FocusOrigin,
    /// Horizontal scroll of the text inside the field, so the caret stays visible.
    scroll_x: Pixels,
    /// The line and bounds painted last, for mouse hit-testing and the input method.
    last_layout: Option<ShapedLine>,
    last_bounds: Option<Bounds<Pixels>>,
    /// Whether the left button went down in the field and has not been released.
    selecting: bool,
    /// Focus and blur subscriptions on the window, dropped with this field.
    _subscriptions: [Subscription; 2],
}

impl TextInput {
    /// An empty, enabled, boxed field.
    pub fn new(window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let focus_handle = cx.focus_handle().tab_stop(true);
        let on_focus = cx.on_focus(&focus_handle, window, |_, _, cx| {
            cx.emit(TextInputEvent::Focused);
            cx.notify();
        });
        let on_blur = cx.on_blur(&focus_handle, window, |this, _, cx| {
            this.buffer.unmark();
            this.selecting = false;
            cx.emit(TextInputEvent::Blurred);
            cx.notify();
        });
        Self {
            focus_handle,
            buffer: EditBuffer::new(LineMode::Single),
            placeholder: SharedString::default(),
            style: FieldStyle::Boxed,
            leading_icon: None,
            masked: false,
            disabled: false,
            error: None,
            surface: Surface::Panel,
            text_style: None,
            focus: FocusOrigin::default(),
            scroll_x: Pixels::ZERO,
            last_layout: None,
            last_bounds: None,
            selecting: false,
            _subscriptions: [on_focus, on_blur],
        }
    }

    /// Sets the placeholder, which describes the input ("Summary", "Filter commits").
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

    /// Sets the surface the field sits on, which picks its fill (the sheet by default; a
    /// field in a dialog or menu passes [`Surface::Raised`]).
    #[must_use]
    pub fn surface(mut self, surface: Surface) -> Self {
        self.surface = surface;
        self
    }

    /// Draws the text in `style` instead of `type.md`: a borderless title field matches the
    /// title it becomes (`type.xxl`).
    #[must_use]
    pub fn text_style(mut self, style: TypeStyle) -> Self {
        self.text_style = Some(style);
        self
    }

    /// Draws no frame (see [`FieldStyle::Borderless`]).
    #[must_use]
    pub fn borderless(mut self) -> Self {
        self.style = FieldStyle::Borderless;
        self
    }

    /// Shows a 14 px `search` icon before the text, for search and filter fields.
    #[must_use]
    pub fn search(mut self) -> Self {
        self.leading_icon = Some(IconName::Search);
        self
    }

    /// Limits the text to `max` characters; longer input is cut at a grapheme boundary.
    #[must_use]
    pub fn max_chars(mut self, max: usize) -> Self {
        self.buffer.set_max_chars(Some(max));
        self
    }

    /// Shows a bullet for every character and disables copy and cut, for tokens and
    /// passphrases.
    #[must_use]
    pub fn masked(mut self) -> Self {
        self.masked = true;
        self
    }

    /// The text.
    pub fn text(&self) -> &str {
        self.buffer.text()
    }

    /// The selected byte range of [`Self::text`] (empty for a caret).
    pub fn selection(&self) -> Range<usize> {
        self.buffer.selection()
    }

    /// Replaces the text without emitting [`TextInputEvent::Changed`] and clears the undo
    /// history (a reset is not an edit to undo).
    pub fn set_text(&mut self, text: &str, cx: &mut Context<'_, Self>) {
        self.buffer.set_text(text);
        cx.notify();
    }

    /// Replaces the placeholder.
    pub fn set_placeholder(
        &mut self,
        placeholder: impl Into<SharedString>,
        cx: &mut Context<'_, Self>,
    ) {
        self.placeholder = placeholder.into();
        cx.notify();
    }

    /// Shows `error` below the field with a `danger` border, or clears it.
    pub fn set_error(&mut self, error: Option<SharedString>, cx: &mut Context<'_, Self>) {
        self.error = error;
        cx.notify();
    }

    /// The error shown below the field, if any.
    pub fn error(&self) -> Option<&SharedString> {
        self.error.as_ref()
    }

    /// Enables or disables the field. A disabled field ignores input, is skipped by Tab and
    /// draws its text in `text.disabled`.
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

    /// Selects all text.
    pub fn select_all(&mut self, cx: &mut Context<'_, Self>) {
        self.buffer.select_all();
        cx.notify();
    }

    // Mouse.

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
        let offset = self.offset_for_position(event.position);
        match event.click_count {
            1 if event.modifiers.shift => self.buffer.select_to(offset),
            1 => self.buffer.move_to(offset),
            2 => self.buffer.select_range(self.buffer.word_range_at(offset)),
            _ => self.buffer.select_all(),
        }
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
            self.buffer
                .select_to(self.offset_for_position(event.position));
            self.selection_changed(window, cx);
        }
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<'_, Self>) {
        if !self.selecting {
            return;
        }
        self.selecting = false;
        // The Linux primary selection: selected text is pasted with a middle click elsewhere.
        if !self.masked && !self.buffer.selection().is_empty() {
            cx.write_to_primary(ClipboardItem::new_string(
                self.buffer.selected_text().to_owned(),
            ));
        }
    }

    fn on_middle_click(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.disabled {
            return;
        }
        let Some(text) = cx.read_from_primary().and_then(|item| item.text()) else {
            return;
        };
        window.focus(&self.focus_handle, cx);
        let offset = self.offset_for_position(event.position);
        self.edit(window, cx, |b| {
            b.move_to(offset);
            b.paste(&text);
        });
    }

    // Helpers.

    fn after_edit(&mut self, before_version: u64, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.buffer.version() != before_version {
            window.notify_text_input_changed(&self.focus_handle);
            cx.emit(TextInputEvent::Changed);
        }
        self.selection_changed(window, cx);
    }

    fn selection_changed(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify();
    }

    /// The text as drawn: the content, or bullets when masked.
    fn display_text(&self) -> SharedString {
        if self.masked {
            self.buffer
                .text()
                .chars()
                .map(|_| MASK)
                .collect::<String>()
                .into()
        } else {
            SharedString::from(self.buffer.text().to_owned())
        }
    }

    /// Maps a byte offset in the text to one in [`Self::display_text`].
    fn display_offset(&self, offset: usize) -> usize {
        if self.masked {
            let chars = self
                .buffer
                .text()
                .get(..offset)
                .map_or(0, |s| s.chars().count());
            chars * MASK.len_utf8()
        } else {
            offset
        }
    }

    /// Maps a byte offset in [`Self::display_text`] back to the text.
    fn text_offset(&self, display_offset: usize) -> usize {
        if self.masked {
            let chars = display_offset / MASK.len_utf8();
            self.buffer
                .text()
                .char_indices()
                .nth(chars)
                .map_or(self.buffer.text().len(), |(index, _)| index)
        } else {
            display_offset
        }
    }

    /// The text offset closest to a window position, using the last painted line.
    fn offset_for_position(&self, position: Point<Pixels>) -> usize {
        let (Some(bounds), Some(line)) = (self.last_bounds, self.last_layout.as_ref()) else {
            return self.buffer.text().len();
        };
        if self.buffer.text().is_empty() {
            return 0;
        }
        let x = position.x - bounds.left() + self.scroll_x;
        self.text_offset(line.closest_index_for_x(x))
    }
}

impl EventEmitter<TextInputEvent> for TextInput {}

impl TextEditing for TextInput {
    fn buffer(&self) -> &EditBuffer {
        &self.buffer
    }

    fn can_copy(&self) -> bool {
        !self.masked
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
        self.after_edit(before_version, window, cx);
    }

    fn navigate(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
        op: impl FnOnce(&mut EditBuffer),
    ) {
        op(&mut self.buffer);
        self.selection_changed(window, cx);
    }

    fn home(&self, _: usize) -> usize {
        0
    }

    fn end(&self, _: usize) -> usize {
        self.buffer.text().len()
    }

    fn confirm(&mut self, cx: &mut Context<'_, Self>) {
        cx.emit(TextInputEvent::Confirmed);
        // Let a palette or dialog binding for the same key run as well.
        cx.propagate();
    }

    fn cancel(&mut self, cx: &mut Context<'_, Self>) {
        cx.emit(TextInputEvent::Cancelled);
        cx.propagate();
    }
}

impl Focusable for TextInput {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl std::fmt::Debug for TextInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TextInput")
            .field(
                "text",
                &if self.masked {
                    "***"
                } else {
                    self.buffer.text()
                },
            )
            .field("selection", &self.buffer.selection())
            .field("disabled", &self.disabled)
            .finish_non_exhaustive()
    }
}

impl EntityInputHandler for TextInput {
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
        self.edit(window, cx, |b| {
            b.replace(range, text);
        });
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
        // The selection arrives in UTF-16 units relative to `text`; convert inside `text`.
        let selected = new_selected_range_utf16.map(|range| {
            let to_utf8 = |units: usize| {
                let mut utf16 = 0;
                let mut utf8 = 0;
                for c in text.chars() {
                    if utf16 >= units {
                        break;
                    }
                    utf16 += c.len_utf16();
                    utf8 += c.len_utf8();
                }
                utf8
            };
            to_utf8(range.start)..to_utf8(range.end)
        });
        self.edit(window, cx, |b| {
            b.replace_and_mark(range, text, selected);
        });
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<'_, Self>,
    ) -> Option<Bounds<Pixels>> {
        let line = self.last_layout.as_ref()?;
        let range = self.buffer.range_from_utf16(&range_utf16);
        let left = bounds.left() - self.scroll_x;
        Some(Bounds::from_corners(
            point(
                left + line.x_for_index(self.display_offset(range.start)),
                bounds.top(),
            ),
            point(
                left + line.x_for_index(self.display_offset(range.end)),
                bounds.bottom(),
            ),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<'_, Self>,
    ) -> Option<usize> {
        self.last_bounds?.localize(&point)?;
        Some(self.buffer.offset_to_utf16(self.offset_for_position(point)))
    }
}

impl Render for TextInput {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let field = editing_actions(
            div()
                .id("text-input")
                .key_context("TextInput")
                .track_focus(&self.focus_handle),
            cx,
        );
        let theme = cx.theme();
        let colors = theme.colors;
        let focused = self.focus_handle.is_focused(window);
        let focus_visible = self
            .focus
            .observe(focused, window.last_input_was_keyboard());
        let text = TextLine { input: cx.entity() };

        let field = field
            .flex()
            .flex_none()
            .items_center()
            .gap_1p5()
            .w_full()
            .overflow_hidden()
            .type_style(self.text_style.unwrap_or_else(|| theme.typography.md()))
            .text_color(if self.disabled {
                colors.text_disabled
            } else {
                colors.text_primary
            })
            .when(!self.disabled, |field| field.cursor(CursorStyle::IBeam))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_down(MouseButton::Middle, cx.listener(Self::on_middle_click))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .when_some(self.leading_icon, |field, icon| {
                field.child(Icon::new(icon).size(metrics::ICON_SM))
            })
            .child(text);

        let field = match self.style {
            FieldStyle::Boxed => field_frame(
                field,
                &colors,
                FieldState {
                    focus_visible,
                    invalid: self.error.is_some(),
                    multiline: false,
                    surface: self.surface,
                },
            ),
            FieldStyle::Borderless => field.h_full(),
        };

        div()
            .flex()
            .flex_col()
            .gap_1p5()
            .w_full()
            .child(field)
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

/// The interaction state of a field frame.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct FieldState {
    /// Focused from the keyboard: the only focus that draws a ring (a click shows the caret).
    pub(crate) focus_visible: bool,
    pub(crate) invalid: bool,
    /// A text area: content height with 6 px vertical padding instead of a fixed 28 px.
    pub(crate) multiline: bool,
    /// The surface under the field, which picks its fill.
    pub(crate) surface: Surface,
}

/// How a field got its focus, so it can draw the ring for keyboard focus only:
/// typing into a field the user clicked is keyboard input too, so the origin is fixed at the
/// moment focus arrives.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct FocusOrigin {
    was_focused: bool,
    from_keyboard: bool,
}

impl FocusOrigin {
    /// Records a change of focus seen while rendering (`keyboard`: the last input was a key
    /// press) and returns whether the field has focus that came from the keyboard.
    pub(crate) fn observe(&mut self, focused: bool, keyboard: bool) -> bool {
        if focused && !self.was_focused {
            self.from_keyboard = keyboard;
        }
        self.was_focused = focused;
        focused && self.from_keyboard
    }
}

/// Applies the design's field box to `element`: the surface's field fill with no outline, a
/// 2 px `accent.focus` ring only for keyboard focus, a `danger` edge and ring when invalid
/// (the one stroke a field keeps: an error must not rely on colour of fill alone), radius 6,
/// 28 px high (or padded 6 px top and bottom for a text area) with 8 px horizontal padding.
pub(crate) fn field_frame<E: Styled + InteractiveElement>(
    element: E,
    colors: &Colors,
    state: FieldState,
) -> E {
    let border = if state.invalid {
        colors.danger
    } else {
        gpui::transparent_black()
    };
    let element = if state.multiline {
        element.py_1p5()
    } else {
        element.h(metrics::CONTROL_HEIGHT)
    };
    let element = element
        .px_2()
        .bg(state.surface.field(colors))
        .border_1()
        .border_color(border)
        .rounded(metrics::RADIUS_MD);
    let ring = if state.invalid {
        colors.danger
    } else {
        colors.accent_focus
    };
    if state.focus_visible {
        element.shadow(vec![BoxShadow {
            color: ring,
            offset: Point::default(),
            blur_radius: Pixels::ZERO,
            spread_radius: metrics::FOCUS_RING_WIDTH,
            inset: false,
        }])
    } else {
        element
    }
}

/// The element that shapes, scrolls and paints the field's line, selection and caret, and
/// registers the platform input handler.
struct TextLine {
    input: Entity<TextInput>,
}

/// What prepaint computed for paint.
struct LinePaint {
    line: ShapedLine,
    selection: Option<PaintQuad>,
    caret: Option<PaintQuad>,
    scroll_x: Pixels,
}

impl Element for TextLine {
    type RequestLayoutState = ();
    type PrepaintState = LinePaint;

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
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = window.line_height().into();
        style.flex_grow = 1.;
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        (): &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let colors = cx.theme().colors;
        let input = self.input.read(cx);
        let focused = input.focus_handle.is_focused(window);
        let style = window.text_style();
        let show_placeholder = input.buffer.text().is_empty();
        let (text, color) = if show_placeholder {
            (input.placeholder.clone(), colors.text_tertiary)
        } else {
            (input.display_text(), style.color)
        };

        let base = TextRun {
            len: text.len(),
            font: style.font(),
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let runs = match input.buffer.marked().filter(|_| !show_placeholder) {
            Some(marked) => {
                let marked = input.display_offset(marked.start)..input.display_offset(marked.end);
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
                        len: marked.len(),
                        underline: Some(underline),
                        ..base.clone()
                    },
                    TextRun {
                        len: text.len().saturating_sub(marked.end),
                        ..base
                    },
                ]
                .into_iter()
                .filter(|run| run.len > 0)
                .collect()
            }
            None => vec![base],
        };
        let font_size = style.font_size.to_pixels(window.rem_size());
        let line = window
            .text_system()
            .shape_line(text, font_size, &runs, None);

        let selection = input.buffer.selection();
        let cursor = input.buffer.cursor();
        let (start, end, caret) = if show_placeholder {
            (0, 0, 0)
        } else {
            (
                input.display_offset(selection.start),
                input.display_offset(selection.end),
                input.display_offset(cursor),
            )
        };
        let caret_x = line.x_for_index(caret);

        // Keep the caret inside the visible width; never scroll past the end of the text.
        let width = bounds.size.width;
        let mut scroll_x = input.scroll_x;
        if caret_x - scroll_x > width - metrics::CARET_WIDTH {
            scroll_x = caret_x - width + metrics::CARET_WIDTH;
        }
        if caret_x < scroll_x {
            scroll_x = caret_x;
        }
        let max_scroll = (line.width() + metrics::CARET_WIDTH - width).max(Pixels::ZERO);
        scroll_x = scroll_x.clamp(Pixels::ZERO, max_scroll);

        let left = bounds.left() - scroll_x;
        let selection = (focused && start != end).then(|| {
            fill(
                Bounds::from_corners(
                    point(left + line.x_for_index(start), bounds.top()),
                    point(left + line.x_for_index(end), bounds.bottom()),
                ),
                colors.text_selection,
            )
        });
        let caret = (focused && start == end && !input.disabled).then(|| {
            fill(
                Bounds::new(
                    point(left + caret_x, bounds.top()),
                    size(metrics::CARET_WIDTH, bounds.size.height),
                ),
                colors.text_primary,
            )
        });
        LinePaint {
            line,
            selection,
            caret,
            scroll_x,
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        (): &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let (focus_handle, disabled) = {
            let input = self.input.read(cx);
            (input.focus_handle.clone(), input.disabled)
        };
        if !disabled {
            window.handle_input(
                &focus_handle,
                ElementInputHandler::new(bounds, self.input.clone()),
                cx,
            );
        }
        let line_height = window.line_height();
        let origin = point(bounds.left() - prepaint.scroll_x, bounds.top());
        window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
            if let Some(selection) = prepaint.selection.take() {
                window.paint_quad(selection);
            }
            if let Err(error) =
                prepaint
                    .line
                    .paint(origin, line_height, TextAlign::Left, None, window, cx)
            {
                debug_assert!(false, "painting a text field failed: {error}");
            }
            if let Some(caret) = prepaint.caret.take() {
                window.paint_quad(caret);
            }
        });

        let line = prepaint.line.clone();
        let scroll_x = prepaint.scroll_x;
        self.input.update(cx, |input, _| {
            input.last_layout = Some(line);
            input.last_bounds = Some(bounds);
            input.scroll_x = scroll_x;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::FocusOrigin;

    #[test]
    fn only_focus_from_the_keyboard_shows_a_ring() {
        let mut clicked = FocusOrigin::default();
        assert!(
            !clicked.observe(true, false),
            "a click shows the caret, no ring"
        );
        assert!(
            !clicked.observe(true, true),
            "typing into a clicked field is not keyboard focus"
        );

        let mut tabbed = FocusOrigin::default();
        assert!(
            tabbed.observe(true, true),
            "Tab into the field shows the ring"
        );
        assert!(
            tabbed.observe(true, false),
            "and keeps it while the field has focus"
        );
        assert!(!tabbed.observe(false, false), "losing focus drops it");
        assert!(
            !tabbed.observe(true, false),
            "a later click does not bring it back"
        );
    }
}
