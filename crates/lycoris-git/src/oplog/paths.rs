//! Reading and writing back the index and working-tree state of individual paths.
//!
//! [`Repository::path_states`] reads what the index holds for each path (every stage) and
//! what the working tree holds (a file's raw bytes, a symlink's target, a directory, or
//! nothing). A file without unstaged changes is recorded as [`WorktreeState::MatchesIndex`]
//! instead of copying its bytes, so undo restores it through git's own checkout (filters
//! such as LFS apply) and large unchanged files never land in the object database.
//! [`Repository::restore_paths`] writes such states back: the index through
//! `git update-index --index-info`, raw files directly, index-matching files through
//! `git checkout-index`.
//!
//! A stage action is about the index alone: [`Repository::index_states`] reads only the
//! entries and marks the file [`WorktreeState::Unrecorded`], and writing such a state back
//! leaves the file alone. A file that a sparse checkout leaves out is
//! [`WorktreeState::LeftOut`], and one that the index hides from git (`--skip-worktree`,
//! `--assume-unchanged`) is read whatever the status says.
//!
//! A path below a file (`a.txt/x.txt` while `a.txt` is a file) holds nothing: it reads as
//! [`WorktreeState::Missing`]. Writing states back copes with a file and a directory having
//! swapped places: removals go first and prune the directories they empty, and a recorded
//! file standing where a recorded path needs its parent directory is removed (it is written
//! back itself, or was captured by whoever runs the restore).

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::io::ErrorKind;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;

use bstr::{BStr, BString, ByteSlice};
use gix::index::entry::Flags;

use super::{IndexEntry, PathState, WorktreeState};
use crate::index::nul_joined;
use crate::many_paths::DistinctPaths;
use crate::many_paths::TreeEntry;
use crate::sparse_index::FoldedFolders;
use crate::{GitError, Interrupt, Oid, Repository, Status, StatusEntry};

/// Git's mode for a regular file, an executable file, a symbolic link and a submodule.
pub(crate) const MODE_FILE: u32 = 0o100_644;
pub(crate) const MODE_EXECUTABLE: u32 = 0o100_755;
pub(crate) const MODE_SYMLINK: u32 = 0o120_000;
pub(crate) const MODE_GITLINK: u32 = 0o160_000;

/// Whether working-tree content read for a state is written to the object database.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Store {
    /// Write blobs: the state is a "before" that undo must be able to restore.
    Write,
    /// Only compute ids: the state is compared, never restored from.
    HashOnly,
}

/// The paths an operation on `requested` affects: for a directory (or an untracked nested
/// repository listed with a trailing `/`), every changed path below it; otherwise the
/// requested path itself; plus the source of every rename among them. Order of first
/// appearance, no duplicates.
pub(crate) fn expand_paths(requested: &[BString], status: &Status) -> Vec<BString> {
    let mut paths = DistinctPaths::default();
    // The entries at each path and below it, by their position in the status.
    let mut covered: HashMap<&BStr, Vec<usize>> = requested
        .iter()
        .map(|path| (path.trim_end_with(|c| c == '/').as_bstr(), Vec::new()))
        .collect();
    for (at, entry) in status.entries.iter().enumerate() {
        let path = entry.path.trim_end_with(|c| c == '/').as_bstr();
        for candidate in self_and_parents(path) {
            if let Some(entries) = covered.get_mut(candidate) {
                entries.push(at);
            }
        }
    }
    for path in requested {
        let trimmed = path.trim_end_with(|c| c == '/').as_bstr();
        // Taken: asking for the same path again adds nothing.
        let Some(entries) = covered.remove(trimmed) else {
            continue;
        };
        if entries.is_empty() {
            paths.push(trimmed);
        }
        for entry in entries.iter().filter_map(|&at| status.entries.get(at)) {
            paths.push(entry.path.trim_end_with(|c| c == '/').as_bstr());
            if let Some(from) = &entry.renamed_from {
                paths.push(from.as_bstr());
            }
        }
    }
    paths.into_vec()
}

/// `path` and every directory it is in, the working directory itself left out.
pub(crate) fn self_and_parents(path: &BStr) -> impl Iterator<Item = &BStr> {
    std::iter::successors(Some(path), |path| {
        let at = path.rfind_byte(b'/')?;
        path.get(..at).map(ByteSlice::as_bstr)
    })
}

