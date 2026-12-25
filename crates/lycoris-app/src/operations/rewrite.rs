//! The rewrites that take more than one git step: reverting
//! several commits, amending an older commit with the staged changes, moving the newest
//! commits to a new branch, splitting a commit, and cherry-picking onto another branch.
//!
//! Each is one function over a repository's model, usable from any screen:
//!
//! - It queues **one job** at once, so the task centre shows it in the frame of the click;
//!   every git call, the checks included, runs inside that job on the write queue.
//! - The job is destructive: **one oplog entry**, so `Ctrl+Z` takes the whole rewrite back
//!   and `Ctrl+Shift+Z` redoes it.
//! - What a user can meet is a sentence, never a failure: nothing staged, a pushed commit in
//!   a move, a branch name that exists, a conflict onto another branch.
//! - A rewrite of pushed commits asks first, with the history edit's own sentence
//!   (`confirm_rewrite`); its first job only finds that out and changes nothing.
//!
//! | Function | git | Oplog entry |
//! |---|---|---|
//! | [`revert_many`] | `git revert --no-edit <newest> … <oldest>` | `Revert` |
//! | [`amend_older`] | `git commit --fixup`, then a history edit melding it | `Amend` |
//! | [`move_to_new_branch`] | new branch at `HEAD`, the current one moved back | `MoveCommits` |
//! | `split_commit` | `commit-tree` for the two halves and the commits above, a leased `update-ref` | `HistoryEdit` |
//! | [`cherry_pick_onto`] | `merge-tree` + `commit-tree` + a leased `update-ref` (another branch); `git cherry-pick` (the current one) | `CherryPick` |
//!
//! # Threading
//!
//! Everything here runs on the UI thread and only queues jobs and posts notices.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use bstr::ByteSlice as _;
use gpui::{App, AppContext as _, Entity, Global, SharedString, Task, Window};
use lycoris_git::{
    AmendOlder, CaptureScope, CheckoutTarget, GitError, Head, IntegrationOutcome, MoveCommits, Oid,
    OpKind, Operation, PathScope, PickOntoOutcome, PlanError, RefError, Repository, SplitOutcome,
    SplitRequest,
};
use lycoris_state::{Job, JobOutcome, NewNotice, Notice, NoticeAction, NoticeId, RepositoryModel};
use lycoris_store::RepoId;

use super::history_edit::{Refusal, confirm_rewrite};
use super::report::{Rerun, report_integration};
use crate::AppState;
use crate::app_state::scratch_dir;
use crate::notices::{self, HandlerKind};

/// Refusal: "Amend … with staged changes" with nothing staged.
pub const NOTHING_STAGED: &str = "Nothing is staged; stage the changes to amend with first";
/// Refusal: a commit of the run to move is already on a remote.
pub const ONLY_UNPUSHED: &str = "Only commits that aren't pushed yet can move";
/// Refusal: the commits to move are not the newest commits of the current branch.
pub const ONLY_THE_TIP: &str = "Only the newest commits of the current branch can move";
/// Refusal: moving would leave the current branch without a commit.
pub const KEEP_ONE_COMMIT: &str = "The branch's first commit can't move; create a branch instead";
/// The button of a conflicting pick onto another branch: switch there and pick again.
pub const SWITCH: &str = "Switch";

/// Registers the [`SWITCH`] button. Called from [`super::init`].
pub(super) fn init(cx: &mut App) {
    notices::register(
        HandlerKind::Custom(SWITCH.into()),
        |notice, _, window, cx| switch_and_pick(notice, window, cx),
        cx,
    );
}

/// Whether `model`'s repository is read and has no merge, rebase, cherry-pick or revert in
/// progress: when a new integration may start.
pub(crate) fn is_idle(model: &Entity<RepositoryModel>, cx: &App) -> bool {
    model
        .read(cx)
        .snapshot()
        .is_some_and(|snapshot| matches!(*snapshot.operation, Operation::None))
}

/// How many characters of a commit id a label shows.
const SHORT_ID: usize = 7;

fn short(oid: Oid) -> String {
    let mut text = oid.to_string();
    text.truncate(SHORT_ID);
    text
}

fn commits(count: usize) -> String {
    if count == 1 {
        "1 commit".to_owned()
    } else {
        format!("{count} commits")
    }
}

// ---- Revert several commits ----

