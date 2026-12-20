//! Shared helpers: a readable rendering of spans for expect tests, and the span invariants.

use std::fmt::Write as _;

use lycoris_syntax::Span;

/// Renders each span as `Class "text"`, one per line, so expect tests read like the code.
pub(crate) fn render(source: &str, spans: &[Span]) -> String {
    let mut out = String::new();
    for span in spans {
        let text = source.get(span.range.clone()).unwrap();
        writeln!(out, "{:?} {text:?}", span.class).unwrap();
    }
    out
}

/// Asserts the guarantees every span list makes: sorted, non-overlapping, non-empty, inside
/// the source, on character boundaries, and merged when adjacent with the same class.
#[track_caller]
pub(crate) fn assert_well_formed(source: &str, spans: &[Span]) {
    for span in spans {
        assert!(!span.range.is_empty(), "empty span {span:?}");
        assert!(span.range.end <= source.len(), "{span:?} past the end");
        assert!(source.is_char_boundary(span.range.start), "{span:?}");
        assert!(source.is_char_boundary(span.range.end), "{span:?}");
    }
    for (a, b) in spans.iter().zip(spans.iter().skip(1)) {
        assert!(
            a.range.end <= b.range.start,
            "overlap or disorder: {a:?} {b:?}"
        );
        assert!(
            !(a.range.end == b.range.start && a.class == b.class),
            "unmerged neighbours: {a:?} {b:?}"
        );
    }
}