/// Every path with a staged, unstaged or untracked change, rename sources included.
pub(crate) fn changed_paths(status: &Status) -> Vec<BString> {
    let mut paths = DistinctPaths::default();
    for entry in &status.entries {
        paths.push(entry.path.trim_end_with(|c| c == '/').as_bstr());
        if let Some(from) = &entry.renamed_from {
            paths.push(from.as_bstr());
        }
    }
    paths.into_vec()
}

impl Repository {
    /// The index and working-tree state of each path, in order. `status` must be current: it
    /// tells which files have unstaged changes.
    pub(crate) fn path_states(
        &self,
        paths: &[BString],
        status: &Status,
        store: Store,
    ) -> Result<Vec<PathState>, GitError> {
        let index = self.read_index()?;
        let changed: HashMap<&BStr, &StatusEntry> = status
            .entries
            .iter()
            .map(|entry| (entry.path.trim_end_with(|c| c == '/').as_bstr(), entry))
            .collect();
        let repo = self.gix();
        let mut folded = FoldedFolders::new(&repo, &index);
        let sparse = self.is_sparse_checkout();
        paths
            .iter()
            .map(|path| {
                let entries = index_entries(&index, &mut folded, path.as_bstr())?;
                let status = changed.get(path.as_bstr());
                let unchanged =
                    status.is_none_or(|entry| entry.worktree.is_none() && entry.conflict.is_none());
                let worktree =
                    if sparse && unchanged && is_plain(&entries) && self.is_gone(path.as_bstr()) {
                        WorktreeState::LeftOut
                    } else {
                        // The status passes over a file that git was told not to look at.
                        let hidden = index
                            .entry_by_path(path.as_bstr())
                            .is_none_or(|entry| entry.flags.intersects(HIDDEN));
                        self.worktree_state(&repo, path.as_bstr(), &entries, status, hidden, store)?
                    };
                Ok(PathState {
                    index: entries,
                    worktree,
                })
            })
            .collect()
    }

    /// What the index holds for each path, in order, and nothing of the working tree
    /// ([`WorktreeState::Unrecorded`]): the states of a stage action. One read of the index
    /// file; no `git status`, no git process.
    pub(crate) fn index_states(&self, paths: &[BString]) -> Result<Vec<PathState>, GitError> {
        let index = self.read_index()?;
        let repo = self.gix();
        let mut folded = FoldedFolders::new(&repo, &index);
        paths
            .iter()
            .map(|path| {
                Ok(PathState {
                    index: index_entries(&index, &mut folded, path.as_bstr())?,
                    worktree: WorktreeState::Unrecorded,
                })
            })
            .collect()
    }

