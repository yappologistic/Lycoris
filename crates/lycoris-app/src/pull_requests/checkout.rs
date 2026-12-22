//! Checking out a pull request from the branch switcher's Pull requests tab
//! (Ctrl+Enter).
//!
//! - **From the repository itself**: a local branch named after the head branch tracks it,
//!   or `pr-<number>-<branch>` when that name is taken by an unrelated branch. A local branch
//!   already tracking it is reused and brought up to date: fast-forwarded to the fetched head
//!   when it is only behind (an undoable [`OpKind::FastForward`]; pulled instead when it is
//!   the current branch), or, when both sides have new commits, switched to with a notice
//!   that offers Pull.
//! - **From a fork**: the fork is added as a remote named after its owner (an existing
//!   remote for the fork is reused), fetched, and tracked the same way.
//! - **From a deleted fork**: GitHub still serves the commits as `refs/pull/<n>/head`; they
//!   are fetched and checked out detached, with a note that there is nothing to push to.
//!
//! When a fork's author did not allow edits from maintainers, a note says pushing will be
//! refused. The switch itself goes through the branch switch (uncommitted changes are
//! carried, stashed or asked about as there).
//!
//! # In a new worktree
//!
//! [`checkout_in_worktree`] fetches the head the same way, then adds a worktree on the local
//! branch in the default folder (`[worktrees] folder`) and switches to it: the worktree the
//! user is in keeps its branch and its changes. A branch that already has a worktree is
//! switched to instead, and a deleted fork's commits get a branch `pr-<number>` (a worktree
//! needs one to be useful).

use bstr::{BString, ByteSlice as _};
use gpui::{App, Entity, Task};
use lycoris_git::{
    AddWorktreeOutcome, BranchKind, CaptureScope, CheckoutTarget, FastForwardOutcome, FetchRequest,
    FetchTarget, Oid, OpKind, PullMode, RefError, WorktreeBranch,
};
use lycoris_github::{PullSummary, RepoRef};
use lycoris_state::{Job, NewNotice, NoticeAction, RepoSnapshot, RepositoryModel};

use super::context::{GitHubRepo, github_repo, remote_repo};
use crate::screens::branches::switch;
use crate::sync::SyncController;
use crate::sync::controller::network_access;
use crate::sync::rejection::PULL_ACTION;
use crate::{AppState, git_jobs, notices};

/// How a pull request's head reaches a local branch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Plan {
    /// Track `remote`/`branch` with local branch `local`, adding `remote` at `add_url` first
    /// when given. `exists`: `local` already tracks it, so it is only fetched and switched to.
    Track {
        remote: String,
        add_url: Option<String>,
        branch: String,
        local: String,
        exists: bool,
    },
    /// The fork is gone: fetch `refs/pull/<number>/head` from `remote` and detach there.
    Detached { remote: String, number: u64 },
}

/// Works out how to check out `pull` of `github`'s repository in `snapshot`.
pub(crate) fn plan(snapshot: &RepoSnapshot, github: &GitHubRepo, pull: &PullSummary) -> Plan {
    let Some(head_repo) = &pull.head.repo else {
        return Plan::Detached {
            remote: github.remote.clone(),
            number: pull.number,
        };
    };
    let branch = pull.head.branch.clone();
    let (remote, add_url) = if *head_repo == github.repo {
        (github.remote.clone(), None)
    } else {
        match remote_for_repo(snapshot, &github.host, head_repo) {
            Some(remote) => (remote, None),
            None => (
                free_remote_name(snapshot, &head_repo.owner),
                Some(fork_url(snapshot, github, head_repo)),
            ),
        }
    };
    let upstream = format!("{remote}/{branch}");
    let locals: Vec<(String, Option<String>)> = snapshot
        .branches
        .iter()
        .filter(|candidate| candidate.kind == BranchKind::Local)
        .map(|candidate| {
            (
                candidate.name.to_str_lossy().into_owned(),
                candidate
                    .upstream
                    .as_ref()
                    .map(|upstream| upstream.name.to_str_lossy().into_owned()),
            )
        })
        .collect();
    let (local, exists) = local_name(&locals, &upstream, &branch, pull.number);
    Plan::Track {
        remote,
        add_url,
        branch,
        local,
        exists,
    }
}

