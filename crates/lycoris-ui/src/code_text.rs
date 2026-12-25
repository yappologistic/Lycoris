//! Drawing one line of code: tabs expanded, syntax colours, word highlights and find matches,
//! shared by the diff view and the code view.
//!
//! Byte ranges (syntax spans, intraline ranges, find matches) refer to the line as stored.
//! Drawing expands tabs and cuts very long lines, so every range is mapped into the drawn
//! text first. A final carriage return is not drawn. Lines that are not valid UTF-8 are
//! drawn lossily and without any ranges, because their byte offsets no longer line up.
//!
//! Word highlights sit at monospace cell positions: a character the code font lacks, drawn
//! wider by a fallback font (CJK, emoji), shifts the highlights after it on that line.

use std::ops::Range;

use bstr::ByteSlice as _;
use gpui::{
    AnyElement, Font, FontWeight, Hsla, IntoElement, ParentElement as _, Pixels, SharedString,
    Styled as _, StyledText, TextRun, Window, div, font, prelude::FluentBuilder as _,
};
use lycoris_syntax::{Highlight, Span};
use lycoris_theme::{Colors, Typography, metrics};

use crate::syntax_color::{syntax_color, syntax_weight};

/// Lines longer than this many characters are drawn up to here, followed by an ellipsis.
/// Shaping a line costs time in its length, and a minified line can be megabytes.
pub(crate) const MAX_DRAWN_CHARS: usize = 2_000;

/// Everything about the code font and colours that is the same for every line of a view.
#[derive(Clone, Debug)]
pub(crate) struct CodeStyle {
    /// The code font with contextual alternates (ligatures) on or off.
    pub(crate) font: Font,
    /// Line height of one code line.
    pub(crate) line_height: Pixels,
    /// Width of one character cell; the code font is monospaced.
    pub(crate) advance: Pixels,
    /// Columns per tab stop.
    pub(crate) tab_width: usize,
    /// Wrap long lines instead of cutting them at the view's edge.
    pub(crate) wrap: bool,
    /// The theme's colours.
    pub(crate) colors: Colors,
}

impl CodeStyle {
    /// The style for `typography`'s code font. `advance` is the measured width of one
    /// character cell at the code size.
    pub(crate) fn new(
        typography: &Typography,
        colors: &Colors,
        advance: Pixels,
        tab_width: usize,
        ligatures: bool,
        wrap: bool,
    ) -> Self {
        let mut font = font(typography.code_family.clone());
        font.features = Typography::code_features(ligatures);
        let code = typography.code_md();
        Self {
            font,
            line_height: code.line_height,
            advance,
            tab_width: tab_width.max(1),
            wrap,
            colors: *colors,
        }
    }
}

/// The ranges that decorate one line, all in bytes of the stored line.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct LineRanges<'a> {
    /// Syntax spans, sorted and non-overlapping.
    pub(crate) syntax: &'a [Span],
    /// Changed words (intraline), sorted and non-overlapping.
    pub(crate) words: &'a [Range<usize>],
    /// Find matches, sorted and non-overlapping; `true` marks the current match.
    pub(crate) finds: &'a [(Range<usize>, bool)],
    /// The selected part of the line, if any.
    pub(crate) selection: Option<Selected>,
}

/// The selected bytes of one line, and whether the selection runs on past its end (so its
/// newline is selected too).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Selected {
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) newline: bool,
}

impl Selected {
    pub(crate) fn new((range, newline): (Range<usize>, bool)) -> Self {
        Self {
            start: range.start,
            end: range.end,
            newline,
        }
    }

    fn range(self) -> Range<usize> {
        self.start..self.end
    }
}

/// One line as it is drawn: tabs expanded, cut at [`MAX_DRAWN_CHARS`], with a map from
/// stored byte offsets to drawn byte offsets.
struct DrawnLine {
    text: String,
    /// `(stored, drawn)` byte offsets at every point where the two stop advancing together
    /// (after each tab), sorted. Empty when they never diverge.
    shifts: Vec<(usize, usize)>,
    /// Stored bytes past this offset were cut off.
    stored_len: usize,
    /// Whether the ranges may be used (the line was valid UTF-8).
    exact: bool,
    truncated: bool,
}