    /// Writes `states` back: index entries first, then removals, then files.
    ///
    /// Raw content is written as stored (no filters), with the executable bit; files that
    /// matched the index are checked out from the restored index; directories are left alone,
    /// except an empty one where a file goes; a file that was not recorded
    /// ([`WorktreeState::Unrecorded`]) is left exactly as it is. A removal also removes the directories it
    /// leaves empty. Only paths in `states` are ever removed to make room (module docs).
    ///
    /// A file that a sparse checkout leaves out is taken off the disk, and its entry says so
    /// again, or git would count the file as deleted. When its folder has been chosen since, it
    /// is checked out. An entry that hides its file from git now keeps doing so.
    pub(crate) fn restore_paths(&self, states: &[(BString, PathState)]) -> Result<(), GitError> {
        if states.is_empty() {
            return Ok(());
        }
        let left_out = self.left_out(states)?;
        let left_out: HashSet<&BStr> = left_out.iter().map(|path| path.as_bstr()).collect();
        let (mut skipped, mut assumed) = (Vec::new(), Vec::new());
        let sparse = self.is_sparse_checkout();
        let index = self.read_index()?;
        let repo = self.gix();
        let mut folded = FoldedFolders::new(&repo, &index);
        for (path, _) in states.iter().filter(|(_, state)| is_plain(&state.index)) {
            let flags = match index.entry_by_path(path.as_bstr()) {
                Some(entry) => entry.flags,
                None if folded.get(path.as_bstr())?.is_some() => Flags::SKIP_WORKTREE,
                None => continue,
            };
            // In a sparse checkout most of these have no file, which is another matter.
            if flags.contains(Flags::SKIP_WORKTREE)
                && !left_out.contains(path.as_bstr())
                && !(sparse && self.is_gone(path.as_bstr()))
            {
                skipped.push(path.clone());
            }
            if flags.contains(Flags::ASSUME_VALID) {
                assumed.push(path.clone());
            }
        }
        let mut index_info = Vec::new();
        for (path, state) in states {
            // A mode-0 record removes every stage of the path; the entries follow.
            index_info.extend_from_slice(b"0 0000000000000000000000000000000000000000\t");
            index_info.extend_from_slice(path);
            index_info.push(0);
            for entry in &state.index {
                index_info.extend_from_slice(
                    format!("{:o} {} {}\t", entry.mode, entry.oid, entry.stage).as_bytes(),
                );
                index_info.extend_from_slice(path);
                index_info.push(0);
            }
        }
        self.git()
            .args(["update-index", "-z", "--index-info"])
            .stdin(index_info)
            .run(&Interrupt::new())?
            .ensure_success()?;
        // Before anything that can fail: until then these files count as deleted.
        let marked: Vec<BString> = left_out.iter().map(|&path| path.to_owned()).collect();
        self.update_entries("--skip-worktree", &marked)?;
        // `git checkout-index` passes over a file with the mark, so these wait, but not for
        // success.
        let written = self.write_files(states, &left_out);
        self.update_entries("--skip-worktree", &skipped)?;
        self.update_entries("--assume-unchanged", &assumed)?;
        written?;
        // The entries written above carry no stat data.
        self.refresh_index()
    }

    /// The part of [`restore_paths`](Self::restore_paths) that is about the disk; the index has
    /// the entries already.
    fn write_files(
        &self,
        states: &[(BString, PathState)],
        left_out: &HashSet<&BStr>,
    ) -> Result<(), GitError> {
        let repo = self.gix();
        let restored: HashSet<&BStr> = states.iter().map(|(path, _)| path.as_bstr()).collect();
        for (path, state) in states {
            if state.worktree == WorktreeState::Missing
                || state.worktree == WorktreeState::LeftOut && left_out.contains(path.as_bstr())
            {
                let existed = !self.is_behind_link(path.as_bstr())
                    && std::fs::symlink_metadata(self.worktree_path(path.as_bstr()))
                        .is_ok_and(|metadata| !metadata.is_dir());
                self.remove_file(path.as_bstr())?;
                if existed {
                    self.prune_empty_parents(path.as_bstr());
                }
            }
        }
        let mut from_index = Vec::new();
        for (path, state) in states {
            match state.worktree {
                WorktreeState::Missing | WorktreeState::Directory | WorktreeState::Unrecorded => {}
                WorktreeState::File { mode, oid } => {
                    self.make_room(path.as_bstr(), &restored)?;
                    self.write_file(&repo, path.as_bstr(), mode, oid)?;
                }
                WorktreeState::LeftOut
                    if left_out.contains(path.as_bstr())
                        || state.index.iter().any(|entry| entry.mode == MODE_GITLINK) => {}
                WorktreeState::MatchesIndex | WorktreeState::LeftOut => {
                    self.make_room(path.as_bstr(), &restored)?;
                    from_index.push(path.clone());
                }
            }
        }
        if !from_index.is_empty() {
            self.check_out_list(&from_index)?;
        }
        Ok(())
    }

