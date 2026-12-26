//! Throwing away changes, always snapshotting first.
//!
//! Before anything is touched, the current index entries and file content of every affected
//! path are recorded ([`Snapshot::Path`], content as blob objects), so a discard can always be
//! undone, even outside the oplog. Untracked directories that are repositories of their own
//! and submodule contents are never deleted.
//!
//! A tracked file whose place a directory took (`a.txt` deleted, `a.txt/` created) is
//! restored only when every file in that directory is among the paths discarded, and so
//! recorded: those files are deleted first, then the emptied directories, then the file comes
//! back. A directory holding anything else (an ignored file, a nested repository, a file the
//! discard does not cover) is never emptied: the whole discard is refused
//! ([`GitError::Refused`]) before anything is touched, because `git restore` would delete those
//! files with no way back. The same goes for a file or link that took the place of a folder
//! (`d` where `d/f` was): it is among the paths discarded, or the discard is refused.

use std::collections::HashSet;
use std::os::unix::ffi::OsStrExt as _;

use bstr::{BStr, BString, ByteSlice as _};
use gix::index::entry::Flags;

use crate::many_paths::TreeEntries;
use crate::oplog::paths::{MODE_GITLINK, Store, changed_paths, expand_paths};
use crate::sparse_index::UNFOLDED;
use crate::{
    Change, GitError, Interrupt, PatchTarget, PathSnapshot, PathState, Repository, Snapshot,
    WorktreeState,
};

/// What [`Repository::discard`] throws away.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Discard {
    /// Every change to these paths, staged and unstaged: tracked files return to `HEAD`,
    /// files new in the index are removed from it and deleted, untracked files are deleted.
    /// A directory stands for every changed path below it; a staged rename's source is
    /// restored with its destination. Paths without changes (ignored files among them) are
    /// left alone.
    Paths(Vec<BString>),
    /// Only the unstaged changes of these paths: files return to their staged content and
    /// untracked files are deleted; the index is untouched. Conflicted paths and paths
    /// without changes are skipped. A file added with `git add -N` (intent-to-add) holds
    /// nothing in the index, so all of it is unstaged: it is deleted like an untracked file
    /// and its placeholder leaves the index (`git restore` would write the placeholder's
    /// empty content over the file and keep listing it as new).
    Unstaged(Vec<BString>),
    /// Some lines of one file: `patch` (from `lycoris_diff::selection_patch` with
    /// `PatchMode::Discard`) is applied in reverse to the working tree.
    Patch {
        /// The file the patch changes.
        path: BString,
        /// The patch.
        patch: Vec<u8>,
    },
    /// Every change in the repository, untracked files included (ignored files are kept).
    All,
}