/// Reverts `commits` in one sequence, newest first: one revert commit each, one undo entry
/// for all. A conflict stops the sequence with the operation banner, as a single revert does.
pub fn revert_many(
    model: &Entity<RepositoryModel>,
    commits: Vec<Oid>,
    window: &mut Window,
    cx: &mut App,
) {
    let label = format!("Reverted {}", self::commits(commits.len()));
    let reverted = commits.clone();
    let job = Job::local(
        format!("Reverting {}", self::commits(commits.len())),
        move |job| job.repository().revert_many(&reverted),
    )
    .destructive(OpKind::Revert, CaptureScope::new());
    let rerun: Rerun = {
        let model = model.clone();
        Rc::new(move |window, cx| revert_many(&model, commits.clone(), window, cx))
    };
    integrate(model, job, label, Some(rerun), window, cx);
}

/// Queues an integrating `job` and reports its outcome with `label` as the success toast.
fn integrate(
    model: &Entity<RepositoryModel>,
    job: Job<IntegrationOutcome>,
    label: String,
    rerun: Option<Rerun>,
    window: &mut Window,
    cx: &mut App,
) {
    let task = model.update(cx, |model, cx| model.enqueue(job, cx));
    let (model, window_handle) = (model.clone(), window.window_handle());
    cx.spawn(async move |cx| {
        // A failure was posted by the queue.
        let Ok(outcome) = task.await else {
            return;
        };
        let _ = window_handle.update(cx, |_, window, cx| {
            report_integration(&model, label, &outcome, rerun, window, cx);
        });
    })
    .detach();
}

// ---- Amend an older commit ----

/// What the amend job found or did.
enum Amended {
    /// Nothing changed: the rewrite reaches pushed commits and was not confirmed yet.
    Pushed,
    /// Nothing changed, for this reason.
    Refused(String),
    /// git refused to commit the staged changes; its output.
    CommitRefused(String),
    /// The history edit ran.
    Edited(IntegrationOutcome),
}

/// Folds the staged changes into `target`, a commit of the current branch, and replays the
/// commits above it ("Amend … with staged changes"). Refused with a sentence when nothing is
/// staged (no job, no git call), when `target` is not on the branch, and when the range holds
/// merges; a range with pushed commits asks first.
pub fn amend_older(
    model: &Entity<RepositoryModel>,
    target: Oid,
    window: &mut Window,
    cx: &mut App,
) {
    let repo = model.read(cx).id;
    let staged = model.read(cx).snapshot().is_some_and(|snapshot| {
        snapshot
            .status
            .entries
            .iter()
            .any(|entry| entry.index.is_some())
    });
    if !staged {
        notices::post(NewNotice::warning(NOTHING_STAGED).scope(repo), cx);
        return;
    }
    queue_amend(model, target, false, window, cx);
}

fn queue_amend(
    model: &Entity<RepositoryModel>,
    target: Oid,
    confirmed: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let repo = model.read(cx).id;
    let runtime: Option<PathBuf> = AppState::global(cx).runtime_dir().map(Path::to_path_buf);
    let job = Job::local(format!("Amending {}", short(target)), move |job| {
        let repository = job.repository();
        // Before the question: a yes could not be followed.
        if let Err(GitError::Refused { reason }) = repository.refuse_at_cut(target) {
            return Ok(Amended::Refused(reason));
        }
        if !confirmed && reaches_pushed(repository, target)? {
            return Ok(Amended::Pushed);
        }
        let runtime = runtime
            .as_deref()
            .filter(|dir| std::fs::create_dir_all(dir).is_ok());
        let scratch = scratch_dir(runtime, repository);
        match repository.amend_older(target, &scratch) {
            Ok(AmendOlder::NothingStaged) => Ok(Amended::Refused(NOTHING_STAGED.to_owned())),
            Ok(AmendOlder::NotOnBranch) => Ok(Amended::Refused(Refusal::NotAnAncestor.message())),
            Ok(AmendOlder::CommitRefused { output }) => Ok(Amended::CommitRefused(output)),
            Ok(AmendOlder::Edited(outcome)) => Ok(Amended::Edited(outcome)),
            Err(error) => match Refusal::of(&error) {
                Some(refusal) => Ok(Amended::Refused(refusal.message())),
                None => Err(error),
            },
        }
    })
    // The changed paths too: when replaying stops on a conflict, the resolved
    // tree is no longer the index as it was, and undo must put the staged change back
    // itself rather than rely on moving the branch.
    .destructive(
        OpKind::Amend,
        CaptureScope::new().with_paths(PathScope::AllChanges),
    );
    let task = model.update(cx, |model, cx| model.enqueue(job, cx));
    let (model, window_handle) = (model.clone(), window.window_handle());
    cx.spawn(async move |cx| {
        // A failure was posted by the queue.
        let Ok(outcome) = task.await else {
            return;
        };
        let _ = window_handle.update(cx, |_, window, cx| match outcome.value {
            Amended::Pushed => {
                let model = model.clone();
                confirm_rewrite(
                    move |window, cx| queue_amend(&model, target, true, window, cx),
                    window,
                    cx,
                );
            }
            Amended::Refused(sentence) => {
                notices::post(NewNotice::warning(sentence).scope(repo), cx);
            }
            Amended::CommitRefused(output) => {
                notices::post(
                    NewNotice::error("Couldn't commit the staged changes")
                        .detail(output)
                        .scope(repo),
                    cx,
                );
            }
            Amended::Edited(value) => {
                let outcome = JobOutcome {
                    value,
                    head: outcome.head,
                    oplog: outcome.oplog,
                    task: outcome.task,
                };
                let label = format!("Amended {} with the staged changes", short(target));
                report_integration(&model, label, &outcome, None, window, cx);
            }
        });
    })
    .detach();
}

