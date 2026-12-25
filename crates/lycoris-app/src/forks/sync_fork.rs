//! "Sync fork": GitHub brings the fork's default branch up to date with the
//! parent's, then the app fetches. When the two conflict, the local way out is offered:
//! fetch `upstream` and move the local branch forward where that loses nothing.

use std::collections::HashMap;

use gpui::{App, AppContext as _, Entity, Global};
use lycoris_git::{CaptureScope, FastForwardOutcome, FetchRequest, FetchTarget, OpKind, RefError};
use lycoris_github::{RepoRef, SyncKind};
use lycoris_state::{
    NewNotice, Notice, NoticeAction, Placement, RepositoryModel, WriteError, sync_fork,
};
use lycoris_store::RepoId;

use super::remote_repo;
use crate::notices::{self, HandlerKind};
use crate::sync::SyncController;
use crate::sync::controller::{account_for_remote, network_access};
use crate::{AppState, git_jobs};

/// The name of the command, as the palette and the Branches header say it.
pub const SYNC_FORK: &str = "Sync fork";

/// The name of the custom notice action that fetches `upstream` and fast-forwards.
pub const SYNC_LOCALLY_ACTION: &str = "Fetch upstream and fast-forward";

/// The branch each repository's conflicting sync was about.
#[derive(Default)]
struct Conflicts(HashMap<RepoId, String>);

impl Global for Conflicts {}

/// Registers the banner button.
pub(super) fn init(cx: &mut App) {
    notices::register(
        HandlerKind::Custom(SYNC_LOCALLY_ACTION.into()),
        |notice, _, _, cx| sync_locally(notice, cx),
        cx,
    );
}

/// Syncs the active repository's fork on GitHub (module docs). Does nothing when it is not
/// a fork or nobody is signed in for its host.
pub(super) fn run(cx: &mut App) {
    let Some(model) = AppState::global(cx).workspace.read(cx).active(cx).cloned() else {
        return;
    };
    if !super::is_fork(cx) {
        return;
    }
    let repo = model.read(cx).id;
    let (Some(snapshot), Some(repository), Some(fork)) = (
        model.read(cx).snapshot().cloned(),
        model.read(cx).repository().cloned(),
        remote_repo(&model, "origin", cx),
    ) else {
        return;
    };
    let Some(account) = account_for_remote(&snapshot, "origin", cx) else {
        notices::post(
            NewNotice::info("Sign in to GitHub to sync the fork.").scope(repo),
            cx,
        );
        return;
    };
    let writes = AppState::global(cx).github.writes.clone();
    let default = cx.background_spawn(async move { repository.default_branch() });
    cx.spawn(async move |cx| {
        let Ok(Some(default)) = default.await else {
            cx.update(|cx| {
                notices::post(
                    NewNotice::info(
                        "Couldn't tell which branch is the default one, so the fork \
                         wasn't synced.",
                    )
                    .scope(repo),
                    cx,
                );
            });
            return;
        };
        let branch = default.name.to_string();
        let fork = RepoRef::new(fork.owner, fork.name);
        let sent = cx.update(|cx| sync_fork(&writes, account, &fork, &branch, Some(repo), cx));
        let answer = sent.await;
        cx.update(|cx| match answer {
            Ok(outcome) => {
                let title = match outcome.kind {
                    SyncKind::UpToDate => format!("{fork}'s {branch} is already up to date"),
                    SyncKind::FastForward | SyncKind::Merge => {
                        format!("Synced {fork}'s {branch} with its parent")
                    }
                };
                notices::post(
                    NewNotice::success(title)
                        .detail(outcome.message)
                        .scope(repo),
                    cx,
                );
                if outcome.kind != SyncKind::UpToDate
                    && let Some(controller) = SyncController::global(cx)
                {
                    controller.update(cx, |controller, cx| controller.fetch_repository(&model, cx));
                }
            }
            Err(WriteError::Changed) => {
                cx.default_global::<Conflicts>()
                    .0
                    .insert(repo, branch.clone());
                notices::post(
                    NewNotice::warning(format!(
                        "Your fork's {branch} has changes the parent doesn't; sync locally"
                    ))
                    .placement(Placement::Banner)
                    .primary(NoticeAction::Custom(SYNC_LOCALLY_ACTION.into()))
                    .scope(repo),
                    cx,
                );
            }
            Err(error) => {
                notices::post(
                    NewNotice::error("Couldn't sync the fork")
                        .detail(error.to_string())
                        .scope(repo),
                    cx,
                );
            }
        });
    })
    .detach();
}