impl Repository {
    /// Discards changes as `what` says and returns the snapshots taken just before, one
    /// [`Snapshot::Path`] per affected path (the same ones [`CaptureScope::discard`]
    /// records, so a caller that captured first may ignore them).
    ///
    /// Destructive: the write queue records [`OpKind::Discard`] first.
    ///
    /// [`CaptureScope::discard`]: crate::CaptureScope::discard
    /// [`OpKind::Discard`]: crate::OpKind::Discard
    #[tracing::instrument(skip_all)]
    pub fn discard(&self, what: &Discard) -> Result<Vec<Snapshot>, GitError> {
        let status = self.status(&Interrupt::new())?;
        let paths = match what {
            Discard::Paths(paths) | Discard::Unstaged(paths) => {
                // Only paths git reports as changed are touched: a requested path without
                // changes (an ignored file, a name outside the working tree) is left alone
                // rather than deleted as "not in HEAD".
                let changed: HashSet<BString> = changed_paths(&status).into_iter().collect();
                expand_paths(paths, &status)
                    .into_iter()
                    .filter(|path| changed.contains(path))
                    .collect()
            }
            Discard::Patch { path, .. } => vec![path.clone()],
            Discard::All => changed_paths(&status),
        };
        let states = self.path_states(&paths, &status, Store::Write)?;
        let snapshots: Vec<Snapshot> = paths
            .iter()
            .zip(&states)
            .map(|(path, before)| {
                Snapshot::Path(PathSnapshot {
                    path: path.clone(),
                    before: before.clone(),
                    after: None,
                })
            })
            .collect();

        match what {
            Discard::Patch { patch, .. } => {
                self.apply_patch(patch, PatchTarget::WorktreeReverse)?;
            }
            Discard::Paths(_) | Discard::All => self.discard_to_head(&paths, &states)?,
            Discard::Unstaged(_) => {
                let intent_to_add: HashSet<&BStr> = status
                    .entries
                    .iter()
                    .filter(|entry| entry.worktree == Some(Change::Added))
                    .map(|entry| entry.path.as_bstr())
                    .collect();
                let only_staged: HashSet<&BStr> = status
                    .entries
                    .iter()
                    .filter(|entry| entry.worktree.is_none() && entry.conflict.is_none())
                    .map(|entry| entry.path.as_bstr())
                    .collect();
                let mut to_index = Vec::new();
                let mut placeholders = Vec::new();
                let mut delete = Vec::new();
                let mut in_the_way = Vec::new();
                for (path, state) in paths.iter().zip(&states) {
                    let staged = state.index.iter().any(|entry| entry.stage == 0);
                    let conflicted = state.index.iter().any(|entry| entry.stage != 0);
                    if conflicted {
                        continue;
                    }
                    if state.worktree == WorktreeState::Directory {
                        if staged && !holds_submodule(state) {
                            in_the_way.push(path.clone());
                            to_index.push(path.clone());
                        }
                        continue;
                    }
                    if intent_to_add.contains(path.as_bstr()) {
                        placeholders.push(path.clone());
                    } else if staged {
                        if state.worktree != WorktreeState::MatchesIndex
                            && !only_staged.contains(path.as_bstr())
                        {
                            to_index.push(path.clone());
                        }
                    } else if state.index.is_empty() {
                        delete.push(path.clone());
                    }
                }
                if !in_the_way.is_empty() {
                    // The status calls a placeholder with a folder in its place deleted.
                    let index = self.read_index()?;
                    let (empty, content) = to_index.into_iter().partition(|path: &BString| {
                        index
                            .entry_by_path(path.as_bstr())
                            .is_some_and(|entry| entry.flags.contains(Flags::INTENT_TO_ADD))
                    });
                    to_index = content;
                    placeholders.extend::<Vec<BString>>(empty);
                }
                self.refuse_kept_files(&in_the_way, &delete)?;
                self.refuse_lost_files(&to_index, &paths)?;
                for path in &delete {
                    self.remove_file(path.as_ref())?;
                }
                for path in &in_the_way {
                    self.remove_empty_directories(path.as_bstr())?;
                }
                let submodules = states.iter().any(holds_submodule);
                if !placeholders.is_empty() {
                    self.with_pathspecs(
                        [
                            "rm",
                            "--cached",
                            "--sparse",
                            "--force",
                            "--quiet",
                            "--ignore-unmatch",
                        ],
                        &placeholders,
                    )
                    .run(&Interrupt::new())?
                    .ensure_success()?;
                    for path in &placeholders {
                        self.remove_file(path.as_ref())?;
                    }
                }
                if !submodules && self.may_check_out_list(to_index.len())? {
                    self.check_out_list(&to_index)?;
                    self.refresh_index()?;
                } else if !to_index.is_empty() {
                    let restore = ["restore", "--worktree"];
                    self.with_pathspecs(UNFOLDED.into_iter().chain(restore), &to_index)
                        .run(&Interrupt::new())?
                        .ensure_success()?;
                }
            }
        }
        Ok(snapshots)
    }

    /// Returns `paths` to `HEAD` in the index and the working tree; paths `HEAD` lacks are
    /// removed from both.
    fn discard_to_head(&self, paths: &[BString], states: &[PathState]) -> Result<(), GitError> {
        let repo = self.gix();
        let mut head = self.head_tree()?.map(|tree| TreeEntries::new(&repo, tree));
        let mut restore = Vec::new();
        let mut restored = Vec::new();
        let mut unindex = Vec::new();
        let mut delete = Vec::new();
        // Tracked files a directory replaced; the directory goes once its files are deleted.
        let mut in_the_way = Vec::new();
        for (path, state) in paths.iter().zip(states) {
            let in_head = match &mut head {
                Some(head) => head.get(path.as_bstr())?,
                None => None,
            };
            if let Some(entry) = in_head {
                // A submodule's folder is its own working tree, not a folder in a file's place:
                // `git restore` resets its pointer and never touches the files inside.
                if state.worktree == WorktreeState::Directory && !entry.is_submodule() {
                    in_the_way.push(path.clone());
                }
                restore.push(path.clone());
                restored.push(entry);
            } else {
                if !state.index.is_empty() {
                    unindex.push(path.clone());
                }
                if state.worktree != WorktreeState::Directory {
                    delete.push(path.clone());
                }
            }
        }
        self.refuse_kept_files(&in_the_way, &delete)?;
        self.refuse_lost_files(&restore, paths)?;
        // One list for both, so that few files go git's own way beside many.
        let plain = !states.iter().any(holds_submodule)
            && !restored
                .iter()
                .any(|entry| entry.is_directory() || entry.is_submodule());
        let listed = plain && self.may_check_out_list(restore.len().max(unindex.len()))?;
        if listed {
            self.write_index_list(unindex.iter().map(|path| (path, None)))?;
        } else if !unindex.is_empty() {
            // Forced: a new file edited after it was staged has other content in the index than
            // on disk, which git refuses to drop. Both are recorded, and only the index changes.
            self.with_pathspecs(
                [
                    "rm",
                    "--cached",
                    "--sparse",
                    "--force",
                    "--quiet",
                    "-r",
                    "--ignore-unmatch",
                ],
                &unindex,
            )
            .run(&Interrupt::new())?
            .ensure_success()?;
        }
        // Untracked files first: one may stand where a restored file's folder goes.
        for path in &delete {
            self.remove_file(path.as_ref())?;
        }
        for path in &in_the_way {
            self.remove_empty_directories(path.as_bstr())?;
        }
        if listed {
            self.restore_list(&restore, &restored)?;
            self.refresh_index()?;
        } else if !restore.is_empty() {
            let command = ["restore", "--source=HEAD", "--staged", "--worktree"];
            self.with_pathspecs(UNFOLDED.into_iter().chain(command), &restore)
                .run(&Interrupt::new())?
                .ensure_success()?;
        }
        Ok(())
    }

