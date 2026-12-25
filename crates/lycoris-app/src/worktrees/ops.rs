//! The worktree jobs (add, move, remove, prune) and what the app says about each outcome.
//!
//! Every job runs on a repository's queue and returns git's answer as an outcome: an
//! expected refusal (a folder that exists, a branch checked out elsewhere, uncommitted
//! changes) is something to tell the user, never a failure. After each job the worktree
//! list is read again.
//!
//! Adding and moving finish whether or not their dialog is still there: git was asked, and
//! closing a dialog does not take that back. What the dialog would have said is then a notice.
//!
//! # Removing never loses work
//!
//! A plain removal is tried first. When git refuses it (uncommitted changes, ignored files,
//! submodules), the app asks, and the confirmed removal is the engine's forced one: the
//! changes are stashed before anything is deleted, and a worktree whose submodules hold
//! work of their own is not removed at all
//! ([`lycoris_git::RemoveWorktreeOutcome::SubmoduleHasWork`]). The app never tells the user
//! to delete a worktree's folder by hand. When git fails after the stash was made, the
//! notice names the stash.

use std::path::{Path, PathBuf};

use futures::channel::oneshot;
use gpui::{App, Entity, Task};
use lycoris_git::{
    AddWorktreeOutcome, MoveWorktreeOutcome, RemoveWorktreeOutcome, WorktreeBranch, WorktreeRemoval,
};
use lycoris_state::{Job, NewNotice, RepositoryModel};
use lycoris_store::RepoId;

use crate::AppState;
use crate::navigation::in_main_window;
use crate::notices::post;
use crate::operations::dialog::ConfirmDialog;
use crate::repositories::folder_name;

/// The danger button of the confirmation a worktree with uncommitted changes needs: what
/// happens is a stash, then the removal.
pub const FORCE_REMOVE: &str = "Remove and stash changes";
/// The danger button of the confirmations that are not about uncommitted changes (ignored
/// files, submodules).
pub const REMOVE_WORKTREE: &str = "Remove worktree";
/// The title of the confirmation a worktree with submodules needs, after the folder's name.
pub const SUBMODULES_QUESTION: &str = "and its submodules?";
/// What the toast adds after a forced removal that stashed changes.
pub const STASHED_NOTE: &str = "Its changes are saved as a stash.";

/// Makes the worktree at `path` the active repository.
///
/// A worktree that is in the repository list becomes active in this update: its last
/// snapshot is drawn in the next frame and the refresh follows (the warm-repository
/// budget). One that is not listed yet is added first, which opens it in the background.
pub fn switch_to(path: &Path, cx: &mut App) {
    let workspace = AppState::global(cx).workspace.clone();
    let listed = workspace
        .read(cx)
        .repository_at(path, cx)
        .map(|model| model.read(cx).id);
    match listed {
        Some(id) => workspace.update(cx, |workspace, cx| workspace.activate(id, cx)),
        None => crate::repositories::add_folder(path.to_owned(), cx),
    }
}

/// Reads repository `repo`'s worktree list again.
fn refresh_list(repo: RepoId, cx: &mut App) {
    if let Some(lists) = super::lists(cx) {
        lists.update(cx, |lists, cx| lists.refresh(repo, cx));
    }
}

/// Adds a worktree at `path` on `branch` as a job of `model`, and switches to it when git
/// made it. Resolves to git's answer, or `None` when the job failed (the queue reported
/// that). When the task is dropped the worktree is still added, but the user stays where they
/// are, and a notice says how it ended.
pub(crate) fn add_and_switch(
    model: &Entity<RepositoryModel>,
    path: PathBuf,
    branch: WorktreeBranch,
    cx: &mut App,
) -> Task<Option<AddWorktreeOutcome>> {
    let repo = model.read(cx).id;
    let job = Job::local("Adding worktree", move |context| {
        context.repository().add_worktree(&path, &branch)
    });
    let run = model.update(cx, |model, cx| model.enqueue(job, cx));
    let (done, outcome) = oneshot::channel();
    cx.spawn(async move |cx| {
        // A failed job has reported itself in the notice centre.
        let Ok(added) = run.await else {
            return;
        };
        let added = added.value;
        cx.update(|cx| {
            refresh_list(repo, cx);
            match (&added, done.is_canceled()) {
                (AddWorktreeOutcome::Added { path }, false) => switch_to(path, cx),
                (AddWorktreeOutcome::Added { path }, true) => {
                    let title = format!("Added worktree {}", folder_name(path));
                    post(NewNotice::success(title).scope(repo), cx);
                }
                (_, false) => {}
                (_, true) => {
                    if let Some(why) = add_refusal(&added, cx) {
                        let notice =
                            NewNotice::warning(format!("The worktree wasn't added: {why}"));
                        post(notice.scope(repo), cx);
                    }
                }
            }
        });
        let _ = done.send(added);
    })
    .detach();
    cx.spawn(async move |_| outcome.await.ok())
}