/// The repository a banner is about.
fn model_of(notice: &Notice, cx: &App) -> Option<Entity<RepositoryModel>> {
    let repo = notice.scope?;
    AppState::global(cx)
        .workspace
        .read(cx)
        .repositories()
        .iter()
        .find(|model| model.read(cx).id == repo)
        .cloned()
}

/// What the local sync did.
enum Local {
    Moved,
    UpToDate,
    Diverged,
    CheckedOut,
    /// `upstream` has no such branch.
    Missing,
}

/// Fetches `upstream` and moves the local branch of the conflicting sync forward to
/// `upstream`'s when it only lacks commits: one network job, one oplog entry.
fn sync_locally(notice: &Notice, cx: &mut App) {
    let Some(model) = model_of(notice, cx) else {
        return;
    };
    let repo = model.read(cx).id;
    let Some(branch) = cx
        .try_global::<Conflicts>()
        .and_then(|conflicts| conflicts.0.get(&repo).cloned())
    else {
        return;
    };
    let (access, runtime) = network_access(cx);
    let scope = CaptureScope::new().with_branch(branch.as_str());
    let job = {
        let branch = branch.clone();
        git_jobs::network_job("Fetching upstream", access, runtime, move |job, net| {
            let repository = job.repository();
            repository.fetch(
                &FetchRequest {
                    target: FetchTarget::Remote("upstream".to_owned()),
                    prune: true,
                },
                net,
                |progress| job.report(progress),
                job.interrupt(),
            )?;
            let Some(target) =
                repository.resolve_commit(&format!("refs/remotes/upstream/{branch}"))?
            else {
                return Ok(Local::Missing);
            };
            Ok::<_, RefError>(match repository.fast_forward_branch(&branch, target)? {
                FastForwardOutcome::Moved { .. } => Local::Moved,
                FastForwardOutcome::UpToDate => Local::UpToDate,
                FastForwardOutcome::Diverged => Local::Diverged,
                FastForwardOutcome::CheckedOut => Local::CheckedOut,
            })
        })
        .destructive(OpKind::FastForward, scope)
    };
    let task = model.update(cx, |model, cx| model.enqueue(job, cx));
    let banner = notice.id;
    cx.spawn(async move |cx| {
        let Ok(outcome) = task.await else {
            return;
        };
        cx.update(|cx| {
            let notice = match (outcome.value, outcome.oplog) {
                (Local::Moved, Some(entry)) => {
                    NewNotice::success(format!("Moved {branch} forward to upstream/{branch}"))
                        .undo(entry)
                }
                (Local::Moved, None) => {
                    NewNotice::success(format!("Moved {branch} forward to upstream/{branch}"))
                }
                (Local::UpToDate, _) => {
                    NewNotice::info(format!("{branch} already has everything from upstream"))
                }
                (Local::Diverged, _) => NewNotice::info(format!(
                    "{branch} and upstream/{branch} have diverged. Merge or rebase {branch} \
                     onto upstream/{branch}, then push."
                )),
                (Local::CheckedOut, _) => NewNotice::info(format!(
                    "{branch} is checked out. Merge upstream/{branch} into it, then push."
                )),
                (Local::Missing, _) => {
                    NewNotice::info(format!("upstream has no branch named {branch}"))
                }
            };
            let center = AppState::global(cx).notices.clone();
            center.update(cx, |center, cx| center.dismiss(banner, cx));
            notices::post(notice.scope(repo), cx);
        });
    })
    .detach();
}
