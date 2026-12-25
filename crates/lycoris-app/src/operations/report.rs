//! [`report_integration`]: how every package shows what a merge, rebase, history edit,
//! cherry-pick, revert, checkout, pull or stash apply ended in.
//!
//! | Outcome | Shown as |
//! |---|---|
//! | `Done` | a toast with the caller's past-tense label, and Undo when the job recorded an oplog entry |
//! | `UpToDate`, `Empty` | an info toast saying nothing changed |
//! | `Stopped` | the operation banner (conflicts, or "Stopped to edit") |
//! | `CommitFailed` | the operation banner with "Show details" (git's output) |
//! | `WouldOverwrite` | a banner listing the files, with "Stash and retry" when the caller can re-run the job (the changes come back afterwards) |
//!
//! Failures (`JobError`) are not reported here: the write queue posts them itself.

use std::collections::HashMap;
use std::rc::Rc;

use bstr::{BString, ByteSlice as _};
use gpui::{App, Entity, Global, SharedString, Window};
use lycoris_git::{GitError, IntegrationOutcome, Oid, Operation, StashOutcome};
use lycoris_state::{
    Job, JobOutcome, NewNotice, Notice, NoticeAction, NoticeId, Placement, RepositoryModel,
    TaskState,
};
use lycoris_store::RepoId;

use super::describe::Stop;
use super::tracker::OperationTracker;
use crate::AppState;
use crate::notices;

/// Runs the job whose outcome is being reported again, reporting its new outcome the same
/// way: what "Stash and retry" calls once the local changes are stashed. It should queue the
/// job before it returns: the stashed changes are restored by a job queued right after it.
pub type Rerun = Rc<dyn Fn(&mut Window, &mut App)>;

/// The label of the button that stashes local changes and re-runs the job they blocked.
pub const STASH_AND_RETRY: &str = "Stash and retry";

/// How many file names a "would be overwritten" banner lists before "and N more".
const LISTED_PATHS: usize = 3;

/// Shows what an integrating job ended in, where the user looks for it (table in the module
/// docs).
///
/// `label` is the past-tense sentence for success ("Merged main into feature"). `rerun`, when
/// given, re-runs the same job; it backs "Stash and retry" on a `WouldOverwrite` outcome.
pub fn report_integration(
    model: &Entity<RepositoryModel>,
    label: impl Into<SharedString>,
    outcome: &JobOutcome<IntegrationOutcome>,
    rerun: Option<Rerun>,
    _window: &mut Window,
    cx: &mut App,
) {
    let repo = model.read(cx).id;
    match &outcome.value {
        IntegrationOutcome::Done { .. } => {
            let mut notice = NewNotice::success(label).scope(repo);
            if let Some(entry) = outcome.oplog {
                notice = notice.undo(entry);
            }
            notices::post(notice, cx);
            remember_stop(model, None, cx);
        }
        IntegrationOutcome::UpToDate => {
            notices::post(
                NewNotice::info("Already up to date; nothing changed").scope(repo),
                cx,
            );
        }
        IntegrationOutcome::Empty => {
            notices::post(
                NewNotice::info("Nothing changed; those changes are already applied").scope(repo),
                cx,
            );
        }
        IntegrationOutcome::Stopped { conflicts, .. } => {
            let stop = conflicts.is_empty().then_some(Stop::Edit);
            remember_stop(model, stop, cx);
        }
        IntegrationOutcome::CommitFailed { output, .. } => {
            remember_stop(model, Some(Stop::CommitFailed(output.clone())), cx);
        }
        IntegrationOutcome::WouldOverwrite { paths } => {
            post_overwrite(repo, paths, rerun, cx);
        }
    }
}

/// How many paths the banner's "Details" list.
const DETAILED_PATHS: usize = 200;

/// The banner title for local changes in the way of `paths`.
pub fn overwrite_title(paths: &[String]) -> String {
    let listed = paths
        .iter()
        .take(LISTED_PATHS)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    let more = paths.len().saturating_sub(LISTED_PATHS);
    let names = if more > 0 {
        format!("{listed} and {more} more")
    } else {
        listed
    };
    let count = if paths.len() == 1 {
        "1 file".to_owned()
    } else {
        format!("{} files", paths.len())
    };
    format!("Local changes would be overwritten in {count}: {names}")
}

