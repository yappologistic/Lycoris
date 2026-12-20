//! The one button of the empty Changes screen: the next useful step once nothing is left to
//! commit.
//!
//! Chosen in this order, from facts already in memory (the repository snapshot and the
//! title bar's pull request indicator), so drawing it asks git and GitHub nothing:
//!
//! 1. the branch has no upstream (and the repository a remote): **Publish branch**;
//! 2. it is behind its upstream: **Pull N commits** (also when it has commits of its own:
//!    pulling comes first, as on the sync button, which follows the same [`SyncVerb`]);
//! 3. it is ahead: **Push N commits**;
//! 4. it is pushed to GitHub, is not the default branch and has no pull request yet:
//!    **Create pull request…**, exactly when the title bar offers the same;
//! 5. otherwise **Open in editor**.
//!
//! The default branch is the one the clone recorded for the branch's remote
//! (`refs/remotes/<remote>/HEAD`, set by `git clone` and `git remote set-head`):
//! [`RemoteDefault`], read off the UI thread when the refs change, never while drawing. Until
//! it is known, or when the clone recorded none, `main` and `master` count as the default.

use bstr::ByteSlice as _;
use gpui::{AppContext as _, Context, Entity, Task};
use lycoris_git::Repository;
use lycoris_state::{RepoSnapshot, RepositoryModel};
use lycoris_store::RepoId;

use super::Changes;
use crate::pull_requests::context::head_branch;
use crate::sync::verb::SyncVerb;

/// What the empty Changes screen offers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NextStep {
    /// Push the branch for the first time and track it.
    PublishBranch,
    /// Bring in the upstream's new commits.
    Pull {
        /// Commits to pull.
        behind: usize,
    },
    /// Send the local commits.
    Push {
        /// Commits to push.
        ahead: usize,
    },
    /// Open the create dialog for the pushed branch.
    CreatePullRequest,
    /// Nothing waits: go and write some code.
    OpenInEditor,
}

impl NextStep {
    /// The step for `snapshot` (`None` while nothing is read yet). `can_create_pull_request`
    /// says whether the current branch is on GitHub without a pull request (the default
    /// branch excluded by the caller, [`RemoteDefault::is_default`]); it matters only once
    /// there is nothing to sync.
    pub(crate) fn of(snapshot: Option<&RepoSnapshot>, can_create_pull_request: bool) -> NextStep {
        let Some(snapshot) = snapshot else {
            return NextStep::OpenInEditor;
        };
        Self::after(SyncVerb::of(snapshot), can_create_pull_request)
    }

    /// The step once the sync button's `verb` is known.
    fn after(verb: SyncVerb, can_create_pull_request: bool) -> NextStep {
        match verb {
            SyncVerb::PublishBranch => NextStep::PublishBranch,
            SyncVerb::Pull { behind, .. } => NextStep::Pull { behind },
            SyncVerb::Push { ahead } => NextStep::Push { ahead },
            SyncVerb::Fetch if can_create_pull_request => NextStep::CreatePullRequest,
            // Publishing a whole repository is a decision about where it lives, not the
            // next step of every clean working tree.
            SyncVerb::Fetch | SyncVerb::PublishRepository => NextStep::OpenInEditor,
        }
    }

    /// The button's element id.
    pub(crate) fn id(self) -> &'static str {
        match self {
            NextStep::PublishBranch => "empty-publish",
            NextStep::Pull { .. } => "empty-pull",
            NextStep::Push { .. } => "empty-push",
            NextStep::CreatePullRequest => "empty-create-pull-request",
            NextStep::OpenInEditor => "empty-open-editor",
        }
    }

    /// The button's label, named as the command it runs is named everywhere else.
    pub(crate) fn label(self) -> String {
        let commits = |count: usize| {
            if count == 1 {
                "1 commit".to_owned()
            } else {
                format!("{count} commits")
            }
        };
        match self {
            NextStep::PublishBranch => SyncVerb::PublishBranch.label().to_owned(),
            NextStep::Pull { behind } => format!("Pull {}", commits(behind)),
            NextStep::Push { ahead } => format!("Push {}", commits(ahead)),
            NextStep::CreatePullRequest => crate::pull_requests::CREATE_NAME.to_owned(),
            NextStep::OpenInEditor => "Open in editor".to_owned(),
        }
    }
}

/// The default branch of the remote the current branch is pushed to, as the clone recorded
/// it (module docs). A pull request from the default branch is never the next step.
#[derive(Default)]
pub(super) struct RemoteDefault {
    /// The repository, remote and refs generation the last read was for.
    read_for: Option<(RepoId, String, u64)>,
    /// The default branch's name on that remote; `None` while unknown.
    name: Option<String>,
    task: Option<Task<()>>,
}

