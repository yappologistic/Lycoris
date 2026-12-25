//! Cherry-picking commits onto the current branch.

use std::collections::HashSet;

use crate::sequencer::{IfUnchanged, parse_oid_lines};
use crate::{GitError, IntegrationOutcome, Interrupt, Oid, Repository};

impl Repository {
    /// Applies `commits` on top of HEAD as new commits (`git cherry-pick`), in history order
    /// (oldest first) whatever order they are given in, with "(cherry picked from commit …)"
    /// appended to each message when `record_origin` is set (`-x`).
    ///
    /// [`IntegrationOutcome::Done`] with the new HEAD; `Stopped` at a conflicting commit (the
    /// operation is `Operation::CherryPick`, with `sequence` when commits remain); `WouldOverwrite`
    /// when local changes are in the way; `Empty` when every commit was already applied.
    /// Commits whose changes are already in HEAD are left out, as rebase does. An empty
    /// `commits` is `Empty`. A merge commit cannot be picked this way: with one among
    /// `commits` nothing is picked, and [`GitError::Refused`] says what to pick instead. So it is
    /// with the commit a shallow clone's history is cut at, whose change is not known.
    ///
    /// Destructive: the write queue records an oplog entry (`OpKind::CherryPick`) before it
    /// runs.
    pub fn cherry_pick(
        &self,
        commits: &[Oid],
        record_origin: bool,
    ) -> Result<IntegrationOutcome, GitError> {
        if commits.is_empty() {
            return Ok(IntegrationOutcome::Empty);
        }
        self.refuse_change_at_cut(commits)?;
        let ordered = self.history_order(commits)?;
        // git would pick the commits before the merge, then stop with "no -m option was given".
        for oid in &ordered {
            if self.commit(*oid)?.parents.len() > 1 {
                return Err(GitError::Refused {
                    reason: format!(
                        "{} is a merge commit, which has no single change to pick. Pick the \
                         commits it brought in instead.",
                        oid.short(7)
                    ),
                });
            }
        }
        let head_before = self.head()?.oid();
        let mut command = self.git().arg("cherry-pick");
        if record_origin {
            command = command.arg("-x");
        }
        let output = command
            .arg("--end-of-options")
            .args(ordered.iter().map(ToString::to_string))
            .run(&Interrupt::new())?;
        self.settle(head_before, output, IfUnchanged::UpToDate)
    }

    /// `commits` without duplicates, oldest first (parents before children, as
    /// `git rev-list --topo-order --reverse` orders them). git applies the commits of one
    /// cherry-pick in the order given, so the engine sorts them.
    pub(crate) fn history_order(&self, commits: &[Oid]) -> Result<Vec<Oid>, GitError> {
        let mut seen = HashSet::new();
        let unique: Vec<Oid> = commits
            .iter()
            .copied()
            .filter(|oid| seen.insert(*oid))
            .collect();
        if unique.len() < 2 {
            return Ok(unique);
        }
        let revisions: Vec<String> = unique.iter().map(ToString::to_string).collect();
        // Walk only from the commits down to their common ancestor; without one (unrelated
        // histories) the walk goes to the roots.
        let base = self
            .git()
            .args(["merge-base", "--octopus", "--end-of-options"])
            .args(&revisions)
            .background_read()
            .run(&Interrupt::new())?;
        let mut command = self
            .git()
            .args(["rev-list", "--topo-order", "--reverse", "--end-of-options"])
            .args(&revisions);
        if base.success() {
            let base = String::from_utf8_lossy(&base.stdout).trim().to_owned();
            command = command.arg(format!("^{base}^@"));
        }
        let output = command
            .background_read()
            .run(&Interrupt::new())?
            .ensure_success()?;
        let walked: Vec<Oid> = parse_oid_lines(&output)?
            .into_iter()
            .filter_map(|line| line.first().copied())
            .filter(|oid| seen.contains(oid))
            .collect();
        if walked.len() == unique.len() {
            Ok(walked)
        } else {
            Err(GitError::Parse {
                command: output.command,
                detail: "the walk did not reach every commit to pick".to_owned(),
            })
        }
    }
}