impl DrawnLine {
    fn new(stored: &[u8], tab_width: usize) -> Self {
        // A CRLF line's carriage return is not drawn; the diff view states line-ending
        // changes in a notice instead.
        let stored = stored.strip_suffix(b"\r").unwrap_or(stored);
        let Ok(text) = stored.to_str() else {
            let lossy = stored.to_str_lossy();
            let (text, truncated) = cut(&lossy);
            return Self {
                text: text.replace('\t', &" ".repeat(tab_width)),
                shifts: Vec::new(),
                stored_len: stored.len(),
                exact: false,
                truncated,
            };
        };
        let (kept, truncated) = cut(text);
        if !kept.as_bytes().contains(&b'\t') {
            return Self {
                text: kept.to_owned(),
                shifts: Vec::new(),
                stored_len: kept.len(),
                exact: true,
                truncated,
            };
        }
        let mut drawn = String::with_capacity(kept.len());
        let mut shifts = Vec::new();
        let mut column = 0;
        for (offset, ch) in kept.char_indices() {
            if ch == '\t' {
                let spaces = tab_width - column % tab_width;
                drawn.extend(std::iter::repeat_n(' ', spaces));
                column += spaces;
                shifts.push((offset + 1, drawn.len()));
            } else {
                drawn.push(ch);
                column += 1;
            }
        }
        Self {
            text: drawn,
            shifts,
            stored_len: kept.len(),
            exact: true,
            truncated,
        }
    }

    /// The drawn offset of stored byte offset `offset`, clamped to the drawn text.
    fn map(&self, offset: usize) -> usize {
        let offset = offset.min(self.stored_len);
        if self.shifts.is_empty() {
            return offset;
        }
        let index = self.shifts.partition_point(|&(stored, _)| stored <= offset);
        match index.checked_sub(1).and_then(|i| self.shifts.get(i)) {
            Some(&(stored, drawn)) => drawn + (offset - stored),
            None => offset,
        }
    }

    fn map_range(&self, range: &Range<usize>) -> Range<usize> {
        self.map(range.start)..self.map(range.end)
    }

    /// The character column of drawn byte offset `offset`.
    fn column(&self, offset: usize) -> usize {
        if self.text.is_ascii() {
            return offset.min(self.text.len());
        }
        self.text
            .get(..offset)
            .map_or(0, |prefix| prefix.chars().count())
    }
}

/// `text` cut to at most [`MAX_DRAWN_CHARS`] characters, and whether it was cut.
fn cut(text: &str) -> (&str, bool) {
    match text.char_indices().nth(MAX_DRAWN_CHARS) {
        Some((end, _)) => (text.get(..end).unwrap_or(text), true),
        None => (text, false),
    }
}

/// The non-overlapping matches of `needle` in `haystack`, ignoring ASCII case, left to
/// right. An empty needle matches nothing.
pub(crate) fn line_matches(haystack: &[u8], needle: &[u8]) -> Vec<Range<usize>> {
    let mut matches = Vec::new();
    if needle.is_empty() || needle.len() > haystack.len() {
        return matches;
    }
    let mut start = 0;
    while let Some(offset) = haystack.get(start..).and_then(|rest| {
        rest.windows(needle.len())
            .position(|window| window.eq_ignore_ascii_case(needle))
    }) {
        let begin = start + offset;
        matches.push(begin..begin + needle.len());
        start = begin + needle.len();
    }
    matches
}

/// The measured width of one code character cell at the code size and of one digit at the
/// line-number size.
pub(crate) fn code_advances(
    window: &Window,
    typography: &Typography,
    ligatures: bool,
) -> (Pixels, Pixels) {
    let code = typography.code_md();
    let numbers = typography.code_line_number();
    let mut code_font = font(typography.code_family.clone());
    code_font.features = Typography::code_features(ligatures);
    let text_system = window.text_system();
    let font_id = text_system.resolve_font(&code_font);
    let advance = text_system
        .advance(font_id, code.size, 'm')
        .map_or(code.size * 0.6, |size| size.width);
    let digit = text_system
        .advance(font_id, numbers.size, '0')
        .map_or(numbers.size * 0.6, |size| size.width);
    (advance, digit)
}

/// The width of a line-number column for numbers up to `max`, at least
/// [`metrics::DIFF_LINE_NUMBER_MIN_WIDTH`].
pub(crate) fn number_column_width(digit: Pixels, max: u32) -> Pixels {
    let digits = max.max(1).ilog10() + 1;
    (columns_width(digit, digits as usize) + metrics::DIFF_LINE_NUMBER_PADDING * 2.)
        .max(metrics::DIFF_LINE_NUMBER_MIN_WIDTH)
}

