//! Branch writes as write-queue jobs, shared by the Branches screen, the branch switcher and
//! the tags feature: create, switch, rename, delete (locally and on the remote) and set the
//! upstream.
//!
//! Creating, renaming, deleting and switching are recorded in the oplog, so Undo reverses
//! them.
//!
//! Switching follows `behaviour.on_switch_with_changes` ([`SwitchPlan`]). While a just-opened
//! repository's working tree is still being read (`RepoSnapshot::status_pending`) its status
//! is unknown, not clean: a switch asked for then first reads the status in the write queue
//! and decides from that ([`checkout`]), so the setting holds from the first frame on. Jobs started from a dialog are quiet and return their failure as a sentence the
//! dialog shows next to its field; the others leave failures to the write queue, which posts
//! them.

use bstr::{BString, ByteSlice as _};
use gpui::{App, AppContext as _, Entity, SharedString, Task};
use lycoris_git::{
    CaptureScope, CarryChanges, CheckoutOutcome, CheckoutTarget, DeleteOutcome, GitError, Oid,
    OpKind, PushOutcome, PushRequest, RefError, Status, Unmerged,
};
use lycoris_state::{
    Job, JobError, JobOutcome, NewNotice, NoticeAction, RepoSnapshot, RepositoryModel,
};
use lycoris_store::SwitchWithChanges;

use crate::AppState;
use crate::notices;
use crate::sync::controller::{account_for_remote, push_job};
use crate::sync::rejection;

/// What switching branches does with the working tree's changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SwitchPlan {
    /// Switch now, doing this with the changes.
    Go(CarryChanges),
    /// There are changes and the setting says to ask.
    Ask,
}

impl SwitchPlan {
    /// The plan for a working tree with `status` under the `setting`.
    pub(crate) fn of(status: &Status, setting: SwitchWithChanges) -> SwitchPlan {
        if !has_tracked_changes(status) {
            return SwitchPlan::Go(CarryChanges::Carry);
        }
        match setting {
            SwitchWithChanges::Ask => SwitchPlan::Ask,
            SwitchWithChanges::Bring => SwitchPlan::Go(CarryChanges::Carry),
            SwitchWithChanges::Stash => SwitchPlan::Go(CarryChanges::Stash),
        }
    }

    /// The plan for the active settings.
    ///
    /// A snapshot whose status is still pending plans a plain switch; [`checkout`] then
    /// reads the status before it switches and plans again, so this is safe to act on.
    pub(crate) fn current(snapshot: &RepoSnapshot, cx: &App) -> SwitchPlan {
        SwitchPlan::of(&snapshot.status, switch_setting(cx))
    }
}

/// `behaviour.on_switch_with_changes` as set now.
fn switch_setting(cx: &App) -> SwitchWithChanges {
    let settings = AppState::global(cx).settings.read(cx).settings();
    settings.behaviour.on_switch_with_changes
}

/// Whether the working tree or index has changes to tracked files. Untracked files alone
/// never stop a switch (git refuses only when the target has the same paths, and says so).
pub(crate) fn has_tracked_changes(status: &Status) -> bool {
    status.entries.iter().any(|entry| {
        entry.conflict.is_some()
            || entry.index.is_some()
            || entry
                .worktree
                .is_some_and(|change| change != lycoris_git::Change::Untracked)
    })
}

/// The sentence a dialog shows for a failed branch or tag write.
pub(crate) fn ref_error_text(error: &JobError<RefError>, noun: &str) -> SharedString {
    match error {
        JobError::Failed(RefError::InvalidName { .. }) => {
            format!("That isn't a valid {noun} name.").into()
        }
        JobError::Failed(RefError::Exists { name }) => {
            format!("A {noun} named “{name}” already exists.").into()
        }
        JobError::Failed(RefError::NotFound { name }) => {
            format!("“{name}” no longer exists.").into()
        }
        JobError::Failed(RefError::CheckedOut { name }) => {
            format!("“{name}” is checked out in another worktree.").into()
        }
        // A refusal is already a whole sentence saying what to do (no commit to branch from).
        JobError::Failed(RefError::Git(GitError::Refused { reason })) => reason.clone().into(),
        other => format!("Couldn't do it: {other}").into(),
    }
}