/// Whether rewriting `target` and the commits above it rewrites commits a remote has.
/// Blocks.
pub(crate) fn reaches_pushed(repository: &Repository, target: Oid) -> Result<bool, PlanError> {
    Ok(match repository.first_parent(target)? {
        Some(base) => repository
            .rebase_preview(base)
            .is_ok_and(|preview| preview.already_pushed),
        None => repository.any_on_remote(&[target])?,
    })
}

// ---- Split a commit ----

/// What a split did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Split {
    /// Two commits took the original's place; the second one.
    Done(Oid),
    /// Nothing changed, for this reason.
    Refused(String),
    /// git failed; the queue posted why.
    Failed,
}

/// Refusal: a merge commit.
pub const MERGE_NOT_SPLIT: &str = "A merge commit can't be split";
/// Refusal: nothing goes into the first commit.
pub const FIRST_HALF_EMPTY: &str = "Choose what goes into the first commit";
/// Refusal: everything goes into the first commit.
pub const SECOND_HALF_EMPTY: &str = "Leave something for the second commit";
/// Refusal: a rewrite while another operation is open.
pub const OPERATION_OPEN: &str = "Finish the operation in progress first";

/// Splits a commit of the current branch as `request` says; a finished split is announced
/// with Undo. `warned` says that the user was told the rewrite reaches pushed commits;
/// without it such a rewrite is refused with the sentence, nothing changed.
pub(crate) fn split_commit(
    model: &Entity<RepositoryModel>,
    request: SplitRequest,
    warned: bool,
    cx: &mut App,
) -> Task<Split> {
    let repo = model.read(cx).id;
    let commit = request.commit;
    let job = Job::local(format!("Splitting {}", short(commit)), move |job| {
        let repository = job.repository();
        if !warned && reaches_pushed(repository, commit)? {
            return Ok(Split::Refused(super::PUSHED_HISTORY_WARNING.to_owned()));
        }
        let refused = |sentence: &str| Ok(Split::Refused(sentence.to_owned()));
        match repository.split_commit(&request) {
            Ok(SplitOutcome::Done { second, .. }) => Ok(Split::Done(second)),
            Ok(SplitOutcome::EmptyFirst) => refused(FIRST_HALF_EMPTY),
            Ok(SplitOutcome::EmptySecond) => refused(SECOND_HALF_EMPTY),
            Ok(SplitOutcome::EmptyMessage) => refused("Both commits need a message"),
            Ok(SplitOutcome::IsMerge) => refused(MERGE_NOT_SPLIT),
            Ok(SplitOutcome::OperationInProgress) => refused(OPERATION_OPEN),
            Ok(SplitOutcome::BranchMoved) => refused(&Refusal::Stale.message()),
            Err(error) => match Refusal::of(&error) {
                Some(refusal) => refused(&refusal.message()),
                None => Err(error),
            },
        }
    })
    .destructive(OpKind::HistoryEdit, CaptureScope::new());
    let task = model.update(cx, |model, cx| model.enqueue(job, cx));
    cx.spawn(async move |cx| {
        let Ok(outcome) = task.await else {
            return Split::Failed;
        };
        if matches!(outcome.value, Split::Done(_)) {
            cx.update(|cx| {
                let mut notice =
                    NewNotice::success(format!("Split {} into two commits", short(commit)));
                if let Some(entry) = outcome.oplog {
                    notice = notice.undo(entry);
                }
                notices::post(notice.scope(repo), cx);
            });
        }
        outcome.value
    })
}