impl RemoteDefault {
    /// Whether `branch` (its name on the remote) is the default branch: the recorded one when
    /// known, else `main` or `master` by name.
    pub(super) fn is_default(&self, branch: &str) -> bool {
        match &self.name {
            Some(name) => name == branch,
            None => matches!(branch, "main" | "master"),
        }
    }
}

impl Changes {
    /// Reads the default branch of the current branch's remote again when the repository, the
    /// remote or the refs changed since the last read. A branch on no remote needs none.
    pub(super) fn read_remote_default(
        &mut self,
        model: &Entity<RepositoryModel>,
        snapshot: &RepoSnapshot,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(remote) = head_branch(snapshot)
            .and_then(|head| head.pushed)
            .map(|pushed| pushed.remote)
        else {
            return;
        };
        let Some(repository) = model.read(cx).repository().cloned() else {
            return;
        };
        let key = (model.read(cx).id, remote.clone(), snapshot.refs_generation);
        let known = &mut self.remote_default;
        if known.read_for.as_ref() == Some(&key) {
            return;
        }
        // Another repository or remote: the name read for the last one says nothing here.
        if known
            .read_for
            .as_ref()
            .is_none_or(|(repo, read_remote, _)| (repo, read_remote) != (&key.0, &key.1))
        {
            known.name = None;
        }
        known.read_for = Some(key);
        let read = cx.background_spawn(async move { recorded_default(&repository, &remote) });
        known.task = Some(cx.spawn(async move |this, cx| {
            let name = read.await;
            this.update(cx, |this, cx| {
                this.remote_default.name = name;
                this.remote_default.task = None;
                cx.notify();
            })
            .ok();
        }));
    }
}

/// The branch `refs/remotes/<remote>/HEAD` names, by its name on `remote`. `None` when the
/// clone recorded no `HEAD` for it, the branch it names is gone, or git fails. Blocks.
fn recorded_default(repository: &Repository, remote: &str) -> Option<String> {
    let read = || -> Result<Option<String>, lycoris_git::GitError> {
        let Some(head) = repository.resolve_commit(&format!("refs/remotes/{remote}/HEAD"))? else {
            return Ok(None);
        };
        // Without a recorded `HEAD` this falls back to `main`, then `master`: a guess, which
        // the commit `HEAD` resolved to rules out.
        let Some((name, tip)) = repository.remote_default_branch(remote)? else {
            return Ok(None);
        };
        if tip != head {
            return Ok(None);
        }
        let prefix = format!("{remote}/");
        Ok(name
            .to_str()
            .ok()
            .and_then(|name| name.strip_prefix(&prefix))
            .map(str::to_owned))
    };
    read().unwrap_or_else(|error| {
        tracing::debug!(%error, "couldn't read the remote's default branch");
        None
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn syncing_comes_before_a_pull_request_and_the_editor_last() {
        let step = NextStep::after;
        assert_eq!(step(SyncVerb::PublishBranch, true), NextStep::PublishBranch);
        // Diverged: pulling comes first, as on the sync button.
        assert_eq!(
            step(
                SyncVerb::Pull {
                    behind: 2,
                    ahead: 1
                },
                true
            ),
            NextStep::Pull { behind: 2 }
        );
        assert_eq!(
            step(SyncVerb::Push { ahead: 3 }, true),
            NextStep::Push { ahead: 3 }
        );
        assert_eq!(step(SyncVerb::Fetch, true), NextStep::CreatePullRequest);
        assert_eq!(step(SyncVerb::Fetch, false), NextStep::OpenInEditor);
        assert_eq!(
            step(SyncVerb::PublishRepository, true),
            NextStep::OpenInEditor
        );
        assert_eq!(NextStep::of(None, true), NextStep::OpenInEditor);
    }

    #[test]
    fn labels_count_commits_and_reuse_the_commands_names() {
        assert_eq!(NextStep::Pull { behind: 1 }.label(), "Pull 1 commit");
        assert_eq!(NextStep::Push { ahead: 4 }.label(), "Push 4 commits");
        assert_eq!(NextStep::PublishBranch.label(), "Publish branch");
        assert_eq!(NextStep::CreatePullRequest.label(), "Create pull request…");
    }

    #[test]
    fn the_recorded_default_branch_wins_over_the_usual_names() {
        let unknown = RemoteDefault::default();
        assert!(unknown.is_default("main") && unknown.is_default("master"));
        assert!(!unknown.is_default("feature/main"));
        let trunk = RemoteDefault {
            name: Some("trunk".to_owned()),
            ..RemoteDefault::default()
        };
        assert!(trunk.is_default("trunk"));
        assert!(!trunk.is_default("main") && !trunk.is_default("master"));
    }
}
