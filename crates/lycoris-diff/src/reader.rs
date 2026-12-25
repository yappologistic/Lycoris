//! Parsing a diff while git prints it.
//!
//! [`DiffReader`] parses each file's section as soon as it is complete and then forgets its
//! text, so a large diff is never held twice, and the lines of a file far too large to show
//! are counted without being kept: a committed database dump of 400 MB costs its two counts
//! instead of gigabytes of lines.

use crate::model::{Content, Diff};
use crate::parse::parse;

/// The most bytes, and the most lines, of one file's hunks that are kept (measured as
/// [`size_class`](crate::size_class) does). Views draw no file above a third of the bytes and
/// a quarter of the lines.
const KEPT_BYTES: u64 = 64 << 20;
const KEPT_LINES: u64 = 2_000_000;

/// The start of a file's section in git's output. No line inside a section starts like this:
/// a hunk's lines start with their marker column, and a binary patch's hold no space.
const SECTION: &[u8] = b"diff --git ";

/// The start of a conflict's section, always kept whole.
const COMBINED: [&[u8]; 2] = [b"diff --cc ", b"diff --combined "];

/// What git prints for an unmerged path it shows no patch of: a notice, not patch text.
const NOTICE: &[u8] = b"* Unmerged path ";

/// Parses the output of `git diff` in pieces of any size, each file as soon as it is complete,
/// and keeps no text it has parsed.
///
/// The result is what [`parse`] gives for the whole text, except that `* Unmerged path`
/// notices are left out and that a file with more than 64 MiB or 2,000,000 lines in its hunks
/// comes back as [`Content::Omitted`].
///
/// ```
/// let mut reader = lycoris_diff::DiffReader::new();
/// reader.push(b"diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1 +1 @@\n-o");
/// reader.push(b"ld\n+new\n");
/// assert_eq!(reader.finish().files[0].stats().added, 1);
/// ```
#[derive(Debug)]
pub struct DiffReader {
    kept_bytes: u64,
    kept_lines: u64,
    diff: Diff,
    /// The text of the section being read, without its hunks once they are too large.
    text: Vec<u8>,
    hunks: Option<Hunks>,
    /// The start of a line too short to tell what it is.
    start: Vec<u8>,
    /// What the rest of the current line belongs to; `None` between lines.
    line: Option<Rest>,
}

/// The hunks of the section being read, as counted so far.
#[derive(Clone, Copy, Debug)]
struct Hunks {
    /// Where they start in the section's text.
    at: usize,
    omitted: bool,
    added: usize,
    removed: usize,
    lines: u64,
    bytes: u64,
}

/// A line whose end has not arrived.
#[derive(Clone, Copy, Debug)]
enum Rest {
    /// Of a hunk: its bytes count.
    Counted,
    /// Any other text of the section.
    Kept,
    /// A notice.
    Skipped,
}

impl Default for DiffReader {
    fn default() -> DiffReader {
        DiffReader::new()
    }
}

impl DiffReader {
    /// A reader at the start of a diff.
    pub fn new() -> DiffReader {
        DiffReader::with_limits(KEPT_BYTES, KEPT_LINES)
    }

    /// A reader that keeps at most `bytes` and `lines` of one file's hunks.
    pub fn with_limits(bytes: u64, lines: u64) -> DiffReader {
        DiffReader {
            kept_bytes: bytes,
            kept_lines: lines,
            diff: Diff::default(),
            text: Vec::new(),
            hunks: None,
            start: Vec::new(),
            line: None,
        }
    }

    /// Reads the next piece of the text; it may end anywhere, in the middle of a line too.
    pub fn push(&mut self, piece: &[u8]) {
        for part in piece.split_inclusive(|&byte| byte == b'\n') {
            let ended = part.ends_with(b"\n");
            if let Some(rest) = self.line {
                self.add(part, rest, part.len());
                if ended {
                    self.line = None;
                }
            } else if self.start.is_empty() && (ended || part.len() >= NOTICE.len()) {
                self.start_line(part, ended);
            } else {
                self.start.extend_from_slice(part);
                if ended || self.start.len() >= NOTICE.len() {
                    let line = std::mem::take(&mut self.start);
                    self.start_line(&line, ended);
                }
            }
        }
    }

    /// The parsed diff, once every piece was pushed.
    pub fn finish(mut self) -> Diff {
        if !self.start.is_empty() {
            let line = std::mem::take(&mut self.start);
            self.start_line(&line, true);
        }
        self.end_section();
        self.diff
    }

    /// Reads the start of a line: all of it when `ended`, else enough to tell what it is.
    fn start_line(&mut self, line: &[u8], ended: bool) {
        if line.starts_with(SECTION) || COMBINED.iter().any(|start| line.starts_with(start)) {
            self.end_section();
        }
        let rest = if line.starts_with(NOTICE) {
            Rest::Skipped
        } else if let Some(hunks) = &mut self.hunks {
            match line.first() {
                Some(b'+') => hunks.added += 1,
                Some(b'-') => hunks.removed += 1,
                // An empty context line loses its marker with `diff.suppressBlankEmpty`.
                Some(b' ' | b'\n') => {}
                _ => {
                    self.add(line, Rest::Kept, 0);
                    self.line = (!ended).then_some(Rest::Kept);
                    return;
                }
            }
            hunks.lines += 1;
            Rest::Counted
        } else {
            if line.starts_with(b"@@ ") && self.text.starts_with(SECTION) {
                self.hunks = Some(Hunks {
                    at: self.text.len(),
                    omitted: false,
                    added: 0,
                    removed: 0,
                    lines: 0,
                    bytes: 0,
                });
            }
            Rest::Kept
        };
        // The marker is not content; a line without one still has its newline.
        let content = line.len() - usize::from(line != b"\n");
        self.add(line, rest, content);
        self.line = (!ended).then_some(rest);
    }

    /// Adds `part` of a line to the section, `content` bytes of it beside the marker.
    fn add(&mut self, part: &[u8], rest: Rest, content: usize) {
        if matches!(rest, Rest::Skipped) {
            return;
        }
        if let Some(hunks) = &mut self.hunks {
            if matches!(rest, Rest::Counted) {
                hunks.bytes += content as u64;
            }
            if hunks.bytes > self.kept_bytes || hunks.lines > self.kept_lines {
                hunks.omitted = true;
                self.text.truncate(hunks.at);
                self.text.shrink_to_fit();
            }
            if hunks.omitted {
                return;
            }
        }
        self.text.extend_from_slice(part);
    }

    fn end_section(&mut self) {
        let mut files = parse(&self.text).files;
        self.text.clear();
        if let Some(hunks) = self.hunks.take().filter(|hunks| hunks.omitted)
            && let Some(file) = files.last_mut()
        {
            file.content = Content::Omitted {
                added: hunks.added,
                removed: hunks.removed,
                lines: hunks.lines,
                bytes: hunks.bytes,
            };
        }
        self.diff.files.append(&mut files);
    }
}