/// Why git did not add the worktree, as the dialog says it; `None` when it was added.
pub(crate) fn add_refusal(outcome: &AddWorktreeOutcome, cx: &App) -> Option<String> {
    Some(match outcome {
        AddWorktreeOutcome::Added { .. } => return None,
        AddWorktreeOutcome::CheckedOutElsewhere { path } => {
            format!(
                "That branch is checked out in {}",
                super::shown_path(path, cx)
            )
        }
        AddWorktreeOutcome::PathExists => "That folder already exists and isn't empty".into(),
        AddWorktreeOutcome::NoSuchBranch => "There is no branch with that name".into(),
        AddWorktreeOutcome::BranchExists => "A branch with that name already exists".into(),
        AddWorktreeOutcome::InvalidBranchName => "That isn't a valid branch name".into(),
        AddWorktreeOutcome::InvalidStart => "Couldn't find that starting point".into(),
    })
}

/// Moves the worktree at `from` to `to` as a job of `model`. A moved worktree that is in
/// the repository list keeps its entry, pointed at the new folder. Resolves to git's
/// answer, or `None` when the job failed. The entry follows even when the task is dropped, and
/// a notice then says what git refused.
pub(crate) fn move_to(
    model: &Entity<RepositoryModel>,
    from: PathBuf,
    to: PathBuf,
    cx: &mut App,
) -> Task<Option<MoveWorktreeOutcome>> {
    let repo = model.read(cx).id;
    let source = from.clone();
    let job = Job::local("Moving worktree", move |context| {
        context.repository().move_worktree(&from, &to)
    });
    let run = model.update(cx, |model, cx| model.enqueue(job, cx));
    let (done, outcome) = oneshot::channel();
    cx.spawn(async move |cx| {
        // A failed job has reported itself in the notice centre.
        let Ok(moved) = run.await else {
            return;
        };
        let moved = moved.value;
        cx.update(|cx| {
            refresh_list(repo, cx);
            let MoveWorktreeOutcome::Moved { path } = &moved else {
                if let Some(why) = move_refusal(&moved).filter(|_| done.is_canceled()) {
                    let notice = NewNotice::warning(format!("The worktree wasn't moved: {why}"));
                    post(notice.scope(repo), cx);
                }
                return;
            };
            let workspace = AppState::global(cx).workspace.clone();
            let listed = workspace
                .read(cx)
                .repository_at(&source, cx)
                .map(|model| model.read(cx).id);
            if let Some(id) = listed {
                let path = path.clone();
                let located = workspace.update(cx, |workspace, cx| workspace.locate(id, path, cx));
                log_failure(
                    located,
                    "couldn't point the repository list at the moved worktree",
                    cx,
                );
            }
        });
        let _ = done.send(moved);
    })
    .detach();
    cx.spawn(async move |_| outcome.await.ok())
}

/// Why git did not move the worktree, as the dialog says it; `None` when it moved.
pub(crate) fn move_refusal(outcome: &MoveWorktreeOutcome) -> Option<String> {
    Some(match outcome {
        MoveWorktreeOutcome::Moved { .. } => return None,
        MoveWorktreeOutcome::NotAWorktree => "That worktree is gone".into(),
        MoveWorktreeOutcome::MainWorktree => "The main worktree can't be moved".into(),
        MoveWorktreeOutcome::Locked(reason) => locked(reason.as_ref()),
        MoveWorktreeOutcome::DestinationExists => "That folder already exists".into(),
        MoveWorktreeOutcome::HasSubmodules => {
            "A worktree that contains submodules can't be moved".into()
        }
    })
}

