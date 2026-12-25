//! Rebasing the current branch onto another commit, and editing its history: the
//! interactive rebase behind the history editor and its quick actions.
//!
//! A plain rebase is `git rebase <onto>`. A history edit is planned as a [`TodoList`]
//! ([`Repository::history_plan`]), changed with the list's quick actions or by setting verbs,
//! and carried out by [`Repository::edit_history`], which writes git's todo file itself and
//! runs `git rebase -i` with `GIT_SEQUENCE_EDITOR` copying it into place. Ranges with
//! merge commits are refused rather than flattened or replayed with `--rebase-merges`.
//!
//! Two rewrites build on these: [`Repository::amend_older`] folds the staged changes into an
//! older commit (a fixup commit plus a history edit), and
//! [`Repository::move_commits_to_branch`] takes the newest commits to a new branch.
//! [`Repository::split_commit`] makes two commits of one without a rebase: no tree changes, so
//! nothing is checked out or replayed.

mod amend_older;
mod edit;
mod move_commits;
mod plan;
mod split;
mod todo;

use bstr::BString;

pub use amend_older::AmendOlder;
pub use move_commits::MoveCommits;
pub use plan::PlanError;
pub use split::{SplitMessage, SplitOutcome, SplitPart, SplitRequest};
pub use todo::{TodoError, TodoItem, TodoList, Verb};

use crate::sequencer::{IfUnchanged, parse_oid_lines};
use crate::{BranchKind, GitError, IntegrationOutcome, Interrupt, Oid, Repository};

/// What rebasing HEAD onto a commit would involve, for the rebase picker and its warnings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RebasePreview {
    /// Commits to replay: those in `onto..HEAD` (`git rev-list --count onto..HEAD`). git may
    /// skip some whose change `onto` already has.
    pub commits: usize,
    /// Commits `onto` has that HEAD lacks (`git rev-list --count HEAD..onto`).
    pub onto_ahead: usize,
    /// Merge commits among the commits to replay. A rebase flattens them away, so the UI warns.
    pub merges: usize,
    /// Whether any commit to replay is reachable from a remote-tracking branch: rewriting it
    /// means a force push.
    pub already_pushed: bool,
    /// Other local branches pointing at a commit to replay, sorted. `update_refs` moves them to
    /// the rewritten commits; otherwise they keep the old ones.
    pub dependent_branches: Vec<BString>,
}

/// A rebase of the current branch (or detached HEAD) onto another commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RebaseRequest {
    /// The commit to replay the branch's own commits on.
    pub onto: Oid,
    /// Move other local branches that point into the rewritten range along with it
    /// (`--update-refs`); see [`RebasePreview::dependent_branches`].
    pub update_refs: bool,
    /// Stash local changes first and restore them afterwards (`--autostash`). Without it, a
    /// dirty tree is refused as [`IntegrationOutcome::WouldOverwrite`] listing the changed
    /// files.
    pub autostash: bool,
}

impl Repository {
    /// What rebasing HEAD onto `onto` would involve. Read-only.
    pub fn rebase_preview(&self, onto: Oid) -> Result<RebasePreview, GitError> {
        let head = self.head_commit()?;
        let range = [head.to_string(), format!("^{onto}")];
        let output = self
            .git()
            .args(["rev-list", "--parents", "--end-of-options"])
            .args(&range)
            .background_read()
            .run(&Interrupt::new())?
            .ensure_success()?;
        let commits = parse_oid_lines(&output)?;
        let merges = commits.iter().filter(|line| line.len() > 2).count();
        let replayed: std::collections::HashSet<Oid> = commits
            .iter()
            .filter_map(|line| line.first().copied())
            .collect();
        let onto_ahead = self.count_commits(&[], &[onto.to_string(), format!("^{head}")])?;
        // Commits in the range that no remote-tracking branch reaches; fewer than the range
        // means some were pushed. The second `--not` makes the range positive again.
        // `--ignore-missing` skips a remote-tracking ref that cannot be read (an empty file,
        // a missing object), as `git for-each-ref` and the branch list do; without it one
        // such ref is fatal ("bad object origin/x") and no rebase could be previewed. The
        // range itself was resolved by the walk above.
        let unpushed =
            self.count_commits(&["--ignore-missing", "--not", "--remotes", "--not"], &range)?;
        let already_pushed = !replayed.is_empty() && unpushed < replayed.len();
        let mut dependent_branches: Vec<BString> = self
            .branches()?
            .into_iter()
            .filter(|branch| {
                branch.kind == BranchKind::Local
                    && !branch.is_head
                    && replayed.contains(&branch.oid)
            })
            .map(|branch| branch.name)
            .collect();
        dependent_branches.sort();
        Ok(RebasePreview {
            commits: replayed.len(),
            onto_ahead,
            merges,
            already_pushed,
            dependent_branches,
        })
    }

    /// Replays the current branch's commits on `request.onto` (`git rebase`).
    ///
    /// [`IntegrationOutcome::UpToDate`] when the branch already sits on `onto`, `Done` when the
    /// rebase finished, `Stopped` at a conflicting commit (the operation is
    /// `Operation::Rebase { step, total, .. }`), `WouldOverwrite` when local changes are in
    /// the way and `autostash` is off. [`GitError::Refused`] when the commits to replay hold the
    /// one a shallow clone's history is cut at, whose change is not known.
    ///
    /// Destructive: the write queue records an oplog entry (`OpKind::Rebase`) before it runs.
    pub fn rebase(&self, request: &RebaseRequest) -> Result<IntegrationOutcome, GitError> {
        let head_before = self.head()?.oid();
        if self.is_shallow()
            && let Some(head) = head_before
        {
            let replayed = self
                .git()
                .args(["rev-list", "--end-of-options"])
                .args([head.to_string(), format!("^{}", request.onto)])
                .background_read()
                .run(&Interrupt::new())?
                .ensure_success()?;
            let replayed: Vec<Oid> = parse_oid_lines(&replayed)?.into_iter().flatten().collect();
            self.refuse_change_at_cut(&replayed)?;
        }
        let output = self
            .git()
            .arg("rebase")
            .arg(if request.update_refs {
                "--update-refs"
            } else {
                "--no-update-refs"
            })
            .arg(if request.autostash {
                "--autostash"
            } else {
                "--no-autostash"
            })
            .arg("--end-of-options")
            .arg(request.onto.to_string())
            .run(&Interrupt::new())?;
        self.settle(head_before, output, IfUnchanged::UpToDate)
    }
}