/// The width of `columns` character cells of `advance` each.
pub(crate) fn columns_width(advance: Pixels, columns: usize) -> Pixels {
    #[expect(
        clippy::cast_precision_loss,
        reason = "columns are counted in drawn characters, far below f32's exact range"
    )]
    let columns = columns as f32;
    advance * columns
}

/// The number of character cells `text` takes once tabs are expanded, capped like drawing.
pub(crate) fn drawn_width(text: &[u8], tab_width: usize) -> usize {
    // Most lines: one cell a byte. A view measures every line of a file it is given.
    if text.is_ascii() && !text.contains(&b'\t') {
        return text.len().min(MAX_DRAWN_CHARS);
    }
    let tab_width = tab_width.max(1);
    let mut column = 0;
    for (index, ch) in text.chars().enumerate() {
        if index >= MAX_DRAWN_CHARS {
            break;
        }
        if ch == '\t' {
            column += tab_width - column % tab_width;
        } else {
            column += 1;
        }
    }
    column
}

/// The stored byte offset nearest to `cells` character cells from the start of `stored` as
/// drawn (tabs expanded): the boundary before a character when `cells` falls in its first
/// half, after it otherwise. Negative cells give 0; cells past the end give the line's length
/// (without a final carriage return). The inverse of drawing for pointer positions, on the
/// same monospace grid as the word highlights.
pub(crate) fn offset_at_cells(stored: &[u8], tab_width: usize, cells: f32) -> usize {
    let stored = stored.strip_suffix(b"\r").unwrap_or(stored);
    let tab_width = tab_width.max(1);
    let mut column = 0_usize;
    for (index, (start, _, ch)) in stored.char_indices().enumerate() {
        if index >= MAX_DRAWN_CHARS {
            return start;
        }
        let width = if ch == '\t' {
            tab_width - column % tab_width
        } else {
            1
        };
        #[expect(
            clippy::cast_precision_loss,
            reason = "columns are counted in drawn characters, far below f32's exact range"
        )]
        let middle = column as f32 + width as f32 / 2.;
        if cells < middle {
            return start;
        }
        column += width;
    }
    stored.len()
}

/// The drawn column (character cell) where stored byte offset `offset` of `stored` starts,
/// tabs expanded: the inverse of [`offset_at_cells`].
pub(crate) fn column_at_offset(stored: &[u8], tab_width: usize, offset: usize) -> usize {
    let line = DrawnLine::new(stored, tab_width.max(1));
    line.column(line.map(offset))
}

