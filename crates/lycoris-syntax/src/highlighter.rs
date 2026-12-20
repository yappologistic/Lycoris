//! Running the highlighter: whole files and the lines of one side of a hunk.

use std::{cell::RefCell, ops::Range};

use tree_sitter_highlight::{HighlightEvent, Highlighter};

use crate::{
    Language,
    grammar::Grammar,
    highlight::{Highlight, Span, class_of},
};

thread_local! {
    /// One highlighter per thread: it owns a parser and query cursors that are expensive to
    /// create and cannot be shared between threads.
    static HIGHLIGHTER: RefCell<Highlighter> = RefCell::new(Highlighter::new());
}

/// The longest line, in bytes, that is highlighted to its end; a longer line is highlighted
/// up to here and its rest is left plain.
///
/// tree-sitter's time grows with the input, and a minified bundle or a patch of one can put
/// megabytes on a single line, nearly all of which is never drawn: the code and diff views
/// draw a line up to 2,000 characters, followed by an ellipsis that tells the reader it goes
/// on. 8 KiB holds at least 2,000 characters of any UTF-8 text (4 bytes each at most), so
/// every line cut here is one those views already draw cut, and the part they draw keeps
/// exactly its colours. The cut is not a mask: the kept part is parsed as it stands, so its
/// colours are the colours of that text, and only a construct opened in the dropped rest (a
/// `/*` or a string) could colour the lines after it differently, which tree-sitter's error
/// recovery already absorbs as it does for a hunk that starts mid-construct.
pub const MAX_HIGHLIGHTED_LINE_BYTES: usize = 8 * 1024;

/// Highlights a whole file. Returns sorted, non-overlapping, non-empty spans with adjacent
/// spans of the same class merged; text without a span is [`Highlight::Text`]. A line longer
/// than [`MAX_HIGHLIGHTED_LINE_BYTES`] is highlighted up to there; no span reaches into the
/// rest of it.
///
/// Never fails: source the grammar cannot parse is highlighted as far as tree-sitter's error
/// recovery allows, and an internal highlighter error yields no spans (plain text).
///
/// ```
/// use lycoris_syntax::{Highlight, Language, highlight};
///
/// let spans = highlight(Language::Rust, b"let x = 1;");
/// assert_eq!(spans[0].range, 0..3);
/// assert_eq!(spans[0].class, Highlight::Keyword);
/// ```
pub fn highlight(language: Language, source: &[u8]) -> Vec<Span> {
    match Truncated::cut(source) {
        None => highlight_whole(language, source),
        Some(truncated) => truncated.restore(source, highlight_whole(language, &truncated.text)),
    }
}

/// [`highlight`] of every byte of `source`, however long its lines.
fn highlight_whole(language: Language, source: &[u8]) -> Vec<Span> {
    let grammar = language.grammar();
    let prelude = grammar.prelude(source);
    if prelude.is_empty() {
        return highlight_source(grammar, source);
    }
    // Parse after the prelude, then drop it and shift the spans back onto `source`.
    let mut padded = Vec::with_capacity(prelude.len() + source.len());
    padded.extend_from_slice(prelude);
    padded.extend_from_slice(source);
    highlight_source(grammar, &padded)
        .into_iter()
        .filter_map(|span| {
            let start = span.range.start.max(prelude.len());
            (start < span.range.end).then(|| Span {
                range: start - prelude.len()..span.range.end - prelude.len(),
                class: span.class,
            })
        })
        .collect()
}

/// [`highlight`] without a prelude: runs `grammar`'s configuration over `source`.
fn highlight_source(grammar: Grammar, source: &[u8]) -> Vec<Span> {
    let Some(configuration) = grammar.configuration() else {
        return Vec::new();
    };
    HIGHLIGHTER.with_borrow_mut(|highlighter| {
        let Ok(events) = highlighter.highlight(configuration, source, None, None, |name| {
            Grammar::for_injection(name).and_then(Grammar::configuration)
        }) else {
            return Vec::new();
        };
        let mut spans: Vec<Span> = Vec::new();
        let mut stack: Vec<Highlight> = Vec::new();
        for event in events {
            match event {
                Ok(HighlightEvent::HighlightStart(highlight)) => stack.push(class_of(highlight.0)),
                Ok(HighlightEvent::HighlightEnd) => {
                    stack.pop();
                }
                Ok(HighlightEvent::Source { start, end }) => {
                    if let Some(&class) = stack.last() {
                        push_merged(&mut spans, source, start..end, class);
                    }
                }
                Err(_) => return Vec::new(),
            }
        }
        spans
    })
}