/// Creates the local branch `name` at `start` (`HEAD` when `None`). Quiet: the failure comes
/// back as a sentence for the dialog.
pub(crate) fn create_branch(
    model: &Entity<RepositoryModel>,
    name: String,
    start: Option<Oid>,
    cx: &mut App,
) -> Task<Result<(), SharedString>> {
    let scope = CaptureScope::new().with_branch(name.as_str());
    let job = Job::local(format!("Creating branch {name}"), move |job| {
        job.repository().create_branch(&name, start)
    })
    .destructive(OpKind::BranchCreate, scope)
    .quiet();
    let task = model.update(cx, |model, cx| model.enqueue(job, cx));
    cx.background_spawn(async move {
        task.await
            .map(|_| ())
            .map_err(|error| ref_error_text(&error, "branch"))
    })
}

/// Creates the local branch `name` at `HEAD` and switches to it with the changes there are.
/// This is one job, so that nothing asked for meanwhile lands on the branch that is left. When
/// git does not switch, the branch is not kept. When it does and still reports an error, as
/// after a failing post-checkout hook, a notice says so. Quiet otherwise, as [`create_branch`]
/// is.
pub(crate) fn create_and_switch(
    model: &Entity<RepositoryModel>,
    name: String,
    cx: &mut App,
) -> Task<Result<(), SharedString>> {
    let branch = name.clone();
    let target = CheckoutTarget::Branch(name.as_str().into());
    let scope = CaptureScope::checkout(&target, CarryChanges::Carry).with_branch(name.as_str());
    let job = Job::local(format!("Creating branch {name}"), move |job| {
        let repository = job.repository();
        repository.create_branch(&name, None)?;
        let error = match repository.checkout(&target, CarryChanges::Carry) {
            Ok(CheckoutOutcome::Switched) => return Ok(None),
            Ok(CheckoutOutcome::WouldOverwrite { .. }) => GitError::Refused {
                reason: "Your changes are in the way of the new branch.".to_owned(),
            },
            Err(error) => error,
        };
        let on_it = repository
            .head()
            .is_ok_and(|head| head.branch_name().is_some_and(|on| *on == name.as_str()));
        if on_it {
            return Ok(Some(match error {
                GitError::Failed { stderr, .. } => stderr,
                error => error.to_string(),
            }));
        }
        // Refused, as during a merge: without the branch, asking again later works.
        if let Err(kept) = repository.delete_branch(&name, Unmerged::Refuse) {
            tracing::warn!(%kept, "the branch that was not switched to stays");
        }
        Err(RefError::Git(error))
    })
    .destructive(OpKind::Checkout, scope)
    .quiet();
    let task = model.update(cx, |model, cx| model.enqueue(job, cx));
    let repository = model.read(cx).id;
    cx.spawn(async move |cx| {
        let done = task
            .await
            .map_err(|error| ref_error_text(&error, "branch"))?;
        if let Some(problem) = done.value {
            // git's own line comes first in its output; the hook's words are what is new.
            let said = problem
                .lines()
                .map(str::trim)
                .find(|line| !line.is_empty() && !line.starts_with("Switched to "))
                .unwrap_or("a hook failed");
            let title = format!("Switched to {branch}, but git reported a problem: {said}");
            let notice = NewNotice::warning(title)
                .detail(problem.clone())
                .action(NoticeAction::CopyDetails)
                .scope(repository);
            cx.update(|cx| {
                notices::post(notice, cx);
            });
        }
        Ok(())
    })
}

/// Switches to `target`, doing `carry` with the changes. `None` when the job failed (the write
/// queue has said why); a `WouldOverwrite` value lists the files in the way.
///
/// While the repository's status is still pending, a switch that would bring the changes
/// along was planned without knowing whether there are any. It first reads the status (a
/// job in the write queue, off the UI thread) and follows the setting for what it finds:
/// bring, stash, or ask in [`SwitchDialog`](super::switch::SwitchDialog), in which case this
/// resolves to `None` and the dialog's answer switches.
pub(crate) fn checkout(
    model: &Entity<RepositoryModel>,
    target: CheckoutTarget,
    carry: CarryChanges,
    cx: &mut App,
) -> Task<Option<JobOutcome<CheckoutOutcome>>> {
    let status_pending = model
        .read(cx)
        .snapshot()
        .is_some_and(|snapshot| snapshot.status_pending);
    if status_pending && carry == CarryChanges::Carry {
        return checkout_after_reading_status(model, target, cx);
    }
    enqueue_checkout(model, target, carry, cx)
}

