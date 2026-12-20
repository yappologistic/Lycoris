//! A commit's files, one directory at a time: what the Code screen's tree draws.
//!
//! Everything here is read in process through gix, straight from the object database, so it
//! works at any commit without touching the index or the working tree and without starting
//! git.
//!
//! - [`Repository::tree_entries`] decodes **one** tree object: the directory asked for and
//!   nothing below it. A file browser calls it when a folder is expanded, never for the
//!   whole tree, so opening the root of a repository with tens of thousands of files costs
//!   one small object read.
//! - [`Repository::tree_entry`] says what one path is (a file, a directory, a submodule),
//!   for opening a path someone named.
//! - [`Repository::tree_files`] walks the whole tree once and lists every file's path: the
//!   list "Go to file" matches against. It is the only read here that is proportional to the
//!   repository, so it takes an [`Interrupt`].
//!
//! Entries come back in git's own order and with git's modes and ids, exactly as `git
//! ls-tree` prints them; sorting for display (folders first) is the view's business.
//!
//! # Threading
//!
//! Blocking; run on a background executor.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Component, Path};

use bstr::{BStr, BString, ByteSlice as _};

use crate::{GitError, Interrupt, Oid, Repository};

/// What a tree entry is, from its mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TreeEntryKind {
    /// A directory (`040000`).
    Directory,
    /// A file (`100644`).
    File,
    /// A file with the executable bit (`100755`).
    Executable,
    /// A symbolic link (`120000`); its blob holds the target path.
    Symlink,
    /// A submodule (`160000`); its id names a commit of another repository.
    Submodule,
}

impl TreeEntryKind {
    /// Whether the entry holds file contents this repository has: a file, an executable or
    /// a symbolic link.
    pub fn is_blob(self) -> bool {
        matches!(
            self,
            TreeEntryKind::File | TreeEntryKind::Executable | TreeEntryKind::Symlink
        )
    }
}

/// One entry of a directory in a commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreeEntry {
    /// The entry's name inside its directory (no slash).
    pub name: BString,
    /// What it is.
    pub kind: TreeEntryKind,
    /// Its mode as stored in the tree, the number `git ls-tree` prints in octal (`0o100644`).
    /// Old repositories hold modes git no longer writes (`0o100664`); they are kept as they
    /// are, and [`TreeEntry::kind`] is git's reading of them.
    pub mode: u32,
    /// The entry's object: a blob, a tree, or a submodule's commit.
    pub oid: Oid,
}

impl Repository {
    /// The entries of directory `dir` in commit `commit`, in git's order (`git ls-tree
    /// <commit>:<dir>`). `dir` is relative to the repository's root, without a trailing
    /// slash; the empty path is the root.
    ///
    /// Reads that one tree object and nothing below it. A commit that does not exist, a
    /// path the commit does not have, a path that is not a directory there and a path that
    /// leaves the repository (absolute, or with `..`) are [`GitError::NotFound`]. Blocks.
    pub fn tree_entries(&self, commit: Oid, dir: &BStr) -> Result<Vec<TreeEntry>, GitError> {
        let repo = self.gix();
        let root = root_tree(&repo, commit)?;
        let tree = if dir.is_empty() {
            root
        } else {
            let entry = root
                .lookup_entry_by_path(inside(dir, commit)?)
                .map_err(|error| GitError::gix(format!("cannot look up {dir}"), error))?
                .filter(|entry| entry.mode().is_tree())
                .ok_or_else(|| not_found(dir, commit))?;
            repo.find_tree(entry.object_id())
                .map_err(|error| GitError::gix(format!("cannot read {dir}"), error))?
        };
        decode(&tree, dir)
    }

    /// What `path` is in commit `commit`, or `None` when the commit has no such path. The
    /// root (the empty path) is not an entry and gives `None`. A missing commit and a path
    /// that leaves the repository are [`GitError::NotFound`]. Blocks.
    pub fn tree_entry(&self, commit: Oid, path: &BStr) -> Result<Option<TreeEntry>, GitError> {
        if path.is_empty() {
            return Ok(None);
        }
        let repo = self.gix();
        let entry = root_tree(&repo, commit)?
            .lookup_entry_by_path(inside(path, commit)?)
            .map_err(|error| GitError::gix(format!("cannot look up {path}"), error))?;
        Ok(entry.map(|entry| {
            let mode = entry.mode();
            TreeEntry {
                name: entry.filename().to_owned(),
                kind: kind_of(mode),
                mode: u32::from(mode.value()),
                oid: Oid::from(entry.object_id()),
            }
        }))
    }

