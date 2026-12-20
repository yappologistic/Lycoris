//! Drawing the diff view's rows: gutters, markers, code, hunk headers, notices and
//! placeholders.

use gpui::{
    AnyElement, App, Bounds, ClickEvent, Context, Hsla, InteractiveElement as _, IntoElement,
    MouseButton, MouseDownEvent, MouseMoveEvent, ParentElement as _, Pixels, SharedString,
    Styled as _, Window, div, prelude::FluentBuilder as _,
};
use lycoris_assets::IconName;
use lycoris_diff::{Hunk, LineId, LineKind, LineRange};
use lycoris_syntax::Span;
use lycoris_theme::{ActiveTheme as _, Colors, Typography, metrics};

use super::{
    DiffLayout, DiffSide, DiffView, annotations, line_finds, rows::Row, summary::PlaceholderText,
};
use crate::text_selection::TextSide;
use crate::{
    Button, ButtonSize, CheckState, Icon, IconButton, IconButtonSize, StyledExt as _,
    choice::checkbox_box,
    code_text::{CodeStyle, LineRanges, code_advances, code_line, number_column_width},
};

/// Everything about one frame's layout that every row needs, computed once in `render`.
pub(super) struct Frame {
    pub(super) style: CodeStyle,
    pub(super) colors: Colors,
    typography: Typography,
    number_width: Pixels,
    selectable: bool,
    expandable: bool,
    /// Line ranges are picked on the numbers, which then take the pointer cursor.
    range_selectable: bool,
    layout: DiffLayout,
    /// Width of the visible code area (of one side in split layout).
    pub(super) code_width: Pixels,
    scroll_x: Pixels,
}

impl Frame {
    pub(super) fn new(view: &DiffView, window: &mut Window, cx: &App) -> Self {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let (advance, digit) = code_advances(window, &typography, view.ligatures);
        let number_width = number_column_width(digit, view.max_line_number());
        let selectable = view.mode.is_some();
        let gutter = if selectable {
            metrics::DIFF_SELECT_GUTTER
        } else {
            Pixels::ZERO
        };
        let mut viewport = view.list.viewport_bounds().size.width;
        if viewport <= Pixels::ZERO {
            viewport = window.viewport_size().width;
        }
        let code_width = match view.layout {
            DiffLayout::Unified => {
                viewport - gutter - number_width * 2. - metrics::DIFF_MARKER_WIDTH
            }
            DiffLayout::Split => {
                (viewport - metrics::HAIRLINE) / 2.
                    - gutter
                    - number_width
                    - metrics::DIFF_MARKER_WIDTH
            }
        }
        .max(Pixels::ZERO);
        Self {
            style: CodeStyle::new(
                &typography,
                &colors,
                advance,
                view.tab_width,
                view.ligatures,
                view.wrap,
            ),
            colors,
            typography,
            number_width,
            selectable,
            expandable: view.expandable,
            range_selectable: view.range_selectable,
            layout: view.layout,
            code_width,
            scroll_x: view.scroll_x,
        }
    }

    /// The left edge of the code of `side` in a row drawn at `bounds`, and the width its
    /// text may take (to the code padding at the right).
    pub(super) fn code_area(&self, bounds: Bounds<Pixels>, side: TextSide) -> (Pixels, Pixels) {
        let gutter = if self.selectable {
            metrics::DIFF_SELECT_GUTTER
        } else {
            Pixels::ZERO
        };
        let middle = Self::split_middle(bounds);
        let (left, right) = match side {
            TextSide::Unified => (
                bounds.left() + gutter + self.number_width * 2. + metrics::DIFF_MARKER_WIDTH,
                bounds.right(),
            ),
            TextSide::Old => (
                bounds.left() + self.number_width + metrics::DIFF_MARKER_WIDTH,
                middle,
            ),
            TextSide::New => (
                middle
                    + metrics::HAIRLINE
                    + gutter
                    + self.number_width
                    + metrics::DIFF_MARKER_WIDTH,
                bounds.right(),
            ),
        };
        (
            left,
            (right - metrics::DIFF_CODE_PADDING - left).max(Pixels::ZERO),
        )
    }