fn remember_stop(model: &Entity<RepositoryModel>, stop: Option<Stop>, cx: &mut App) {
    if let Some(tracker) = OperationTracker::global(cx) {
        tracker.update(cx, |tracker, cx| tracker.set_stop(model, stop, cx));
    }
}

/// The re-run behind each repository's "would be overwritten" banner, and the paths in its
/// way. One banner per repository: a newer one replaces the older.
#[derive(Default)]
struct Overwrites(HashMap<RepoId, (NoticeId, Rerun, Vec<BString>)>);

impl Global for Overwrites {}

/// Posts the "would be overwritten" banner for `repo`, replacing an earlier one.
fn post_overwrite(repo: RepoId, paths: &[BString], rerun: Option<Rerun>, cx: &mut App) {
    let named: Vec<String> = paths
        .iter()
        .map(|path| path.to_str_lossy().into_owned())
        .collect();
    let mut detail = named
        .iter()
        .take(DETAILED_PATHS)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join("\n");
    if named.len() > DETAILED_PATHS {
        // A folder of made files can hold tens of thousands.
        detail.push_str(&format!("\nand {} more", named.len() - DETAILED_PATHS));
    }
    let mut notice = NewNotice::warning(overwrite_title(&named))
        .detail(detail)
        .placement(Placement::Banner)
        .scope(repo);
    if rerun.is_some() {
        notice = notice.action(NoticeAction::Custom(STASH_AND_RETRY.into()));
    }
    let previous = cx.default_global::<Overwrites>().0.remove(&repo);
    if let Some((previous, ..)) = previous {
        let notices = AppState::global(cx).notices.clone();
        notices.update(cx, |notices, cx| notices.dismiss(previous, cx));
    }
    let id = notices::post(notice, cx);
    if let Some(rerun) = rerun {
        cx.default_global::<Overwrites>()
            .0
            .insert(repo, (id, rerun, paths.to_vec()));
    }
}

/// The "Stash and retry" button: stashes every local change (untracked files included, since
/// git also refuses to overwrite those), re-runs the blocked job, then puts the changes back
/// ("auto-restore after"). Ignored files in the way are stashed in an entry of their own, which
/// is kept: the job's result has files of the same names.
///
/// The restore is queued right behind the re-run job, so it runs once that job is done:
///
/// - the job finished or failed: the stash is popped; if it conflicts with what the job
///   wrote, git keeps the stash and a notice says so;
/// - the job stopped with an operation in progress (conflicts, an `edit` stop): the stash is
///   kept for after the operation, and a notice says where the changes are.
///
/// The pop is not recorded for undo: a clean pop leaves every change in the working tree and
/// a conflicted one keeps the stash, so nothing can be lost, and recording it would put it in
/// front of the re-run operation's own Undo.
pub(crate) fn stash_and_retry(notice: &Notice, window: &mut Window, cx: &mut App) {
    let Some(repo) = notice.scope else {
        return;
    };
    let (rerun, paths) = match cx.default_global::<Overwrites>().0.get(&repo) {
        Some((id, rerun, paths)) if *id == notice.id => (rerun.clone(), paths.clone()),
        _ => {
            tracing::warn!(?repo, "this banner's job can no longer be re-run");
            return;
        }
    };
    let Some(model) = AppState::global(cx)
        .workspace
        .read(cx)
        .repository(repo, cx)
        .cloned()
    else {
        return;
    };
    cx.default_global::<Overwrites>().0.remove(&repo);
    let notices = AppState::global(cx).notices.clone();
    notices.update(cx, |notices, cx| notices.dismiss(notice.id, cx));

    let job = Job::local("Stashing local changes", move |job| {
        let repository = job.repository();
        let ignored = repository.stash_ignored(IGNORED_STASH, &paths)?;
        let changes = repository.stash_push(Some("Stashed by Lycoris before retrying"), true)?;
        Ok::<_, GitError>((changes, ignored.is_some()))
    });
    let task = model.update(cx, |model, cx| model.enqueue(job, cx));
    let window_handle = window.window_handle();
    cx.spawn(async move |cx| {
        let Ok(outcome) = task.await else {
            // The queue posted the failure; the changes are still in place.
            return;
        };
        let _ = window_handle.update(cx, |_, window, cx| {
            rerun(window, cx);
            let (stash, kept_ignored) = outcome.value;
            if kept_ignored {
                notices::post(
                    NewNotice::info(
                        "Files that git ignores here were in the way; they're in Stashes",
                    )
                    .scope(repo),
                    cx,
                );
            }
            let Some(stash) = stash else {
                // Nothing needed stashing after all.
                return;
            };
            if has_queued_job(repo, cx) {
                restore_stash(&model, stash, cx);
            } else {
                // The re-run queued nothing yet (it asks something first): restoring now would
                // put the changes back in its way.
                notices::post(
                    NewNotice::info("Stashed your local changes; they're in Stashes").scope(repo),
                    cx,
                );
            }
        });
    })
    .detach();
}

