//! Working tree status: what changed between `HEAD`, the index and the working directory.

use std::collections::BTreeMap;

use bstr::{BString, ByteSlice as _};
use gix::status::index_worktree::Item as WorktreeItem;
use gix::status::plumbing::index_as_worktree::{Change as WorktreeChange, Conflict, EntryStatus};

use crate::{GitError, Interrupt, Oid, Repository};

mod porcelain;

/// The status of a working tree: one entry per changed path, sorted by path.
///
/// It matches `git status --porcelain=v2 --untracked-files=all`: untracked files are listed
/// one by one (the UI collapses directories), ignored files are left out, renames are
/// detected between `HEAD` and the index as `status.renames` configures, and submodules are
/// inspected as their `ignore` setting asks.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    /// Changed paths, sorted by path.
    pub entries: Vec<StatusEntry>,
    /// Facts worth acting on that do not change the entries.
    pub warnings: Vec<StatusWarning>,
}

/// One changed path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusEntry {
    /// The path relative to the working directory root, `/`-separated. An untracked nested
    /// repository ends in `/` (git cannot list inside it).
    pub path: BString,
    /// The change from `HEAD` to the index (staged), if any.
    pub index: Option<Change>,
    /// The staged blob: the object id of the path's index entry when [`StatusEntry::index`]
    /// leaves one (added, modified, renamed, copied, type changed); `None` without a staged
    /// change, for a staged deletion and for a conflict. Two statuses with the same id staged
    /// the same content: a different one means the index was rewritten in between (a hunk
    /// staged or unstaged).
    pub index_oid: Option<Oid>,
    /// The change from the index to the working directory (unstaged), if any.
    pub worktree: Option<Change>,
    /// For an index rename or copy, the source path.
    pub renamed_from: Option<BString>,
    /// Set for an unmerged path; `index` and `worktree` are then `None`.
    pub conflict: Option<ConflictKind>,
    /// Set when the path is a submodule, with what changed inside it.
    pub submodule: Option<SubmoduleChanges>,
}

impl StatusEntry {
    /// Whether the change is entirely staged: something in the index, nothing left in the
    /// working directory and no conflict. Drives the checkbox in simple staging mode.
    pub fn is_fully_staged(&self) -> bool {
        self.index.is_some() && self.worktree.is_none() && self.conflict.is_none()
    }
}

/// The kind of a change on one side of the index.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Change {
    /// A new path (in the index: newly staged; in the worktree: intent-to-add, `git add -N`).
    Added,
    /// Content or the executable bit changed.
    Modified,
    /// The path was removed.
    Deleted,
    /// Renamed from [`StatusEntry::renamed_from`] (index side only).
    Renamed,
    /// Copied from [`StatusEntry::renamed_from`] (index side only, when copy detection is on).
    Copied,
    /// The kind changed: file, symlink or submodule.
    TypeChanged,
    /// Not tracked at all (worktree side only).
    Untracked,
}

/// The seven kinds of unmerged paths, as `git status` names them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ConflictKind {
    /// `DD`: deleted on both sides.
    BothDeleted,
    /// `AU`: added by us only.
    AddedByUs,
    /// `UD`: modified by us, deleted by them.
    DeletedByThem,
    /// `UA`: added by them only.
    AddedByThem,
    /// `DU`: deleted by us, modified by them.
    DeletedByUs,
    /// `AA`: added on both sides with different content.
    BothAdded,
    /// `UU`: modified on both sides.
    BothModified,
}

/// What changed inside a submodule's working tree (porcelain v2 `S<c><m><u>`). All false for a
/// submodule whose only change is staged in the superproject.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct SubmoduleChanges {
    /// The checked-out commit differs from the one recorded in the index.
    pub commit_changed: bool,
    /// Tracked content is modified (or staged) inside the submodule.
    pub modified: bool,
    /// The submodule has untracked files.
    pub untracked: bool,
}