/// Reads the working tree's status, then switches to `target` as the setting says for it
/// (see [`checkout`]).
fn checkout_after_reading_status(
    model: &Entity<RepositoryModel>,
    target: CheckoutTarget,
    cx: &mut App,
) -> Task<Option<JobOutcome<CheckoutOutcome>>> {
    let setting = switch_setting(cx);
    let read = Job::local("Reading the working tree", |job| {
        job.repository().status(job.interrupt())
    });
    let read = model.update(cx, |model, cx| model.enqueue(read, cx));
    let model = model.clone();
    cx.spawn(async move |cx| {
        let status = read.await.ok()?.value;
        let switching = cx.update(|cx| match SwitchPlan::of(&status, setting) {
            SwitchPlan::Go(carry) => Some(enqueue_checkout(&model, target, carry, cx)),
            SwitchPlan::Ask => {
                super::switch::ask(&model, target, cx);
                None
            }
        });
        switching?.await
    })
}

/// Enqueues the switch itself.
fn enqueue_checkout(
    model: &Entity<RepositoryModel>,
    target: CheckoutTarget,
    carry: CarryChanges,
    cx: &mut App,
) -> Task<Option<JobOutcome<CheckoutOutcome>>> {
    let label = format!("Switching to {}", target_label(&target));
    let scope = CaptureScope::checkout(&target, carry);
    let job = Job::local(label, move |job| job.repository().checkout(&target, carry))
        .destructive(OpKind::Checkout, scope);
    let task = model.update(cx, |model, cx| model.enqueue(job, cx));
    let model = model.clone();
    cx.spawn(async move |cx| {
        let outcome = task.await.ok()?;
        // Back on a branch left with "Stash changes": offer that stash.
        cx.update(|cx| super::auto_stash::offer_on_return(&model, &outcome, cx));
        Some(outcome)
    })
}

/// The name a checkout target is shown by.
pub(crate) fn target_label(target: &CheckoutTarget) -> String {
    match target {
        CheckoutTarget::Branch(name) | CheckoutTarget::Tag(name) => name.to_string(),
        CheckoutTarget::RemoteBranch { branch, .. } => branch.to_string(),
        CheckoutTarget::Detached(oid) => oid.to_string().chars().take(7).collect(),
    }
}

/// Renames the local branch `from` to `to`. Quiet: the failure comes back as a sentence for
/// the dialog.
pub(crate) fn rename_branch(
    model: &Entity<RepositoryModel>,
    from: String,
    to: String,
    cx: &mut App,
) -> Task<Result<(), SharedString>> {
    let scope = CaptureScope::new()
        .with_branch(from.as_str())
        .with_branch(to.as_str());
    // A pin follows its branch to the new name.
    let pin = (
        model.read(cx).id,
        format!("refs/heads/{from}"),
        format!("refs/heads/{to}"),
    );
    let job = Job::local(format!("Renaming branch {from}"), move |job| {
        job.repository().rename_branch(&from, &to)
    })
    .destructive(OpKind::BranchRename, scope)
    .quiet();
    let task = model.update(cx, |model, cx| model.enqueue(job, cx));
    let workspace = AppState::global(cx).workspace.clone();
    cx.spawn(async move |cx| {
        let renamed = task
            .await
            .map(|_| ())
            .map_err(|error| ref_error_text(&error, "branch"));
        if renamed.is_ok() {
            let (id, old, new) = pin;
            cx.update(|cx| {
                workspace.update(cx, |workspace, cx| {
                    workspace.branch_renamed(id, &old, &new, cx).detach();
                });
            });
        }
        renamed
    })
}

