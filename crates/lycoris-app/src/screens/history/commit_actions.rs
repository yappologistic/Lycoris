//! The writes the History screen starts on a commit: checking it out, reverting it,
//! cherry-picking commits onto the current branch and resetting the branch to it.
//!
//! The commands on a selection that take more than one git step (revert several commits,
//! amend an older commit with the staged changes, move commits to a new branch, cherry-pick
//! onto another branch) check the selection here and hand over to
//! [`crate::operations::rewrite`].
//!
//! Each runs as a job on the repository's write queue. Revert, cherry-pick and reset are
//! destructive (an oplog entry is recorded first, so the toast's Undo and `Ctrl+Z` restore
//! the repository); checkout is recorded too, so it can be switched back. Outcomes are
//! reported the way every integration is: a toast for success, the operation banner for
//! conflicts, and the "local changes in the way" banner with a retry when git refuses.

use std::rc::Rc;

use gpui::{App, Entity, SharedString, Window};
use lycoris_git::{
    CaptureScope, CarryChanges, CheckoutOutcome, CheckoutTarget, IntegrationOutcome, Oid, OpKind,
    ResetMode,
};
use lycoris_state::{Job, JobOutcome, NewNotice, RepositoryModel};

use super::abilities::Abilities;
use super::actions::{AmendWithStaged, CherryPickOnto, MoveToNewBranch, SplitCommit};
use super::dialogs::{MoveToBranchDialog, PickOntoDialog};
use super::list::CommitList;
use crate::AppState;
use crate::commands::{Availability, Category, Command, CommandRegistry};
use crate::notices;
use crate::operations::{Rerun, report_integration, rewrite, still_checked_out};

/// Registers the palette commands of the rewrites on a selection. Called from the History
/// screen's `init`.
pub(crate) fn register_commands(cx: &mut App) {
    let commands = [
        Command::new(
            AmendWithStaged,
            "Amend commit with staged changes",
            Category::History,
        )
        .synonyms(&["fixup", "amend older commit", "fold staged changes"]),
        Command::new(
            MoveToNewBranch,
            "Move commits to new branch…",
            Category::History,
        )
        .synonyms(&["wrong branch", "extract commits", "move to branch"]),
        Command::new(SplitCommit, super::split::SPLIT_COMMIT, Category::History).synonyms(&[
            "divide commit",
            "two commits",
            "break up commit",
        ]),
        Command::new(
            CherryPickOnto,
            "Cherry-pick onto another branch…",
            Category::History,
        )
        .synonyms(&[
            "apply commit to branch",
            "copy commit to branch",
            "backport",
        ]),
    ];
    for command in commands {
        CommandRegistry::register(command.available(Availability::InFocus), cx);
    }
}

/// What a command on the selection needs: the repository, what the selection allows, and
/// the selected commits, newest first.
struct Selected {
    model: Entity<RepositoryModel>,
    abilities: Abilities,
    commits: Vec<Oid>,
    /// The first parent of the oldest selected commit.
    below: Option<Oid>,
    /// Whether any selected commit is on the current branch's upstream.
    pushed: bool,
    branch: Option<SharedString>,
}

fn selected(list: &Entity<CommitList>, cx: &App) -> Option<Selected> {
    let list = list.read(cx);
    let model = list.model(cx)?;
    let rows = list.selected_rows();
    let has_upstream = list.log().context().upstream.is_some();
    Some(Selected {
        model,
        abilities: list.abilities(),
        commits: rows.iter().map(|row| row.commit.oid).collect(),
        below: rows
            .last()
            .and_then(|row| row.commit.parents.first().copied()),
        pushed: has_upstream && rows.iter().any(|row| !row.unpushed),
        branch: list.branch(),
    })
}

/// Reverts the selected commits in one sequence when several are selected; `false` leaves a
/// single commit to the screen's own revert (which asks for a merge's side).
pub(crate) fn revert_selected(
    list: &Entity<CommitList>,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    let Some(selected) = selected(list, cx).filter(|selected| selected.commits.len() > 1) else {
        return false;
    };
    if selected.abilities.revert {
        rewrite::revert_many(&selected.model, selected.commits, window, cx);
    }
    true
}

/// "Amend with staged changes": folds the staged changes into the selected commit. With
/// nothing staged it says so and runs nothing.
pub(crate) fn amend_with_staged(list: &Entity<CommitList>, window: &mut Window, cx: &mut App) {
    let Some(selected) = selected(list, cx) else {
        return;
    };
    let (true, [target]) = (selected.abilities.amend_target, selected.commits.as_slice()) else {
        return;
    };
    // `amend_older` refuses with the sentence when nothing is staged.
    rewrite::amend_older(&selected.model, *target, window, cx);
}

/// "Move to new branch…": asks for the name. A pushed commit in the selection is refused
/// here with the sentence, before any git call.
pub(crate) fn move_to_new_branch(list: &Entity<CommitList>, window: &mut Window, cx: &mut App) {
    let Some(selected) = selected(list, cx) else {
        return;
    };
    let (true, Some(below), Some(branch)) = (
        selected.abilities.move_to_branch,
        selected.below,
        selected.branch,
    ) else {
        return;
    };
    if selected.pushed {
        let repo = selected.model.read(cx).id;
        notices::post(NewNotice::warning(rewrite::ONLY_UNPUSHED).scope(repo), cx);
        return;
    }
    MoveToBranchDialog::open(selected.model, selected.commits, branch, below, window, cx);
}

