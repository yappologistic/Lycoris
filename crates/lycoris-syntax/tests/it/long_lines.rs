//! Lines longer than `MAX_HIGHLIGHTED_LINE_BYTES`: highlighted up to there,
//! never masked.
//!
//! What the views draw of such a line (its first 2,000 characters, then an ellipsis) must keep
//! exactly the colours a full highlight gives it, no span may reach into the dropped rest, and
//! the lines after it must be highlighted at their own offsets.

use lycoris_syntax::{
    Highlight, Language, MAX_HIGHLIGHTED_LINE_BYTES, Span, highlight, highlight_lines,
};

/// The bytes of a line the views draw at most (2,000 characters, one byte each here).
const DRAWN: usize = 2_000;

/// Minified JavaScript: statements of every colour, repeated to `bytes` bytes or more.
fn minified_js(bytes: usize) -> Vec<u8> {
    let unit = br#"var a0=1,b1="two";function f(x){return x?b1:/re/g.test(a0)}if(a0>2){f(null)}"#;
    let mut line = Vec::with_capacity(bytes + unit.len());
    while line.len() < bytes {
        line.extend_from_slice(unit);
    }
    line
}

/// The spans that start within the first `limit` bytes, clipped there: what a view draws.
fn visible(spans: &[Span], limit: usize) -> Vec<Span> {
    spans
        .iter()
        .filter(|span| span.range.start < limit)
        .map(|span| Span {
            range: span.range.start..span.range.end.min(limit),
            class: span.class,
        })
        .collect()
}

#[test]
fn a_megabyte_minified_line_keeps_its_drawn_colours() {
    let long = minified_js(1 << 20);
    // The same text short enough to be highlighted whole: the colours a full highlight gives
    // the drawn part, since every token here is local to its statement.
    let short = &long[..MAX_HIGHLIGHTED_LINE_BYTES / 2];
    let long_spans = highlight(Language::JavaScript, &long);
    let short_spans = highlight(Language::JavaScript, short);
    let drawn = visible(&long_spans, DRAWN);
    assert!(
        drawn.len() > 100,
        "the drawn part is coloured: {}",
        drawn.len()
    );
    assert_eq!(drawn, visible(&short_spans, DRAWN));
    for class in [
        Highlight::Keyword,
        Highlight::String,
        Highlight::Function,
        Highlight::Number,
    ] {
        assert!(drawn.iter().any(|span| span.class == class), "{class:?}");
    }
}

#[test]
fn no_span_reaches_past_the_cut() {
    let long = minified_js(1 << 20);
    let spans = highlight(Language::JavaScript, &long);
    let last = spans.last().unwrap();
    assert!(
        last.range.end <= MAX_HIGHLIGHTED_LINE_BYTES,
        "a span reaches {} of a line cut at {MAX_HIGHLIGHTED_LINE_BYTES}",
        last.range.end
    );
}

#[test]
fn a_line_of_exactly_the_limit_is_highlighted_to_its_end() {
    let mut comment = b"// ".to_vec();
    comment.resize(MAX_HIGHLIGHTED_LINE_BYTES, b'x');
    let spans = highlight(Language::Rust, &comment);
    assert_eq!(
        spans,
        [Span {
            range: 0..MAX_HIGHLIGHTED_LINE_BYTES,
            class: Highlight::Comment,
        }]
    );
    comment.push(b'x');
    let spans = highlight(Language::Rust, &comment);
    assert_eq!(
        spans,
        [Span {
            range: 0..MAX_HIGHLIGHTED_LINE_BYTES,
            class: Highlight::Comment,
        }]
    );
}

#[test]
fn a_three_megabyte_added_line_in_a_hunk_leaves_the_other_lines_alone() {
    let mut added = b"+".to_vec();
    added.extend_from_slice(&minified_js(3 << 20));
    let hunk = |long: &[u8]| -> Vec<Vec<u8>> {
        vec![
            b"@@ -1,3 +1,4 @@".to_vec(),
            b"-var old = 1;".to_vec(),
            long.to_vec(),
            b" // context".to_vec(),
            b"+var added = \"two\";".to_vec(),
        ]
    };
    let with_long = hunk(&added);
    let with_short = hunk(&added[..MAX_HIGHLIGHTED_LINE_BYTES / 2]);
    let lines = |hunk: &[Vec<u8>]| -> Vec<Vec<Span>> {
        let lines: Vec<&[u8]> = hunk.iter().map(Vec::as_slice).collect();
        highlight_lines(Language::Diff, &lines)
    };
    let long_spans = lines(&with_long);
    let short_spans = lines(&with_short);
    assert_eq!(long_spans.len(), 5);
    for index in [0, 1, 3, 4] {
        assert_eq!(long_spans[index], short_spans[index], "line {index}");
    }
    for index in [0, 1, 4] {
        assert!(!long_spans[index].is_empty(), "line {index} is coloured");
    }
    assert_eq!(
        visible(&long_spans[2], DRAWN),
        visible(&short_spans[2], DRAWN)
    );
    assert!(
        long_spans[2]
            .iter()
            .all(|span| span.range.end <= MAX_HIGHLIGHTED_LINE_BYTES),
        "{:?}",
        long_spans[2].last()
    );
}

#[test]
fn lines_after_a_cut_line_keep_their_offsets_in_a_whole_file() {
    let mut source = minified_js(MAX_HIGHLIGHTED_LINE_BYTES * 3);
    source.extend_from_slice(b"\nvar tail = \"end\";\n");
    let tail_start = source.len() - b"var tail = \"end\";\n".len();
    let spans = highlight(Language::JavaScript, &source);
    let tail: Vec<Span> = spans
        .iter()
        .filter(|span| span.range.start >= tail_start)
        .map(|span| Span {
            range: span.range.start - tail_start..span.range.end - tail_start,
            class: span.class,
        })
        .collect();
    assert_eq!(
        tail,
        highlight(Language::JavaScript, b"var tail = \"end\";\n")
    );
    assert!(
        spans
            .iter()
            .all(|span| span.range.end <= MAX_HIGHLIGHTED_LINE_BYTES
                || span.range.start >= tail_start),
        "no span covers the dropped rest of the long line"
    );
}

#[test]
fn one_side_of_a_hunk_with_a_long_line_highlights_its_other_lines_at_their_offsets() {
    // How the diff and code views call it: one side's lines in the file's language.
    let long = minified_js(2 << 20);
    let side = |long: &[u8]| -> Vec<Vec<Span>> {
        let lines: Vec<&[u8]> = vec![b"let before = 1;", long, b"const after = \"x\";"];
        highlight_lines(Language::JavaScript, &lines)
    };
    let long_spans = side(&long);
    let short_spans = side(&long[..MAX_HIGHLIGHTED_LINE_BYTES / 2]);
    assert_eq!(long_spans[0], short_spans[0]);
    assert_eq!(long_spans[2], short_spans[2]);
    assert!(
        !long_spans[2].is_empty(),
        "the line after the long one is coloured"
    );
    assert_eq!(
        visible(&long_spans[1], DRAWN),
        visible(&short_spans[1], DRAWN)
    );
}
