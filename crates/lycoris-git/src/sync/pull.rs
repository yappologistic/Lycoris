//! `pull`: fetch the current branch's upstream and integrate it the way the user configured.

use bstr::{BString, ByteSlice as _};

use crate::{GitEnv, GitError, Interrupt, Oid, Operation, Progress, Repository};

/// A request to pull the current branch from its upstream. Not a GitHub pull
/// request.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PullRequest {
    /// How to integrate the upstream's commits.
    pub mode: PullMode,
}

/// How a pull integrates the upstream's commits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PullMode {
    /// As the user configured (`pull.rebase`, `pull.ff`); with neither set and the branches
    /// diverged, the pull stops with [`PullOutcome::Diverged`] so the app can ask.
    #[default]
    Configured,
    /// Merge (`--no-rebase`), fast-forwarding when possible. The choice is explicit, so it
    /// holds against a `merge.ff = only` setting too (`--ff`), as git lets `--no-rebase` hold
    /// against `pull.ff = only`.
    Merge,
    /// Rebase local commits onto the upstream (`--rebase`).
    Rebase,
    /// Fast-forward or nothing (`--ff-only`).
    FastForwardOnly,
}

/// What a pull did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PullOutcome {
    /// The branch already had everything.
    UpToDate,
    /// The branch moved forward to the upstream, gaining `commits` commits.
    FastForwarded {
        /// Upstream commits the branch did not have before.
        commits: usize,
    },
    /// A merge commit joined local and upstream commits.
    Merged {
        /// Upstream commits the branch did not have before (the merge commit aside).
        commits: usize,
    },
    /// Local commits were replayed on top of the upstream.
    Rebased {
        /// Upstream commits the branch did not have before (the replayed local ones aside).
        commits: usize,
    },
    /// Local and upstream commits diverged and the configuration does not say how to join
    /// them (or says fast-forward only). Nothing changed besides the fetch.
    Diverged,
    /// The merge or rebase stopped on conflicts; the repository is mid-operation.
    Conflicts,
    /// The merge or rebase stopped although nothing conflicts: a `pre-merge-commit` or
    /// `commit-msg` hook rejected the commit, or signing failed. The repository is
    /// mid-operation with the changes staged; once the cause is fixed, continuing retries the
    /// commit, as for [`IntegrationOutcome::CommitFailed`](crate::IntegrationOutcome).
    CommitFailed {
        /// The operation left in progress.
        operation: Operation,
        /// git's stderr (the hook's or the signer's output), progress settled and redacted.
        output: String,
    },
    /// Local changes to these files stand in the way. Nothing changed besides the fetch.
    WouldOverwrite {
        /// The files, as git names them; when git names none (a rebase refuses a dirty tree, a
        /// merge a dirty index), every changed tracked file or every staged file.
        paths: Vec<BString>,
    },
}

impl Repository {
    /// Pulls the current branch from its upstream: `git pull --progress` with the flag for
    /// `request.mode`. A merge commit gets git's default message (no editor opens).
    ///
    /// Destructive in the oplog sense when it merges or rebases: the write queue records an
    /// [`OpKind::Merge`](crate::OpKind) entry before it runs, and undo resets to the recorded
    /// HEAD with `reset --keep`.
    pub fn pull(
        &self,
        request: &PullRequest,
        net: &GitEnv,
        progress: impl FnMut(Progress),
        interrupt: &Interrupt,
    ) -> Result<PullOutcome, GitError> {
        let before = self.head()?.oid();
        let mut command = self.network(net).args(["pull", "--progress"]);
        command = match request.mode {
            PullMode::Configured => command,
            // Asked to merge, the pull merges: `merge.ff = only` would refuse the merge commit
            // and the refusal reads as "diverged", the question just answered. `--ff` still
            // fast-forwards when it can. Any other `merge.ff` is left to decide.
            PullMode::Merge if self.merges_fast_forward_only()? => {
                command.args(["--no-rebase", "--ff"])
            }
            PullMode::Merge => command.arg("--no-rebase"),
            PullMode::Rebase => command.arg("--rebase"),
            PullMode::FastForwardOnly => command.arg("--ff-only"),
        };
        let output = command.on_progress(progress).run(interrupt)?;
        if output.success() {
            let after = self.head()?.oid();
            return self.integration(before, after);
        }

        let stderr = output.stderr.as_bstr();
        if stderr.contains_str("Need to specify how to reconcile divergent branches")
            || stderr.contains_str("Not possible to fast-forward")
        {
            return Ok(PullOutcome::Diverged);
        }
        if let Some(paths) = self.paths_in_the_way(stderr, interrupt)? {
            return Ok(PullOutcome::WouldOverwrite { paths });
        }
        let operation = self.operation()?;
        if operation != Operation::None {
            if self.conflicted_paths()?.is_empty() {
                return Ok(PullOutcome::CommitFailed {
                    operation,
                    output: output.stderr_report(),
                });
            }
            return Ok(PullOutcome::Conflicts);
        }
        Err(output.into_failure())
    }

    /// Whether `merge.ff` is `only`: git then refuses every merge that needs a merge commit.
    fn merges_fast_forward_only(&self) -> Result<bool, GitError> {
        Ok(self
            .config_value("merge.ff")?
            .is_some_and(|value| value.trim().eq_ignore_ascii_case("only")))
    }

    /// How HEAD got from `before` to `after` after a successful pull, and how many upstream
    /// commits came in: those reachable from what was integrated (a merge's second parent,
    /// else the upstream, `@{upstream}`) that `before` lacked.
    fn integration(
        &self,
        before: Option<Oid>,
        after: Option<Oid>,
    ) -> Result<PullOutcome, GitError> {
        let Some(after) = after else {
            return Ok(PullOutcome::UpToDate);
        };
        let Some(before) = before else {
            // Pulling into an unborn branch checks out the upstream as it is.
            let commits = self.count_commits(&[], &[after.to_string()])?;
            return Ok(PullOutcome::FastForwarded { commits });
        };
        if before == after {
            return Ok(PullOutcome::UpToDate);
        }
        let new_since =
            |tip: Oid| self.count_commits(&[], &[format!("^{before}"), tip.to_string()]);
        let parents = self.commit(after)?.parents;
        if let [first, theirs, ..] = parents.as_slice()
            && *first == before
        {
            let commits = new_since(*theirs)?;
            return Ok(PullOutcome::Merged { commits });
        }
        if self.is_ancestor(before, after)? {
            let commits = new_since(after)?;
            return Ok(PullOutcome::FastForwarded { commits });
        }
        let upstream = self.resolve_commit("@{upstream}")?.unwrap_or(after);
        let commits = new_since(upstream)?;
        Ok(PullOutcome::Rebased { commits })
    }
}
