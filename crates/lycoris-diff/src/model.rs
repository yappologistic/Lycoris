//! The parsed diff: files, hunks and lines, plus the facts views derive from them.
//!
//! Every type here is plain data with public fields. The parser fills them in; callers may
//! adjust them (for example, a pull request view sets the paths of a bare GitHub `patch`, and
//! a caller that knows a binary file's sizes from the object database may fill them in).

use std::fmt;

use bstr::{BStr, BString, ByteSlice};

/// Every file of one diff, in input order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Diff {
    /// The files, including entries for input the parser did not understand
    /// ([`Content::Unparsed`]).
    pub files: Vec<FileDiff>,
}

/// One file's change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileDiff {
    /// Path before the change, without the `a/` prefix. `None` for an added file and when the
    /// input carries no path (a bare hunk list such as GitHub's per-file `patch`).
    pub old_path: Option<BString>,
    /// Path after the change, without the `b/` prefix. `None` for a deleted file and when the
    /// input carries no path.
    pub new_path: Option<BString>,
    /// What happened to the file as a whole.
    pub status: FileStatus,
    /// Mode before the change, when the input states it.
    pub old_mode: Option<Mode>,
    /// Mode after the change, when the input states it.
    pub new_mode: Option<Mode>,
    /// Rename or copy similarity in percent (0–100), from `similarity index`.
    pub similarity: Option<u8>,
    /// The change itself.
    pub content: Content,
}

/// What happened to a file as a whole.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FileStatus {
    /// The file did not exist before.
    Added,
    /// The file does not exist after.
    Deleted,
    /// Content or mode changed in place (also the status of input without file headers).
    Modified,
    /// Moved from `old_path` to `new_path`, possibly with content changes.
    Renamed,
    /// Copied from `old_path` to `new_path`, possibly with content changes.
    Copied,
}

/// The body of a file's change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Content {
    /// A text change. Empty for changes without content lines: a mode change, a pure rename,
    /// an added or deleted empty file.
    Text(Vec<Hunk>),
    /// A binary change. Sizes are known only when the input is a `GIT binary patch` with
    /// literal data (`Binary files … differ` carries none, and a side that does not exist has
    /// none); callers that can read the blobs may fill them in.
    Binary {
        /// Size in bytes before the change.
        old_size: Option<u64>,
        /// Size in bytes after the change.
        new_size: Option<u64>,
    },
    /// Input the parser does not model, kept verbatim so the UI can show it raw: text outside
    /// any file, a malformed file section, or a combined (`diff --cc`) merge diff of text,
    /// which has no two-sided line model.
    Unparsed(BString),
    /// A text change whose lines were counted but not kept, because there are far more than any
    /// view shows ([`DiffReader`](crate::DiffReader)).
    Omitted {
        /// Added lines.
        added: usize,
        /// Removed lines.
        removed: usize,
        /// Lines in all, context included.
        lines: u64,
        /// The bytes of those lines with their newlines.
        bytes: u64,
    },
}

/// One `@@` hunk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hunk {
    /// The old side's range as stated in the header.
    pub old: LineRange,
    /// The new side's range as stated in the header.
    pub new: LineRange,
    /// The text after the closing `@@` (git's enclosing function or section), without the
    /// separating space; empty when absent.
    pub section: BString,
    /// The hunk's lines in order.
    pub lines: Vec<Line>,
}

/// A range of lines on one side of a hunk, as unified diff headers state it: `start` is
/// 1-based, and when `count` is 0 the range is empty and sits just after line `start`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct LineRange {
    /// First line of the range (or the line before an empty range).
    pub start: u32,
    /// Number of lines.
    pub count: u32,
}

/// One line of a hunk.
#[derive(Clone, Debug, PartialEq, Eq)]
#[expect(
    clippy::struct_field_names,
    reason = "`old_line`/`new_line` are the names the crate contract uses; `old`/`new` would read as content"
)]
pub struct Line {
    /// Whether the line is unchanged, added or removed.
    pub kind: LineKind,
    /// The line's bytes without the `+`/`-`/space marker and without the final `\n`. A `\r`
    /// before the newline is kept: line endings are content, and patches must reproduce them.
    pub text: BString,
    /// 1-based line number on the old side; `None` for added lines.
    pub old_line: Option<u32>,
    /// 1-based line number on the new side; `None` for removed lines.
    pub new_line: Option<u32>,
    /// The line is its side's last line and has no newline (`\ No newline at end of file`
    /// followed it). For a context line this holds on both sides.
    pub no_newline_at_eof: bool,
}

/// The role of a line in a hunk.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LineKind {
    /// Unchanged, present on both sides.
    Context,
    /// Present only on the new side.
    Added,
    /// Present only on the old side.
    Removed,
}

impl LineKind {
    /// Whether the line is a change (added or removed), which is what selections pick.
    pub fn is_change(self) -> bool {
        self != LineKind::Context
    }
}

/// A git file mode such as `100644`.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Mode(u32);

impl Mode {
    /// A regular, non-executable file (`100644`).
    pub const REGULAR: Mode = Mode(0o100_644);
    /// An executable file (`100755`).
    pub const EXECUTABLE: Mode = Mode(0o100_755);
    /// A symbolic link (`120000`); its "content" is the link target.
    pub const SYMLINK: Mode = Mode(0o120_000);
    /// A submodule commit (`160000`, a gitlink).
    pub const SUBMODULE: Mode = Mode(0o160_000);

    /// The mode with these bits.
    pub const fn new(bits: u32) -> Mode {
        Mode(bits)
    }

