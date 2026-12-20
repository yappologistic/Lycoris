//! Find in a diff: every match of a query across the hunks' lines, in display order.

use std::ops::Range;

use lycoris_diff::{FileDiff, LineId};

use crate::code_text::line_matches;

/// One match: the line and the byte range within it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Match {
    pub(crate) line: LineId,
    pub(crate) range: Range<usize>,
}

/// The matches of `query` in `file`, case-insensitive for ASCII letters, in hunk and line
/// order and left to right within a line. Matches do not overlap. An empty query matches
/// nothing.
pub(crate) fn find(file: &FileDiff, query: &str) -> Vec<Match> {
    let needle = query.as_bytes();
    let mut matches = Vec::new();
    if needle.is_empty() {
        return matches;
    }
    for (hunk_index, hunk) in file.hunks().iter().enumerate() {
        for (line_index, line) in hunk.lines.iter().enumerate() {
            let id = LineId {
                hunk: hunk_index,
                line: line_index,
            };
            matches.extend(
                line_matches(&line.text, needle)
                    .into_iter()
                    .map(|range| Match { line: id, range }),
            );
        }
    }
    matches
}

#[cfg(test)]
mod tests {
    use lycoris_diff::parse;

    use super::*;

    #[test]
    fn matches_are_case_insensitive_and_ordered() {
        let file = parse(b"--- a/f\n+++ b/f\n@@ -1,2 +1,2 @@\n Fetch fetch\n-FETCHED\n+none\n")
            .files
            .remove(0);
        let matches = find(&file, "fetch");
        let found: Vec<_> = matches
            .iter()
            .map(|m| (m.line.line, m.range.clone()))
            .collect();
        assert_eq!(found, [(0, 0..5), (0, 6..11), (1, 0..5)]);
        assert_eq!(find(&file, ""), Vec::new());
        assert_eq!(find(&file, "a much longer query than any line"), Vec::new());
    }

    #[test]
    fn matches_do_not_overlap() {
        let file = parse(b"--- a/f\n+++ b/f\n@@ -1 +1 @@\n-aaaa\n+b\n")
            .files
            .remove(0);
        assert_eq!(find(&file, "aa").len(), 2);
    }
}