/// The local branch for upstream `upstream`: one already tracking it, else `branch` when
/// free, else `pr-<number>-<branch>`. Returns the name and whether it exists.
pub(crate) fn local_name(
    locals: &[(String, Option<String>)],
    upstream: &str,
    branch: &str,
    number: u64,
) -> (String, bool) {
    if let Some((name, _)) = locals
        .iter()
        .find(|(_, tracking)| tracking.as_deref() == Some(upstream))
    {
        return (name.clone(), true);
    }
    let taken = |name: &str| locals.iter().any(|(local, _)| local == name);
    if !taken(branch) {
        return (branch.to_owned(), false);
    }
    let mut candidate = format!("pr-{number}-{branch}");
    let mut suffix = 2;
    while taken(&candidate) {
        candidate = format!("pr-{number}-{branch}-{suffix}");
        suffix += 1;
    }
    (candidate, false)
}

/// The local remote pointing at `repo` on `host`.
fn remote_for_repo(snapshot: &RepoSnapshot, host: &str, repo: &RepoRef) -> Option<String> {
    snapshot.remotes.iter().find_map(|remote| {
        let hosted = remote_repo(remote)?;
        (hosted.host == host && hosted.owner == repo.owner && hosted.name == repo.name)
            .then(|| remote.name.to_str_lossy().into_owned())
    })
}

/// A remote name for a fork: its owner, or `<owner>-fork` (then numbered) when taken.
fn free_remote_name(snapshot: &RepoSnapshot, owner: &str) -> String {
    let taken = |name: &str| snapshot.remotes.iter().any(|remote| remote.name == name);
    if !taken(owner) {
        return owner.to_owned();
    }
    let mut candidate = format!("{owner}-fork");
    let mut suffix = 2;
    while taken(&candidate) {
        candidate = format!("{owner}-fork-{suffix}");
        suffix += 1;
    }
    candidate
}

/// The fork's URL in the style of the repository's own remote: SSH when that remote uses
/// SSH, else HTTPS.
fn fork_url(snapshot: &RepoSnapshot, github: &GitHubRepo, fork: &RepoRef) -> String {
    let ssh = snapshot
        .remotes
        .iter()
        .find(|remote| remote.name == github.remote.as_str())
        .is_some_and(|remote| {
            let url = remote.fetch_url.to_str_lossy();
            url.starts_with("git@") || url.starts_with("ssh://")
        });
    if ssh {
        format!("git@{}:{}/{}.git", github.host, fork.owner, fork.name)
    } else {
        format!("https://{}/{}/{}.git", github.host, fork.owner, fork.name)
    }
}