/// "Split commit…": opens the split editor on the selected commit, or says why it cannot be
/// split.
pub(crate) fn split_commit(list: &Entity<CommitList>, window: &mut Window, cx: &mut App) {
    let Some(selected) = selected(list, cx) else {
        return;
    };
    let (true, [commit]) = (selected.abilities.split, selected.commits.as_slice()) else {
        return;
    };
    super::SplitCommitSheet::open(&selected.model, *commit, window, cx);
}

/// "Cherry-pick onto…": asks for the local branch.
pub(crate) fn cherry_pick_onto(list: &Entity<CommitList>, window: &mut Window, cx: &mut App) {
    let Some(selected) = selected(list, cx) else {
        return;
    };
    if selected.abilities.pick_onto {
        PickOntoDialog::open(&selected.model, selected.commits, window, cx);
    }
}

/// Switches to `oid` without a branch, carrying local changes along.
pub(crate) fn checkout(
    model: &Entity<RepositoryModel>,
    oid: Oid,
    window: &mut Window,
    cx: &mut App,
) {
    let target = CheckoutTarget::Detached(oid);
    let scope = CaptureScope::checkout(&target, CarryChanges::Carry);
    let job = Job::local("Checking out commit", move |job| {
        job.repository()
            .checkout(&target, CarryChanges::Carry)
            .map(|outcome| match outcome {
                CheckoutOutcome::Switched => IntegrationOutcome::Done { head: oid },
                CheckoutOutcome::WouldOverwrite { paths } => {
                    IntegrationOutcome::WouldOverwrite { paths }
                }
            })
    })
    .destructive(OpKind::Checkout, scope);
    let rerun = rerun(model, move |model, window, cx| {
        checkout(model, oid, window, cx);
    });
    let label = format!("Checked out {}", super::short(oid));
    run(model, job, label, Some(rerun), window, cx);
}

/// Creates a commit that undoes `oid`; `mainline` names the parent (from 1) a merge is
/// reverted against.
pub(crate) fn revert(
    model: &Entity<RepositoryModel>,
    oid: Oid,
    mainline: Option<u32>,
    summary: SharedString,
    window: &mut Window,
    cx: &mut App,
) {
    let job = Job::local("Reverting commit", move |job| {
        job.repository().revert(oid, mainline)
    })
    .destructive(OpKind::Revert, CaptureScope::new());
    let label = format!("Reverted “{summary}”");
    let rerun = rerun(model, move |model, window, cx| {
        revert(model, oid, mainline, summary.clone(), window, cx);
    });
    run(model, job, label, Some(rerun), window, cx);
}

/// Applies `commits` (oldest first) on top of the current branch.
pub(crate) fn cherry_pick(
    model: &Entity<RepositoryModel>,
    commits: Vec<Oid>,
    window: &mut Window,
    cx: &mut App,
) {
    let label = match commits.len() {
        1 => "Cherry-picked 1 commit".to_owned(),
        count => format!("Cherry-picked {count} commits"),
    };
    let picked = commits.clone();
    let job = Job::local("Cherry-picking", move |job| {
        job.repository().cherry_pick(&picked, false)
    })
    .destructive(OpKind::CherryPick, CaptureScope::new());
    let rerun = rerun(model, move |model, window, cx| {
        cherry_pick(model, commits.clone(), window, cx);
    });
    run(model, job, label, Some(rerun), window, cx);
}

/// Resets `branch` (`None`: a detached HEAD) to `oid` and posts a toast with Undo. Refused when
/// something else, such as a terminal, checked out another branch since the user chose.
pub(crate) fn reset(
    model: &Entity<RepositoryModel>,
    branch: Option<SharedString>,
    oid: Oid,
    mode: ResetMode,
    cx: &mut App,
) {
    let repo = model.read(cx).id;
    let job = Job::local("Resetting branch", move |job| {
        let repository = job.repository();
        still_checked_out(repository, branch.as_deref(), "reset")?;
        repository.reset(oid, mode)
    })
    .destructive(OpKind::Reset, CaptureScope::reset(oid, mode));
    let task = model.update(cx, |model, cx| model.enqueue(job, cx));
    let how = match mode {
        ResetMode::Soft => "keeping changes staged",
        ResetMode::Mixed => "keeping changes",
        ResetMode::Hard => "discarding changes",
    };
    let title = format!("Reset to {}, {how}", super::short(oid));
    cx.spawn(async move |cx| {
        // A failure was posted by the queue.
        let Ok(outcome) = task.await else {
            return;
        };
        cx.update(|cx| {
            let mut notice = NewNotice::success(title).scope(repo);
            if let Some(entry) = outcome.oplog {
                notice = notice.undo(entry);
            }
            let notices = AppState::global(cx).notices.clone();
            notices.update(cx, |notices, cx| notices.post(notice, cx));
        });
    })
    .detach();
}

/// A retry for the "local changes in the way" banner.
fn rerun(
    model: &Entity<RepositoryModel>,
    action: impl Fn(&Entity<RepositoryModel>, &mut Window, &mut App) + 'static,
) -> Rerun {
    let model = model.clone();
    Rc::new(move |window, cx| action(&model, window, cx))
}

/// Queues `job` and reports its outcome with `label` as the success toast.
fn run(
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
        let outcome: JobOutcome<IntegrationOutcome> = outcome;
        let _ = window_handle.update(cx, |_, window, cx| {
            report_integration(&model, label, &outcome, rerun, window, cx);
        });
    })
    .detach();
}