    /// The side whose line-number column lies under `x` in a row drawn at `bounds`.
    pub(super) fn number_side_at(&self, bounds: Bounds<Pixels>, x: Pixels) -> Option<DiffSide> {
        let gutter = if self.selectable {
            metrics::DIFF_SELECT_GUTTER
        } else {
            Pixels::ZERO
        };
        let within = |left: Pixels| x >= left && x < left + self.number_width;
        match self.layout {
            DiffLayout::Unified => {
                let old = bounds.left() + gutter;
                if within(old) {
                    Some(DiffSide::Old)
                } else if within(old + self.number_width) {
                    Some(DiffSide::New)
                } else {
                    None
                }
            }
            DiffLayout::Split => {
                let new = Self::split_middle(bounds) + metrics::HAIRLINE + gutter;
                if within(bounds.left()) {
                    Some(DiffSide::Old)
                } else if within(new) {
                    Some(DiffSide::New)
                } else {
                    None
                }
            }
        }
    }

    /// Where a split row at `bounds` changes from the old side to the hairline.
    pub(super) fn split_middle(bounds: Bounds<Pixels>) -> Pixels {
        bounds.left() + (bounds.size.width - metrics::HAIRLINE) / 2.
    }

    /// The layout the frame draws.
    pub(super) fn layout(&self) -> DiffLayout {
        self.layout
    }

    /// The scroll offset the frame draws code at.
    pub(super) fn scroll_x(&self) -> Pixels {
        self.scroll_x
    }

    /// The background of a line of `kind`, and of its line-number cells.
    fn line_colors(&self, kind: LineKind) -> (Option<Hsla>, Option<Hsla>, Hsla) {
        let colors = &self.colors;
        match kind {
            LineKind::Added => (
                Some(colors.diff_add_bg),
                Some(colors.diff_add_gutter),
                colors.text_secondary,
            ),
            LineKind::Removed => (
                Some(colors.diff_del_bg),
                Some(colors.diff_del_gutter),
                colors.text_secondary,
            ),
            LineKind::Context => (None, None, colors.text_tertiary),
        }
    }

    fn word_color(&self, kind: LineKind) -> Option<Hsla> {
        match kind {
            LineKind::Added => Some(self.colors.diff_add_word),
            LineKind::Removed => Some(self.colors.diff_del_word),
            LineKind::Context => None,
        }
    }

    /// A line row. Its cells take no height of their own: the row's flex layout stretches
    /// them, so backgrounds fill a wrapped row's full height too.
    fn row(&self) -> gpui::Div {
        let row = div().relative().flex().w_full();
        if self.style.wrap {
            row.min_h(self.style.line_height)
        } else {
            row.h(self.style.line_height)
        }
    }