/// Draws one line of code. `word_color` fills changed words (the line kind's word tint).
/// The element is as tall as one code line, or taller when wrapping.
pub(crate) fn code_line(
    stored: &[u8],
    ranges: LineRanges<'_>,
    word_color: Option<Hsla>,
    style: &CodeStyle,
) -> AnyElement {
    let line = DrawnLine::new(stored, style.tab_width);
    let ranges = if line.exact {
        ranges
    } else {
        LineRanges::default()
    };
    let colors = &style.colors;

    // Word highlights: rounded quads behind the text at monospace cell positions. In
    // wrap mode cells no longer map to positions, so they become text backgrounds instead.
    let quads: Vec<AnyElement> = match word_color {
        Some(color) if !style.wrap && !ranges.words.is_empty() => {
            let ascii = line.text.is_ascii();
            let mut cursor_byte = 0usize;
            let mut cursor_col = 0usize;
            let mut col_at = |offset: usize| -> usize {
                if ascii {
                    return offset.min(line.text.len());
                }
                if offset >= cursor_byte
                    && let Some(slice) = line.text.get(cursor_byte..offset)
                {
                    cursor_col += slice.chars().count();
                    cursor_byte = offset;
                    return cursor_col;
                }
                line.column(offset)
            };
            let mut out = Vec::with_capacity(ranges.words.len());
            for range in ranges.words {
                let mapped = line.map_range(range);
                if mapped.is_empty() {
                    continue;
                }
                let start = col_at(mapped.start);
                let end = col_at(mapped.end);
                if end > start {
                    out.push(
                        div()
                            .absolute()
                            .top(metrics::DIFF_WORD_INSET)
                            .bottom(metrics::DIFF_WORD_INSET)
                            .left(columns_width(style.advance, start))
                            .w(columns_width(style.advance, end - start))
                            .rounded(metrics::RADIUS_XS)
                            .bg(color)
                            .into_any_element(),
                    );
                }
            }
            out
        }
        _ => Vec::new(),
    };
    // The selection: one quad over its cells, one cell longer when it runs on past the
    // line's end, so a selected empty line shows too. In wrap mode it is a text background.
    let selection_quad = ranges
        .selection
        .filter(|_| !style.wrap)
        .and_then(|selected| {
            let range = line.map_range(&selected.range());
            let start = line.column(range.start);
            let end = line.column(range.end) + usize::from(selected.newline);
            (end > start).then(|| {
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(columns_width(style.advance, start))
                    .w(columns_width(style.advance, end - start))
                    .bg(colors.text_selection)
                    .into_any_element()
            })
        });
    let word_backgrounds = if style.wrap { word_color } else { None };

    let mut runs = runs(&line, ranges, word_backgrounds, style);
    let truncated = line.truncated;
    let mut text = line.text;
    if truncated {
        text.push('…');
        runs.push(TextRun {
            len: '…'.len_utf8(),
            font: style.font.clone(),
            color: colors.text_tertiary,
            background_color: None,
            underline: None,
            strikethrough: None,
        });
    }

    div()
        .relative()
        .min_h(style.line_height)
        .children(quads)
        .children(selection_quad)
        .child(
            div()
                .relative()
                .when(!style.wrap, gpui::Styled::whitespace_nowrap)
                .child(StyledText::new(SharedString::from(text)).with_runs(runs)),
        )
        .into_any_element()
}

/// The text runs of a drawn line: syntax colours, plus find-match backgrounds (and word
/// backgrounds in wrap mode), split at every boundary of any of them.
fn runs(
    line: &DrawnLine,
    ranges: LineRanges<'_>,
    word_background: Option<Hsla>,
    style: &CodeStyle,
) -> Vec<TextRun> {
    let colors = &style.colors;
    let len = line.text.len();
    let has_words = word_background.is_some() && !ranges.words.is_empty();
    let has_selection = style.wrap && ranges.selection.is_some();
    if ranges.syntax.is_empty() && ranges.finds.is_empty() && !has_words && !has_selection {
        return vec![TextRun {
            len,
            font: style.font.clone(),
            color: colors.syn_text,
            background_color: None,
            underline: None,
            strikethrough: None,
        }];
    }
    let syntax: Vec<(Range<usize>, Highlight)> = ranges
        .syntax
        .iter()
        .map(|span| (line.map_range(&span.range), span.class))
        .collect();
    let finds: Vec<(Range<usize>, bool)> = ranges
        .finds
        .iter()
        .map(|(range, current)| (line.map_range(range), *current))
        .collect();
    let selection: Vec<(Range<usize>, ())> = ranges
        .selection
        .iter()
        .filter(|_| style.wrap)
        .map(|selected| (line.map_range(&selected.range()), ()))
        .collect();
    let words: Vec<(Range<usize>, ())> = if word_background.is_some() {
        ranges
            .words
            .iter()
            .map(|range| (line.map_range(range), ()))
            .collect()
    } else {
        Vec::new()
    };

    let mut points: Vec<usize> = vec![0, len];
    for range in syntax
        .iter()
        .map(|(range, _)| range)
        .chain(finds.iter().map(|(range, _)| range))
        .chain(words.iter().map(|(range, ())| range))
        .chain(selection.iter().map(|(range, ())| range))
    {
        points.push(range.start.min(len));
        points.push(range.end.min(len));
    }
    points.sort_unstable();
    points.dedup();
    // Runs must cover the text exactly; a range edge inside a character moves to its start.
    points.retain(|&point| line.text.is_char_boundary(point));

    // Every list is sorted, so one forward cursor per list finds what covers each piece:
    // linear in the line's ranges, even for a minified line with thousands of spans.
    let mut cursors = [0; 4];
    let [syntax_at, finds_at, words_at, selection_at] = &mut cursors;
    let mut result = Vec::with_capacity(points.len());
    for window in points.windows(2) {
        let &[start, end] = window else { continue };
        if start >= end {
            continue;
        }
        let span = covering(&syntax, syntax_at, start..end).copied();
        let (color, weight) = span.map_or((colors.syn_text, FontWeight::NORMAL), |class| {
            (syntax_color(class, colors), syntax_weight(class))
        });
        let selected = covering(&selection, selection_at, start..end).is_some();
        let background = match covering(&finds, finds_at, start..end) {
            _ if selected => Some(colors.text_selection),
            Some(true) => Some(colors.find_match_current),
            Some(false) => Some(colors.find_match),
            None => word_background.filter(|_| covering(&words, words_at, start..end).is_some()),
        };
        let mut font = style.font.clone();
        font.weight = weight;
        result.push(TextRun {
            len: end - start,
            font,
            color,
            background_color: background,
            underline: None,
            strikethrough: None,
        });
    }
    if result.is_empty() {
        result.push(TextRun {
            len,
            font: style.font.clone(),
            color: colors.syn_text,
            background_color: None,
            underline: None,
            strikethrough: None,
        });
    }
    result
}