    /// Refuses, before anything is touched, when a directory that took the place of one of
    /// `in_the_way` holds anything but the files of `delete` (module docs).
    fn refuse_kept_files(
        &self,
        in_the_way: &[BString],
        delete: &[BString],
    ) -> Result<(), GitError> {
        let discarded: HashSet<&BStr> = delete.iter().map(|path| path.as_bstr()).collect();
        for path in in_the_way {
            if let Some(kept) = self.first_file_not_in(path.as_bstr(), &discarded)? {
                return Err(GitError::Refused {
                    reason: format!(
                        "Can't discard the changes to {path}: a folder took its place, and \
                         {kept} in it would be lost. Move the folder away first."
                    ),
                });
            }
        }
        Ok(())
    }

    /// Refuses, before anything is touched, when a file or link took the place of a folder of
    /// one of `restore` and is not among the paths discarded, `recorded` (module docs).
    fn refuse_lost_files(&self, restore: &[BString], recorded: &[BString]) -> Result<(), GitError> {
        let recorded: HashSet<&BStr> = recorded.iter().map(|path| path.as_bstr()).collect();
        let mut folders: HashSet<&BStr> = HashSet::new();
        for path in restore {
            for end in path.find_iter(b"/") {
                let folder = path.get(..end).unwrap_or_default().as_bstr();
                // It goes, and with a link everything that seems to be below it.
                if recorded.contains(folder) {
                    break;
                }
                if !folders.insert(folder) {
                    continue;
                }
                let found = std::fs::symlink_metadata(self.worktree_path(folder));
                if found.is_ok_and(|found| !found.is_dir()) {
                    return Err(GitError::Refused {
                        reason: format!(
                            "Can't discard the changes to {path}: {folder} took the place of \
                             its folder and would be lost. Move {folder} away first."
                        ),
                    });
                }
            }
        }
        Ok(())
    }

    /// The first file (or symlink, or anything not a directory) under the directory `path`
    /// that is not in `covered`, relative to the working directory; `None` when every file
    /// below is covered. Symbolic links are not followed.
    pub(crate) fn first_file_not_in(
        &self,
        path: &BStr,
        covered: &HashSet<&BStr>,
    ) -> Result<Option<BString>, GitError> {
        let mut pending = vec![BString::from(path)];
        while let Some(directory) = pending.pop() {
            let absolute = self.worktree_path(directory.as_bstr());
            let read_error = |source| GitError::ReadFile {
                path: absolute.clone(),
                source,
            };
            for entry in std::fs::read_dir(&absolute).map_err(read_error)? {
                let entry = entry.map_err(read_error)?;
                let mut child = directory.clone();
                child.push(b'/');
                child.extend_from_slice(entry.file_name().as_bytes());
                if entry.file_type().map_err(read_error)?.is_dir() {
                    pending.push(child);
                } else if !covered.contains(child.as_bstr()) {
                    return Ok(Some(child));
                }
            }
        }
        Ok(None)
    }

    /// Removes the directory `path` and the directories below it, all of which must be
    /// empty of files by now (a file left there fails the removal instead of being deleted).
    fn remove_empty_directories(&self, path: &BStr) -> Result<(), GitError> {
        let absolute = self.worktree_path(path);
        let write_error = |source| GitError::WriteFile {
            path: absolute.clone(),
            source,
        };
        let mut directories = vec![absolute.clone()];
        let mut index = 0;
        while let Some(directory) = directories.get(index).cloned() {
            index += 1;
            for entry in std::fs::read_dir(&directory).map_err(write_error)? {
                let entry = entry.map_err(write_error)?;
                if entry.file_type().map_err(write_error)?.is_dir() {
                    directories.push(entry.path());
                }
            }
        }
        // Deepest first; `remove_dir` refuses a directory that still holds anything.
        for directory in directories.iter().rev() {
            std::fs::remove_dir(directory).map_err(|source| GitError::WriteFile {
                path: directory.clone(),
                source,
            })?;
        }
        Ok(())
    }
}

/// Whether the index has a submodule at the path of `state`.
fn holds_submodule(state: &PathState) -> bool {
    state.index.iter().any(|entry| entry.mode == MODE_GITLINK)
}
