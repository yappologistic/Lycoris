//! A file's contents in the working tree, the index or a commit: the lines a diff leaves out
//! (context expansion) and "Show full file".
//!
//! The index and commit versions are read in process through gix, as raw blob bytes
//! (`git cat-file blob`), without any filter or text conversion: exactly the text the diff
//! lines come from. The working-tree version is the file on disk.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Component, Path};

use bstr::BStr;

use crate::{GitError, Oid, Repository};

/// Which version of a file [`Repository::read_file`] reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FileSource {
    /// The file in the working tree, as it is on disk (a symbolic link is followed).
    Worktree,
    /// The staged version (`git show :<path>`; the merged entry, not a conflict's sides).
    Index,
    /// The version in a commit (`git show <commit>:<path>`).
    Commit(Oid),
}

impl Repository {
    /// The contents of `path` (relative to the working directory, as git names it) in
    /// `source`. A path the source does not have is [`GitError::NotFound`], as is a path that
    /// leaves the working directory (absolute, or with `..`). Blocks.
    pub fn read_file(&self, source: FileSource, path: &BStr) -> Result<Vec<u8>, GitError> {
        let relative = Path::new(OsStr::from_bytes(path));
        let inside = relative
            .components()
            .all(|component| matches!(component, Component::Normal(_)));
        if !inside || path.is_empty() {
            return Err(not_found(source, path));
        }
        match source {
            FileSource::Worktree => {
                let absolute = self.work_dir().join(relative);
                std::fs::read(&absolute).map_err(|error| match error.kind() {
                    std::io::ErrorKind::NotFound => not_found(source, path),
                    _ => GitError::ReadFile {
                        path: absolute,
                        source: error,
                    },
                })
            }
            FileSource::Index => {
                let repo = self.gix();
                if !repo.index_path().exists() {
                    return Err(not_found(source, path));
                }
                // Read fresh: the shared snapshot is only as current as the file's mtime.
                let index = repo
                    .open_index()
                    .map_err(|error| GitError::gix("cannot read the index", error))?;
                let Some(oid) = self.staged_object(&index, path)? else {
                    return Err(not_found(source, path));
                };
                read_blob(&repo, oid.into(), source, path)
            }
            FileSource::Commit(oid) => {
                let repo = self.gix();
                let tree = repo
                    .find_commit(gix::ObjectId::from(oid))
                    .and_then(|commit| commit.tree())
                    .map_err(|_| GitError::NotFound {
                        what: format!("commit {oid}"),
                    })?;
                let entry = tree
                    .lookup_entry_by_path(relative)
                    .map_err(|error| GitError::gix(format!("cannot look up {path}"), error))?
                    .ok_or_else(|| not_found(source, path))?;
                read_blob(&repo, entry.object_id(), source, path)
            }
        }
    }
}

/// The bytes of the blob `id`; a tree or submodule commit at the path is not a file.
fn read_blob(
    repo: &gix::Repository,
    id: gix::ObjectId,
    source: FileSource,
    path: &BStr,
) -> Result<Vec<u8>, GitError> {
    let object = repo
        .try_find_object(id)
        .map_err(|error| GitError::gix(format!("cannot read {path}"), error))?;
    match object {
        Some(object) if object.kind == gix::object::Kind::Blob => Ok(object.detach().data),
        // A directory, or a submodule whose commit lives in another repository.
        _ => Err(not_found(source, path)),
    }
}

fn not_found(source: FileSource, path: &BStr) -> GitError {
    let what = match source {
        FileSource::Worktree => format!("{path} in the working tree"),
        FileSource::Index => format!("{path} in the index"),
        FileSource::Commit(oid) => format!("{path} in {}", oid.short(7)),
    };
    GitError::NotFound { what }
}