    /// A line-number cell: tinted like its line, or with the accent while it is in the
    /// picked line range, and an annotation's marker bar at its right edge.
    fn number_cell(&self, slot: NumberSlot, kind: LineKind) -> gpui::Div {
        let (_, gutter, color) = self.line_colors(kind);
        let (background, color) = if slot.selected {
            (Some(self.colors.accent_subtle), self.colors.accent_text)
        } else {
            (gutter, color)
        };
        let numbers = self.typography.code_line_number();
        div()
            .relative()
            .flex()
            .flex_none()
            .justify_end()
            .w(self.number_width)
            .pr(metrics::DIFF_LINE_NUMBER_PADDING)
            .font_family(self.typography.code_family.clone())
            .type_style(numbers)
            .text_color(color)
            .when_some(background, gpui::Styled::bg)
            .when(self.range_selectable && slot.number.is_some(), |cell| {
                cell.cursor_pointer()
            })
            .when(slot.commentable && slot.number.is_some(), |cell| {
                cell.group(NUMBER_GROUP).child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left_0()
                        .flex()
                        .items_center()
                        .pl(metrics::DIFF_CURSOR_BAR)
                        .invisible()
                        .group_hover(NUMBER_GROUP, gpui::Styled::visible)
                        .child(
                            Icon::new(IconName::Plus)
                                .size(metrics::ICON_XS)
                                .color(self.colors.accent_text),
                        ),
                )
            })
            .children(
                slot.number
                    .map(|number| SharedString::from(number.to_string())),
            )
            .children(slot.marker.map(|marker| {
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .right_0()
                    .w(metrics::DIFF_CURSOR_BAR)
                    .bg(marker)
            }))
    }

    fn marker_cell(&self, kind: LineKind) -> gpui::Div {
        let (marker, color) = match kind {
            LineKind::Added => ("+", self.colors.diff_marker_add),
            LineKind::Removed => ("\u{2212}", self.colors.diff_marker_del),
            LineKind::Context => ("", self.colors.text_tertiary),
        };
        div()
            .flex()
            .flex_none()
            .justify_center()
            .w(metrics::DIFF_MARKER_WIDTH)
            .font_family(self.typography.code_family.clone())
            .type_style(self.typography.code_md())
            .text_color(color)
            .child(marker)
    }

    fn code_cell(
        &self,
        text: &[u8],
        ranges: LineRanges<'_>,
        word_color: Option<Hsla>,
        no_newline: bool,
    ) -> gpui::Div {
        let code = code_line(text, ranges, word_color, &self.style);
        let label = no_newline.then(|| {
            div()
                .flex_none()
                .ml_2()
                .font_family(self.typography.ui_family.clone())
                .type_style(self.typography.xs())
                .text_color(self.colors.text_tertiary)
                .child("No newline at end of file")
        });
        let inner = if self.style.wrap {
            div().w_full().child(code).children(label)
        } else {
            div()
                .relative()
                .left(-self.scroll_x)
                .flex()
                .items_center()
                .child(code)
                .children(label)
        };
        div()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .pr(metrics::DIFF_CODE_PADDING)
            .font_family(self.typography.code_family.clone())
            .type_style(self.typography.code_md())
            .text_color(self.colors.syn_text)
            .child(inner)
    }

    /// The number, marker and code cells of one side of a line.
    fn line_cells(
        &self,
        kind: LineKind,
        numbers: &[NumberSlot],
        text: &[u8],
        ranges: LineRanges<'_>,
        no_newline: bool,
    ) -> Vec<AnyElement> {
        let mut cells: Vec<AnyElement> = numbers
            .iter()
            .map(|&slot| self.number_cell(slot, kind).into_any_element())
            .collect();
        cells.push(self.marker_cell(kind).into_any_element());
        cells.push(
            self.code_cell(text, ranges, self.word_color(kind), no_newline)
                .into_any_element(),
        );
        cells
    }

    fn hunk_inset(&self) -> Pixels {
        if self.selectable {
            metrics::DIFF_SELECT_GUTTER + metrics::DIFF_HUNK_INSET_SELECTABLE
        } else if self.expandable {
            metrics::DIFF_HUNK_INSET + metrics::CONTROL_HEIGHT_SM + metrics::DIFF_EXPAND_INSET
        } else {
            metrics::DIFF_HUNK_INSET
        }
    }

    fn expand_left(&self) -> Pixels {
        let gutter = if self.selectable {
            metrics::DIFF_SELECT_GUTTER
        } else {
            Pixels::ZERO
        };
        gutter + metrics::DIFF_EXPAND_INSET
    }
}

/// What a line-number cell shows: the number, an annotation's marker colour, whether the
/// line is in the picked line range, and whether a comment can start there (a line of a hunk
/// with range selection on: a quiet "+" shows while the pointer is over the number).
#[derive(Clone, Copy, Debug, Default)]
struct NumberSlot {
    number: Option<u32>,
    marker: Option<Hsla>,
    selected: bool,
    commentable: bool,
}

/// The hover group of one line-number cell, which shows its "+".
const NUMBER_GROUP: &str = "diff-line-number";

/// `@@ −38,9 +38,13 @@`, with the count left out when it is 1 as git does, and a real
/// minus sign.
pub(super) fn hunk_label(hunk: &Hunk) -> String {
    fn range(range: LineRange) -> String {
        if range.count == 1 {
            range.start.to_string()
        } else {
            format!("{},{}", range.start, range.count)
        }
    }
    format!("@@ \u{2212}{} +{} @@", range(hunk.old), range(hunk.new))
}