/// The value of the range in `items` (sorted, non-overlapping) that covers `piece`, moving
/// `cursor` past the ranges that end before it. Pieces must be asked for left to right.
fn covering<'a, T>(
    items: &'a [(Range<usize>, T)],
    cursor: &mut usize,
    piece: Range<usize>,
) -> Option<&'a T> {
    while items
        .get(*cursor)
        .is_some_and(|(range, _)| range.end <= piece.start)
    {
        *cursor += 1;
    }
    items
        .get(*cursor)
        .filter(|(range, _)| range.start <= piece.start && piece.end <= range.end)
        .map(|(_, value)| value)
}

#[cfg(test)]
mod tests {
    use gpui::px;

    use super::*;

    #[test]
    fn tabs_expand_to_the_next_stop_and_ranges_follow() {
        let line = DrawnLine::new(b"\tab\tc", 4);
        assert_eq!(line.text, "    ab  c");
        assert_eq!(line.map(0), 0);
        assert_eq!(line.map(1), 4, "after the first tab");
        assert_eq!(line.map(3), 6, "at the second tab");
        assert_eq!(line.map(4), 8, "after the second tab");
        assert_eq!(line.map(5), 9);
        assert_eq!(line.map(99), 9, "clamped to the end");
        assert_eq!(line.column(8), 8);
    }

    #[test]
    fn long_lines_are_cut_and_offsets_clamp() {
        let long = "x".repeat(MAX_DRAWN_CHARS + 50);
        let line = DrawnLine::new(long.as_bytes(), 4);
        assert!(line.truncated);
        assert_eq!(line.text.len(), MAX_DRAWN_CHARS);
        assert_eq!(line.map(MAX_DRAWN_CHARS + 10), MAX_DRAWN_CHARS);
        assert_eq!(drawn_width(long.as_bytes(), 4), MAX_DRAWN_CHARS);
    }

    #[test]
    fn invalid_utf8_is_drawn_without_ranges() {
        let line = DrawnLine::new(b"a\xffb", 4);
        assert!(!line.exact);
        assert_eq!(line.text, "a\u{fffd}b");
    }

    #[test]
    fn a_final_carriage_return_is_not_drawn() {
        let line = DrawnLine::new(b"ab\r", 4);
        assert_eq!(line.text, "ab");
        assert_eq!(line.map_range(&(1..3)), 1..2);
    }

    #[test]
    fn runs_split_at_every_range_and_take_each_ranges_style() {
        let colors = Colors::dark();
        let style = CodeStyle::new(&Typography::default(), &colors, px(7.5), 4, false, true);
        let line = DrawnLine::new(b"let x = 10;", 4);
        let syntax = [
            Span {
                range: 0..3,
                class: Highlight::Keyword,
            },
            Span {
                range: 8..10,
                class: Highlight::Number,
            },
        ];
        let words = [Range { start: 9, end: 10 }];
        let ranges = LineRanges {
            syntax: &syntax,
            words: &words,
            finds: &[(4..5, true), (8..9, false)],
            selection: None,
        };
        let runs = runs(&line, ranges, Some(colors.diff_add_word), &style);
        let summary: Vec<_> = runs
            .iter()
            .map(|run| (run.len, run.color, run.background_color))
            .collect();
        assert_eq!(
            summary,
            [
                (3, colors.syn_keyword, None),
                (1, colors.syn_text, None),
                (1, colors.syn_text, Some(colors.find_match_current)),
                (3, colors.syn_text, None),
                (1, colors.syn_number, Some(colors.find_match)),
                (1, colors.syn_number, Some(colors.diff_add_word)),
                (1, colors.syn_text, None),
            ]
        );
    }

