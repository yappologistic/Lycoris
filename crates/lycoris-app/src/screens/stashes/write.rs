//! The stash writes, queued on the repository's write queue: stash all, apply, pop, drop and
//! branch from a stash, each reporting its outcome as a notice.
//!
//! Apply, pop, drop and branch-from-stash are destructive jobs: the queue records an oplog
//! entry first, and the notice carries Undo (toast button and `Ctrl+Z`). Branch-from-stash
//! is recorded as the switch it is, with the new branch and the stash list: undoing it puts
//! the stash back where it was in the list, the newest or an older one, under its own message
//! (the same stash commit while its changes are untouched; edits made since are kept in it),
//! switches back and deletes the branch. Undoing an apply takes its changes back out of the
//! files; the stash stays listed either way. Failures are posted by the queue, except for
//! branch-from-stash, whose dialog shows them. The jobs run whatever happens to the reporting
//! tasks, which only post the outcome.
//!
//! Each write names its stash by commit: the engine finds the stash wherever pushes and drops
//! have moved it in the list by the time the job runs, and changes nothing when it is gone.

use bstr::ByteSlice as _;
use gpui::{App, Entity, Task};
use lycoris_git::{CaptureScope, Oid, OpKind, RefError, StashOutcome, StashUse};
use lycoris_state::{JobError, NewNotice, RepositoryModel};

use crate::AppState;

/// Stashes the changes of `paths` only, untracked files among them included;
/// every other change stays. `files` is how many files the user chose, for the toast.
pub(crate) fn stash_files(
    model: &Entity<RepositoryModel>,
    paths: Vec<bstr::BString>,
    files: usize,
    cx: &mut App,
) {
    let job = lycoris_state::Job::local(
        format!("Stashing {}", super::entry::file_count(files)),
        move |job| job.repository().stash_paths(None, &paths),
    );
    let task = model.update(cx, |model, cx| model.enqueue(job, cx));
    let repo = model.read(cx).id;
    cx.spawn(async move |cx| {
        let Ok(outcome) = task.await else {
            return;
        };
        let notice = match outcome.value {
            Some(_) => NewNotice::success(format!("Stashed {}", super::entry::file_count(files))),
            None => NewNotice::info("Those files had no changes to stash"),
        };
        post(notice.scope(repo), cx);
    })
    .detach();
}

/// Stashes what is staged and nothing else (`git stash push --staged`).
pub(crate) fn stash_staged(model: &Entity<RepositoryModel>, cx: &mut App) {
    let job = lycoris_state::Job::local("Stashing staged changes", move |job| {
        job.repository().stash_staged(None)
    });
    let task = model.update(cx, |model, cx| model.enqueue(job, cx));
    let repo = model.read(cx).id;
    cx.spawn(async move |cx| {
        let Ok(outcome) = task.await else {
            return;
        };
        let notice = match outcome.value {
            Some(_) => NewNotice::success("Stashed the staged changes"),
            None => NewNotice::info("Nothing is staged to stash"),
        };
        post(notice.scope(repo), cx);
    })
    .detach();
}

/// How many paths a "would be overwritten" notice lists before "and N more".
const LISTED_PATHS: usize = 5;

/// Stashes every change in `model`'s repository, untracked files included, with `message` or
/// git's "WIP on <branch>" default.
pub(crate) fn stash_all(model: &Entity<RepositoryModel>, message: Option<String>, cx: &mut App) {
    let files = model
        .read(cx)
        .snapshot()
        .map_or(0, |snapshot| snapshot.status.entries.len());
    let job = lycoris_state::Job::local("Stashing changes", move |job| {
        job.repository().stash_push(message.as_deref(), true)
    });
    let task = model.update(cx, |model, cx| model.enqueue(job, cx));
    let repo = model.read(cx).id;
    cx.spawn(async move |cx| {
        let Ok(outcome) = task.await else {
            return;
        };
        let notice = match outcome.value {
            Some(_) => NewNotice::success(format!("Stashed {}", super::entry::file_count(files))),
            None => NewNotice::info("There were no changes to stash"),
        };
        post(notice.scope(repo), cx);
    })
    .detach();
}

/// Applies the stash `stash` in `model`'s repository; with [`StashUse::Pop`], drops it when
/// it applied cleanly.
pub(crate) fn apply(model: &Entity<RepositoryModel>, stash: Oid, kept: StashUse, cx: &mut App) {
    let label = match kept {
        StashUse::Apply => "Applying stash",
        StashUse::Pop => "Popping stash",
    };
    let job =
        lycoris_state::Job::local(label, move |job| job.repository().stash_apply(stash, kept));
    let job = match kept {
        StashUse::Apply => job.destructive(OpKind::StashApply, CaptureScope::stash_apply(stash)),
        StashUse::Pop => job.destructive(OpKind::StashPop, CaptureScope::stash_pop(stash)),
    };
    let task = model.update(cx, |model, cx| model.enqueue(job, cx));
    let repo = model.read(cx).id;
    cx.spawn(async move |cx| {
        let Ok(outcome) = task.await else {
            return;
        };
        let notice = match outcome.value {
            StashOutcome::Missing => list_changed(),
            StashOutcome::Applied if kept == StashUse::Pop => {
                NewNotice::success("Popped the stash")
            }
            StashOutcome::Applied => NewNotice::success("Applied the stash"),
            // The operation banner lists the conflicted files and how to resolve them.
            StashOutcome::Conflicts { .. } => {
                NewNotice::warning("Stash applied with conflicts; the stash was kept")
            }
            StashOutcome::WouldOverwrite { paths } => {
                NewNotice::error("Your changes would be overwritten by the stash")
                    .detail(overwrite_detail(&paths))
            }
            // The operation banner lists the files.
            StashOutcome::Unresolved { .. } => {
                NewNotice::error("Resolve the conflicts before applying a stash")
            }
        };
        let notice = match outcome.oplog {
            Some(entry) => notice.undo(entry),
            None => notice,
        };
        post(notice.scope(repo), cx);
    })
    .detach();
}