// ---- Move commits to a new branch ----

/// What the move job did.
enum Moved {
    Done,
    /// Nothing changed, for this reason.
    Refused(String),
    /// Nothing changed: staying on the branch would overwrite these local changes.
    WouldOverwrite(Vec<String>),
}

/// Moves `tip_commits`, the newest commits of the current branch, to the new branch `name`:
/// the branch is created at `HEAD`, the current branch goes back to the commit below the
/// run, and `HEAD` switches to the new branch when `switch` (no file changes then; staying
/// rewinds the files and carries local changes along).
///
/// Refused with a sentence, nothing changed: a commit that is already pushed
/// ([`ONLY_UNPUSHED`]), commits that are not the run at the tip ([`ONLY_THE_TIP`]), a name
/// that exists or is not valid.
pub fn move_to_new_branch(
    model: &Entity<RepositoryModel>,
    name: String,
    tip_commits: Vec<Oid>,
    switch: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(Head::Branch { name: current, .. }) = model
        .read(cx)
        .snapshot()
        .map(|snapshot| snapshot.head.clone())
    else {
        return;
    };
    let scope = CaptureScope::new()
        .with_branch(current)
        .with_branch(name.as_str());
    if switch {
        queue_move(model, name, tip_commits, None, scope, window, cx);
        return;
    }
    // Staying rewrites files, so the entry records the paths that differ from the commit the
    // branch goes back to: read first, off the UI thread.
    let Some(repository) = model.read(cx).repository().cloned() else {
        return;
    };
    let repo = model.read(cx).id;
    let run = tip_commits.clone();
    let keep = cx.background_spawn(async move { run_base(&repository, &run) });
    let (model, window_handle) = (model.clone(), window.window_handle());
    cx.spawn(async move |cx| {
        let keep = keep.await;
        let _ = window_handle.update(cx, |_, window, cx| match keep {
            Ok(Ok(keep)) => {
                let scope = scope.with_paths(PathScope::ResetTo(keep));
                queue_move(&model, name, tip_commits, Some(keep), scope, window, cx);
            }
            Ok(Err(sentence)) => {
                notices::post(NewNotice::warning(sentence).scope(repo), cx);
            }
            Err(error) => {
                notices::post(
                    NewNotice::error("Couldn't read the commits to move")
                        .caused_by(&error)
                        .scope(repo),
                    cx,
                );
            }
        });
    })
    .detach();
}

/// The commit below `run` when `run` is exactly the newest commits of the current branch
/// along first parents, or the sentence saying why it cannot move. Blocks.
fn run_base(repository: &Repository, run: &[Oid]) -> Result<Result<Oid, &'static str>, GitError> {
    let mut remaining: HashSet<Oid> = run.iter().copied().collect();
    let Some(mut cursor) = repository.head()?.oid() else {
        return Ok(Err(ONLY_THE_TIP));
    };
    while !remaining.is_empty() {
        if !remaining.remove(&cursor) {
            return Ok(Err(ONLY_THE_TIP));
        }
        match repository.first_parent(cursor)? {
            Some(parent) => cursor = parent,
            None => return Ok(Err(KEEP_ONE_COMMIT)),
        }
    }
    if run.is_empty() {
        return Ok(Err(ONLY_THE_TIP));
    }
    Ok(Ok(cursor))
}

