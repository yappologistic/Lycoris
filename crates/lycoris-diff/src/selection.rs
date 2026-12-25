//! Line selections and the patches built from them: what hunk and line staging, unstaging and
//! discarding hand to `git apply`.
//!
//! A selection is a set of changed lines of one [`FileDiff`]. The patch keeps the selected
//! changes and neutralises the others, so applying it moves exactly the selected lines:
//!
//! | Mode | Diff it is built from | Unselected `+` | Unselected `-` | Applied with |
//! |---|---|---|---|---|
//! | [`PatchMode::Stage`] | index → worktree | dropped | becomes context | `git apply --cached` |
//! | [`PatchMode::Unstage`] | `HEAD` → index | becomes context | dropped | `git apply --cached -R` |
//! | [`PatchMode::Discard`] | index → worktree | becomes context | dropped | `git apply -R` |
//!
//! Hunk headers are computed exactly (start and count on both sides), so the patch applies
//! with or without `--recount`.

use std::collections::BTreeSet;

use bstr::BStr;

use crate::model::{Content, FileDiff, FileStatus, Hunk, Line, LineKind, Mode};
use crate::path::push_quoted;

/// Identifies one line of a file's diff: the hunk's index in [`FileDiff::hunks`] and the
/// line's index in [`Hunk::lines`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LineId {
    /// Index of the hunk.
    pub hunk: usize,
    /// Index of the line within the hunk.
    pub line: usize,
}

/// A set of lines of one file's diff, picked for staging, unstaging or discarding.
///
/// Only changed lines matter: context lines and ids that do not exist in the file are
/// ignored by [`selection_patch`]. Iteration is in file order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LineSelection {
    lines: BTreeSet<LineId>,
}

/// What the patch from [`selection_patch`] is for, which decides how unselected lines are
/// neutralised (see the module docs for the table).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PatchMode {
    /// Add the selected changes of an index → worktree diff to the index.
    Stage,
    /// Remove the selected changes of a `HEAD` → index diff from the index.
    Unstage,
    /// Remove the selected changes of an index → worktree diff from the worktree. The patch is
    /// built like an unstage patch; the mode exists so callers say which diff they hold.
    Discard,
}

impl LineSelection {
    /// An empty selection.
    pub fn new() -> LineSelection {
        LineSelection::default()
    }

    /// Every changed line of `file`.
    pub fn all(file: &FileDiff) -> LineSelection {
        changed_lines(file).collect()
    }

    /// Every changed line of one hunk of `file`.
    pub fn hunk(file: &FileDiff, hunk: usize) -> LineSelection {
        changed_lines(file).filter(|id| id.hunk == hunk).collect()
    }

    /// The changed lines of `file` that are not in this selection.
    #[must_use]
    pub fn complement(&self, file: &FileDiff) -> LineSelection {
        changed_lines(file)
            .filter(|id| !self.lines.contains(id))
            .collect()
    }

    /// Adds a line; returns whether it was new.
    pub fn insert(&mut self, id: LineId) -> bool {
        self.lines.insert(id)
    }

    /// Removes a line; returns whether it was present.
    pub fn remove(&mut self, id: LineId) -> bool {
        self.lines.remove(&id)
    }

    /// Adds the line if absent, removes it if present.
    pub fn toggle(&mut self, id: LineId) {
        if !self.lines.remove(&id) {
            self.lines.insert(id);
        }
    }

    /// Whether the line is selected.
    pub fn contains(&self, id: LineId) -> bool {
        self.lines.contains(&id)
    }

    /// Whether nothing is selected.
    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// Number of selected ids.
    pub fn len(&self) -> usize {
        self.lines.len()
    }