/// Highlights lines that belong together, such as one side of a diff hunk, and returns each
/// line's spans with byte ranges relative to that line. The lines are joined with `\n`
/// before parsing, so constructs that span lines (block comments, multi-line strings) are
/// recognised; a hunk that starts inside such a construct is highlighted as well as
/// tree-sitter's error recovery allows.
///
/// The result has one entry per input line, with the same guarantees per line as
/// [`highlight`], [`MAX_HIGHLIGHTED_LINE_BYTES`] included.
pub fn highlight_lines(language: Language, lines: &[&[u8]]) -> Vec<Vec<Span>> {
    let mut source = Vec::with_capacity(lines.iter().map(|line| line.len() + 1).sum());
    let mut starts = Vec::with_capacity(lines.len());
    for line in lines {
        starts.push(source.len());
        source.extend_from_slice(line);
        source.push(b'\n');
    }
    let spans = highlight(language, &source);

    let mut result = vec![Vec::new(); lines.len()];
    let mut spans = spans.into_iter().peekable();
    for ((line_spans, &start), line) in result.iter_mut().zip(&starts).zip(lines) {
        let end = start + line.len();
        while let Some(span) = spans.peek() {
            if span.range.start > end {
                break;
            }
            let clipped = span.range.start.max(start)..span.range.end.min(end);
            if !clipped.is_empty() {
                line_spans.push(Span {
                    range: clipped.start - start..clipped.end - start,
                    class: span.class,
                });
            }
            // A span that reaches past this line continues on the next one.
            if span.range.end > end + 1 {
                break;
            }
            spans.next();
        }
    }
    result
}

/// Appends a span for `range` of `source`, trimmed of whitespace at both ends (whitespace has
/// no colour, and queries that capture a whole `key = value` pair would otherwise colour the
/// spaces). The previous span is extended instead when it has the same class and only
/// whitespace lies between them, so a string or comment split by nested captures stays one
/// span. Empty ranges and [`Highlight::Text`] are dropped.
fn push_merged(spans: &mut Vec<Span>, source: &[u8], range: Range<usize>, class: Highlight) {
    if class == Highlight::Text {
        return;
    }
    let Some(text) = source.get(range.clone()) else {
        return;
    };
    let leading = text
        .iter()
        .take_while(|byte| byte.is_ascii_whitespace())
        .count();
    let trailing = text
        .iter()
        .rev()
        .take_while(|byte| byte.is_ascii_whitespace())
        .count();
    if leading == text.len() {
        return;
    }
    let range = range.start + leading..range.end - trailing;
    match spans.last_mut() {
        Some(last)
            if last.class == class
                && source
                    .get(last.range.end..range.start)
                    .is_some_and(|gap| gap.iter().all(u8::is_ascii_whitespace)) =>
        {
            last.range.end = range.end;
        }
        _ => spans.push(Span { range, class }),
    }
}

/// A source with every line longer than [`MAX_HIGHLIGHTED_LINE_BYTES`] cut to that length,
/// and where the cuts are, to map spans back onto the full source.
#[derive(Debug, PartialEq, Eq)]
struct Truncated {
    /// The source with the long lines' rests removed (their line breaks kept).
    text: Vec<u8>,
    /// Each cut as (offset in `text` where the kept part of the line ends, bytes removed
    /// there), in source order.
    cuts: Vec<(usize, usize)>,
}

impl Truncated {
    /// `source` with its long lines cut, or `None` when no line is too long (the common
    /// case: nothing is copied). A cut never splits a UTF-8 character.
    fn cut(source: &[u8]) -> Option<Truncated> {
        let mut lines = source.split(|&byte| byte == b'\n');
        if lines.all(|line| line.len() <= MAX_HIGHLIGHTED_LINE_BYTES) {
            return None;
        }
        let mut text = Vec::with_capacity(source.len().min(MAX_HIGHLIGHTED_LINE_BYTES * 64));
        let mut cuts = Vec::new();
        for (index, line) in source.split(|&byte| byte == b'\n').enumerate() {
            if index > 0 {
                text.push(b'\n');
            }
            let keep = char_boundary_at_or_before(line, MAX_HIGHLIGHTED_LINE_BYTES);
            text.extend_from_slice(line.get(..keep).unwrap_or(line));
            if keep < line.len() {
                cuts.push((text.len(), line.len() - keep));
            }
        }
        Some(Truncated { text, cuts })
    }

