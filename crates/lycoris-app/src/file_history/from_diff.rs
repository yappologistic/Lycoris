//! "Blame this line" and "Line history" in a diff's menu: which file, commit and lines a
//! diff's cursor or selection means.
//!
//! A commit's diff (or a range's) names lines of the file as it is at that commit: its new
//! side. A working-copy diff (unstaged or staged changes) has no commit of its own, so the
//! entries look at `HEAD` and take the old side's line numbers, which are `HEAD`'s for
//! staged changes and near enough for unstaged ones. Other diffs (an untracked file, a
//! conflict, a stash) get no entries: there is no committed line to ask about.

use std::ops::RangeInclusive;

use bstr::BString;
use lycoris_diff::{FileStatus, LineId};
use lycoris_git::Oid;
use lycoris_ui::{DiffView, Menu, MenuEntry};

use crate::diff_pane::{DiffFile, DiffSource};

/// The lines of a committed file that a diff's menu acts on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LineTarget {
    /// The file as it is named at `at`.
    pub(crate) path: BString,
    /// The commit, or `None` for `HEAD`.
    pub(crate) at: Option<Oid>,
    /// The lines, 1-based, both ends included.
    pub(crate) lines: RangeInclusive<u32>,
}

impl LineTarget {
    /// What `file`, shown in `view`, offers: the selected lines, else the line under the
    /// cursor, else the first changed line.
    pub(crate) fn of(file: &DiffFile, view: &DiffView) -> Option<LineTarget> {
        let (at, new_side) = match file.source {
            DiffSource::Commit(oid) | DiffSource::Range { to: oid, .. } => (Some(oid), true),
            DiffSource::Unstaged | DiffSource::Staged => (None, false),
            DiffSource::Untracked(_)
            | DiffSource::Conflict(_)
            | DiffSource::Stash(_)
            | DiffSource::StashUntracked(_) => return None,
        };
        let diff = view.file()?;
        // The side asked about must hold the file at all.
        let absent = if new_side {
            FileStatus::Deleted
        } else {
            FileStatus::Added
        };
        if diff.status == absent {
            return None;
        }
        let number = |id: LineId| {
            let line = diff.hunks().get(id.hunk)?.lines.get(id.line)?;
            if new_side {
                line.new_line.or(line.old_line)
            } else {
                line.old_line.or(line.new_line)
            }
        };
        let selected = view.selection().iter().filter_map(number);
        let (first, last) = selected.fold((u32::MAX, 0), |(first, last), line| {
            (first.min(line), last.max(line))
        });
        let lines = if first <= last {
            first..=last
        } else {
            let line = view.cursor_line().and_then(number).or_else(|| {
                let hunk = diff.hunks().first()?;
                let range = if new_side { hunk.new } else { hunk.old };
                Some(range.start.max(1))
            })?;
            line..=line
        };
        let path = match (&file.old_path, new_side) {
            (Some(old), false) => old.clone(),
            _ => file.path.clone(),
        };
        Some(LineTarget { path, at, lines })
    }

    /// Appends "Blame this line" and "Line history" to `menu`.
    pub(crate) fn add_to(self, menu: Menu) -> Menu {
        let blamed = self.clone();
        menu.entry(MenuEntry::new("Blame this line", move |_, cx| {
            let line = *blamed.lines.start() as usize;
            crate::blame::open(blamed.path.clone(), blamed.at, Some(line), cx);
        }))
        .entry(MenuEntry::new("Line history", move |_, cx| {
            super::open_lines(self.path.clone(), self.at, self.lines.clone(), cx);
        }))
    }
}