/// Something status noticed that is not a change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusWarning {
    /// This many index entries have outdated stat data (typical after a checkout). Reads stay
    /// correct but slower until git refreshes the index (`git update-index --refresh`), which
    /// Lycoris never does implicitly from a read.
    StaleIndexStat {
        /// Entries whose content matched but whose stat data did not.
        entries: usize,
    },
}

impl Repository {
    /// The untracked directories git reports as wholly new, each with a trailing `/`: `git
    /// ls-files --others --exclude-standard --directory --no-empty-directory`. A directory
    /// is listed when nothing below it is tracked or ignored-only, so the changes list can
    /// show it as one row. Directories holding only ignored files are left out.
    ///
    /// A background read; `interrupt` stops it. Blocks.
    pub fn untracked_directories(&self, interrupt: &Interrupt) -> Result<Vec<BString>, GitError> {
        let output = self
            .git()
            .args([
                "ls-files",
                "-z",
                "--others",
                "--exclude-standard",
                "--directory",
                "--no-empty-directory",
            ])
            .background_read()
            .run(interrupt)?
            .ensure_success()?;
        // Untracked files outside such directories are listed too, without the slash.
        Ok(output
            .stdout
            .split(|&byte| byte == 0)
            .filter(|entry| entry.ends_with(b"/"))
            .map(BString::from)
            .collect())
    }

    /// Computes the status (gix, in parallel). Never writes the index.
    ///
    /// With `HEAD` on a branch that cannot be decoded the status is asked of git instead
    /// (one process, no optional locks): there are no commits yet as far as git can tell.
    ///
    /// Cancelled with [`GitError::Cancelled`] when `interrupt` is set.
    #[tracing::instrument(skip_all, fields(repo = %self.work_dir().display()))]
    pub fn status(&self, interrupt: &Interrupt) -> Result<Status, GitError> {
        let repo = self.gix();
        // `HEAD` on a branch whose file cannot be decoded (empty, garbled): `git status` says
        // "No commits yet" and compares the index with nothing, while gix refuses to start
        // (see the `porcelain` module). A branch naming a missing object stays an error, as
        // it is fatal for git too.
        if repo.head().is_err() && crate::refs::current_branch(&repo).is_some() {
            return self.status_from_git(interrupt);
        }
        let mut iter = repo
            .status(gix::progress::Discard)
            .map_err(|error| GitError::gix("cannot start status", error))?
            .untracked_files(gix::status::UntrackedFiles::Files)
            .index_worktree_rewrites(None)
            .index_worktree_submodules(gix::status::Submodule::AsConfigured { check_dirty: false })
            .should_interrupt_owned(interrupt.flag().clone())
            .into_iter(None)
            .map_err(|error| GitError::gix("cannot start status", error))?;

        let mut entries: BTreeMap<BString, EntryState> = BTreeMap::new();
        for item in iter.by_ref() {
            let item = item.map_err(|error| {
                if interrupt.is_interrupted() {
                    GitError::Cancelled {
                        what: "status".to_owned(),
                    }
                } else {
                    GitError::gix("cannot compute status", error)
                }
            })?;
            match item {
                gix::status::Item::TreeIndex(change) => add_index_change(&mut entries, &change),
                gix::status::Item::IndexWorktree(item) => add_worktree_item(&mut entries, item),
            }
        }
        if interrupt.is_interrupted() {
            return Err(GitError::Cancelled {
                what: "status".to_owned(),
            });
        }
        // Racily clean entries (written in the same second as the index) are re-read until the
        // next index write by any git command; only genuinely outdated stat data is reported.
        let stale_stat = iter.into_outcome().map_or(0, |outcome| {
            let tracked = &outcome.index_worktree.tracked_file_modification;
            tracked.entries_to_update.saturating_sub(tracked.racy_clean)
        });

        let entries = entries
            .into_iter()
            .filter_map(|(path, state)| {
                let mut entry = StatusEntry {
                    path,
                    index: state.index,
                    index_oid: state.index_oid,
                    worktree: state.worktree,
                    renamed_from: state.renamed_from,
                    conflict: state.conflict,
                    submodule: state.submodule,
                };
                if entry.conflict.is_some() {
                    entry.index = None;
                    entry.index_oid = None;
                    entry.worktree = None;
                    entry.renamed_from = None;
                }
                (entry.index.is_some() || entry.worktree.is_some() || entry.conflict.is_some())
                    .then_some(entry)
            })
            .collect();
        let warnings = if stale_stat > 0 {
            vec![StatusWarning::StaleIndexStat {
                entries: stale_stat,
            }]
        } else {
            Vec::new()
        };
        Ok(Status { entries, warnings })
    }
}

