//! Reverting one commit, or several in one sequence, on the current branch.

use crate::sequencer::IfUnchanged;
use crate::{GitError, IntegrationOutcome, Interrupt, Oid, Repository};

impl Repository {
    /// Creates a commit that undoes `commit` on top of HEAD (`git revert --no-edit`), with
    /// git's default message ("Revert \"…\"", editable afterwards by amending).
    ///
    /// A merge commit needs `mainline`: the parent number (from 1) whose side is kept, i.e.
    /// the changes brought in by the other parents are undone (`-m`).
    ///
    /// [`IntegrationOutcome::Done`] with the new HEAD; `Stopped` on conflicts (the operation is
    /// `Operation::Revert`); `WouldOverwrite` when local changes are in the way; `Empty` when
    /// HEAD no longer has the commit's changes. [`GitError::Refused`] for the commit a shallow
    /// clone's history is cut at, whose change is not known.
    ///
    /// Destructive: the write queue records an oplog entry (`OpKind::Revert`) before it runs.
    pub fn revert(
        &self,
        commit: Oid,
        mainline: Option<u32>,
    ) -> Result<IntegrationOutcome, GitError> {
        self.refuse_change_at_cut(&[commit])?;
        let head_before = self.head()?.oid();
        let mut command = self.git().args(["revert", "--no-edit"]);
        if let Some(parent) = mainline {
            command = command.arg("--mainline").arg(parent.to_string());
        }
        let output = command
            .arg("--end-of-options")
            .arg(commit.to_string())
            .run(&Interrupt::new())?;
        self.settle(head_before, output, IfUnchanged::UpToDate)
    }

    /// Creates one commit per commit of `commits` that undoes it, on top of HEAD, in one
    /// `git revert --no-edit` sequence: newest first (the reverse of history order, whatever
    /// order they are given in), so each revert applies to what the later commits left.
    ///
    /// The outcomes are those of [`revert`](Self::revert); `Stopped` leaves the sequence open
    /// (`Operation::Revert` with the commits that remain), and `Empty` when `commits` is empty
    /// or HEAD has none of their changes. A merge commit is a [`GitError::Failed`]: it needs a
    /// mainline, which only the single revert asks for. Nothing is reverted when one of them is
    /// refused.
    ///
    /// Destructive: the write queue records one oplog entry (`OpKind::Revert`) for the whole
    /// sequence before it runs.
    pub fn revert_many(&self, commits: &[Oid]) -> Result<IntegrationOutcome, GitError> {
        if commits.is_empty() {
            return Ok(IntegrationOutcome::Empty);
        }
        self.refuse_change_at_cut(commits)?;
        let mut ordered = self.history_order(commits)?;
        ordered.reverse();
        let head_before = self.head()?.oid();
        let output = self
            .git()
            .args(["revert", "--no-edit", "--end-of-options"])
            .args(ordered.iter().map(ToString::to_string))
            .run(&Interrupt::new())?;
        self.settle(head_before, output, IfUnchanged::UpToDate)
    }
}
