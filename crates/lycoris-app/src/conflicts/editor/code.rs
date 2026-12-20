//! Drawing the conflict editor's code rows: one line of a [`Pane`] in the code font, with its
//! line number, the fill of its [`LineKind`] and its syntax colours.
//!
//! Lines are drawn as they are read: invalid UTF-8 shows replacement characters and tabs
//! expand to the diff tab width. Syntax spans are byte ranges of the stored line, so they are
//! mapped through the same conversion ([`display_line`]). Marker and hand-written lines take
//! no colours.

use std::ops::Range;

use bstr::ByteSlice as _;
use gpui::{
    AnyElement, HighlightStyle, Hsla, IntoElement, ParentElement as _, Pixels, SharedString,
    Styled as _, StyledText, div, prelude::FluentBuilder as _,
};
use lycoris_syntax::Span;
use lycoris_theme::{Colors, Typography, metrics};
use lycoris_ui::{StyledExt as _, syntax_color, syntax_weight};

use super::document::{LineKind, Pane};

/// `bytes` as drawn text: invalid sequences as U+FFFD and tabs expanded to the next multiple
/// of `tab_width` columns, with `spans` moved onto the drawn text.
pub(super) fn display_line(
    bytes: &[u8],
    spans: &[Span],
    tab_width: usize,
    colors: &Colors,
) -> (SharedString, Vec<(Range<usize>, HighlightStyle)>) {
    let tab_width = tab_width.max(1);
    let mut text = String::with_capacity(bytes.len());
    // `offsets[i]` is where source byte `i` starts in `text`.
    let mut offsets = vec![0; bytes.len() + 1];
    let mut column = 0;
    for (start, end, character) in bytes.char_indices() {
        for offset in offsets.get_mut(start..end).unwrap_or_default() {
            *offset = text.len();
        }
        if character == '\t' {
            let spaces = tab_width - column % tab_width;
            text.extend(std::iter::repeat_n(' ', spaces));
            column += spaces;
        } else {
            text.push(character);
            column += 1;
        }
    }
    if let Some(last) = offsets.last_mut() {
        *last = text.len();
    }
    let highlights = spans
        .iter()
        .filter_map(|span| {
            let start = *offsets.get(span.range.start)?;
            let end = *offsets.get(span.range.end)?;
            (start < end).then(|| {
                let style = HighlightStyle {
                    color: Some(syntax_color(span.class, colors)),
                    font_weight: Some(syntax_weight(span.class)),
                    ..HighlightStyle::default()
                };
                (start..end, style)
            })
        })
        .collect();
    (text.into(), highlights)
}

/// The fill behind a line of `kind`.
pub(super) fn line_fill(kind: LineKind, colors: &Colors) -> Option<Hsla> {
    match kind {
        LineKind::Plain => None,
        LineKind::Ours => Some(colors.conflict_ours_bg),
        LineKind::Theirs => Some(colors.conflict_theirs_bg),
        LineKind::Base | LineKind::Custom => Some(colors.conflict_base_bg),
        LineKind::Marker => Some(colors.bg_inset),
    }
}

/// What a row needs besides its line.
pub(super) struct RowStyle<'a> {
    pub(super) typography: &'a Typography,
    pub(super) colors: &'a Colors,
    pub(super) number_width: Pixels,
    pub(super) tab_width: usize,
}

/// Row `index` of `pane`: its number, then its text over its fill. `spans` colour it (empty
/// for a line without an origin); `current` draws the accent bar of the current block.
pub(super) fn row(
    pane: &Pane,
    index: usize,
    spans: &[Span],
    current: bool,
    style: &RowStyle<'_>,
) -> AnyElement {
    let colors = style.colors;
    let kind = pane
        .lines
        .get(index)
        .map_or(LineKind::Plain, |line| line.kind);
    let (text, highlights) = display_line(pane.line_text(index), spans, style.tab_width, colors);
    let text_color = if kind == LineKind::Marker {
        colors.text_tertiary
    } else {
        colors.syn_text
    };
    div()
        .relative()
        .flex()
        .flex_none()
        .w_full()
        .h(style.typography.code_md().line_height)
        .when_some(line_fill(kind, colors), gpui::Styled::bg)
        .child(
            div()
                .flex_none()
                .w(style.number_width)
                .pr(metrics::DIFF_LINE_NUMBER_PADDING)
                .flex()
                .justify_end()
                .font_family(style.typography.code_family.clone())
                .type_style(style.typography.code_line_number())
                .text_color(colors.text_tertiary)
                .child(SharedString::from((index + 1).to_string())),
        )
        .child(
            div()
                .flex_none()
                .pl(metrics::DIFF_LINE_NUMBER_PADDING)
                .pr(metrics::DIFF_CODE_PADDING)
                .whitespace_nowrap()
                .font_family(style.typography.code_family.clone())
                .type_style(style.typography.code_md())
                .text_color(text_color)
                .child(StyledText::new(text).with_highlights(highlights)),
        )
        .when(current, |row| {
            row.child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left_0()
                    .w(metrics::DIFF_CURSOR_BAR)
                    .bg(colors.accent_solid),
            )
        })
        .into_any_element()
}

/// The index of the line drawn widest in `pane` (by columns, tabs expanded), which sizes the
/// pane's horizontal scrolling.
pub(super) fn widest_line(pane: &Pane, tab_width: usize) -> usize {
    (0..pane.lines.len())
        .max_by_key(|&index| {
            let bytes = pane.line_text(index);
            let tabs = bytes.find_iter(b"\t").count();
            bytes.chars().count() + tabs * tab_width.saturating_sub(1)
        })
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use lycoris_syntax::Highlight;
    use lycoris_theme::{Appearance, Theme};

    use super::*;

    #[test]
    fn tabs_and_invalid_bytes_keep_spans_on_their_characters() {
        let colors = Theme::new(Appearance::Dark).colors;
        let spans = [Span {
            range: 1..4,
            class: Highlight::Keyword,
        }];
        let (text, highlights) = display_line(b"\tfn\xff x", &spans, 4, &colors);
        assert_eq!(text.as_ref(), "    fn\u{fffd} x");
        assert_eq!(highlights.len(), 1);
        assert_eq!(&text[highlights[0].0.clone()], "fn\u{fffd}");
    }
}