    /// Maps `spans` of [`Truncated::text`] back onto `source`: offsets after a cut move past
    /// the bytes it removed, and a span that ran over a cut is split there, so no span covers
    /// a removed rest. Pieces are trimmed of whitespace as [`push_merged`] trims spans.
    fn restore(&self, source: &[u8], spans: Vec<Span>) -> Vec<Span> {
        let mut restored = Vec::with_capacity(spans.len());
        // How many cuts lie before the current span, and the bytes they removed: spans are
        // sorted, so one forward pass over the cuts serves every span.
        let mut next_cut = 0;
        let mut removed = 0;
        for span in spans {
            while let Some(&(at, length)) = self.cuts.get(next_cut)
                && at <= span.range.start
            {
                removed += length;
                next_cut += 1;
            }
            let mut start = span.range.start;
            let mut shift = removed;
            let mut cut = next_cut;
            loop {
                let end = match self.cuts.get(cut) {
                    Some(&(at, _)) if at < span.range.end => at,
                    _ => span.range.end,
                };
                push_trimmed(
                    &mut restored,
                    source,
                    start + shift..end + shift,
                    span.class,
                );
                let Some(&(at, length)) = self.cuts.get(cut).filter(|_| end < span.range.end)
                else {
                    break;
                };
                start = at;
                shift += length;
                cut += 1;
            }
        }
        restored
    }
}

/// The largest offset at most `limit` that does not split a UTF-8 character of `line` (bytes
/// that are not UTF-8 count as characters of their own).
fn char_boundary_at_or_before(line: &[u8], limit: usize) -> usize {
    if line.len() <= limit {
        return line.len();
    }
    // A continuation byte (0b10xx_xxxx) never starts a character; at most three precede one.
    (limit.saturating_sub(3)..=limit)
        .rev()
        .find(|&offset| line.get(offset).is_none_or(|&byte| byte & 0xC0 != 0x80))
        .unwrap_or(limit)
}

/// Appends a span for `range` of `source` with surrounding whitespace trimmed, unless only
/// whitespace is left.
fn push_trimmed(spans: &mut Vec<Span>, source: &[u8], range: Range<usize>, class: Highlight) {
    let Some(text) = source.get(range.clone()) else {
        return;
    };
    let leading = text
        .iter()
        .take_while(|byte| byte.is_ascii_whitespace())
        .count();
    if leading == text.len() {
        return;
    }
    let trailing = text
        .iter()
        .rev()
        .take_while(|byte| byte.is_ascii_whitespace())
        .count();
    spans.push(Span {
        range: range.start + leading..range.end - trailing,
        class,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_lines_are_not_copied() {
        let line = vec![b'x'; MAX_HIGHLIGHTED_LINE_BYTES];
        assert_eq!(Truncated::cut(&line), None);
        assert_eq!(Truncated::cut(b"a\nb\n"), None);
    }

    #[test]
    fn long_lines_are_cut_and_their_breaks_kept() {
        let mut source = b"ab\n".to_vec();
        source.extend(std::iter::repeat_n(b'x', MAX_HIGHLIGHTED_LINE_BYTES + 5));
        source.extend_from_slice(b"\ncd");
        let truncated = Truncated::cut(&source).unwrap();
        let kept_end = 3 + MAX_HIGHLIGHTED_LINE_BYTES;
        assert_eq!(truncated.cuts, [(kept_end, 5)]);
        assert_eq!(truncated.text.len(), source.len() - 5);
        assert_eq!(&truncated.text[kept_end..], b"\ncd");
    }

    #[test]
    fn a_cut_never_splits_a_character() {
        // "é" is two bytes; place one across the limit.
        let mut line = vec![b'x'; MAX_HIGHLIGHTED_LINE_BYTES - 1];
        line.extend_from_slice("é".as_bytes());
        line.extend_from_slice(b"tail");
        let truncated = Truncated::cut(&line).unwrap();
        assert_eq!(truncated.text.len(), MAX_HIGHLIGHTED_LINE_BYTES - 1);
        assert!(std::str::from_utf8(&truncated.text).is_ok());
    }

    #[test]
    fn spans_map_back_past_cuts_and_split_at_them() {
        let long = MAX_HIGHLIGHTED_LINE_BYTES + 10;
        let mut source = vec![b'a'; long];
        source.extend_from_slice(b"\nbb\n");
        source.extend(std::iter::repeat_n(b'c', long));
        source.extend_from_slice(b"\ndd");
        let truncated = Truncated::cut(&source).unwrap();
        let max = MAX_HIGHLIGHTED_LINE_BYTES;
        // In the cut text: line 1 is 0..max, "bb" at max+1..max+3, line 3 at max+4..2max+4,
        // "dd" at 2max+5..2max+7.
        let spans = vec![
            Span {
                range: 2..max,
                class: Highlight::String,
            },
            // One span over "bb", the third line and "dd": it crosses the second cut.
            Span {
                range: max + 1..2 * max + 7,
                class: Highlight::Comment,
            },
        ];
        let restored = truncated.restore(&source, spans);
        let bb = long + 1;
        let third = bb + 3;
        let dd = third + long + 1;
        assert_eq!(
            restored,
            [
                Span {
                    range: 2..max,
                    class: Highlight::String,
                },
                Span {
                    range: bb..third + max,
                    class: Highlight::Comment,
                },
                Span {
                    range: dd..dd + 2,
                    class: Highlight::Comment,
                },
            ]
        );
    }
}
