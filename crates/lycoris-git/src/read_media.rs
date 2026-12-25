//! A file's size before its contents: [`Repository::read_file_within`] looks at the size
//! first (the blob's object header, or the file's metadata on disk) and reads the bytes only
//! when they fit the caller's limit, so a diff of a 2 GB video costs a header lookup, never
//! a 2 GB read. The media view of a diff uses it for both sides of a binary file.
//!
//! The bytes are the raw blob, exactly as [`Repository::read_file`] reads them.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Component, Path};

use bstr::BStr;

use crate::{FileSource, GitError, Oid, Repository};

/// One side of a file read with a size limit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SizedFile {
    /// The file's size in bytes.
    pub size: u64,
    /// Its blob, for the index and commit versions (a stable name for its content); `None`
    /// for the working-tree file.
    pub blob: Option<Oid>,
    /// Its contents, when `size` is within the limit asked for.
    pub bytes: Option<Vec<u8>>,
}

impl Repository {
    /// The size of `path` in `source`, and its contents when they are at most `max_bytes`.
    /// A path the source does not have (or a directory or submodule there) is
    /// [`GitError::NotFound`], as is a path that leaves the working directory. Blocks.
    pub fn read_file_within(
        &self,
        source: FileSource,
        path: &BStr,
        max_bytes: u64,
    ) -> Result<SizedFile, GitError> {
        let relative = Path::new(OsStr::from_bytes(path));
        let inside = relative
            .components()
            .all(|component| matches!(component, Component::Normal(_)));
        if !inside || path.is_empty() {
            return Err(not_found(path));
        }
        let (size, blob) = match source {
            FileSource::Worktree => {
                let metadata = std::fs::metadata(self.work_dir().join(relative))
                    .map_err(|_| not_found(path))?;
                if !metadata.is_file() {
                    return Err(not_found(path));
                }
                (metadata.len(), None)
            }
            FileSource::Index => {
                let repo = self.gix();
                if !repo.index_path().exists() {
                    return Err(not_found(path));
                }
                let index = repo
                    .open_index()
                    .map_err(|error| GitError::gix("cannot read the index", error))?;
                let oid = self
                    .staged_object(&index, path)?
                    .ok_or_else(|| not_found(path))?;
                (blob_size(&repo, oid.into(), path)?, Some(oid))
            }
            FileSource::Commit(oid) => {
                let repo = self.gix();
                let tree = repo
                    .find_commit(gix::ObjectId::from(oid))
                    .and_then(|commit| commit.tree())
                    .map_err(|_| GitError::NotFound {
                        what: format!("commit {oid}"),
                    })?;
                let id = tree
                    .lookup_entry_by_path(relative)
                    .map_err(|error| GitError::gix(format!("cannot look up {path}"), error))?
                    .ok_or_else(|| not_found(path))?
                    .object_id();
                (blob_size(&repo, id, path)?, Some(Oid::from(id)))
            }
        };
        let bytes = if size <= max_bytes {
            Some(self.read_file(source, path)?)
        } else {
            None
        };
        Ok(SizedFile { size, blob, bytes })
    }

    /// The first parent of commit `oid` (the side a commit's diff starts from), or `None`
    /// for a root commit and for a commit a shallow clone's history is cut at, whose parents
    /// were never downloaded (git treats it as a root). A missing commit is
    /// [`GitError::NotFound`]. Blocks.
    pub fn first_parent(&self, oid: Oid) -> Result<Option<Oid>, GitError> {
        let repo = self.gix();
        let commit =
            repo.find_commit(gix::ObjectId::from(oid))
                .map_err(|_| GitError::NotFound {
                    what: format!("commit {oid}"),
                })?;
        if crate::diff::is_shallow_boundary(&repo, oid)? {
            return Ok(None);
        }
        Ok(commit.parent_ids().next().map(Oid::from))
    }
}

/// The size of blob `id` from its object header; a tree or a commit (a submodule) at the
/// path is not a file.
fn blob_size(repo: &gix::Repository, id: gix::ObjectId, path: &BStr) -> Result<u64, GitError> {
    let header = repo
        .try_find_header(id)
        .map_err(|error| GitError::gix(format!("cannot read {path}"), error))?
        .ok_or_else(|| not_found(path))?;
    if header.kind() == gix::object::Kind::Blob {
        Ok(header.size())
    } else {
        Err(not_found(path))
    }
}

fn not_found(path: &BStr) -> GitError {
    GitError::NotFound {
        what: path.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use bstr::ByteSlice as _;
    use lycoris_testkit::TestRepo;

    use super::*;
    use crate::{GitEnv, RepositoryOptions};

    fn open(repo: &TestRepo) -> Repository {
        Repository::discover_with(
            repo.path(),
            RepositoryOptions {
                env: GitEnv::hermetic(repo.home()),
                ..RepositoryOptions::default()
            },
        )
        .unwrap()
    }

    #[test]
    fn the_size_comes_first_and_the_bytes_only_within_the_limit() {
        let fixture = TestRepo::script("write big.bin 0123456789\ncommit first");
        fixture.write("big.bin", b"01234567890123456789");
        fixture.git(&["add", "big.bin"]);
        fixture.write("big.bin", b"0123");
        let repo = open(&fixture);
        let head: Oid = fixture.rev_parse("HEAD").trim().parse().unwrap();
        let path = b"big.bin".as_bstr();

        let committed = repo
            .read_file_within(FileSource::Commit(head), path, 100)
            .unwrap();
        assert_eq!(committed.size, 11, "the script writes a final newline");
        assert_eq!(committed.bytes.as_deref(), Some(b"0123456789\n".as_slice()));
        let blob: Oid = fixture.rev_parse("HEAD:big.bin").trim().parse().unwrap();
        assert_eq!(committed.blob, Some(blob), "git's blob id");

        let staged = repo.read_file_within(FileSource::Index, path, 10).unwrap();
        assert_eq!(
            (staged.size, staged.bytes),
            (20, None),
            "over the limit: size only"
        );

        let on_disk = repo
            .read_file_within(FileSource::Worktree, path, 4)
            .unwrap();
        assert_eq!(on_disk.size, 4);
        assert_eq!(on_disk.blob, None);
        assert_eq!(on_disk.bytes.as_deref(), Some(b"0123".as_slice()));
    }

    #[test]
    fn a_commit_names_its_first_parent_and_a_root_none() {
        let fixture =
            TestRepo::script("write a.txt one\ncommit first\nwrite a.txt two\ncommit second");
        let repo = open(&fixture);
        let head: Oid = fixture.rev_parse("HEAD").trim().parse().unwrap();
        let root: Oid = fixture.rev_parse("HEAD~1").trim().parse().unwrap();
        assert_eq!(repo.first_parent(head).unwrap(), Some(root));
        assert_eq!(repo.first_parent(root).unwrap(), None);
    }

    #[test]
    fn missing_paths_directories_and_escapes_are_not_found() {
        let fixture = TestRepo::script("write dir/a.txt a\ncommit first");
        let repo = open(&fixture);
        let head: Oid = fixture.rev_parse("HEAD").trim().parse().unwrap();
        for (source, path) in [
            (FileSource::Commit(head), "nope.png"),
            (FileSource::Commit(head), "dir"),
            (FileSource::Index, "nope.png"),
            (FileSource::Worktree, "dir"),
            (FileSource::Worktree, "../outside"),
        ] {
            let result = repo.read_file_within(source, path.as_bytes().as_bstr(), 100);
            assert!(
                matches!(result, Err(GitError::NotFound { .. })),
                "{source:?} {path}: {result:?}"
            );
        }
    }
}