/// Checks out `pull`: fetches its head (adding the fork's remote and the tracking branch as
/// needed), then switches to it.
pub(crate) fn checkout(
    model: &Entity<RepositoryModel>,
    github: &GitHubRepo,
    pull: &PullSummary,
    cx: &mut App,
) -> Task<()> {
    let Some(snapshot) = model.read(cx).snapshot().cloned() else {
        return Task::ready(());
    };
    let plan = plan(&snapshot, github, pull);
    let note = push_note(&plan, pull, github, cx);
    let (access, runtime) = network_access(cx);
    let label = format!("Fetching pull request #{}", pull.number);
    let job_plan = plan.clone();
    let job = git_jobs::network_job(label, access, runtime, move |job, net| {
        fetch_head(&job_plan, job, net)
    });
    let task = model.update(cx, |model, cx| model.enqueue(job, cx));
    let model = model.clone();
    let repo_id = model.read(cx).id;
    cx.spawn(async move |cx| {
        let Ok(outcome) = task.await else {
            // A failed fetch is reported by the task list with git's output.
            return;
        };
        let local = match &plan {
            Plan::Track { local, .. } => local.clone(),
            Plan::Detached { .. } => String::new(),
        };
        cx.update(|cx| {
            let target = match outcome.value {
                Fetched::Detach(oid) => CheckoutTarget::Detached(oid),
                Fetched::Ready => CheckoutTarget::Branch(BString::from(local.as_str())),
                Fetched::Behind { head } => {
                    if is_current(&model, &local, cx) {
                        // Moving the checked-out branch moves files: that is a pull.
                        if let Some(controller) = SyncController::global(cx) {
                            controller.update(cx, |c, cx| {
                                c.pull_repository(&model, PullMode::Configured, cx);
                            });
                        }
                    } else {
                        fast_forward(&model, &local, head, cx);
                    }
                    CheckoutTarget::Branch(BString::from(local.as_str()))
                }
                Fetched::Diverged { upstream } => {
                    notices::post(diverged_notice(&local, &upstream).scope(repo_id), cx);
                    CheckoutTarget::Branch(BString::from(local.as_str()))
                }
            };
            switch::switch(&model, target, cx);
            if let Some(note) = note {
                notices::post(note.scope(repo_id), cx);
            }
        });
    })
}

/// Checks a pull request out in a new worktree (see the module documentation), for a
/// pull request of the repository `model`'s GitHub remote; nothing happens when it has
/// none or is not open.
pub fn check_out_in_new_worktree(
    model: &Entity<RepositoryModel>,
    pull: &PullSummary,
    cx: &mut App,
) -> Task<()> {
    let Some(github) = model
        .read(cx)
        .snapshot()
        .and_then(|snapshot| github_repo(snapshot))
    else {
        return Task::ready(());
    };
    checkout_in_worktree(model, &github, pull, cx)
}

/// Checks out `pull` in a new worktree: fetches its head as [`checkout`] does, then
/// adds a worktree on the local branch and switches to it. The worktree of `model` is not
/// touched.
pub(crate) fn checkout_in_worktree(
    model: &Entity<RepositoryModel>,
    github: &GitHubRepo,
    pull: &PullSummary,
    cx: &mut App,
) -> Task<()> {
    let Some(snapshot) = model.read(cx).snapshot().cloned() else {
        return Task::ready(());
    };
    let plan = plan(&snapshot, github, pull);
    let note = push_note(&plan, pull, github, cx);
    let (access, runtime) = network_access(cx);
    let label = format!("Fetching pull request #{}", pull.number);
    let job_plan = plan.clone();
    let job = git_jobs::network_job(label, access, runtime, move |job, net| {
        fetch_head(&job_plan, job, net)
    });
    let task = model.update(cx, |model, cx| model.enqueue(job, cx));
    let model = model.clone();
    let repo_id = model.read(cx).id;
    let number = pull.number;
    cx.spawn(async move |cx| {
        let Ok(outcome) = task.await else {
            // A failed fetch is reported by the task list with git's output.
            return;
        };
        let adding = cx.update(|cx| {
            let branch = match (&plan, outcome.value) {
                // The fork is gone: its commits get a branch of their own to work on.
                (_, Fetched::Detach(oid)) => WorktreeBranch::New {
                    name: format!("pr-{number}").into(),
                    start: oid.to_string().into(),
                },
                (Plan::Track { local, .. }, fetched) => {
                    match fetched {
                        // Queued before the worktree is added, so it checks out the head.
                        Fetched::Behind { head } if !is_current(&model, local, cx) => {
                            fast_forward(&model, local, head, cx);
                        }
                        Fetched::Diverged { upstream } => {
                            notices::post(diverged_notice(local, &upstream).scope(repo_id), cx);
                        }
                        Fetched::Behind { .. } | Fetched::Ready | Fetched::Detach(_) => {}
                    }
                    WorktreeBranch::Existing(local.as_str().into())
                }
                // A detached plan's fetch always answers `Detach`, handled above.
                (Plan::Detached { .. }, _) => return None,
            };
            let name = match &branch {
                WorktreeBranch::Existing(name) | WorktreeBranch::New { name, .. } => {
                    name.to_str_lossy().into_owned()
                }
            };
            let path = crate::worktrees::default_path(model.read(cx), &name, cx);
            Some(crate::worktrees::add_and_switch(&model, path, branch, cx))
        });
        let Some(adding) = adding else {
            return;
        };
        let added = adding.await;
        cx.update(|cx| match added {
            Some(AddWorktreeOutcome::Added { .. }) => {
                if let Some(note) = note {
                    notices::post(note.scope(repo_id), cx);
                }
            }
            // The branch has a worktree already: that is where to work on it.
            Some(AddWorktreeOutcome::CheckedOutElsewhere { path }) => {
                if path == model.read(cx).path() {
                    let notice = NewNotice::info(format!(
                        "Pull request #{number} is already checked out in this worktree"
                    ));
                    notices::post(notice.scope(repo_id), cx);
                } else {
                    crate::worktrees::switch_to(&path, cx);
                }
            }
            Some(refused) => {
                if let Some(why) = crate::worktrees::add_refusal(&refused, cx) {
                    let notice = NewNotice::warning(format!(
                        "Couldn't check out pull request #{number} in a new worktree: {why}"
                    ));
                    notices::post(notice.scope(repo_id), cx);
                }
            }
            // The job failed and said so in the notice centre.
            None => {}
        });
    })
}