/// Renames the branch on `remote` after a local rename from `old` to `new`: pushes `new`,
/// makes it the upstream, and deletes `old` there. The upstream setting still names the old
/// remote branch after the local rename, so it is cleared first, or the push would go there.
pub(crate) fn rename_on_remote(
    model: &Entity<RepositoryModel>,
    remote: &str,
    old: String,
    new: &str,
    cx: &mut App,
) -> Task<Option<PushOutcome>> {
    let unset = {
        let new = new.to_owned();
        Job::local("Clearing the upstream", move |job| {
            job.repository().set_upstream(&new, None)
        })
    };
    let request = PushRequest {
        remote: remote.to_owned(),
        branch: Some(new.to_owned()),
        set_upstream: true,
        delete_branches: vec![old],
        ..PushRequest::default()
    };
    // The write queue runs jobs in order, so the push sees the cleared upstream.
    model
        .update(cx, |model, cx| model.enqueue(unset, cx))
        .detach();
    run_push(model, format!("Renaming {new} on {remote}"), request, cx)
}

/// Deletes the local branch `name`; with [`Unmerged::Delete`], also when its commits are not
/// merged. A deleted branch gets a toast with Undo. Quiet: the failure comes back as a
/// sentence.
pub(crate) fn delete_branch(
    model: &Entity<RepositoryModel>,
    name: String,
    unmerged: Unmerged,
    cx: &mut App,
) -> Task<Result<DeleteOutcome, SharedString>> {
    let scope = CaptureScope::new().with_branch(name.as_str());
    let label = format!("Deleting branch {name}");
    let job = {
        let name = name.clone();
        Job::local(label, move |job| {
            job.repository().delete_branch(&name, unmerged)
        })
        .destructive(OpKind::BranchDelete, scope)
        .quiet()
    };
    let repo = model.read(cx).id;
    let task = model.update(cx, |model, cx| model.enqueue(job, cx));
    let notices = AppState::global(cx).notices.clone();
    cx.spawn(async move |cx| {
        let outcome = task
            .await
            .map_err(|error| ref_error_text(&error, "branch"))?;
        if let (DeleteOutcome::Deleted { .. }, Some(entry)) = (outcome.value, outcome.oplog) {
            notices.update(cx, |notices, cx| {
                notices.post(
                    NewNotice::success(format!("Deleted branch {name}"))
                        .undo(entry)
                        .scope(repo),
                    cx,
                );
            });
        }
        Ok(outcome.value)
    })
}

/// Deletes the branch `branch` on `remote` (git also drops the remote-tracking branch). Not
/// undoable: the caller has asked.
pub(crate) fn delete_on_remote(
    model: &Entity<RepositoryModel>,
    remote: String,
    branch: String,
    cx: &mut App,
) -> Task<Option<PushOutcome>> {
    let label = format!("Deleting {branch} on {remote}");
    let request = PushRequest {
        remote,
        delete_branches: vec![branch],
        ..PushRequest::default()
    };
    run_push(model, label, request, cx)
}

/// Pushes the local branch `branch` to `remote` and makes the pushed branch its upstream.
pub(crate) fn publish(
    model: &Entity<RepositoryModel>,
    remote: String,
    branch: String,
    cx: &mut App,
) -> Task<Option<PushOutcome>> {
    let label = format!("Publishing {branch} to {remote}");
    let request = PushRequest {
        remote,
        branch: Some(branch),
        set_upstream: true,
        ..PushRequest::default()
    };
    run_push(model, label, request, cx)
}

/// Runs a push in `model`'s repository and shows a refusal as the push-rejected banner. The
/// outcome is `None` when the job failed (the write queue said why).
pub(crate) fn run_push(
    model: &Entity<RepositoryModel>,
    label: String,
    request: PushRequest,
    cx: &mut App,
) -> Task<Option<PushOutcome>> {
    let remote = request.remote.clone();
    let repo = model.read(cx).id;
    let account = model
        .read(cx)
        .snapshot()
        .and_then(|snapshot| account_for_remote(snapshot, &remote, cx));
    let branch = request.branch.clone();
    let job = push_job(label, request, cx);
    let task = model.update(cx, |model, cx| model.enqueue(job, cx));
    let notices = AppState::global(cx).notices.clone();
    let model = model.clone();
    cx.spawn(async move |cx| {
        let outcome = match task.await {
            Ok(outcome) => outcome.value,
            Err(error) => {
                // A push the account has no permission for may offer a fork.
                if let Some(branch) = &branch {
                    cx.update(|cx| crate::forks::push_failed(&model, &remote, branch, &error, cx));
                }
                return None;
            }
        };
        if let PushOutcome::Rejected { reason, .. } = &outcome {
            let context = rejection::Context {
                remote,
                account,
                forced: false,
            };
            notices.update(cx, |notices, cx| {
                rejection::post(notices, repo, reason, &context, cx);
            });
        }
        Some(outcome)
    })
}