    /// What `before` cannot be written to `path` over: a file or link where a folder goes, or
    /// a file in a folder that stands at `path`. `None` when there is nothing, or when it is in
    /// `recorded`, whose state now is known and can be brought back.
    ///
    /// `git checkout-index --force` would remove it.
    pub(crate) fn in_the_way(
        &self,
        path: &BStr,
        before: &PathState,
        recorded: &HashSet<&BStr>,
    ) -> Result<Option<BString>, GitError> {
        let writes = match before.worktree {
            WorktreeState::File { .. } | WorktreeState::MatchesIndex => true,
            // Behind a link to a folder is a file that is not at `path`.
            WorktreeState::Missing | WorktreeState::LeftOut if !self.is_gone(path) => false,
            _ => return Ok(None),
        };
        let kind = |path: &BStr| {
            std::fs::symlink_metadata(self.worktree_path(path))
                .ok()
                .map(|metadata| metadata.is_dir())
        };
        let parent = self_and_parents(path)
            .skip(1)
            .find(|parent| kind(parent) == Some(false) && !recorded.contains(parent));
        if let Some(parent) = parent {
            return Ok(Some(parent.to_owned()));
        }
        if !writes || kind(path) != Some(true) {
            return Ok(None);
        }
        if let Some(file) = self.first_file_not_in(path, recorded)? {
            return Ok(Some(file));
        }
        // Folders that the removal of the recorded files empties go with them; one that is
        // empty now is the user's.
        let mut folders = vec![path.to_owned()];
        while let Some(folder) = folders.pop() {
            let absolute = self.worktree_path(folder.as_bstr());
            let failed = |source| GitError::ReadFile {
                path: absolute.clone(),
                source,
            };
            let mut empty = true;
            for entry in std::fs::read_dir(&absolute).map_err(failed)? {
                let entry = entry.map_err(failed)?;
                empty = false;
                if entry.file_type().map_err(failed)?.is_dir() {
                    let mut child = folder.clone();
                    child.push(b'/');
                    child.extend_from_slice(entry.file_name().as_bytes());
                    folders.push(child);
                }
            }
            if empty && folder != path {
                return Ok(Some(folder));
            }
        }
        Ok(None)
    }

    /// The files of `states` that a sparse checkout is to leave out: outside the chosen folders,
    /// and left out when they were recorded or, where only the index was, not on disk now.
    fn left_out(&self, states: &[(BString, PathState)]) -> Result<Vec<BString>, GitError> {
        let absent: Vec<BString> = states
            .iter()
            .filter(|(path, state)| {
                is_plain(&state.index)
                    && match state.worktree {
                        WorktreeState::LeftOut => true,
                        WorktreeState::Unrecorded => self.is_gone(path.as_bstr()),
                        _ => false,
                    }
            })
            .map(|(path, _)| path.clone())
            .collect();
        self.outside(absent)
    }

    /// `git update-index <option>` for the index entries of `paths`.
    pub(crate) fn update_entries(&self, option: &str, paths: &[BString]) -> Result<(), GitError> {
        if paths.is_empty() {
            return Ok(());
        }
        self.git()
            .args(["update-index", option, "-z", "--stdin"])
            .stdin(nul_joined(paths))
            .run(&Interrupt::new())?
            .ensure_success()?;
        Ok(())
    }

    /// Whether nothing is on disk at `path`.
    pub(crate) fn is_gone(&self, path: &BStr) -> bool {
        std::fs::symlink_metadata(self.worktree_path(path)).is_err_and(|error| is_absent(&error))
    }

    /// The absolute path of `path` (relative to the working directory).
    pub(crate) fn worktree_path(&self, path: &BStr) -> PathBuf {
        self.work_dir().join(OsStr::from_bytes(path))
    }

    /// Whether a link stands in the place of a folder above `path`. As for git, nothing is at
    /// `path` then: what is found there is a file of the folder the link leads to, which can
    /// be outside the repository.
    fn is_behind_link(&self, path: &BStr) -> bool {
        self_and_parents(path).skip(1).any(|parent| {
            std::fs::symlink_metadata(self.worktree_path(parent))
                .is_ok_and(|metadata| metadata.is_symlink())
        })
    }

    /// Deletes the file or symbolic link at `path`, if any. A directory there is left alone;
    /// a path below a file or a link holds nothing to delete.
    pub(crate) fn remove_file(&self, path: &BStr) -> Result<(), GitError> {
        if self.is_behind_link(path) {
            return Ok(());
        }
        let absolute = self.worktree_path(path);
        match std::fs::symlink_metadata(&absolute) {
            Ok(metadata) if metadata.is_dir() => Ok(()),
            Ok(_) => std::fs::remove_file(&absolute).map_err(|source| GitError::WriteFile {
                path: absolute,
                source,
            }),
            Err(error) if is_absent(&error) => Ok(()),
            Err(source) => Err(GitError::WriteFile {
                path: absolute,
                source,
            }),
        }
    }

