//! `Repository::move_commits_to_branch`: taking the newest commits of the current branch to
//! a new branch, for work that was committed on the wrong branch.
//!
//! The new branch is created at HEAD, so it has the commits; the current branch goes back to
//! the commit to keep. Switching to the new branch (the default) changes no file at all:
//! `HEAD` is pointed at the new branch, which is the commit already checked out, and the old
//! branch's ref moves behind it. Staying on the current branch moves it with
//! `git reset --keep`, which carries local changes along and refuses when they are in the way.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt as _;

use bstr::{BString, ByteSlice as _};

use crate::branch::branch_ref;
use crate::{GitError, Head, Interrupt, Oid, RefError, Repository};

/// What [`Repository::move_commits_to_branch`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MoveCommits {
    /// The new branch has the commits and the current branch ends at the commit to keep.
    Moved,
    /// Nothing changed: staying on the current branch would overwrite local changes in
    /// these files.
    WouldOverwrite {
        /// Paths relative to the working directory.
        paths: Vec<BString>,
    },
}

impl Repository {
    /// Creates the branch `name` at HEAD and moves the current branch back to `keep`, a
    /// commit below its tip; with `switch`, HEAD moves to `name` (module docs). The new
    /// branch gets no upstream.
    ///
    /// [`RefError::InvalidName`] and [`RefError::Exists`] for the name; [`GitError::NotFound`]
    /// when HEAD is not a branch or `keep` is not a commit below its tip. Nothing changes in
    /// those cases, nor for [`MoveCommits::WouldOverwrite`].
    ///
    /// Destructive: the write queue records one oplog entry first, `OpKind::MoveCommits` with
    /// `CaptureScope::new().with_branch(current).with_branch(name)`, plus
    /// `PathScope::ResetTo(keep)` when not switching (the reset rewrites files).
    pub fn move_commits_to_branch(
        &self,
        name: &str,
        keep: Oid,
        switch: bool,
    ) -> Result<MoveCommits, RefError> {
        let Head::Branch {
            name: current,
            oid: tip,
        } = self.head()?
        else {
            return Err(RefError::Git(GitError::NotFound {
                what: "a branch at HEAD".to_owned(),
            }));
        };
        if keep == tip || !self.is_ancestor(keep, tip)? {
            return Err(RefError::Git(GitError::NotFound {
                what: format!("commits above {keep} on the current branch"),
            }));
        }
        self.create_branch(name, Some(tip))?;
        let new_ref = branch_ref(name.as_bytes().as_bstr());
        let current_ref = branch_ref(current.as_bstr());
        let moved = if switch {
            self.switch_and_rewind(&current_ref, &new_ref, &current, name, keep, tip)
                .map(|()| MoveCommits::Moved)
        } else {
            self.rewind_keeping(keep)
        };
        // Whatever stopped the move, the branch made for it goes away again.
        if !matches!(moved, Ok(MoveCommits::Moved)) {
            self.delete_ref(&new_ref, tip);
        }
        Ok(moved?)
    }

    /// Points HEAD at `new_ref` (the commit already checked out), then moves `current_ref`
    /// back to `keep`. If the ref cannot move, HEAD returns to it.
    fn switch_and_rewind(
        &self,
        current_ref: &BString,
        new_ref: &BString,
        current: &BString,
        name: &str,
        keep: Oid,
        tip: Oid,
    ) -> Result<(), GitError> {
        self.point_head_at(
            new_ref,
            &format!("checkout: moving from {current} to {name}"),
        )?;
        let rewound = self
            .git()
            .args(["update-ref", "-m", &format!("reset: moving to {keep}")])
            .arg("--end-of-options")
            .arg(OsStr::from_bytes(current_ref))
            .arg(keep.to_string())
            .arg(tip.to_string())
            .run(&Interrupt::new())
            .and_then(crate::Output::ensure_success);
        if let Err(error) = rewound {
            if let Err(back) = self.point_head_at(
                current_ref,
                &format!("checkout: moving from {name} to {current}"),
            ) {
                tracing::warn!(%back, "cannot point HEAD back at the branch");
            }
            return Err(error);
        }
        Ok(())
    }

    /// `git reset --keep <keep>`, or the local changes in its way.
    fn rewind_keeping(&self, keep: Oid) -> Result<MoveCommits, GitError> {
        let output = self
            .git()
            .args(["reset", "--quiet", "--keep"])
            .arg(keep.to_string())
            .arg("--")
            .run(&Interrupt::new())?;
        if output.success() {
            return Ok(MoveCommits::Moved);
        }
        match self.paths_in_the_way(&output.stderr, &Interrupt::new())? {
            Some(paths) => Ok(MoveCommits::WouldOverwrite { paths }),
            None => Err(output.into_failure()),
        }
    }

    /// `git symbolic-ref HEAD <full>`, with `reason` in the reflog.
    fn point_head_at(&self, full: &BString, reason: &str) -> Result<(), GitError> {
        self.git()
            .args(["symbolic-ref", "-m", reason, "HEAD"])
            .arg(OsStr::from_bytes(full))
            .run(&Interrupt::new())?
            .ensure_success()?;
        Ok(())
    }

    /// Deletes the ref `full` if it still points at `expected`; a failure is only logged (the
    /// caller is already reporting why the move did not happen).
    fn delete_ref(&self, full: &BString, expected: Oid) {
        let deleted = self
            .git()
            .args(["update-ref", "-d", "--end-of-options"])
            .arg(OsStr::from_bytes(full))
            .arg(expected.to_string())
            .run(&Interrupt::new())
            .and_then(crate::Output::ensure_success);
        if let Err(error) = deleted {
            tracing::warn!(%error, "cannot remove the branch made for a move that did not happen");
        }
    }
}