    /// The selected ids in file order.
    pub fn iter(&self) -> impl Iterator<Item = LineId> + '_ {
        self.lines.iter().copied()
    }

    /// This selection plus the lines git needs alongside it at the end of a file that lacks a
    /// final newline.
    ///
    /// A line marked `\ No newline at end of file` must stay its side's last line. When a
    /// selection would put another line after it (for example staging lines added after a
    /// last line that had no newline, or half of the `-last` / `+last` pair that only adds
    /// the newline), its partner is added: the old last line's removal when staging, the
    /// re-added lines when unstaging or discarding. [`selection_patch`] applies this itself;
    /// views call it to show the extra lines as selected.
    #[must_use]
    pub fn with_eof_partners(&self, file: &FileDiff, mode: PatchMode) -> LineSelection {
        let mut selection = self.clone();
        for (hunk_index, hunk) in file.hunks().iter().enumerate() {
            for line in eof_partners(hunk, hunk_index, self, mode) {
                selection.insert(LineId {
                    hunk: hunk_index,
                    line,
                });
            }
        }
        selection
    }
}

impl FromIterator<LineId> for LineSelection {
    fn from_iter<I: IntoIterator<Item = LineId>>(iter: I) -> LineSelection {
        LineSelection {
            lines: iter.into_iter().collect(),
        }
    }
}

impl Extend<LineId> for LineSelection {
    fn extend<I: IntoIterator<Item = LineId>>(&mut self, iter: I) {
        self.lines.extend(iter);
    }
}

fn changed_lines(file: &FileDiff) -> impl Iterator<Item = LineId> + '_ {
    file.hunks().iter().enumerate().flat_map(|(hunk, h)| {
        h.lines
            .iter()
            .enumerate()
            .filter(|(_, line)| line.kind.is_change())
            .map(move |(line, _)| LineId { hunk, line })
    })
}

/// How one line appears in the generated patch.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Emit {
    Context,
    Added,
    Removed,
    Dropped,
}

fn emit(kind: LineKind, selected: bool, mode: PatchMode) -> Emit {
    let staging = mode == PatchMode::Stage;
    match (kind, selected) {
        (LineKind::Added, true) => Emit::Added,
        (LineKind::Removed, true) => Emit::Removed,
        (LineKind::Added, false) if staging => Emit::Dropped,
        (LineKind::Removed, false) if !staging => Emit::Dropped,
        // Context stays; the remaining unselected changes are neutralised into context.
        (LineKind::Context, _) | (LineKind::Added | LineKind::Removed, false) => Emit::Context,
    }
}

/// The unselected lines that must join the selection so that no line marked "no newline at
/// end of file" is followed by another line on the same side of the patch.
///
/// Only one side can go wrong: the side the patch changes relative to the diff (the new side
/// when staging, the old side otherwise); the other side is the diff's own and already valid.
/// The lines that can leave that side by being selected are the unselected `-` lines when
/// staging (they would turn into context) and the unselected `+` lines otherwise.
fn eof_partners(
    hunk: &Hunk,
    hunk_index: usize,
    selection: &LineSelection,
    mode: PatchMode,
) -> Vec<usize> {
    let mut partners = Vec::new();
    if !hunk.lines.iter().any(|line| line.no_newline_at_eof) {
        return partners;
    }
    // The lines on the changing side, in order, each with whether it can leave that side.
    let mut side = hunk
        .lines
        .iter()
        .enumerate()
        .filter_map(|(index, line)| {
            let selected = selection.contains(LineId {
                hunk: hunk_index,
                line: index,
            });
            match emit(line.kind, selected, mode) {
                Emit::Context => Some((index, line, line.kind.is_change())),
                Emit::Added if mode == PatchMode::Stage => Some((index, line, false)),
                Emit::Removed if mode != PatchMode::Stage => Some((index, line, false)),
                _ => None,
            }
        })
        .peekable();
    while let Some((index, line, can_leave)) = side.next() {
        if !line.no_newline_at_eof || side.peek().is_none() {
            continue;
        }
        if can_leave {
            partners.push(index);
            continue;
        }
        // It stays, so every line after it that can leave has to.
        partners.extend(
            side.by_ref()
                .filter(|&(_, _, can_leave)| can_leave)
                .map(|(index, _, _)| index),
        );
    }
    partners
}