/// What the fetch found, for the switch that follows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Fetched {
    /// Detach at this commit (the fork is gone).
    Detach(Oid),
    /// The local branch is ready: just created, at the head, or ahead of it.
    Ready,
    /// The existing local branch is behind the fetched `head`.
    Behind { head: Oid },
    /// The existing local branch and `upstream` (`origin/fix`) each have commits the other
    /// lacks.
    Diverged { upstream: String },
}

/// Whether `local` is the branch checked out in `model`'s repository.
fn is_current(model: &Entity<RepositoryModel>, local: &str, cx: &App) -> bool {
    model
        .read(cx)
        .snapshot()
        .and_then(|snapshot| snapshot.head.branch_name().map(|name| name == local))
        .unwrap_or(false)
}

/// Queues the undoable fast-forward of `local` to `head` (before the switch, which queues
/// behind it) and says so once it moved.
pub(super) fn fast_forward(model: &Entity<RepositoryModel>, local: &str, head: Oid, cx: &mut App) {
    let name = local.to_owned();
    let job = Job::local(format!("Fast-forwarding {local}"), move |job| {
        job.repository().fast_forward_branch(&name, head)
    })
    .destructive(OpKind::FastForward, CaptureScope::new().with_branch(local));
    let task = model.update(cx, |model, cx| model.enqueue(job, cx));
    let repo_id = model.read(cx).id;
    let local = local.to_owned();
    cx.spawn(async move |cx| {
        if let Ok(outcome) = task.await
            && matches!(outcome.value, FastForwardOutcome::Moved { .. })
        {
            cx.update(|cx| {
                let notice = NewNotice::info(format!(
                    "Fast-forwarded {local} to the pull request's latest commit"
                ));
                notices::post(notice.scope(repo_id), cx);
            });
        }
    })
    .detach();
}

/// The notice for an existing branch that diverged from the pull request's head.
pub(super) fn diverged_notice(local: &str, upstream: &str) -> NewNotice {
    NewNotice::warning(format!("{local} and {upstream} have diverged"))
        .detail(
            "Both have commits the other doesn't. Pull to merge or rebase them, or reset your \
             branch to the pull request's from Branches.",
        )
        .primary(NoticeAction::Custom(PULL_ACTION.into()))
}