/// "The worktree is locked", with git's reason when one was given.
fn locked(reason: &bstr::BStr) -> String {
    if reason.is_empty() {
        "The worktree is locked. Unlock it with git worktree unlock first.".into()
    } else {
        format!("The worktree is locked: {reason}")
    }
}

/// Removes the worktree at `path` as a job of `model` (another worktree of the same
/// repository) and reports the outcome.
///
/// With [`WorktreeRemoval::IfClean`] a worktree with uncommitted changes, ignored files or
/// submodules is refused; the app then asks, and the confirmed removal runs with
/// [`WorktreeRemoval::Force`], which stashes the changes first, deletes the ignored files,
/// and removes nothing while a submodule holds work of its own
/// ([`lycoris_git::Repository::remove_worktree`]). The branch is never deleted.
pub(crate) fn remove(
    model: &Entity<RepositoryModel>,
    path: PathBuf,
    removal: WorktreeRemoval,
    cx: &mut App,
) {
    let target = path.clone();
    let job = Job::local("Removing worktree", move |context| {
        context.repository().remove_worktree(&target, removal)
    });
    let run = model.update(cx, |model, cx| model.enqueue(job, cx));
    let model = model.clone();
    cx.spawn(async move |cx| {
        // A failed job has reported itself in the notice centre.
        let Ok(outcome) = run.await else {
            return;
        };
        cx.update(|cx| removed(&model, path, outcome.value, cx));
    })
    .detach();
}

/// Tells the user how removing the worktree at `path` ended.
fn removed(
    model: &Entity<RepositoryModel>,
    path: PathBuf,
    outcome: RemoveWorktreeOutcome,
    cx: &mut App,
) {
    let repo = model.read(cx).id;
    let name = folder_name(&path);
    match outcome {
        RemoveWorktreeOutcome::Removed { stash } => {
            refresh_list(repo, cx);
            forget(&path, cx);
            let title = if stash.is_some() {
                format!("Removed worktree {name}. {STASHED_NOTE}")
            } else {
                format!("Removed worktree {name}")
            };
            post(NewNotice::success(title).scope(repo), cx);
        }
        RemoveWorktreeOutcome::Dirty => {
            let model = model.clone();
            in_main_window(cx, move |window, cx| {
                ConfirmDialog::open(
                    format!("Remove {name} with its uncommitted changes?"),
                    "The changes are saved as a stash first, untracked files included, so \
                     you can get them back. The branch is kept.",
                    FORCE_REMOVE,
                    move |_, cx| remove(&model, path.clone(), WorktreeRemoval::Force, cx),
                    window,
                    cx,
                );
            });
        }
        RemoveWorktreeOutcome::HasIgnoredFiles { paths, count } => {
            let model = model.clone();
            let body = format!(
                "Removing it deletes {}, which git ignores, so no stash can keep them. \
                 Uncommitted changes, if any, are saved as a stash first. The branch is kept.",
                ignored_list(&paths, count)
            );
            in_main_window(cx, move |window, cx| {
                ConfirmDialog::open(
                    format!("Remove {name} and its ignored files?"),
                    body,
                    REMOVE_WORKTREE,
                    move |_, cx| remove(&model, path.clone(), WorktreeRemoval::Force, cx),
                    window,
                    cx,
                );
            });
        }
        RemoveWorktreeOutcome::NotAWorktree => {
            refresh_list(repo, cx);
            post(
                NewNotice::info(format!("{name} is no longer a worktree of this repository")),
                cx,
            );
        }
        RemoveWorktreeOutcome::MainWorktree => {
            post(NewNotice::info("The main worktree can't be removed"), cx);
        }
        RemoveWorktreeOutcome::Locked(reason) => {
            post(NewNotice::warning(locked(reason.as_ref())).scope(repo), cx);
        }
        RemoveWorktreeOutcome::CurrentWorktree => {
            post(
                NewNotice::info("Switch to another worktree before removing this one").scope(repo),
                cx,
            );
        }
        RemoveWorktreeOutcome::HasSubmodules => {
            // git removes such a worktree only when forced. The forced removal stashes
            // first and checks the submodules, so it is offered; deleting the folder by
            // hand would lose whatever is uncommitted in it.
            let model = model.clone();
            in_main_window(cx, move |window, cx| {
                ConfirmDialog::open(
                    format!("Remove {name} {SUBMODULES_QUESTION}"),
                    "Uncommitted changes are saved as a stash first, untracked files \
                     included. Nothing is removed if a submodule has changes or commits \
                     that aren't on its remote. The branch is kept.",
                    REMOVE_WORKTREE,
                    move |_, cx| remove(&model, path.clone(), WorktreeRemoval::Force, cx),
                    window,
                    cx,
                );
            });
        }
        RemoveWorktreeOutcome::SubmoduleHasWork { paths } => {
            post(
                NewNotice::warning(submodule_work(&name, &paths)).scope(repo),
                cx,
            );
        }
        RemoveWorktreeOutcome::StashedNotRemoved { stash, message } => {
            // git has forgotten the worktree even though part of its folder is left.
            refresh_list(repo, cx);
            post(
                NewNotice::error(stashed_not_removed(&name, stash))
                    .detail(message.to_string())
                    .scope(repo),
                cx,
            );
        }
    }
}