    #[test]
    fn matches_ignore_ascii_case_and_do_not_overlap() {
        assert_eq!(line_matches(b"Fetch fetch", b"FETCH"), vec![0..5, 6..11]);
        assert_eq!(line_matches(b"aaaa", b"aa"), vec![0..2, 2..4]);
        assert_eq!(line_matches(b"abc", b""), Vec::<Range<usize>>::new());
    }

    #[test]
    fn pointer_cells_map_to_the_nearest_character_boundary() {
        // "\tab": the tab takes cells 0..4, `a` cell 4, `b` cell 5.
        let line = b"\tab\r";
        assert_eq!(offset_at_cells(line, 4, -3.), 0);
        assert_eq!(offset_at_cells(line, 4, 1.9), 0, "first half of the tab");
        assert_eq!(offset_at_cells(line, 4, 2.1), 1, "second half of the tab");
        assert_eq!(offset_at_cells(line, 4, 4.4), 1, "first half of `a`");
        assert_eq!(offset_at_cells(line, 4, 4.6), 2);
        assert_eq!(
            offset_at_cells(line, 4, 40.),
            3,
            "the end, before the carriage return"
        );
        assert_eq!(
            offset_at_cells("hé!".as_bytes(), 4, 1.6),
            3,
            "after the two-byte é"
        );
        assert_eq!(column_at_offset(line, 4, 1), 4);
        assert_eq!(column_at_offset(line, 4, 2), 5);
    }

    #[test]
    fn drawn_width_counts_characters_and_tab_stops() {
        assert_eq!(drawn_width("héllo".as_bytes(), 4), 5);
        assert_eq!(drawn_width(b"a\tb", 4), 5);
        assert_eq!(drawn_width(b"a\tb", 2), 3);
        assert_eq!(drawn_width(b"", 4), 0);
        assert_eq!(
            drawn_width(b"plain\r", 4),
            6,
            "a carriage return counts as before"
        );
        for text in ["fn main() {", "caf\u{e9}", "\u{7f}\u{1}", "x"] {
            assert_eq!(
                drawn_width(text.as_bytes(), 4),
                text.chars().count(),
                "{text:?}"
            );
        }
    }

    #[test]
    fn perf_code_line_plain_and_intraline_batch() {
        let colors = Colors::dark();
        let style = CodeStyle::new(&Typography::default(), &colors, px(7.5), 4, false, false);
        let plain =
            b"    let result = compute_value(alpha, beta, gamma, delta); // ordinary code line";
        let words: Vec<Range<usize>> = (0..20).map(|i| (i * 3)..(i * 3 + 2)).collect();
        let decorated = LineRanges {
            syntax: &[],
            words: &words,
            finds: &[],
            selection: None,
        };

        let t_plain = std::time::Instant::now();
        for _ in 0..5_000 {
            let _ = std::hint::black_box(code_line(plain, LineRanges::default(), None, &style));
        }
        let plain_ms = t_plain.elapsed().as_secs_f64() * 1000.0;

        let t_words = std::time::Instant::now();
        for _ in 0..5_000 {
            let _ = std::hint::black_box(code_line(
                plain,
                decorated,
                Some(colors.diff_add_word),
                &style,
            ));
        }
        let words_ms = t_words.elapsed().as_secs_f64() * 1000.0;

        eprintln!(
            "perf code_line (5,000 iters): plain={plain_ms:.2} ms, 20-word-ranges={words_ms:.2} ms"
        );
    }

    mod proptests {
        use proptest::prelude::*;

        use super::*;

        fn utf8_line() -> impl Strategy<Value = String> {
            const PIECES: &[&str] = &[
                "",
                "fn ",
                "let x = ",
                "\t",
                "  ",
                "alpha",
                "beta_1",
                "é",
                "e\u{301}",
                "日本語",
                "αβγ",
                "🚀",
                "🇯🇵",
                "()",
                ";",
            ];
            (
                prop::collection::vec(prop::sample::select(PIECES), 0..=16),
                any::<bool>(),
            )
                .prop_map(|(parts, cr)| {
                    let mut s = parts.concat();
                    if cr {
                        s.push('\r');
                    }
                    s
                })
        }

