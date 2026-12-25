//! Restoring one file to its version in a commit ("Restore this version").
//!
//! `git restore --source=<commit> --staged --worktree -- <path>` writes the commit's blob into
//! both the index and the working tree, so the change shows as staged against `HEAD`. It is
//! destructive: whatever the file held is replaced. The write queue records
//! [`OpKind::RestoreFile`](crate::OpKind::RestoreFile) with
//! [`CaptureScope::restore_file`](crate::CaptureScope::restore_file) first, so one undo writes
//! back the index entries and content the path had.
//!
//! A path the commit does not have is an expected state ([`RestoreOutcome::NotInCommit`]),
//! checked before anything is touched: `git restore` would otherwise delete the file.

use bstr::{BStr, ByteSlice as _};

use crate::sparse_index::UNFOLDED;
use crate::{GitError, Interrupt, Oid, Repository};

/// How [`Repository::restore_path`] ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestoreOutcome {
    /// The index entry and the working-tree file now hold the commit's version.
    Restored,
    /// The commit has no file at the path (it was added later or deleted by then); nothing
    /// changed.
    NotInCommit,
}

impl Repository {
    /// Replaces `path`'s index entry and working-tree file with its version in `commit`
    /// (module docs). The path is taken literally (no globs). Blocks.
    ///
    /// Destructive: the write queue records [`OpKind::RestoreFile`](crate::OpKind::RestoreFile)
    /// with [`CaptureScope::restore_file`](crate::CaptureScope::restore_file) first.
    #[tracing::instrument(skip_all)]
    pub fn restore_path(&self, commit: Oid, path: &BStr) -> Result<RestoreOutcome, GitError> {
        if !self.commit_has_file(commit, path)? {
            return Ok(RestoreOutcome::NotInCommit);
        }
        self.literal_git()
            .args(UNFOLDED)
            .args(["restore", "--staged", "--worktree"])
            .arg(format!("--source={commit}"))
            .arg("--")
            .arg(path.to_os_str_lossy())
            .run(&Interrupt::new())?
            .ensure_success()?;
        Ok(RestoreOutcome::Restored)
    }

    /// Whether `commit`'s tree has a file, symbolic link or submodule (not a directory) at
    /// `path`. Blocks.
    fn commit_has_file(&self, commit: Oid, path: &BStr) -> Result<bool, GitError> {
        let output = self
            .literal_git()
            .args(["ls-tree", "-z", "--full-tree", "--format=%(objecttype)"])
            .arg(commit.to_string())
            .arg("--")
            .arg(path.to_os_str_lossy())
            .run(&Interrupt::new())?
            .ensure_success()?;
        Ok(output
            .stdout
            .split_str("\0")
            .any(|kind| kind == b"blob" || kind == b"commit"))
    }
}