/// Accumulated state for one path while building [`Status`] (avoids duplicating the path
/// `BString` in both the map key and value, and skips allocating on lookup hits).
#[derive(Default)]
struct EntryState {
    index: Option<Change>,
    index_oid: Option<Oid>,
    worktree: Option<Change>,
    renamed_from: Option<BString>,
    conflict: Option<ConflictKind>,
    submodule: Option<SubmoduleChanges>,
}

fn with_entry(
    entries: &mut BTreeMap<BString, EntryState>,
    path: &[u8],
    update: impl FnOnce(&mut EntryState),
) {
    if let Some(existing) = entries.get_mut(path.as_bstr()) {
        update(existing);
    } else {
        let mut state = EntryState::default();
        update(&mut state);
        entries.insert(BString::from(path), state);
    }
}

/// Records a `HEAD` → index change.
fn add_index_change(
    entries: &mut BTreeMap<BString, EntryState>,
    change: &gix::diff::index::Change,
) {
    use gix::diff::index::ChangeRef;
    let (path, kind, is_submodule, source) = match change {
        ChangeRef::Addition {
            location,
            entry_mode,
            ..
        } => (location, Change::Added, entry_mode.is_submodule(), None),
        ChangeRef::Deletion {
            location,
            entry_mode,
            ..
        } => (location, Change::Deleted, entry_mode.is_submodule(), None),
        ChangeRef::Modification {
            location,
            previous_entry_mode,
            entry_mode,
            ..
        } => {
            let kind = if kind_of(*previous_entry_mode) == kind_of(*entry_mode) {
                Change::Modified
            } else {
                Change::TypeChanged
            };
            let submodule = previous_entry_mode.is_submodule() || entry_mode.is_submodule();
            (location, kind, submodule, None)
        }
        ChangeRef::Rewrite {
            source_location,
            location,
            entry_mode,
            copy,
            ..
        } => {
            let kind = if *copy {
                Change::Copied
            } else {
                Change::Renamed
            };
            (
                location,
                kind,
                entry_mode.is_submodule(),
                Some(source_location),
            )
        }
    };
    // The index side's id: every change but a deletion leaves an entry in the index.
    let staged = match change {
        ChangeRef::Addition { id, .. }
        | ChangeRef::Modification { id, .. }
        | ChangeRef::Rewrite { id, .. } => Some(Oid::from(id.as_ref().to_owned())),
        ChangeRef::Deletion { .. } => None,
    };
    with_entry(entries, path, |entry| {
        entry.index = Some(kind);
        entry.index_oid = staged;
        entry.renamed_from = source.map(|source| BString::from(source.as_ref()));
        if is_submodule {
            entry.submodule.get_or_insert_default();
        }
    });
}

