//! Resetting the current branch to another commit, and undoing a root commit,
//! which has no commit to reset to.

use crate::{GitError, Head, Interrupt, Oid, Repository};

/// How much of the working state [`Repository::reset`] rewrites.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResetMode {
    /// Only the branch moves; the index and files keep their content, so the commits'
    /// changes show as staged.
    Soft,
    /// The branch moves and the index matches the commit; files keep their content, so the
    /// changes show as unstaged.
    Mixed,
    /// The branch, the index and tracked files all match the commit; local changes to
    /// tracked files are lost (untracked files stay).
    Hard,
}

impl Repository {
    /// Moves the current branch (or detached `HEAD`) to `to` with `git reset`.
    ///
    /// Destructive (a hard reset loses local changes, every mode can strand commits): the
    /// write queue records [`OpKind::Reset`](crate::OpKind::Reset) first with
    /// [`CaptureScope::reset`](crate::CaptureScope::reset).
    pub fn reset(&self, to: Oid, mode: ResetMode) -> Result<(), GitError> {
        let mode = match mode {
            ResetMode::Soft => "--soft",
            ResetMode::Mixed => "--mixed",
            ResetMode::Hard => "--hard",
        };
        self.reset_with(mode, to)
    }

    /// Takes the commit `last` at `HEAD` back and keeps its changes staged ("undo last
    /// commit"): a soft reset to its first parent. When `last` is a merge commit, the merge
    /// is then put back in progress ([`Repository::resume_merge`]), so committing again makes
    /// the merge again instead of a one-parent commit of everything it brought.
    ///
    /// [`GitError::Refused`] when `HEAD` is no longer `last`: a commit was made since the
    /// caller looked (a queued commit, a terminal), and resetting to `last`'s parent would
    /// take that commit back too. [`GitError::NotFound`] for a root commit, which has no
    /// parent to return to ([`Repository::uncommit_root`]).
    ///
    /// Destructive (the commit is stranded): the write queue records
    /// [`OpKind::Reset`](crate::OpKind::Reset) first with
    /// [`CaptureScope::new`](crate::CaptureScope::new), which records the branch. Undoing
    /// that entry puts the branch back on `last` and ends a merge this put back.
    pub fn uncommit(&self, last: Oid) -> Result<(), GitError> {
        if self.head()?.oid() != Some(last) {
            return Err(GitError::Refused {
                reason: format!(
                    "The last commit is no longer {}: another commit was made since. Nothing \
                     was undone; try again.",
                    last.short(7)
                ),
            });
        }
        let parents = self.commit(last)?.parents;
        let Some(first) = parents.first() else {
            return Err(GitError::NotFound {
                what: format!("a parent of {}", last.short(7)),
            });
        };
        self.reset_with("--soft", *first)?;
        if parents.len() > 1 {
            self.resume_merge(last)?;
        }
        Ok(())
    }

    /// Undoes the current branch's only commit, `root`: the branch becomes unborn again,
    /// with the index and the files exactly as they were, so the commit's content shows as
    /// staged new files. This is "undo last commit" for a root commit, where a soft reset has
    /// no parent to move to: `git update-ref -d HEAD <root>`, which refuses if the branch
    /// moved meanwhile.
    ///
    /// [`GitError::NotFound`] unless `HEAD` is a branch pointing at `root` and `root` has no
    /// parents (a detached `HEAD` has no branch to make unborn).
    ///
    /// Destructive (the commit is stranded): the write queue records
    /// [`OpKind::Reset`](crate::OpKind::Reset) first with
    /// [`CaptureScope::new`](crate::CaptureScope::new), which records the branch; undo puts
    /// the branch back on `root` and redo makes it unborn again.
    pub fn uncommit_root(&self, root: Oid) -> Result<(), GitError> {
        let on_branch = matches!(self.head()?, Head::Branch { oid, .. } if oid == root);
        if !on_branch || !self.commit(root)?.parents.is_empty() {
            return Err(GitError::NotFound {
                what: format!("a root commit {} checked out on a branch", root.short(7)),
            });
        }
        self.git()
            .args(["update-ref", "-m", "undo root commit", "-d", "HEAD"])
            .arg(root.to_string())
            .run(&Interrupt::new())?
            .ensure_success()?;
        Ok(())
    }

    /// `git reset --quiet <mode> <commit> --`.
    ///
    /// The commit is a full object id, which never starts with `-`, and the trailing `--`
    /// tells git it is a revision rather than a path. `--end-of-options` is not used: before
    /// git 2.43.1, `git reset` kept it in its arguments and then refused it as a misplaced
    /// option ("option '--end-of-options' must come before non-option arguments").
    pub(crate) fn reset_with(&self, mode: &str, to: Oid) -> Result<(), GitError> {
        self.git()
            .args(["reset", "--quiet", mode])
            .arg(to.to_string())
            .arg("--")
            .run(&Interrupt::new())?
            .ensure_success()?;
        Ok(())
    }
}