/// Builds the patch that stages, unstages or discards the selected lines of `file`.
///
/// Returns `None` when the selection holds no changed line of the file, and for content that
/// has no lines to select: binary and unparsed files, and files without a path (bare hunks
/// whose caller has not set the paths). The selection is first completed with
/// [`LineSelection::with_eof_partners`].
///
/// The patch carries content only; mode changes are staged with the whole file. Its headers
/// follow what the patch does:
///
/// - Staging part of a deletion (or unstaging part of an addition) leaves the file in place,
///   so the patch is a modification. Staging an addition or unstaging a deletion keeps the
///   `new file` / `deleted file` header, which is what partial staging of an intent-to-add
///   file needs.
/// - Staging keeps a rename or copy header, because the old content lives at the old path.
///   Unstaging and discarding patch the new path in place: line selections move lines, never
///   the rename.
///
/// With every changed line selected the patch reproduces the diff's content changes exactly;
/// applying it to the diff's old side yields its new side.
pub fn selection_patch(
    file: &FileDiff,
    selection: &LineSelection,
    mode: PatchMode,
) -> Option<Vec<u8>> {
    let Content::Text(hunks) = &file.content else {
        return None;
    };
    let selection = selection.with_eof_partners(file, mode);

    let mut body = Vec::new();
    let mut offset: i64 = 0;
    let mut old_total = 0u64;
    let mut new_total = 0u64;
    for (hunk_index, hunk) in hunks.iter().enumerate() {
        let lines: Vec<(Emit, &Line)> = hunk
            .lines
            .iter()
            .enumerate()
            .map(|(index, line)| {
                let id = LineId {
                    hunk: hunk_index,
                    line: index,
                };
                (emit(line.kind, selection.contains(id), mode), line)
            })
            .collect();
        if !lines
            .iter()
            .any(|(emit, _)| matches!(emit, Emit::Added | Emit::Removed))
        {
            continue;
        }
        let old_count = count(&lines, |emit| matches!(emit, Emit::Context | Emit::Removed));
        let new_count = count(&lines, |emit| matches!(emit, Emit::Context | Emit::Added));
        old_total += old_count;
        new_total += new_count;

        // The side the diff fixes keeps its position; the other side shifts by the size
        // changes of the hunks emitted before this one.
        let (old_start, new_start) = match mode {
            PatchMode::Stage => {
                let before = lines_before(hunk.old.start, old_count);
                let other = shifted(before, offset);
                offset +=
                    i64::try_from(new_count).unwrap_or(0) - i64::try_from(old_count).unwrap_or(0);
                (start(before, old_count), start(other, new_count))
            }
            PatchMode::Unstage | PatchMode::Discard => {
                let before = lines_before(hunk.new.start, new_count);
                let other = shifted(before, offset);
                offset +=
                    i64::try_from(old_count).unwrap_or(0) - i64::try_from(new_count).unwrap_or(0);
                (start(other, old_count), start(before, new_count))
            }
        };
        body.extend_from_slice(
            format!("@@ -{old_start},{old_count} +{new_start},{new_count} @@").as_bytes(),
        );
        if !hunk.section.is_empty() {
            body.push(b' ');
            body.extend_from_slice(&hunk.section);
        }
        body.push(b'\n');
        for (emit, line) in lines {
            let marker = match emit {
                Emit::Context => b' ',
                Emit::Added => b'+',
                Emit::Removed => b'-',
                Emit::Dropped => continue,
            };
            body.push(marker);
            body.extend_from_slice(&line.text);
            body.push(b'\n');
            if line.no_newline_at_eof {
                body.extend_from_slice(b"\\ No newline at end of file\n");
            }
        }
    }
    if body.is_empty() {
        return None;
    }

    let mut patch = file_header(file, mode, old_total == 0, new_total == 0)?;
    patch.extend_from_slice(&body);
    Some(patch)
}

fn count(lines: &[(Emit, &Line)], on_side: impl Fn(Emit) -> bool) -> u64 {
    let matched = lines.iter().filter(|(emit, _)| on_side(*emit)).count();
    u64::try_from(matched).unwrap_or(u64::MAX)
}

/// Lines before a hunk on one side: unified diff headers name the first line of a non-empty
/// range but the line before an empty one.
fn lines_before(start: u32, count: u64) -> u64 {
    if count == 0 {
        u64::from(start)
    } else {
        u64::from(start.saturating_sub(1))
    }
}