/// Sets the upstream of the local branch `branch` to the remote-tracking branch `upstream`
/// (`origin/main`), or removes it.
pub(crate) fn set_upstream(
    model: &Entity<RepositoryModel>,
    branch: String,
    upstream: Option<String>,
    cx: &mut App,
) -> Task<Result<(), JobError<GitError>>> {
    let label = match &upstream {
        Some(upstream) => format!("Tracking {upstream}"),
        None => format!("Untracking {branch}"),
    };
    let job = Job::local(label, move |job| {
        job.repository().set_upstream(&branch, upstream.as_deref())
    });
    let task = model.update(cx, |model, cx| model.enqueue(job, cx));
    cx.background_spawn(async move { task.await.map(|_| ()) })
}

/// How a commit is named in a dialog: the current branch's name when `oid` is `None` or the
/// `HEAD` commit, else a local branch at it, a tag at it, or the short id.
pub(crate) fn commit_label(snapshot: &RepoSnapshot, oid: Option<Oid>) -> SharedString {
    let head = snapshot.head.oid();
    if (oid.is_none() || oid == head)
        && let Some(name) = snapshot.head.branch_name()
    {
        return name.to_string().into();
    }
    let Some(oid) = oid.or(head) else {
        return "HEAD".into();
    };
    let branch = snapshot
        .branches
        .iter()
        .find(|branch| branch.kind == lycoris_git::BranchKind::Local && branch.oid == oid)
        .map(|branch| branch.name.to_string());
    let tag = || {
        snapshot
            .tags
            .iter()
            .find(|tag| tag.target == oid)
            .map(|tag| tag.name.to_string())
    };
    branch
        .or_else(tag)
        .unwrap_or_else(|| oid.to_string().chars().take(7).collect())
        .into()
}

/// The remote and the branch name there for a remote-tracking branch's short name
/// (`origin/feature/x` → `origin`, `feature/x`), using the longest matching remote name.
pub(crate) fn split_remote_branch(
    snapshot: &RepoSnapshot,
    name: &[u8],
) -> Option<(BString, BString)> {
    let remote = crate::sync::verb::remote_of(name.as_bstr(), &snapshot.remotes)?;
    let branch = crate::sync::verb::name_on_remote(name.as_bstr(), remote)?;
    Some((remote.name.clone(), branch.into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use lycoris_git::{Change, StatusEntry};

    fn snapshot_with(entries: Vec<StatusEntry>) -> Status {
        Status {
            entries,
            ..Status::default()
        }
    }

    fn entry(index: Option<Change>, worktree: Option<Change>) -> StatusEntry {
        StatusEntry {
            path: "a".into(),
            index,
            index_oid: None,
            worktree,
            renamed_from: None,
            conflict: None,
            submodule: None,
        }
    }

    #[test]
    fn untracked_files_alone_switch_without_asking() {
        let untracked = snapshot_with(vec![entry(None, Some(Change::Untracked))]);
        assert_eq!(
            SwitchPlan::of(&untracked, SwitchWithChanges::Ask),
            SwitchPlan::Go(CarryChanges::Carry)
        );
        let modified = snapshot_with(vec![entry(None, Some(Change::Modified))]);
        assert_eq!(
            SwitchPlan::of(&modified, SwitchWithChanges::Ask),
            SwitchPlan::Ask
        );
        assert_eq!(
            SwitchPlan::of(&modified, SwitchWithChanges::Stash),
            SwitchPlan::Go(CarryChanges::Stash)
        );
        let staged = snapshot_with(vec![entry(Some(Change::Added), None)]);
        assert_eq!(
            SwitchPlan::of(&staged, SwitchWithChanges::Bring),
            SwitchPlan::Go(CarryChanges::Carry)
        );
    }
}
