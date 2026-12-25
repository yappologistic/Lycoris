//! Size tiers for huge diffs: how much of a file's diff a view should render.
//!
//! Sizes are measured on the diff text: the bytes of every line plus its newline, and the
//! number of lines. The tiers follow the feature spec: render normally up to 1 MB and 20,000
//! lines; above that, collapse and render without syntax or intraline highlighting; above
//! 5 MB or 100,000 lines, ask before loading; above 20 MB or 500,000 lines, do not render
//! (staging the whole file still works). Generated and minified files are collapsed by the
//! caller, which knows the path and the git attributes.

use bstr::ByteSlice;

use crate::model::{Content, FileDiff};

/// How a view should treat a file's diff, by size.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SizeClass {
    /// Render with syntax and intraline highlighting.
    Normal,
    /// Collapsed until expanded; rendered without syntax or intraline highlighting.
    Large,
    /// Collapsed behind an explicit "Load anyway"; rendered like `Large`.
    Huge,
    /// Not rendered at all.
    Refuse,
}

/// Upper bounds (bytes, lines) of each tier below `Refuse`.
const TIERS: [(SizeClass, u64, u64); 3] = [
    (SizeClass::Normal, 1 << 20, 20_000),
    (SizeClass::Large, 5 << 20, 100_000),
    (SizeClass::Huge, 20 << 20, 500_000),
];

/// The size tier of a file's diff. Binary content is always `Normal`: views show a summary,
/// never the bytes.
pub fn size_class(diff: &FileDiff) -> SizeClass {
    let (bytes, lines) =
        match &diff.content {
            Content::Text(hunks) => hunks.iter().flat_map(|hunk| &hunk.lines).fold(
                (0u64, 0u64),
                |(bytes, lines), line| {
                    let len = u64::try_from(line.text.len()).unwrap_or(u64::MAX);
                    (
                        bytes.saturating_add(len).saturating_add(1),
                        lines.saturating_add(1),
                    )
                },
            ),
            Content::Unparsed(raw) => (
                u64::try_from(raw.len()).unwrap_or(u64::MAX),
                u64::try_from(raw.lines().count()).unwrap_or(u64::MAX),
            ),
            Content::Omitted { lines, bytes, .. } => (*bytes, *lines),
            Content::Binary { .. } => return SizeClass::Normal,
        };
    TIERS
        .iter()
        .find(|&&(_, max_bytes, max_lines)| bytes <= max_bytes && lines <= max_lines)
        .map_or(SizeClass::Refuse, |&(class, _, _)| class)
}