/// Drops the stash `stash` in `model`'s repository, recording it for Undo.
pub(crate) fn drop_stash(model: &Entity<RepositoryModel>, stash: Oid, cx: &mut App) {
    let job = lycoris_state::Job::local("Dropping stash", move |job| {
        job.repository().stash_drop(stash)
    })
    .destructive(OpKind::StashDrop, CaptureScope::stash_drop());
    let task = model.update(cx, |model, cx| model.enqueue(job, cx));
    let repo = model.read(cx).id;
    cx.spawn(async move |cx| {
        let Ok(outcome) = task.await else {
            return;
        };
        let notice = match (outcome.value, outcome.oplog) {
            (false, _) => list_changed(),
            (true, Some(entry)) => NewNotice::success("Dropped the stash").undo(entry),
            (true, None) => NewNotice::success("Dropped the stash"),
        };
        post(notice.scope(repo), cx);
    })
    .detach();
}

/// What a write says when its stash left the list before it ran.
fn list_changed() -> NewNotice {
    NewNotice::info("The stash list changed; select the stash again")
}

/// Creates the branch `name` at the commit the stash `stash` was made on, switches to it
/// and applies the stash there (dropping it when it applied cleanly). The task resolves to
/// the message to show in the dialog when it failed; on success it posts a notice itself.
pub(crate) fn branch_from(
    model: &Entity<RepositoryModel>,
    stash: Oid,
    name: String,
    cx: &mut App,
) -> Task<Result<(), String>> {
    let branch = name.clone();
    let scope = CaptureScope::new().with_branch(name.clone()).with_stashes();
    let job = lycoris_state::Job::local("Creating branch from stash", move |job| {
        job.repository().stash_branch(stash, &branch)
    })
    .destructive(OpKind::Checkout, scope)
    // The dialog shows why it failed, next to the name.
    .quiet();
    let task = model.update(cx, |model, cx| model.enqueue(job, cx));
    let repo = model.read(cx).id;
    cx.spawn(async move |cx| match task.await {
        Ok(outcome) => {
            let notice = NewNotice::success(format!("Created {name} from the stash"));
            let notice = match outcome.oplog {
                Some(entry) => notice.undo(entry),
                None => notice,
            };
            post(notice.scope(repo), cx);
            Ok(())
        }
        Err(error) => Err(branch_error(&error)),
    })
}

/// What the branch dialog says when branch-from-stash failed.
fn branch_error(error: &JobError<RefError>) -> String {
    match error {
        JobError::Failed(RefError::InvalidName { .. }) => {
            "That isn't a valid branch name.".to_owned()
        }
        JobError::Failed(RefError::Exists { .. }) => "A branch with that name exists.".to_owned(),
        JobError::Failed(RefError::NotFound { .. }) => {
            "The stash is no longer in the list.".to_owned()
        }
        JobError::Failed(RefError::Git(git)) => git.to_string(),
        other => other.to_string(),
    }
}

/// The files in the way of a stash, as a short list.
fn overwrite_detail(paths: &[bstr::BString]) -> String {
    let mut lines: Vec<String> = paths
        .iter()
        .take(LISTED_PATHS)
        .map(|path| path.to_str_lossy().into_owned())
        .collect();
    if paths.len() > LISTED_PATHS {
        lines.push(format!("and {} more", paths.len() - LISTED_PATHS));
    }
    format!(
        "Commit or stash your changes to these files first:\n{}",
        lines.join("\n")
    )
}

/// Posts `notice` to the notice centre.
fn post(notice: NewNotice, cx: &mut gpui::AsyncApp) {
    cx.update(|cx| {
        let notices = AppState::global(cx).notices.clone();
        notices.update(cx, |notices, cx| notices.post(notice, cx));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overwrite_detail_lists_a_few_paths_and_counts_the_rest() {
        let paths: Vec<bstr::BString> = (1..=7).map(|n| format!("src/file{n}.rs").into()).collect();
        let detail = overwrite_detail(&paths);
        assert!(detail.contains("src/file1.rs\n"));
        assert!(detail.contains("src/file5.rs\n"));
        assert!(!detail.contains("src/file6.rs"));
        assert!(detail.ends_with("and 2 more"));
        assert!(!overwrite_detail(&paths[..2]).contains("more"));
    }
}
