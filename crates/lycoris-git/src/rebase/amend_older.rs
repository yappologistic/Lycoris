//! `Repository::amend_older`: folding the staged changes into an older commit of the current
//! branch.
//!
//! The staged changes become a `fixup!` commit (`git commit --fixup=<target>`), and a history
//! edit of the commits from the target up melds that commit into the target and replays the
//! commits above it: what `git rebase -i --autosquash` would do, planned here so that only
//! this fixup moves (other `fixup!` commits the user keeps stay where they are, whatever
//! `rebase.autoSquash` says).
//!
//! Everything a user can meet is refused before anything changes: nothing staged, a target
//! that is not on the branch, merges in the range. If the history edit cannot start after
//! the fixup commit was made, that commit is taken back (`reset --soft`), so the changes are
//! staged again.
//!
//! When the edit stops (a conflict above the target), a marker in git's own `rebase-merge`
//! directory names the commit the fixup was made on ([`AMEND_OLDER_MARKER`]). git deletes that
//! directory when the rebase ends in any way, so the marker lives exactly as long as this
//! rebase. Aborting it ([`Repository::abort_operation`]) reads the marker and takes the fixup
//! commit back as well, so an abort leaves the branch and the staged change as they were
//! before the amend.

use std::path::Path;

use super::{PlanError, TodoItem, TodoList, Verb};
use crate::{GitError, IntegrationOutcome, Interrupt, Oid, Repository};

/// The file in `<git dir>/rebase-merge/` that marks a stopped amend of an older commit; it
/// holds the full id of the commit the `fixup!` commit was made on (module docs).
pub(crate) const AMEND_OLDER_MARKER: &str = "lycoris-amend-older";

/// What [`Repository::amend_older`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AmendOlder {
    /// Nothing changed: nothing is staged.
    NothingStaged,
    /// Nothing changed: the target is not a commit of the current branch.
    NotOnBranch,
    /// Nothing changed: git refused to commit the staged changes (a `pre-commit` hook said
    /// no, signing failed).
    CommitRefused {
        /// git's stderr, hook output included.
        output: String,
    },
    /// The fixup commit was made and the history edit ran; how it ended. `Stopped` means the
    /// staged change conflicts with a commit above the target: the rebase is open, as after
    /// any history edit.
    Edited(IntegrationOutcome),
}

impl Repository {
    /// Folds the staged changes into `target`, a commit of the current branch, and replays
    /// the commits above it (module docs). Unstaged changes are stashed for the rewrite and
    /// restored afterwards, as [`edit_history`](Self::edit_history) does. `scratch` is the
    /// directory for the todo file.
    ///
    /// Refuses, before changing anything, with [`AmendOlder::NothingStaged`],
    /// [`AmendOlder::NotOnBranch`], and [`PlanError::ContainsMerges`] when a merge lies between
    /// the target and HEAD (or the target is one).
    ///
    /// Destructive: the write queue records one oplog entry first, `OpKind::Amend` with
    /// `CaptureScope::new().with_paths(PathScope::AllChanges)`. When the edit ends without
    /// conflicts the rewritten HEAD's tree is the index as it was, so moving the branch back
    /// stages the changes again; when it stopped on a conflict and was resolved, the resolved
    /// tree differs, and the captured paths put the staged change back as it was.
    pub fn amend_older(&self, target: Oid, scratch: &Path) -> Result<AmendOlder, PlanError> {
        if !self.has_staged_changes()? {
            return Ok(AmendOlder::NothingStaged);
        }
        let head = self.head_commit()?;
        if !self.is_ancestor(target, head)? {
            return Ok(AmendOlder::NotOnBranch);
        }
        // A shallow clone's cut-off commit reads as a root, but it has a parent that was
        // never downloaded: rewriting it as a root would cut the branch's history off there.
        if crate::diff::is_shallow_boundary(&self.gix(), target)? {
            return Err(GitError::NotFound {
                what: format!("the parent of {target}, which this shallow clone has not fetched"),
            }
            .into());
        }
        let base = self.first_parent(target)?;
        // Refuses a range with merges before the fixup commit exists.
        self.edit_range(base, head)?;

        let output = self
            .git()
            .args(["commit", "--quiet"])
            .arg(format!("--fixup={target}"))
            .run(&Interrupt::new())?;
        if !output.success() {
            return Ok(AmendOlder::CommitRefused {
                output: String::from_utf8_lossy(&output.stderr)
                    .trim_end()
                    .to_owned(),
            });
        }
        match self.meld_fixup(base, target, scratch) {
            Ok(outcome) => {
                if matches!(outcome, IntegrationOutcome::Stopped { .. }) {
                    self.mark_amend_older(head);
                }
                Ok(AmendOlder::Edited(outcome))
            }
            Err(error) => {
                // The edit did not start: take the fixup commit back, changes staged again.
                if self
                    .operation()
                    .is_ok_and(|operation| operation == crate::Operation::None)
                    && let Err(reset) = self.reset_with("--soft", head)
                {
                    tracing::warn!(%reset, "cannot take back the fixup commit");
                }
                Err(error)
            }
        }
    }

    /// Writes [`AMEND_OLDER_MARKER`] naming `head`, the commit the fixup was made on, into the
    /// open rebase's directory. A failure only costs the abort its clean-up, so it is logged.
    fn mark_amend_older(&self, head: Oid) {
        let dir = self.layout().git_dir.join("rebase-merge");
        if !dir.is_dir() {
            return;
        }
        if let Err(error) = std::fs::write(dir.join(AMEND_OLDER_MARKER), format!("{head}\n")) {
            tracing::warn!(%error, "cannot mark the stopped amend of an older commit");
        }
    }

    /// The commit a stopped amend of an older commit was made on, when the open rebase is one
    /// ([`AMEND_OLDER_MARKER`]) and HEAD's rebase started at a `fixup!` commit on top of it.
    pub(crate) fn amend_older_base(&self) -> Option<Oid> {
        let marker = self
            .layout()
            .git_dir
            .join("rebase-merge")
            .join(AMEND_OLDER_MARKER);
        let text = std::fs::read_to_string(marker).ok()?;
        let base: Oid = text.trim().parse().ok()?;
        let origin = self.operation_origin().ok().flatten()?;
        let fixup = self.commit(origin).ok()?;
        (fixup.summary.starts_with(b"fixup! ") && fixup.parents.first() == Some(&base))
            .then_some(base)
    }

    /// Melds HEAD (a fixup commit just made) into `target` by editing `base..HEAD`.
    fn meld_fixup(
        &self,
        base: Option<Oid>,
        target: Oid,
        scratch: &Path,
    ) -> Result<IntegrationOutcome, PlanError> {
        let head = self.head_commit()?;
        let items: Vec<TodoItem> = self
            .edit_range(base, head)?
            .into_iter()
            .map(|commit| TodoItem {
                verb: Verb::Pick,
                commit: commit.oid,
                summary: commit.summary,
            })
            .collect();
        let mut plan = TodoList { base, head, items };
        let fixup = plan.items.len().saturating_sub(1);
        let Some(target) = plan.items.iter().position(|item| item.commit == target) else {
            return Err(PlanError::Stale);
        };
        plan.fixup_into(fixup, target)?;
        self.edit_history(&plan, scratch)
    }
}