/// Queues the move. `expected_keep` is the commit the entry's path scope was made for (a
/// stay-put move): the job refuses when the branch moved since.
fn queue_move(
    model: &Entity<RepositoryModel>,
    name: String,
    tip_commits: Vec<Oid>,
    expected_keep: Option<Oid>,
    scope: CaptureScope,
    window: &mut Window,
    cx: &mut App,
) {
    let repo = model.read(cx).id;
    let switch = expected_keep.is_none();
    let count = tip_commits.len();
    let branch = name.clone();
    let job = Job::local(format!("Moving {} to {name}", commits(count)), move |job| {
        let repository = job.repository();
        let keep = match run_base(repository, &tip_commits)? {
            Ok(keep) => keep,
            Err(sentence) => return Ok(Moved::Refused(sentence.to_owned())),
        };
        if expected_keep.is_some_and(|expected| expected != keep) {
            return Ok(Moved::Refused(Refusal::Stale.message()));
        }
        if repository.any_on_remote(&tip_commits)? {
            return Ok(Moved::Refused(ONLY_UNPUSHED.to_owned()));
        }
        match repository.move_commits_to_branch(&branch, keep, switch) {
            Ok(MoveCommits::Moved) => Ok(Moved::Done),
            Ok(MoveCommits::WouldOverwrite { paths }) => Ok(Moved::WouldOverwrite(
                paths
                    .iter()
                    .map(|path| path.to_str_lossy().into_owned())
                    .collect(),
            )),
            Err(RefError::Git(error)) => Err(error),
            Err(RefError::Exists { name }) => Ok(Moved::Refused(format!(
                "A branch named {name} already exists"
            ))),
            Err(RefError::InvalidName { name }) => {
                Ok(Moved::Refused(format!("{name} isn't a valid branch name")))
            }
            Err(error @ (RefError::NotFound { .. } | RefError::CheckedOut { .. })) => {
                Ok(Moved::Refused(error.to_string()))
            }
        }
    })
    .destructive(OpKind::MoveCommits, scope);
    let task = model.update(cx, |model, cx| model.enqueue(job, cx));
    let _ = window;
    cx.spawn(async move |cx| {
        // A failure was posted by the queue.
        let Ok(outcome) = task.await else {
            return;
        };
        cx.update(|cx| {
            let notice = match outcome.value {
                Moved::Done => {
                    let mut notice =
                        NewNotice::success(format!("Moved {} to {name}", commits(count)));
                    if let Some(entry) = outcome.oplog {
                        notice = notice.undo(entry);
                    }
                    notice
                }
                Moved::Refused(sentence) => NewNotice::warning(sentence),
                Moved::WouldOverwrite(paths) => {
                    NewNotice::warning(super::report::overwrite_title(&paths))
                        .detail(paths.join("\n"))
                }
            };
            notices::post(notice.scope(repo), cx);
        });
    })
    .detach();
}

// ---- Cherry-pick onto a branch ----

/// A pick onto another branch that conflicted: what [`SWITCH`] picks, and where.
struct PendingPick {
    notice: NoticeId,
    branch: SharedString,
    commits: Vec<Oid>,
}

/// The conflicting pick behind each repository's "switch to cherry-pick there" toast; a newer
/// one replaces the older.
#[derive(Default)]
struct PendingPicks(HashMap<RepoId, PendingPick>);

impl Global for PendingPicks {}

/// Applies `commits` (in history order, whatever order they are given in) on top of the
/// local branch `branch`.
///
/// For another branch than the current one, the checkout is not touched: the commits are
/// made in the object database and the branch moves at the end. A conflict moves nothing and
/// says "Conflicts in 2 files; switch to `<branch>` to cherry-pick there", with [`SWITCH`]
/// doing exactly that. For the current branch this is the ordinary cherry-pick.
pub fn cherry_pick_onto(
    model: &Entity<RepositoryModel>,
    commits: Vec<Oid>,
    branch: SharedString,
    window: &mut Window,
    cx: &mut App,
) {
    let current = model.read(cx).snapshot().and_then(|snapshot| {
        snapshot
            .head
            .branch_name()
            .map(|name| name.to_str_lossy().into_owned())
    });
    if current.as_deref() == Some(branch.as_ref()) {
        pick_here(model, commits, None, window, cx);
        return;
    }
    let repo = model.read(cx).id;
    let count = commits.len();
    let (picked, target) = (commits.clone(), branch.clone());
    let job = Job::local(
        format!("Cherry-picking {} onto {branch}", self::commits(count)),
        move |job| {
            job.repository()
                .pick_onto(&picked, target.as_bytes().as_bstr(), false)
        },
    )
    .destructive(
        OpKind::CherryPick,
        CaptureScope::new().with_branch(branch.as_ref()),
    );
    let task = model.update(cx, |model, cx| model.enqueue(job, cx));
    let _ = window;
    cx.spawn(async move |cx| {
        // A failure was posted by the queue.
        let Ok(outcome) = task.await else {
            return;
        };
        cx.update(|cx| {
            let notice = match outcome.value {
                PickOntoOutcome::Done { picked, .. } => {
                    let mut notice = NewNotice::success(format!(
                        "Cherry-picked {} onto {branch}",
                        self::commits(picked)
                    ));
                    if let Some(entry) = outcome.oplog {
                        notice = notice.undo(entry);
                    }
                    notice
                }
                PickOntoOutcome::Conflicts { paths, .. } => {
                    let files = if paths.len() == 1 {
                        "1 file".to_owned()
                    } else {
                        format!("{} files", paths.len())
                    };
                    let detail = paths
                        .iter()
                        .map(|path| path.to_str_lossy().into_owned())
                        .collect::<Vec<_>>()
                        .join("\n");
                    let notice = NewNotice::warning(format!(
                        "Conflicts in {files}; switch to {branch} to cherry-pick there"
                    ))
                    .detail(detail)
                    .primary(NoticeAction::Custom(SWITCH.into()))
                    .scope(repo);
                    let id = notices::post(notice, cx);
                    cx.default_global::<PendingPicks>().0.insert(
                        repo,
                        PendingPick {
                            notice: id,
                            branch,
                            commits,
                        },
                    );
                    return;
                }
                PickOntoOutcome::Empty => NewNotice::info(format!(
                    "Nothing changed; {branch} already has those changes"
                )),
                PickOntoOutcome::CheckedOut => NewNotice::warning(format!(
                    "{branch} is checked out in another worktree; cherry-pick there"
                )),
                PickOntoOutcome::BranchMoved => {
                    NewNotice::warning(format!("{branch} changed meanwhile; try again"))
                }
            };
            notices::post(notice.scope(repo), cx);
        });
    })
    .detach();
}