    /// Removes the directories above `path` that are empty, up to the working directory.
    /// Best effort: a directory that cannot be removed simply stays.
    fn prune_empty_parents(&self, path: &BStr) {
        let mut absolute = self.worktree_path(path);
        while absolute.pop() && absolute != self.work_dir() && absolute.starts_with(self.work_dir())
        {
            // `remove_dir` removes only an empty directory.
            if std::fs::remove_dir(&absolute).is_err() {
                break;
            }
        }
    }

    /// Makes room to write `path`: an empty directory at `path` itself is removed, and so is a
    /// file or symbolic link standing where one of its parent directories goes, when that
    /// file is one of `restored` (never anything else).
    fn make_room(&self, path: &BStr, restored: &HashSet<&BStr>) -> Result<(), GitError> {
        let mut ancestor = BString::default();
        let components: Vec<&[u8]> = path.split_str("/").collect();
        for component in components.iter().take(components.len().saturating_sub(1)) {
            if !ancestor.is_empty() {
                ancestor.push(b'/');
            }
            ancestor.extend_from_slice(component);
            let at = self.worktree_path(ancestor.as_bstr());
            let in_the_way =
                std::fs::symlink_metadata(&at).is_ok_and(|metadata| !metadata.is_dir());
            if in_the_way && !restored.contains(ancestor.as_bstr()) {
                return Err(GitError::WriteFile {
                    path: at,
                    source: ErrorKind::NotADirectory.into(),
                });
            }
            if in_the_way {
                std::fs::remove_file(&at).map_err(|source| GitError::WriteFile {
                    path: at.clone(),
                    source,
                })?;
            }
        }
        // After the parents: through a link among them this would be another folder.
        let absolute = self.worktree_path(path);
        if std::fs::symlink_metadata(&absolute).is_ok_and(|metadata| metadata.is_dir()) {
            std::fs::remove_dir(&absolute).map_err(|source| GitError::WriteFile {
                path: absolute,
                source,
            })?;
        }
        Ok(())
    }

    /// The current index, read fresh from disk (empty when there is no index file yet).
    pub(crate) fn read_index(&self) -> Result<gix::index::File, GitError> {
        let repo = self.gix();
        if !repo.index_path().exists() {
            return Ok(gix::index::File::from_state(
                gix::index::State::new(repo.object_hash()),
                repo.index_path(),
            ));
        }
        repo.open_index()
            .map_err(|error| GitError::gix("cannot read the index", error))
    }

    fn worktree_state(
        &self,
        repo: &gix::Repository,
        path: &BStr,
        entries: &[IndexEntry],
        status: Option<&&StatusEntry>,
        hidden: bool,
        store: Store,
    ) -> Result<WorktreeState, GitError> {
        if entries.iter().any(|entry| entry.mode == MODE_GITLINK) {
            let exists = self.worktree_path(path).is_dir();
            return Ok(if exists {
                WorktreeState::Directory
            } else {
                WorktreeState::Missing
            });
        }
        let conflicted = entries.iter().any(|entry| entry.stage != 0);
        let staged = entries.iter().any(|entry| entry.stage == 0);
        // Intent-to-add entries (`worktree == Added`) hold no content, so the file itself is
        // the only copy.
        let unstaged =
            status.is_some_and(|entry| entry.worktree.is_some() || entry.conflict.is_some());
        if staged && !conflicted && !unstaged && !hidden {
            return Ok(WorktreeState::MatchesIndex);
        }
        let absolute = self.worktree_path(path);
        let metadata = match std::fs::symlink_metadata(&absolute) {
            Ok(_) if self.is_behind_link(path) => return Ok(WorktreeState::Missing),
            Ok(metadata) => metadata,
            Err(error) if is_absent(&error) => return Ok(WorktreeState::Missing),
            Err(source) => {
                return Err(GitError::ReadFile {
                    path: absolute,
                    source,
                });
            }
        };
        let read_error = |source| GitError::ReadFile {
            path: absolute.clone(),
            source,
        };
        let (mode, bytes) = if metadata.is_dir() {
            return Ok(WorktreeState::Directory);
        } else if metadata.is_symlink() {
            let target = std::fs::read_link(&absolute).map_err(read_error)?;
            (MODE_SYMLINK, target.into_os_string().into_encoded_bytes())
        } else if !metadata.is_file() {
            // Reading a named pipe waits until someone writes to it.
            return Err(GitError::Refused {
                reason: format!(
                    "Can't keep {path} for undo: it is not an ordinary file. Move it away first."
                ),
            });
        } else {
            let executable = metadata.permissions().mode() & 0o100 != 0;
            let bytes = std::fs::read(&absolute).map_err(read_error)?;
            (
                if executable {
                    MODE_EXECUTABLE
                } else {
                    MODE_FILE
                },
                bytes,
            )
        };
        let oid = match store {
            Store::Write => repo
                .write_blob(&bytes)
                .map_err(|error| GitError::gix(format!("cannot store {path}"), error))?
                .detach(),
            Store::HashOnly => {
                gix::objs::compute_hash(repo.object_hash(), gix::objs::Kind::Blob, &bytes)
                    .map_err(|error| GitError::gix(format!("cannot hash {path}"), error))?
            }
        };
        let oid = Oid::from(oid);
        // A hidden file may be unchanged all the same.
        let as_staged = matches!(
            entries,
            [entry] if entry.stage == 0 && (entry.mode, entry.oid) == (mode, oid)
        );
        Ok(if as_staged && !unstaged {
            WorktreeState::MatchesIndex
        } else {
            WorktreeState::File { mode, oid }
        })
    }