/// Records an index → worktree item.
fn add_worktree_item(entries: &mut BTreeMap<BString, EntryState>, item: WorktreeItem) {
    match item {
        WorktreeItem::Modification {
            rela_path,
            status,
            entry: index_entry,
            ..
        } => {
            let is_submodule = index_entry.mode.is_submodule();
            let (worktree, conflict, submodule) = match status {
                // Stat data is outdated but the content is unchanged: not a change.
                EntryStatus::NeedsUpdate(_) => return,
                EntryStatus::Conflict { summary, .. } => (None, Some(conflict_kind(summary)), None),
                EntryStatus::IntentToAdd => (Some(Change::Added), None, None),
                EntryStatus::Change(change) => match change {
                    WorktreeChange::Removed => (Some(Change::Deleted), None, None),
                    WorktreeChange::Type { .. } => (Some(Change::TypeChanged), None, None),
                    WorktreeChange::Modification { .. } => (Some(Change::Modified), None, None),
                    WorktreeChange::SubmoduleModification(status) => (
                        Some(Change::Modified),
                        None,
                        Some(submodule_changes(&status)),
                    ),
                },
            };
            with_entry(entries, &rela_path, |entry| {
                if worktree.is_some() {
                    entry.worktree = worktree;
                }
                if conflict.is_some() {
                    entry.conflict = conflict;
                }
                if let Some(changes) = submodule {
                    entry.submodule = Some(changes);
                } else if is_submodule {
                    entry.submodule.get_or_insert_default();
                }
            });
        }
        WorktreeItem::DirectoryContents {
            entry: dir_entry, ..
        } => {
            if dir_entry.status != gix::dir::entry::Status::Untracked {
                return;
            }
            let mut path = dir_entry.rela_path;
            // A nested repository (or a collapsed directory) is shown as the directory itself.
            if matches!(
                dir_entry.disk_kind,
                Some(gix::dir::entry::Kind::Directory | gix::dir::entry::Kind::Repository)
            ) {
                path.push(b'/');
            }
            if let Some(existing) = entries.get_mut(path.as_bstr()) {
                existing.worktree = Some(Change::Untracked);
            } else {
                entries.insert(
                    path,
                    EntryState {
                        worktree: Some(Change::Untracked),
                        ..EntryState::default()
                    },
                );
            }
        }
        // Worktree rename tracking is off (as in `git status`), so rewrites are never emitted.
        WorktreeItem::Rewrite { .. } => {
            debug_assert!(false, "index-worktree rewrites are disabled");
        }
    }
}

/// The coarse kind of an index entry mode, for telling a modification from a type change.
#[derive(PartialEq, Eq)]
enum EntryKind {
    File,
    Symlink,
    Submodule,
    Other,
}

fn kind_of(mode: gix::index::entry::Mode) -> EntryKind {
    use gix::index::entry::Mode;
    if mode == Mode::FILE || mode == Mode::FILE_EXECUTABLE {
        EntryKind::File
    } else if mode == Mode::SYMLINK {
        EntryKind::Symlink
    } else if mode == Mode::COMMIT {
        EntryKind::Submodule
    } else {
        EntryKind::Other
    }
}

fn conflict_kind(conflict: Conflict) -> ConflictKind {
    match conflict {
        Conflict::BothDeleted => ConflictKind::BothDeleted,
        Conflict::AddedByUs => ConflictKind::AddedByUs,
        Conflict::DeletedByThem => ConflictKind::DeletedByThem,
        Conflict::AddedByThem => ConflictKind::AddedByThem,
        Conflict::DeletedByUs => ConflictKind::DeletedByUs,
        Conflict::BothAdded => ConflictKind::BothAdded,
        Conflict::BothModified => ConflictKind::BothModified,
    }
}

fn submodule_changes(status: &gix::submodule::Status) -> SubmoduleChanges {
    let mut changes = SubmoduleChanges {
        commit_changed: status.checked_out_head_id != status.index_id,
        ..SubmoduleChanges::default()
    };
    for item in status.changes.iter().flatten() {
        match item {
            gix::status::Item::TreeIndex(_) => changes.modified = true,
            gix::status::Item::IndexWorktree(WorktreeItem::DirectoryContents { entry, .. }) => {
                if entry.status == gix::dir::entry::Status::Untracked {
                    changes.untracked = true;
                }
            }
            gix::status::Item::IndexWorktree(WorktreeItem::Modification { status, .. }) => {
                if !matches!(status, EntryStatus::NeedsUpdate(_)) {
                    changes.modified = true;
                }
            }
            gix::status::Item::IndexWorktree(WorktreeItem::Rewrite { .. }) => {
                changes.modified = true;
            }
        }
    }
    changes
}
