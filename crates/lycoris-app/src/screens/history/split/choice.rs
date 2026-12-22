//! What of a commit goes into the first half of a split: one [`SplitFile`] per file of the
//! commit, each wholly in, out, or in with some of its lines. Pure data; the sheet draws it.

use std::collections::HashSet;
use std::sync::Arc;

use bstr::BString;
use lycoris_diff::{
    Content, FileDiff, FileStatus, LineId, LineKind, LineSelection, PatchMode, selection_patch,
};
use lycoris_git::{ChangedFile, SplitPart};
use lycoris_ui::CheckState;

/// How much of one file goes into the first commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Choice {
    /// Nothing: the whole file is the second commit's.
    Nothing,
    /// The whole change, mode and rename included.
    All,
    /// These lines of this diff of the file.
    Lines {
        /// The diff the lines were picked in, which their patch is built from.
        diff: Arc<FileDiff>,
        /// Some, but not all, of its changed lines.
        lines: LineSelection,
    },
}

/// One file of the commit being split.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SplitFile {
    /// The path before the commit; `None` when it added the file.
    pub(crate) old_path: Option<BString>,
    /// The path after the commit; `None` when it deleted the file.
    pub(crate) new_path: Option<BString>,
    /// What happened to the file.
    pub(crate) status: FileStatus,
    /// The file became another kind of thing (a symlink, say): git shows that as a deletion
    /// and an addition under one path, which only make sense together.
    pub(crate) whole_only: bool,
    /// What of it goes first.
    pub(crate) choice: Choice,
}

/// The files of a commit, nothing chosen yet. The two entries of a file that changed its
/// type become one that can only be taken whole.
pub(crate) fn split_files(files: Vec<ChangedFile>) -> Vec<SplitFile> {
    let mut rows: Vec<SplitFile> = Vec::with_capacity(files.len());
    for file in files {
        if let Some(previous) = rows.last_mut()
            && previous.status == FileStatus::Deleted
            && file.status == FileStatus::Added
            && previous.old_path == file.new_path
        {
            previous.new_path = file.new_path;
            previous.status = FileStatus::Modified;
            previous.whole_only = true;
            continue;
        }
        rows.push(SplitFile {
            old_path: file.old_path,
            new_path: file.new_path,
            status: file.status,
            whole_only: false,
            choice: Choice::Nothing,
        });
    }
    rows
}

impl SplitFile {
    /// The path the row shows: the new one, or the old one of a deleted file.
    pub(crate) fn path(&self) -> BString {
        self.new_path
            .clone()
            .or_else(|| self.old_path.clone())
            .unwrap_or_default()
    }

    /// The old path when it is another one (a rename).
    pub(crate) fn renamed_from(&self) -> Option<BString> {
        self.old_path
            .clone()
            .filter(|old| self.new_path.as_ref().is_some_and(|new| new != old))
    }

    /// The row's checkbox.
    pub(crate) fn check(&self) -> CheckState {
        match self.choice {
            Choice::Nothing => CheckState::Unchecked,
            Choice::All => CheckState::Checked,
            Choice::Lines { .. } => CheckState::Mixed,
        }
    }

    /// Puts the whole file in, or takes it out when it is wholly in.
    pub(crate) fn toggle(&mut self) {
        self.choice = match self.choice {
            Choice::All => Choice::Nothing,
            Choice::Nothing | Choice::Lines { .. } => Choice::All,
        };
    }

    /// Takes over the lines the user picked in `diff`: none and all of them are the whole
    /// file out and in.
    pub(crate) fn pick(&mut self, diff: &Arc<FileDiff>, lines: &LineSelection) {
        self.choice = if lines.is_empty() {
            Choice::Nothing
        } else if lines.len() == LineSelection::all(diff).len() {
            Choice::All
        } else {
            Choice::Lines {
                diff: Arc::clone(diff),
                lines: lines.clone(),
            }
        };
    }

    /// The lines to show as picked in `diff`, which may show another amount of context than
    /// the diff they were picked in.
    pub(crate) fn lines_in(&self, diff: &FileDiff) -> LineSelection {
        match &self.choice {
            Choice::Nothing => LineSelection::new(),
            Choice::All => LineSelection::all(diff),
            Choice::Lines { diff: from, lines } => carried(from, lines, diff),
        }
    }

    /// What of this file goes into the first commit; `None` for nothing.
    fn part(&self) -> Option<SplitPart> {
        match &self.choice {
            Choice::Nothing => None,
            Choice::All => Some(SplitPart::File {
                old_path: self.old_path.clone(),
                new_path: self.new_path.clone(),
            }),
            Choice::Lines { diff, lines } => selection_patch(diff, lines, PatchMode::Stage)
                .map(|patch| SplitPart::Lines { patch }),
        }
    }
}