/// The message of the stash that keeps ignored files out of the way of a retry.
const IGNORED_STASH: &str = "Ignored files, stashed by Lycoris before retrying";

/// Whether a job of `repo` is waiting or running.
fn has_queued_job(repo: RepoId, cx: &App) -> bool {
    AppState::global(cx).tasks.read(cx).tasks().any(|task| {
        task.repo == repo && matches!(task.state, TaskState::Queued | TaskState::Running { .. })
    })
}

/// What restoring the stash after the re-run did.
enum Restored {
    /// The changes are back and the stash is gone.
    Applied,
    /// The changes conflicted with the re-run's result; git kept the stash.
    Conflicts,
    /// The re-run stopped with an operation in progress; the stash waits for after it.
    Kept,
    /// The stash is no longer listed (dropped or popped meanwhile).
    Gone,
}

/// Queues the pop of `stash` (found by its commit, wherever it sits in the list by then) and
/// says what happened unless it simply worked.
fn restore_stash(model: &Entity<RepositoryModel>, stash: Oid, cx: &mut App) {
    let repo = model.read(cx).id;
    let job = Job::local(
        "Restoring your local changes",
        move |job| -> Result<Restored, GitError> {
            let repository = job.repository();
            if repository.operation()? != Operation::None {
                return Ok(Restored::Kept);
            }
            Ok(
                match repository.stash_apply(stash, lycoris_git::StashUse::Pop)? {
                    StashOutcome::Applied => Restored::Applied,
                    StashOutcome::Missing => Restored::Gone,
                    StashOutcome::Conflicts { .. } => Restored::Conflicts,
                    // Something new is in the way of the stash: it stays listed. `Unresolved`
                    // (unmerged paths with no operation in progress) is defensive: a re-run switch
                    // has nothing left to carry, and every other re-run that conflicts (merge,
                    // cherry-pick, revert, continue, skip) leaves its operation, caught above. Only
                    // a git run outside Lycoris between the two jobs gets here.
                    StashOutcome::WouldOverwrite { .. } | StashOutcome::Unresolved { .. } => {
                        Restored::Kept
                    }
                },
            )
        },
    );
    let task = model.update(cx, |model, cx| model.enqueue(job, cx));
    cx.spawn(async move |cx| {
        // A failure was posted by the queue, and the stash is still listed.
        let Ok(outcome) = task.await else {
            return;
        };
        let notice = match outcome.value {
            Restored::Applied | Restored::Gone => return,
            Restored::Conflicts => NewNotice::warning(
                "Your local changes conflict with the result; the stash was kept",
            ),
            Restored::Kept => {
                NewNotice::info("Your local changes are in Stashes; apply them when you're done")
            }
        };
        cx.update(|cx| {
            notices::post(notice.scope(repo), cx);
        });
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::overwrite_title;

    #[test]
    fn the_overwrite_banner_lists_a_few_files_and_counts_the_rest() {
        let one = vec!["a.txt".to_owned()];
        assert_eq!(
            overwrite_title(&one),
            "Local changes would be overwritten in 1 file: a.txt"
        );
        let five: Vec<String> = (1..=5).map(|n| format!("f{n}.txt")).collect();
        assert_eq!(
            overwrite_title(&five),
            "Local changes would be overwritten in 5 files: f1.txt, f2.txt, f3.txt and 2 more"
        );
    }
}