/// The git half of a checkout, on the write queue: fetches the head (adding the fork's
/// remote and creating the tracking branch as needed) and says how the local branch stands.
pub(super) fn fetch_head(
    plan: &Plan,
    job: &lycoris_state::JobContext<'_>,
    net: &lycoris_git::GitEnv,
) -> Result<Fetched, RefError> {
    let repository = job.repository();
    match plan {
        Plan::Detached { remote, number } => {
            let oid = repository.fetch_pull_request(
                remote,
                *number,
                None,
                net,
                |progress| job.report(progress),
                job.interrupt(),
            )?;
            Ok(Fetched::Detach(oid))
        }
        Plan::Track {
            remote,
            add_url,
            branch,
            local,
            exists,
        } => {
            if let Some(url) = add_url
                && !repository
                    .remotes()?
                    .iter()
                    .any(|known| known.name == remote.as_str())
            {
                repository.add_remote(remote, url)?;
            }
            let request = FetchRequest {
                target: FetchTarget::Remote(remote.clone()),
                prune: false,
            };
            repository.fetch(
                &request,
                net,
                |progress| job.report(progress),
                job.interrupt(),
            )?;
            let tracking = format!("refs/remotes/{remote}/{branch}");
            let head = repository.resolve_commit(&tracking)?;
            if !exists {
                // Never a branch at `HEAD` instead: the fetch did not bring this one (deleted, or
                // outside what the remote is set to fetch).
                let head = head.ok_or_else(|| RefError::NotFound {
                    name: format!("{remote}/{branch}"),
                })?;
                repository.create_branch(local, Some(head))?;
                repository.set_upstream(local, Some(&format!("{remote}/{branch}")))?;
                return Ok(Fetched::Ready);
            }
            let (Some(head), Some(tip)) = (
                head,
                repository.resolve_commit(&format!("refs/heads/{local}"))?,
            ) else {
                return Ok(Fetched::Ready);
            };
            Ok(match repository.merge_base(tip, head)? {
                Some(base) if base == head => Fetched::Ready,
                Some(base) if base == tip => Fetched::Behind { head },
                _ => Fetched::Diverged {
                    upstream: format!("{remote}/{branch}"),
                },
            })
        }
    }
}

/// The note shown after the checkout when pushing will not work: a deleted fork, or a fork
/// whose author did not allow edits from maintainers.
fn push_note(plan: &Plan, pull: &PullSummary, github: &GitHubRepo, cx: &App) -> Option<NewNotice> {
    if matches!(plan, Plan::Detached { .. }) {
        return Some(NewNotice::warning(
            "This pull request's fork was deleted; you can't push to it",
        ));
    }
    let fork = pull
        .head
        .repo
        .as_ref()
        .filter(|repo| **repo != github.repo)?;
    let viewer = AppState::global(cx)
        .session
        .read(cx)
        .account_for_hosted(&github.host, &github.repo)
        .map(|account| account.key.login.clone());
    let own = viewer.as_deref() == Some(fork.owner.as_str());
    (!own && pull.maintainer_can_modify == Some(false)).then(|| {
        NewNotice::warning("You can't push to this branch")
            .detail("Its author did not allow edits from maintainers.")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn locals(entries: &[(&str, Option<&str>)]) -> Vec<(String, Option<String>)> {
        entries
            .iter()
            .map(|(name, upstream)| ((*name).to_owned(), upstream.map(str::to_owned)))
            .collect()
    }

    #[test]
    fn a_branch_already_tracking_the_head_is_reused() {
        let known = locals(&[("mine", Some("origin/fix")), ("fix", None)]);
        assert_eq!(
            local_name(&known, "origin/fix", "fix", 7),
            ("mine".to_owned(), true)
        );
    }

    #[test]
    fn a_taken_name_gets_the_pull_request_number() {
        let known = locals(&[("fix", Some("origin/other")), ("pr-7-fix", None)]);
        assert_eq!(
            local_name(&known, "bob/fix", "fix", 7),
            ("pr-7-fix-2".to_owned(), false)
        );
        assert_eq!(
            local_name(&known, "bob/feature", "feature", 7),
            ("feature".to_owned(), false)
        );
    }
}