/// `lines` of `from` as the same lines of `to`, another diff of the same change. A changed
/// line is known by its side and its number there.
fn carried(from: &FileDiff, lines: &LineSelection, to: &FileDiff) -> LineSelection {
    type Key = (LineKind, Option<u32>, Option<u32>);
    let keys: HashSet<Key> = lines
        .iter()
        .filter_map(|id| from.hunks().get(id.hunk)?.lines.get(id.line))
        .map(|line| (line.kind, line.old_line, line.new_line))
        .collect();
    let Content::Text(hunks) = &to.content else {
        return LineSelection::new();
    };
    hunks
        .iter()
        .enumerate()
        .flat_map(|(hunk, h)| {
            h.lines
                .iter()
                .enumerate()
                .map(move |(line, l)| (LineId { hunk, line }, l))
        })
        .filter(|(_, line)| {
            line.kind.is_change() && keys.contains(&(line.kind, line.old_line, line.new_line))
        })
        .map(|(id, _)| id)
        .collect()
}

/// What goes into the first commit.
pub(crate) fn parts(files: &[SplitFile]) -> Vec<SplitPart> {
    files.iter().filter_map(SplitFile::part).collect()
}

/// Which half the choice leaves empty.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EmptyHalf {
    /// Nothing is chosen.
    First,
    /// Everything is chosen.
    Second,
}

/// The half that would be empty, if one would.
pub(crate) fn empty_half(files: &[SplitFile]) -> Option<EmptyHalf> {
    if files.iter().all(|file| file.choice == Choice::Nothing) {
        Some(EmptyHalf::First)
    } else if files.iter().all(|file| file.choice == Choice::All) {
        Some(EmptyHalf::Second)
    } else {
        None
    }
}

/// How many files each half touches; a file with some lines chosen is in both.
pub(crate) fn file_counts(files: &[SplitFile]) -> (usize, usize) {
    let first = files
        .iter()
        .filter(|file| file.choice != Choice::Nothing)
        .count();
    let second = files
        .iter()
        .filter(|file| file.choice != Choice::All)
        .count();
    (first, second)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn changed(old: Option<&str>, new: Option<&str>, status: FileStatus) -> ChangedFile {
        ChangedFile {
            old_path: old.map(BString::from),
            new_path: new.map(BString::from),
            status,
            similarity: None,
        }
    }

    fn diff(context: &str) -> Arc<FileDiff> {
        let text = format!("diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n{context}");
        Arc::new(lycoris_diff::parse(text.as_bytes()).files.remove(0))
    }

    #[test]
    fn a_type_change_is_one_file_that_goes_whole() {
        let files = split_files(vec![
            changed(Some("link"), None, FileStatus::Deleted),
            changed(None, Some("link"), FileStatus::Added),
            changed(Some("x"), None, FileStatus::Deleted),
            changed(None, Some("y"), FileStatus::Added),
        ]);
        let shape: Vec<_> = files
            .iter()
            .map(|file| (file.path().to_string(), file.status, file.whole_only))
            .collect();
        assert_eq!(
            shape,
            [
                ("link".to_owned(), FileStatus::Modified, true),
                ("x".to_owned(), FileStatus::Deleted, false),
                ("y".to_owned(), FileStatus::Added, false),
            ]
        );
    }

    #[test]
    fn picked_lines_survive_a_reload_with_other_context() {
        let short = diff("@@ -2 +2 @@\n-b\n+B\n@@ -4 +4 @@\n-d\n+D\n");
        let long = diff("@@ -1,4 +1,4 @@\n a\n-b\n+B\n c\n-d\n+D\n");
        let mut files = split_files(vec![changed(
            Some("a.txt"),
            Some("a.txt"),
            FileStatus::Modified,
        )]);
        let file = files.first_mut().unwrap();
        file.pick(&short, &LineSelection::hunk(&short, 1));
        assert_eq!(file.check(), CheckState::Mixed);
        let lines: Vec<_> = file
            .lines_in(&long)
            .iter()
            .map(|id| long.hunks()[id.hunk].lines[id.line].text.to_string())
            .collect();
        assert_eq!(lines, ["d", "D"]);

        file.pick(&long, &LineSelection::all(&long));
        assert_eq!(file.choice, Choice::All);
        file.pick(&long, &LineSelection::new());
        assert_eq!(file.choice, Choice::Nothing);
    }

    #[test]
    fn a_half_is_empty_only_when_nothing_or_everything_is_chosen() {
        let mut files = split_files(vec![
            changed(None, Some("a"), FileStatus::Added),
            changed(None, Some("b"), FileStatus::Added),
        ]);
        assert_eq!(empty_half(&files), Some(EmptyHalf::First));
        files[0].toggle();
        assert_eq!(empty_half(&files), None);
        assert_eq!(file_counts(&files), (1, 1));
        files[1].toggle();
        assert_eq!(empty_half(&files), Some(EmptyHalf::Second));
        assert_eq!(parts(&files).len(), 2);
    }
}