fn shifted(before: u64, offset: i64) -> u64 {
    before.saturating_add_signed(offset)
}

fn start(before: u64, count: u64) -> u64 {
    if count == 0 { before } else { before + 1 }
}

/// The header kinds a selection patch can have.
enum Header<'a> {
    New {
        path: &'a BStr,
        mode: Mode,
    },
    Deleted {
        path: &'a BStr,
        mode: Mode,
    },
    Moved {
        old: &'a BStr,
        new: &'a BStr,
        copy: bool,
        similarity: Option<u8>,
    },
    Modified {
        old: &'a BStr,
        new: &'a BStr,
    },
}

fn file_header(
    file: &FileDiff,
    mode: PatchMode,
    old_empty: bool,
    new_empty: bool,
) -> Option<Vec<u8>> {
    let old_path = file.old_path.as_ref().map(BStr::new);
    let new_path = file.new_path.as_ref().map(BStr::new);
    let staging = mode == PatchMode::Stage;
    let header = match file.status {
        FileStatus::Added if old_empty => Header::New {
            path: new_path?,
            mode: file.new_mode.unwrap_or(Mode::REGULAR),
        },
        FileStatus::Deleted if new_empty => Header::Deleted {
            path: old_path?,
            mode: file.old_mode.unwrap_or(Mode::REGULAR),
        },
        FileStatus::Renamed | FileStatus::Copied if staging => Header::Moved {
            old: old_path?,
            new: new_path?,
            copy: file.status == FileStatus::Copied,
            similarity: file.similarity,
        },
        FileStatus::Deleted => Header::Modified {
            old: old_path?,
            new: old_path?,
        },
        FileStatus::Added | FileStatus::Renamed | FileStatus::Copied => Header::Modified {
            old: new_path?,
            new: new_path?,
        },
        FileStatus::Modified => Header::Modified {
            old: old_path.or(new_path)?,
            new: new_path.or(old_path)?,
        },
    };

    let mut out = Vec::new();
    let (minus, plus) = match header {
        Header::New { path, mode } => {
            git_line(&mut out, path, path);
            out.extend_from_slice(format!("new file mode {mode}\n").as_bytes());
            (None, Some(path))
        }
        Header::Deleted { path, mode } => {
            git_line(&mut out, path, path);
            out.extend_from_slice(format!("deleted file mode {mode}\n").as_bytes());
            (Some(path), None)
        }
        Header::Moved {
            old,
            new,
            copy,
            similarity,
        } => {
            git_line(&mut out, old, new);
            if let Some(similarity) = similarity {
                out.extend_from_slice(format!("similarity index {similarity}%\n").as_bytes());
            }
            let verb: &[u8] = if copy { b"copy" } else { b"rename" };
            for (direction, path) in [(&b" from "[..], old), (&b" to "[..], new)] {
                out.extend_from_slice(verb);
                out.extend_from_slice(direction);
                push_quoted(&mut out, b"", path);
                out.push(b'\n');
            }
            (Some(old), Some(new))
        }
        Header::Modified { old, new } => {
            git_line(&mut out, old, new);
            (Some(old), Some(new))
        }
    };
    name_line(&mut out, b"--- ", b"a/", minus);
    name_line(&mut out, b"+++ ", b"b/", plus);
    Some(out)
}

fn git_line(out: &mut Vec<u8>, old: &BStr, new: &BStr) {
    out.extend_from_slice(b"diff --git ");
    push_quoted(out, b"a/", old);
    out.push(b' ');
    push_quoted(out, b"b/", new);
    out.push(b'\n');
}

/// Writes a `---`/`+++` line. Like git, a tab follows a name with a space, so readers that
/// stop at whitespace (traditional patch tools) still find the end of the name.
fn name_line(out: &mut Vec<u8>, lead: &[u8], prefix: &[u8], path: Option<&BStr>) {
    out.extend_from_slice(lead);
    match path {
        Some(path) => {
            push_quoted(out, prefix, path);
            if path.contains(&b' ') {
                out.push(b'\t');
            }
        }
        None => out.extend_from_slice(b"/dev/null"),
    }
    out.push(b'\n');
}