impl DiffView {
    /// The largest line number any row shows, which sizes the number columns.
    pub(super) fn max_line_number(&self) -> u32 {
        self.max_line_number
    }

    /// The selection state of the changed lines in `row`, or `None` without any.
    fn check_state(&self, row: usize) -> Option<CheckState> {
        self.mode.as_ref()?;
        let ids = self.changed_in(row, row);
        if ids.is_empty() {
            return None;
        }
        let selected = ids
            .iter()
            .filter(|&&id| self.selection.contains(id))
            .count();
        Some(match selected {
            0 => CheckState::Unchecked,
            n if n == ids.len() => CheckState::Checked,
            _ => CheckState::Mixed,
        })
    }

    pub(super) fn render_row(
        &mut self,
        index: usize,
        _: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        self.drawn = if self.drawn.is_empty() {
            index..index + 1
        } else {
            self.drawn.start.min(index)..self.drawn.end.max(index + 1)
        };
        let (Some(row), Some(frame)) = (self.rows.get(index).copied(), self.frame.as_ref()) else {
            return div().into_any_element();
        };
        let element = match row {
            Row::Notice(notice) => self.notice_row(notice, cx).into_any_element(),
            Row::Hunk(hunk) => self.hunk_header(hunk, frame, cx),
            Row::Line(id) => self.unified_line(index, id, frame, cx),
            Row::Pair { hunk, old, new } => self.split_line(index, hunk, old, new, frame, cx),
            Row::Context { gap, index: line } => self.context_line(index, gap, line, frame, cx),
            Row::TrailingExpand => self.trailing_expand(frame, cx),
            Row::Raw(line) => self.raw_line(line, frame),
            Row::Block(id) => annotations::block_row(self, id, cx),
        };
        if self.cursor == Some(index) && row.is_line() {
            div()
                .relative()
                .child(element)
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left_0()
                        .w(metrics::DIFF_CURSOR_BAR)
                        .bg(frame.colors.accent_solid),
                )
                .into_any_element()
        } else {
            element
        }
    }

    /// The decorations of hunk line `id`.
    fn ranges(&self, id: LineId) -> (&[Span], &[std::ops::Range<usize>]) {
        self.decorations
            .get(id.hunk)
            .and_then(|lines| lines.get(id.line))
            .map_or((&[], &[]), |decoration| {
                (decoration.syntax.as_slice(), decoration.words.as_slice())
            })
    }

    fn select_cell(
        index: usize,
        state: Option<CheckState>,
        frame: &Frame,
        cx: &mut Context<'_, Self>,
    ) -> gpui::Div {
        div()
            .flex_none()
            .w(metrics::DIFF_SELECT_GUTTER)
            .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                if event.pressed_button == Some(MouseButton::Left) && this.drag.is_some() {
                    this.gutter_drag(index, cx);
                }
            }))
            .when_some(state, |cell, state| {
                // Centred on the first line, beside the line number, when the row wraps.
                cell.cursor_pointer()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .h(frame.style.line_height)
                            .child(checkbox_box(state, false, &frame.colors)),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            this.gutter_down(index, event.modifiers.shift, window, cx);
                        }),
                    )
            })
    }

    /// A line row: a press moves the line cursor there and starts a text selection, and a
    /// drag over it moves the selection's head.
    ///
    /// With range selection on, a press on a line number starts a line range instead, and a
    /// drag then extends the range.
    fn line_row(index: usize, frame: &Frame, cx: &mut Context<'_, Self>) -> gpui::Div {
        frame
            .row()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    if let Some(side) = this.number_side_at(index, event.position.x) {
                        this.range_down(index, side, event.modifiers.shift, window, cx);
                        return;
                    }
                    this.line_down(index, window, cx);
                    this.text_down(index, event, cx);
                }),
            )
            .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                if event.pressed_button == Some(MouseButton::Left) && !this.range_drag(index, cx) {
                    this.text_drag(index, event.position, cx);
                }
            }))
    }

    /// The number slots of row `index` for the line numbers `[old, new]` it shows.
    fn number_slots(
        &self,
        index: usize,
        numbers: [Option<u32>; 2],
        frame: &Frame,
    ) -> [NumberSlot; 2] {
        let [old_marker, new_marker] = self.markers_at(index, &frame.colors);
        let selected = self.in_line_range(index);
        // Revealed context is not part of the diff: GitHub takes no comment there.
        let commentable = frame.range_selectable && self.is_range_line(index);
        [
            NumberSlot {
                number: numbers[0],
                marker: old_marker,
                selected: selected && numbers[0].is_some(),
                commentable,
            },
            NumberSlot {
                number: numbers[1],
                marker: new_marker,
                selected: selected && numbers[1].is_some(),
                commentable,
            },
        ]
    }

    fn unified_line(
        &self,
        index: usize,
        id: LineId,
        frame: &Frame,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let Some(line) = self
            .file
            .as_ref()
            .and_then(|file| file.hunks().get(id.hunk))
            .and_then(|hunk| hunk.lines.get(id.line))
        else {
            return div().into_any_element();
        };
        let (syntax, words) = self.ranges(id);
        let finds = line_finds(self, id);
        let ranges = LineRanges {
            syntax,
            words,
            finds: &finds,
            selection: self.selection_in(index, TextSide::Unified, &line.text),
        };
        let (background, _, _) = frame.line_colors(line.kind);
        let state = self.check_state(index);
        let slots = self.number_slots(index, [line.old_line, line.new_line], frame);
        Self::line_row(index, frame, cx)
            .when_some(background, gpui::Styled::bg)
            .when(frame.selectable, |row| {
                row.child(Self::select_cell(index, state, frame, cx))
            })
            .children(frame.line_cells(
                line.kind,
                &slots,
                &line.text,
                ranges,
                line.no_newline_at_eof,
            ))
            .into_any_element()
    }

    /// One half of a split row: the line `line` of hunk `hunk`, or a filler.
    fn split_side(
        &self,
        index: usize,
        hunk: usize,
        line: Option<usize>,
        old_side: bool,
        frame: &Frame,
    ) -> gpui::Div {
        let side = div().flex().flex_1().min_w_0();
        let Some(id) = line.map(|line| LineId { hunk, line }) else {
            return side.bg(frame.colors.diff_empty);
        };
        let Some(line) = self
            .file
            .as_ref()
            .and_then(|file| file.hunks().get(hunk))
            .and_then(|hunk| hunk.lines.get(id.line))
        else {
            return side;
        };
        let (syntax, words) = self.ranges(id);
        let finds = line_finds(self, id);
        let text_side = if old_side {
            TextSide::Old
        } else {
            TextSide::New
        };
        let ranges = LineRanges {
            syntax,
            words,
            finds: &finds,
            selection: self.selection_in(index, text_side, &line.text),
        };
        let (background, _, _) = frame.line_colors(line.kind);
        let [old_slot, new_slot] = self.number_slots(index, [line.old_line, line.new_line], frame);
        let slot = if old_side { old_slot } else { new_slot };
        side.when_some(background, gpui::Styled::bg)
            .children(frame.line_cells(
                line.kind,
                &[slot],
                &line.text,
                ranges,
                line.no_newline_at_eof,
            ))
    }

    fn split_line(
        &self,
        index: usize,
        hunk: usize,
        old: Option<usize>,
        new: Option<usize>,
        frame: &Frame,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let state = self.check_state(index);
        let right = self.split_side(index, hunk, new, false, frame);
        Self::line_row(index, frame, cx)
            .child(self.split_side(index, hunk, old, true, frame))
            .child(
                div()
                    .flex_none()
                    .w(metrics::HAIRLINE)
                    .bg(frame.colors.border_subtle),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .when(frame.selectable, |side| {
                        // The gutter takes the new side's colour: its line's tint, the
                        // filler's when that side is empty, none for context.
                        let kind = new.and_then(|line| {
                            self.file
                                .as_ref()?
                                .hunks()
                                .get(hunk)?
                                .lines
                                .get(line)
                                .map(|line| line.kind)
                        });
                        let background = match kind {
                            Some(kind) => frame.line_colors(kind).0,
                            None => Some(frame.colors.diff_empty),
                        };
                        side.child(
                            Self::select_cell(index, state, frame, cx)
                                .when_some(background, gpui::Styled::bg),
                        )
                    })
                    .child(right),
            )
            .into_any_element()
    }

    fn context_line(
        &self,
        index: usize,
        gap: usize,
        line: usize,
        frame: &Frame,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let Some(gap_data) = self.gaps.get(gap) else {
            return div().into_any_element();
        };
        let Some(text) = gap_data.lines.get(line) else {
            return div().into_any_element();
        };
        let syntax = self
            .gap_spans
            .get(gap)
            .and_then(|lines| lines.get(line))
            .map_or(&[][..], Vec::as_slice);
        let ranges = |side| LineRanges {
            syntax,
            words: &[],
            finds: &[],
            selection: self.selection_in(index, side, text.as_bytes()),
        };
        let [old, new] = self.number_slots(
            index,
            [Some(gap_data.old_line(line)), Some(gap_data.new_line(line))],
            frame,
        );
        let row = Self::line_row(index, frame, cx);
        match frame.layout {
            DiffLayout::Unified => row
                .when(frame.selectable, |row| {
                    row.child(Self::select_cell(index, None, frame, cx))
                })
                .children(frame.line_cells(
                    LineKind::Context,
                    &[old, new],
                    text.as_bytes(),
                    ranges(TextSide::Unified),
                    false,
                ))
                .into_any_element(),
            DiffLayout::Split => row
                .child(div().flex().flex_1().min_w_0().children(frame.line_cells(
                    LineKind::Context,
                    &[old],
                    text.as_bytes(),
                    ranges(TextSide::Old),
                    false,
                )))
                .child(
                    div()
                        .flex_none()
                        .w(metrics::HAIRLINE)
                        .bg(frame.colors.border_subtle),
                )
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .min_w_0()
                        .when(frame.selectable, |side| {
                            side.child(Self::select_cell(index, None, frame, cx))
                        })
                        .children(frame.line_cells(
                            LineKind::Context,
                            &[new],
                            text.as_bytes(),
                            ranges(TextSide::New),
                            false,
                        )),
                )
                .into_any_element(),
        }
    }

    fn raw_line(&self, line: usize, frame: &Frame) -> AnyElement {
        let Some(text) = self.raw.get(line) else {
            return div().into_any_element();
        };
        frame
            .row()
            .pl(frame.hunk_inset())
            .child(frame.code_cell(text.as_bytes(), LineRanges::default(), None, false))
            .into_any_element()
    }

    /// The expand-context button for gap `gap`, placed at the left of a header row.
    fn expand_button(
        &self,
        gap: usize,
        icon: IconName,
        frame: &Frame,
        cx: &mut Context<'_, Self>,
    ) -> Option<AnyElement> {
        if !frame.expandable {
            return None;
        }
        let data = self.gaps.get(gap)?;
        if !data.can_expand() {
            return None;
        }
        let tooltip = match data.hidden {
            Some(hidden) if hidden <= super::CONTEXT_STEP => match hidden {
                1 => "Show 1 hidden line".to_owned(),
                _ => format!("Show {hidden} hidden lines"),
            },
            _ => format!("Show {} more lines", super::CONTEXT_STEP),
        };
        Some(
            div()
                .absolute()
                .left(frame.expand_left())
                .top((metrics::DIFF_HUNK_HEIGHT - metrics::CONTROL_HEIGHT_SM) / 2.)
                .child(
                    IconButton::new(("diff-expand", gap), icon)
                        .size(IconButtonSize::Sm)
                        .tooltip(tooltip, None)
                        .on_click(
                            cx.listener(move |this, _: &ClickEvent, _, cx| this.expand(gap, cx)),
                        ),
                )
                .into_any_element(),
        )
    }

    fn hunk_header(
        &self,
        hunk_index: usize,
        frame: &Frame,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let Some(hunk) = self
            .file
            .as_ref()
            .and_then(|file| file.hunks().get(hunk_index))
        else {
            return div().into_any_element();
        };
        let colors = &frame.colors;
        let typography = &frame.typography;
        let group = SharedString::from(format!("diff-hunk-{hunk_index}"));
        let section = String::from_utf8_lossy(&hunk.section).trim().to_owned();
        let right = self.mode.as_ref().and_then(|mode| {
            let total = self.changed.get(hunk_index).copied().unwrap_or(0);
            if total == 0 {
                return None;
            }
            let selected = self.selected_in_hunk(hunk_index);
            let button = Button::new(("diff-hunk-action", hunk_index), mode.hunk_action.clone())
                .size(ButtonSize::Sm)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.hunk_action(hunk_index, cx);
                }));
            let right = div()
                .flex()
                .flex_none()
                .items_center()
                .gap_2()
                .font_family(typography.ui_family.clone());
            Some(if selected > 0 {
                let lines = if total == 1 { "line" } else { "lines" };
                right
                    .child(
                        div()
                            .type_style(typography.sm())
                            .text_color(colors.text_tertiary)
                            .child(format!(
                                "{selected} of {total} {lines} {}",
                                mode.selected_word
                            )),
                    )
                    .child(button)
            } else {
                let shown = self.cursor_hunk() == Some(hunk_index);
                right.child(
                    div()
                        .when(!shown, |slot| {
                            slot.invisible()
                                .group_hover(group.clone(), gpui::Styled::visible)
                        })
                        .child(button.ghost()),
                )
            })
        });
        div()
            .id(("diff-hunk", hunk_index))
            .group(group)
            .relative()
            .flex()
            .items_center()
            .gap_2()
            .w_full()
            .h(metrics::DIFF_HUNK_HEIGHT)
            .pl(frame.hunk_inset())
            .pr_3()
            .bg(colors.diff_hunk_bg)
            .font_family(typography.code_family.clone())
            .type_style(typography.code_sm())
            .text_color(colors.diff_hunk_text)
            .children(self.expand_button(hunk_index, IconName::ChevronsUpDown, frame, cx))
            .child(
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .child(hunk_label(hunk)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_color(colors.text_tertiary)
                    .child(section),
            )
            .children(right)
            .into_any_element()
    }

    fn trailing_expand(&self, frame: &Frame, cx: &mut Context<'_, Self>) -> AnyElement {
        let gap = self.gaps.len().saturating_sub(1);
        div()
            .relative()
            .w_full()
            .h(metrics::DIFF_HUNK_HEIGHT)
            .bg(frame.colors.diff_hunk_bg)
            .children(self.expand_button(gap, IconName::ChevronDown, frame, cx))
            .into_any_element()
    }

    pub(super) fn notice_row(&self, index: usize, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let text = self.notices.get(index).cloned().unwrap_or_default();
        div()
            .flex()
            .items_center()
            .gap_2()
            .w_full()
            .h(cx.theme().list_row_height())
            .px(metrics::DIFF_HUNK_INSET)
            .border_b(metrics::HAIRLINE)
            .border_color(colors.border_subtle)
            .font_family(theme.typography.ui_family.clone())
            .type_style(theme.typography.sm())
            .text_color(colors.text_secondary)
            .child(
                Icon::new(IconName::Info)
                    .size(metrics::ICON_SM)
                    .color(colors.text_tertiary),
            )
            .child(text)
            .into_any_element()
    }

    pub(super) fn placeholder_panel(
        text: PlaceholderText,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        div()
            .flex()
            .flex_col()
            .items_start()
            .gap_1()
            .p(metrics::DIFF_HUNK_INSET)
            .font_family(typography.ui_family.clone())
            .child(
                div()
                    .type_style(typography.md_medium())
                    .text_color(colors.text_primary)
                    .child(text.title),
            )
            .children(text.detail.map(|detail| {
                div()
                    .max_w(metrics::HELP_TEXT_WIDTH)
                    .type_style(typography.md())
                    .text_color(colors.text_secondary)
                    .child(detail)
            }))
            .children(text.action.map(|action| {
                div().pt_2().child(
                    Button::new("diff-load", action)
                        .size(ButtonSize::Sm)
                        .on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| this.load_collapsed(cx)),
                        ),
                )
            }))
            .into_any_element()
    }
}