/// `git cherry-pick` of `commits` onto the current branch; with `only_on`, only when that
/// branch is the one checked out by the time the job runs (it follows a switch that may
/// have been refused).
fn pick_here(
    model: &Entity<RepositoryModel>,
    commits: Vec<Oid>,
    only_on: Option<&SharedString>,
    window: &mut Window,
    cx: &mut App,
) {
    let label = format!("Cherry-picked {}", self::commits(commits.len()));
    let picked = commits.clone();
    let guard = only_on.cloned();
    let job = Job::local("Cherry-picking", move |job| {
        let repository = job.repository();
        if let Some(branch) = &guard {
            let head = repository.head()?;
            if head.branch_name().map(|name| name.to_str_lossy()) != Some(branch.as_ref().into()) {
                // The switch did not happen (it said why); nothing to pick onto.
                return Ok(IntegrationOutcome::UpToDate);
            }
        }
        repository.cherry_pick(&picked, false)
    })
    .destructive(OpKind::CherryPick, CaptureScope::new());
    if only_on.is_some() {
        // After a refused switch the pick is a no-op the switch already explained.
        let task = model.update(cx, |model, cx| model.enqueue(job, cx));
        let (model, window_handle) = (model.clone(), window.window_handle());
        cx.spawn(async move |cx| {
            let Ok(outcome) = task.await else {
                return;
            };
            if outcome.value == IntegrationOutcome::UpToDate {
                return;
            }
            let _ = window_handle.update(cx, |_, window, cx| {
                report_integration(&model, label, &outcome, None, window, cx);
            });
        })
        .detach();
        return;
    }
    let rerun: Rerun = {
        let model = model.clone();
        Rc::new(move |window, cx| pick_here(&model, commits.clone(), None, window, cx))
    };
    integrate(model, job, label, Some(rerun), window, cx);
}

/// The [`SWITCH`] button: switches to the branch of the conflicting pick (carrying local
/// changes, as any switch does) and cherry-picks there, where the conflict can be resolved.
fn switch_and_pick(notice: &Notice, window: &mut Window, cx: &mut App) {
    let Some(repo) = notice.scope else {
        return;
    };
    let pending = match cx.default_global::<PendingPicks>().0.remove(&repo) {
        Some(pending) if pending.notice == notice.id => pending,
        other => {
            if let Some(other) = other {
                cx.default_global::<PendingPicks>().0.insert(repo, other);
            }
            return;
        }
    };
    let notices = AppState::global(cx).notices.clone();
    notices.update(cx, |notices, cx| notices.dismiss(notice.id, cx));
    let Some(model) = AppState::global(cx)
        .workspace
        .read(cx)
        .repository(repo, cx)
        .cloned()
    else {
        return;
    };
    let target = CheckoutTarget::Branch(pending.branch.as_bytes().into());
    crate::screens::branches::switch_to(&model, target, cx);
    pick_here(&model, pending.commits, Some(&pending.branch), window, cx);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_read_as_words() {
        assert_eq!(commits(1), "1 commit");
        assert_eq!(commits(3), "3 commits");
        let oid: Oid = "0123456789abcdef0123456789abcdef01234567".parse().unwrap();
        assert_eq!(short(oid), "0123456");
    }
}