        proptest! {
            #![proptest_config(ProptestConfig {
                cases: 128,
                failure_persistence: None,
                ..ProptestConfig::default()
            })]

            #[test]
            fn word_diff_ranges_and_text_runs_stay_within_utf8_bounds(
                old_line in utf8_line(),
                new_line in utf8_line(),
                tab_width in 1usize..=8,
                wrap in any::<bool>(),
            ) {
                let colors = Colors::dark();
                let style = CodeStyle::new(
                    &Typography::default(),
                    &colors,
                    px(7.5),
                    tab_width,
                    false,
                    wrap,
                );
                let (old_words, new_words) =
                    lycoris_diff::intraline(old_line.as_bytes(), new_line.as_bytes());

                for (raw, words) in [(&old_line, &old_words), (&new_line, &new_words)] {
                    // Raw intraline ranges must stay within the UTF-8 line on char boundaries.
                    for r in words {
                        prop_assert!(r.start <= r.end && r.end <= raw.len());
                        prop_assert!(raw.is_char_boundary(r.start));
                        prop_assert!(raw.is_char_boundary(r.end));
                    }

                    let drawn = DrawnLine::new(raw.as_bytes(), tab_width);
                    prop_assert!(drawn.exact);
                    for r in words {
                        let mapped = drawn.map_range(r);
                        prop_assert!(mapped.start <= mapped.end && mapped.end <= drawn.text.len());
                        prop_assert!(drawn.text.is_char_boundary(mapped.start));
                        prop_assert!(drawn.text.is_char_boundary(mapped.end));
                    }

                    let ranges = LineRanges {
                        syntax: &[],
                        words,
                        finds: &[],
                        selection: None,
                    };
                    let text_runs = runs(&drawn, ranges, wrap.then_some(colors.diff_add_word), &style);
                    prop_assert!(!text_runs.is_empty());
                    let mut pos = 0usize;
                    for run in &text_runs {
                        pos += run.len;
                        prop_assert!(pos <= drawn.text.len());
                        prop_assert!(drawn.text.is_char_boundary(pos));
                    }
                    prop_assert_eq!(pos, drawn.text.len());

                    // Rendering the full element must never panic.
                    let _ = code_line(
                        raw.as_bytes(),
                        ranges,
                        Some(colors.diff_add_word),
                        &style,
                    );
                }
            }

            #[test]
            fn cell_column_and_offset_are_inverses_and_line_matches_stay_on_char_boundaries(
                line in utf8_line(),
                needle in prop::sample::select(vec!["", "a", "fn", "ALPHA", "é", "日", "🚀", "x"]),
                tab_width in 1usize..=8,
            ) {
                let stripped = line.strip_suffix('\r').unwrap_or(&line);
                for (offset, _) in stripped.char_indices() {
                    let col = column_at_offset(stripped.as_bytes(), tab_width, offset);
                    #[expect(clippy::cast_precision_loss, reason = "test lines are short")]
                    let round_trip = offset_at_cells(stripped.as_bytes(), tab_width, col as f32);
                    prop_assert_eq!(round_trip, offset);
                }
                let end_col = column_at_offset(stripped.as_bytes(), tab_width, stripped.len());
                #[expect(clippy::cast_precision_loss, reason = "test lines are short")]
                let end_round = offset_at_cells(stripped.as_bytes(), tab_width, end_col as f32);
                prop_assert_eq!(end_round, stripped.len());

                for probe in [-5.0_f32, 0.0, 0.49, 0.51, 3.7, 1e6, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
                    let off = offset_at_cells(line.as_bytes(), tab_width, probe);
                    prop_assert!(off <= stripped.len());
                    prop_assert!(stripped.is_char_boundary(off));
                }

                let found = line_matches(line.as_bytes(), needle.as_bytes());
                let mut prev_end = 0usize;
                for r in found {
                    prop_assert!(r.start >= prev_end && r.start < r.end && r.end <= line.len());
                    prop_assert!(line.is_char_boundary(r.start));
                    prop_assert!(line.is_char_boundary(r.end));
                    prop_assert!(line.as_bytes()[r.clone()].eq_ignore_ascii_case(needle.as_bytes()));
                    prev_end = r.end;
                }
            }
        }
    }
}