    /// Replaces whatever file is at `path` with the blob `oid`, as a regular file (with the
    /// executable bit for `MODE_EXECUTABLE`) or a symbolic link.
    fn write_file(
        &self,
        repo: &gix::Repository,
        path: &BStr,
        mode: u32,
        oid: Oid,
    ) -> Result<(), GitError> {
        let blob = repo.find_blob(gix::ObjectId::from(oid)).map_err(|error| {
            GitError::gix(format!("cannot read the saved content of {path}"), error)
        })?;
        let absolute = self.worktree_path(path);
        let write_error = |source| GitError::WriteFile {
            path: absolute.clone(),
            source,
        };
        self.remove_file(path)?;
        if let Some(parent) = absolute.parent() {
            std::fs::create_dir_all(parent).map_err(write_error)?;
        }
        if mode == MODE_SYMLINK {
            return std::os::unix::fs::symlink(OsStr::from_bytes(&blob.data), &absolute)
                .map_err(write_error);
        }
        std::fs::write(&absolute, &blob.data).map_err(write_error)?;
        if mode == MODE_EXECUTABLE {
            let mut permissions = std::fs::metadata(&absolute)
                .map_err(write_error)?
                .permissions();
            // Execute wherever read is allowed, which is how git honours the umask.
            let bits = permissions.mode();
            permissions.set_mode(bits | ((bits & 0o444) >> 2));
            std::fs::set_permissions(&absolute, permissions).map_err(write_error)?;
        }
        Ok(())
    }
}

/// Whether `error` means nothing is at a path: it does not exist, or one of its parents is
/// a file (`ENOTDIR`).
pub(crate) fn is_absent(error: &std::io::Error) -> bool {
    matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory)
}

/// The marks of an index entry whose file git is told not to look at.
const HIDDEN: Flags = Flags::SKIP_WORKTREE.union(Flags::ASSUME_VALID);

/// Whether `entries` is one file without a conflict.
fn is_plain(entries: &[IndexEntry]) -> bool {
    matches!(entries, [entry] if entry.stage == 0)
}

/// Every index entry for exactly `path`, in stage order; for a file in a folder the index
/// holds as one entry, the one it would have.
fn index_entries(
    index: &gix::index::File,
    folded: &mut FoldedFolders<'_>,
    path: &BStr,
) -> Result<Vec<IndexEntry>, GitError> {
    let Some(range) = index.entry_range(path) else {
        let entry = folded.get(path)?.map(|TreeEntry { mode, oid }| IndexEntry {
            mode,
            oid,
            stage: 0,
        });
        return Ok(entry.into_iter().collect());
    };
    Ok(index
        .entries()
        .get(range)
        .unwrap_or_default()
        .iter()
        .map(index_entry)
        .collect())
}

/// What the oplog records of one entry of the index: its mode, object and stage.
pub(crate) fn index_entry(entry: &gix::index::Entry) -> IndexEntry {
    IndexEntry {
        mode: entry.mode.bits(),
        oid: entry.id.into(),
        stage: u8::try_from(entry.stage_raw()).unwrap_or(0),
    }
}