    /// The path of every file in commit `commit` (files, executables, symbolic links and
    /// submodules; never directories), in git's order: `git ls-tree -r --name-only
    /// <commit>`.
    ///
    /// Walks every tree of the commit once, so its cost grows with the repository: a
    /// background read that `interrupt` stops with [`GitError::Cancelled`]. Blocks.
    pub fn tree_files(&self, commit: Oid, interrupt: &Interrupt) -> Result<Vec<BString>, GitError> {
        let repo = self.gix();
        let root = root_tree(&repo, commit)?.id;
        let mut files = Vec::new();
        // Depth first, each directory read where it stands among its siblings: the order
        // `ls-tree -r` prints. An explicit stack, so a deep tree cannot exhaust the call
        // stack.
        let mut stack = vec![children(&repo, root, None)?.into_iter()];
        while let Some(siblings) = stack.last_mut() {
            let Some(child) = siblings.next() else {
                stack.pop();
                continue;
            };
            let Some(tree) = child.tree else {
                files.push(child.path);
                continue;
            };
            if interrupt.is_interrupted() {
                return Err(GitError::Cancelled {
                    what: "listing the files of a commit".to_owned(),
                });
            }
            stack.push(children(&repo, tree, Some(child.path.as_bstr()))?.into_iter());
        }
        Ok(files)
    }
}

/// An entry met while listing every file: its full path, and its tree when it is a
/// directory.
struct Child {
    path: BString,
    tree: Option<gix::ObjectId>,
}

/// The entries of tree `id`, the directory `dir` (`None` for the root), with full paths.
fn children(
    repo: &gix::Repository,
    id: gix::ObjectId,
    dir: Option<&BStr>,
) -> Result<Vec<Child>, GitError> {
    let name = dir.unwrap_or_default();
    let tree = repo
        .find_tree(id)
        .map_err(|error| GitError::gix(format!("cannot read the tree of {name:?}"), error))?;
    let decoded = tree
        .decode()
        .map_err(|error| GitError::gix(format!("cannot decode the tree of {name:?}"), error))?;
    Ok(decoded
        .entries
        .iter()
        .map(|entry| {
            let mut path = BString::default();
            if let Some(dir) = dir {
                path.extend_from_slice(dir);
                path.push(b'/');
            }
            path.extend_from_slice(entry.filename);
            Child {
                path,
                tree: entry.mode.is_tree().then(|| entry.oid.to_owned()),
            }
        })
        .collect())
}

/// The root tree of `commit`.
fn root_tree(repo: &gix::Repository, commit: Oid) -> Result<gix::Tree<'_>, GitError> {
    repo.find_commit(gix::ObjectId::from(commit))
        .and_then(|commit| commit.tree())
        .map_err(|_| GitError::NotFound {
            what: format!("commit {commit}"),
        })
}

/// `path` as a relative path that stays inside the repository.
fn inside(path: &BStr, commit: Oid) -> Result<&Path, GitError> {
    let relative = Path::new(OsStr::from_bytes(path));
    let stays = relative
        .components()
        .all(|component| matches!(component, Component::Normal(_)));
    if stays {
        Ok(relative)
    } else {
        Err(not_found(path, commit))
    }
}

/// The entries of `tree`, the directory `dir`.
fn decode(tree: &gix::Tree<'_>, dir: &BStr) -> Result<Vec<TreeEntry>, GitError> {
    let decoded = tree
        .decode()
        .map_err(|error| GitError::gix(format!("cannot decode the tree of {dir:?}"), error))?;
    Ok(decoded
        .entries
        .iter()
        .map(|entry| TreeEntry {
            name: entry.filename.to_owned(),
            kind: kind_of(entry.mode),
            mode: u32::from(entry.mode.value()),
            oid: Oid::from(entry.oid.to_owned()),
        })
        .collect())
}

/// git's reading of a stored mode.
fn kind_of(mode: gix::objs::tree::EntryMode) -> TreeEntryKind {
    use gix::objs::tree::EntryKind;
    match mode.kind() {
        EntryKind::Tree => TreeEntryKind::Directory,
        EntryKind::Blob => TreeEntryKind::File,
        EntryKind::BlobExecutable => TreeEntryKind::Executable,
        EntryKind::Link => TreeEntryKind::Symlink,
        EntryKind::Commit => TreeEntryKind::Submodule,
    }
}

fn not_found(path: &BStr, commit: Oid) -> GitError {
    GitError::NotFound {
        what: format!("directory {path} in {}", commit.short(7)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_that_leave_the_repository_are_refused() {
        let commit: Oid = "ab".repeat(20).parse().unwrap();
        for path in ["../x", "/etc", "a/../../b", "./a"] {
            assert!(inside(path.as_bytes().as_bstr(), commit).is_err(), "{path}");
        }
        assert!(inside(b"src/deep/file.rs".as_bstr(), commit).is_ok());
    }
}