/// Why the worktree `name` stays: these submodules (paths from its top) hold work that
/// removing it would delete, and what to do about it.
pub(crate) fn submodule_work(name: &str, paths: &[bstr::BString]) -> String {
    let list = paths
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    let (noun, verb) = match paths {
        [_] => ("submodule", "has"),
        _ => ("submodules", "have"),
    };
    format!(
        "Worktree {name} wasn't removed: its {noun} {list} {verb} changes or commits that \
         aren't on the remote. Commit and push them first."
    )
}

/// What the user needs after git failed to delete the worktree `name` whose changes were
/// already stashed: where the changes are.
pub(crate) fn stashed_not_removed(name: &str, stash: lycoris_git::Oid) -> String {
    let short: String = stash.to_string().chars().take(7).collect();
    format!(
        "Couldn't remove all of worktree {name}. Its changes are saved as stash {short}, \
         the newest in Stashes."
    )
}

/// The ignored files a removal deletes, as the confirmation names them: the first few
/// (`paths`) and how many more of the `count` there are.
fn ignored_list(paths: &[bstr::BString], count: usize) -> String {
    let list = paths
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    match count.saturating_sub(paths.len()) {
        0 => list,
        more => format!("{list} and {more} more"),
    }
}

/// Takes the removed worktree at `path` out of the repository list, if it is in it: its
/// folder is gone, so the entry could only say "missing".
fn forget(path: &Path, cx: &mut App) {
    let workspace = AppState::global(cx).workspace.clone();
    let listed = workspace
        .read(cx)
        .repository_at(path, cx)
        .map(|model| model.read(cx).id);
    if let Some(id) = listed {
        let removing = workspace.update(cx, |workspace, cx| workspace.remove(id, cx));
        log_failure(removing, "couldn't save the repository list", cx);
    }
}

/// Waits for a save of the repository list and logs its failure: the list in memory is
/// already right, and the next save writes it again.
fn log_failure<E: std::fmt::Display + 'static>(
    save: Task<Result<(), E>>,
    what: &'static str,
    cx: &mut App,
) {
    cx.spawn(async move |_| {
        if let Err(error) = save.await {
            tracing::warn!(%error, "{what}");
        }
    })
    .detach();
}

/// Forgets the active repository's worktrees whose folder is gone and says how many.
pub(crate) fn prune(cx: &mut App) {
    let Some(model) = super::active(cx) else {
        return;
    };
    let repo = model.read(cx).id;
    let job = Job::local("Pruning worktrees", |context| {
        context.repository().prune_worktrees()
    });
    let run = model.update(cx, |model, cx| model.enqueue(job, cx));
    cx.spawn(async move |cx| {
        let Ok(outcome) = run.await else {
            return;
        };
        cx.update(|cx| {
            refresh_list(repo, cx);
            let notice = match outcome.value.len() {
                0 => NewNotice::info("No worktrees to prune"),
                1 => NewNotice::success("Pruned 1 worktree"),
                count => NewNotice::success(format!("Pruned {count} worktrees")),
            };
            post(notice.scope(repo), cx);
        });
    })
    .detach();
}
