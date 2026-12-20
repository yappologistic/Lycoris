//! The end of the diff hunk a review comment is on, highlighted as GitHub shows it: the file's
//! syntax colours (picked by its path) over the diff's add and remove fills.
//!
//! Each side of the hunk is highlighted as one block, as the diff view does, so constructs
//! spanning lines are recognised: removed lines take their colours from the old side (context
//! and removed lines), added and context lines from the new side. The work runs off the UI
//! thread when the conversation arrives ([`Timeline`](super::Timeline) keeps the result per
//! comment); drawing only reads it.
//!
//! ```
//! use lycoris_app::conversation::{SnippetKind, snippet_lines};
//!
//! let hunk = "@@ -1,2 +1,2 @@\n fn main() {\n-    let x = 1;\n+    let x = 2;";
//! let lines = snippet_lines("src/main.rs", hunk, 3);
//! assert_eq!(lines.len(), 3);
//! assert_eq!(lines[1].kind, SnippetKind::Removed);
//! assert!(!lines[2].syntax.is_empty(), "`let` and `2` are coloured");
//! ```

use std::path::Path;

use gpui::SharedString;
use lycoris_syntax::{Language, Span, highlight_lines};

/// What a line of a hunk is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnippetKind {
    /// `+`: on the new side only.
    Added,
    /// `-`: on the old side only.
    Removed,
    /// ` `: on both sides.
    Context,
    /// `@@ … @@`: where the hunk starts.
    Header,
    /// `\ No newline at end of file`.
    Marker,
}

/// One line of a snippet, ready to draw.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnippetLine {
    /// The line as the hunk has it, with its `+`, `-` or space first.
    pub text: SharedString,
    /// What the line is.
    pub kind: SnippetKind,
    /// Syntax spans, as byte ranges of `text` (past its first character).
    pub syntax: Vec<Span>,
}

impl SnippetKind {
    fn of(line: &str) -> SnippetKind {
        match line.as_bytes().first() {
            Some(b'+') => SnippetKind::Added,
            Some(b'-') => SnippetKind::Removed,
            Some(b'@') => SnippetKind::Header,
            Some(b'\\') => SnippetKind::Marker,
            _ => SnippetKind::Context,
        }
    }

    /// Whether the line is code on `side` (`Added` for the new side, `Removed` for the old).
    fn on_side(self, side: SnippetKind) -> bool {
        self == side || self == SnippetKind::Context
    }
}

/// The last `keep` lines of `hunk` (a review comment's `diff_hunk`), with syntax spans when
/// `path`'s language is known. Blocking: call it off the UI thread.
pub fn snippet_lines(path: &str, hunk: &str, keep: usize) -> Vec<SnippetLine> {
    let lines: Vec<&str> = hunk.lines().collect();
    let kinds: Vec<SnippetKind> = lines.iter().map(|line| SnippetKind::of(line)).collect();
    let mut syntax: Vec<Vec<Span>> = vec![Vec::new(); lines.len()];
    if let Some(language) = Language::for_path(Path::new(path)) {
        for side in [SnippetKind::Removed, SnippetKind::Added] {
            let indices: Vec<usize> = (0..lines.len())
                .filter(|&index| kinds.get(index).is_some_and(|kind| kind.on_side(side)))
                .collect();
            let texts: Vec<&[u8]> = indices
                .iter()
                .map(|&index| code_of(lines.get(index).copied().unwrap_or_default()))
                .collect();
            for (index, spans) in indices.into_iter().zip(highlight_lines(language, &texts)) {
                // Context lines are on both sides; the new side decides.
                let decides = side == SnippetKind::Added || kinds.get(index) == Some(&side);
                if decides && let Some(slot) = syntax.get_mut(index) {
                    *slot = spans.iter().map(past_prefix).collect();
                }
            }
        }
    }
    let start = lines.len().saturating_sub(keep);
    lines
        .into_iter()
        .zip(kinds)
        .zip(syntax)
        .skip(start)
        .map(|((text, kind), syntax)| SnippetLine {
            text: SharedString::from(text.to_owned()),
            kind,
            syntax,
        })
        .collect()
}

/// A code line without its one-character `+`, `-` or space prefix.
fn code_of(line: &str) -> &[u8] {
    line.as_bytes().get(1..).unwrap_or_default()
}

/// `span`, moved from the code to the line it sits in (one byte of prefix).
fn past_prefix(span: &Span) -> Span {
    Span {
        range: span.range.start + 1..span.range.end + 1,
        class: span.class,
    }
}

#[cfg(test)]
mod tests {
    use lycoris_syntax::Highlight;

    use super::*;

    fn classes(line: &SnippetLine) -> Vec<(&str, Highlight)> {
        line.syntax
            .iter()
            .filter_map(|span| Some((line.text.get(span.range.clone())?, span.class)))
            .collect()
    }

    #[test]
    fn each_side_is_highlighted_and_spans_skip_the_prefix() {
        let hunk = "@@ -1,3 +1,3 @@\n fn main() {\n-    let old = \"a\";\n+    let new = 2;\n }";
        let lines = snippet_lines("src/main.rs", hunk, 10);
        let kinds: Vec<SnippetKind> = lines.iter().map(|line| line.kind).collect();
        assert_eq!(
            kinds,
            [
                SnippetKind::Header,
                SnippetKind::Context,
                SnippetKind::Removed,
                SnippetKind::Added,
                SnippetKind::Context,
            ]
        );
        assert!(lines[0].syntax.is_empty(), "the header is not code");
        assert!(classes(&lines[1]).contains(&("fn", Highlight::Keyword)));
        assert!(classes(&lines[2]).contains(&("let", Highlight::Keyword)));
        assert!(classes(&lines[2]).contains(&("\"a\"", Highlight::String)));
        assert!(classes(&lines[3]).contains(&("2", Highlight::Number)));
    }

    #[test]
    fn only_the_last_lines_are_kept_and_an_unknown_language_has_no_colours() {
        let hunk = "@@ -1,3 +1,3 @@\n one\n-two\n+three\n\\ No newline at end of file";
        let lines = snippet_lines("notes.unknown-extension", hunk, 2);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].text.as_ref(), "+three");
        assert_eq!(lines[1].kind, SnippetKind::Marker);
        assert!(lines.iter().all(|line| line.syntax.is_empty()));
    }
}