    /// The raw mode bits.
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// Whether this is a symbolic link.
    pub const fn is_symlink(self) -> bool {
        self.0 & 0o170_000 == 0o120_000
    }

    /// Whether this is a submodule (gitlink).
    pub const fn is_submodule(self) -> bool {
        self.0 & 0o170_000 == 0o160_000
    }

    /// Whether this is a regular file with the executable bit.
    pub const fn is_executable(self) -> bool {
        self.0 & 0o170_000 == 0o100_000 && self.0 & 0o111 != 0
    }

    /// Parses git's octal notation (`100644`). Returns `None` for anything else.
    pub(crate) fn parse(text: &[u8]) -> Option<Mode> {
        if text.is_empty() || text.len() > 7 {
            return None;
        }
        text.iter()
            .try_fold(0u32, |bits, &digit| match digit {
                b'0'..=b'7' => Some(bits * 8 + u32::from(digit - b'0')),
                _ => None,
            })
            .map(Mode)
    }
}

impl fmt::Display for Mode {
    /// Formats the mode as git does: six octal digits.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:06o}", self.0)
    }
}

impl fmt::Debug for Mode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Mode({self})")
    }
}

/// Added and removed line counts, as shown next to a file name (`+12 −3`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DiffStats {
    /// Number of added lines.
    pub added: usize,
    /// Number of removed lines.
    pub removed: usize,
}

/// A change that only converts line endings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EolChange {
    /// Every changed line went from CRLF to LF.
    CrlfToLf,
    /// Every changed line went from LF to CRLF.
    LfToCrlf,
}

/// One row of a side-by-side view: indices into [`Hunk::lines`] for the left (old) and right
/// (new) column. A context line fills both columns; inside a run of changes the i-th removed
/// line sits next to the i-th added line, and the longer side continues alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SplitRow {
    /// The line shown in the old column.
    pub old: Option<usize>,
    /// The line shown in the new column.
    pub new: Option<usize>,
}

impl FileDiff {
    /// The path to show for the file: the new path, or the old path for a deletion.
    pub fn path(&self) -> Option<&BStr> {
        self.new_path
            .as_ref()
            .or(self.old_path.as_ref())
            .map(|path| path.as_bstr())
    }

    /// The hunks of a text change; empty for binary, unparsed and omitted content.
    pub fn hunks(&self) -> &[Hunk] {
        match &self.content {
            Content::Text(hunks) => hunks,
            Content::Binary { .. } | Content::Unparsed(_) | Content::Omitted { .. } => &[],
        }
    }

    /// Added and removed line counts over all hunks.
    pub fn stats(&self) -> DiffStats {
        if let Content::Omitted { added, removed, .. } = self.content {
            return DiffStats { added, removed };
        }
        let mut stats = DiffStats::default();
        for line in self.hunks().iter().flat_map(|hunk| &hunk.lines) {
            match line.kind {
                LineKind::Added => stats.added += 1,
                LineKind::Removed => stats.removed += 1,
                LineKind::Context => {}
            }
        }
        stats
    }

    /// Whether the mode changed (for example `100644 → 100755`).
    pub fn mode_changed(&self) -> bool {
        matches!((self.old_mode, self.new_mode), (Some(old), Some(new)) if old != new)
    }

    /// Detects a change that only converts line endings: every removed line is paired with an
    /// added line whose bytes are equal apart from a final `\r`, all in the same direction.
    /// Returns `None` for any other change, and for a file without changed lines.
    pub fn eol_change(&self) -> Option<EolChange> {
        let mut direction = None;
        for hunk in self.hunks() {
            for row in hunk.split_rows() {
                let (old, new) = match (row.old, row.new) {
                    (Some(old), Some(new)) if old == new => continue,
                    (Some(old), Some(new)) => (hunk.lines.get(old)?, hunk.lines.get(new)?),
                    _ => return None,
                };
                let this = match (old.text.strip_suffix(b"\r"), new.text.strip_suffix(b"\r")) {
                    (Some(old), None) if old == new.text.as_slice() => EolChange::CrlfToLf,
                    (None, Some(new)) if new == old.text.as_slice() => EolChange::LfToCrlf,
                    _ => return None,
                };
                if *direction.get_or_insert(this) != this {
                    return None;
                }
            }
        }
        direction
    }
}

impl Hunk {
    /// Lays the hunk out for a side-by-side view (see [`SplitRow`]). The rows that hold a
    /// removed and an added line are also the pairs worth an [`intraline`](crate::intraline)
    /// comparison.
    pub fn split_rows(&self) -> Vec<SplitRow> {
        let mut rows = Vec::with_capacity(self.lines.len());
        let mut removed = Vec::new();
        let mut added = Vec::new();
        for (index, line) in self.lines.iter().enumerate() {
            match line.kind {
                LineKind::Removed => removed.push(index),
                LineKind::Added => added.push(index),
                LineKind::Context => {
                    pair_changes(&mut removed, &mut added, &mut rows);
                    rows.push(SplitRow {
                        old: Some(index),
                        new: Some(index),
                    });
                }
            }
        }
        pair_changes(&mut removed, &mut added, &mut rows);
        rows
    }
}

/// Emits the rows of one run of changes, pairing removed and added lines by position.
fn pair_changes(removed: &mut Vec<usize>, added: &mut Vec<usize>, rows: &mut Vec<SplitRow>) {
    let len = removed.len().max(added.len());
    rows.extend((0..len).map(|i| SplitRow {
        old: removed.get(i).copied(),
        new: added.get(i).copied(),
    }));
    removed.clear();
    added.clear();
}
