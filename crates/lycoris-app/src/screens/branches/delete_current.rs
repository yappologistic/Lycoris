//! "Delete current branch…" (Ctrl+Shift+D): deleting the branch `HEAD` is on.
//!
//! git never deletes the checked-out branch, so the command switches to the default branch
//! first ([`Repository::default_branch`](lycoris_git::Repository::default_branch), read off
//! the UI thread when the command runs) and then deletes. Both happen in one write-queue job
//! recorded as one oplog entry ([`OpKind::Checkout`] over the switch's scope plus the
//! branch), so the toast's Undo and Ctrl+Z bring the branch back and switch to it again.
//!
//! The question is [`DeleteBranchDialog`] with one more line ([`SwitchFirst::sentence`])
//! naming the branch it switches to and what happens to uncommitted changes: stashed when
//! `behaviour.on_switch_with_changes` says so, else brought along (the dialog is the asking).
//! The job changes nothing when the branch has commits that are merged neither into its
//! upstream nor into the default branch (the dialog then offers "Delete anyway", as for any
//! other branch) and when git refuses to carry the changes over (the dialog names the files).
//!
//! On the default branch itself, or when no default branch can be told, there is nothing to
//! switch to: a notice says so and nothing opens.

use bstr::{BString, ByteSlice as _};
use gpui::{App, AppContext as _, Entity, SharedString, Task};
use lycoris_git::{
    BranchKind, CaptureScope, CarryChanges, CheckoutOutcome, CheckoutTarget, DefaultBranch,
    DeleteOutcome, OpKind, RefError, Unmerged, UpstreamState,
};
use lycoris_state::{Job, JobError, NewNotice, RepoSnapshot, RepositoryModel};

use super::dialogs::DeleteBranchDialog;
use super::ops::{self, SwitchPlan, split_remote_branch};
use crate::navigation::in_main_window;
use crate::{Shell, notices};

/// The command's name, in the palette and the shortcut sheet.
pub(crate) const DELETE_CURRENT: &str = "Delete current branch…";

/// How many files in the way the dialog names when git refuses to carry changes over.
const LISTED_PATHS: usize = 4;

/// The switch that comes before deleting the current branch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SwitchFirst {
    /// The default branch's short name (`main`), as the dialog shows it.
    pub(crate) to: String,
    /// The switch to it: to its local branch, or creating that from its remote-tracking
    /// branch when there is no local one.
    pub(crate) target: CheckoutTarget,
    /// What happens to uncommitted changes.
    pub(crate) carry: CarryChanges,
    /// Whether there are uncommitted changes to tracked files, which the dialog then
    /// mentions. `false` while the working tree is still being read.
    pub(crate) has_changes: bool,
    /// The ref the branch's commits must be in for it to count as merged, by git's rule for
    /// `branch -d`: its upstream when that exists, else where `HEAD` will be (the default
    /// branch).
    pub(crate) merged_into: BString,
}

impl SwitchFirst {
    /// The dialog's extra line.
    pub(crate) fn sentence(&self) -> String {
        let to = &self.to;
        match (self.has_changes, self.carry) {
            (false, _) => format!("Switches to {to} first."),
            (true, CarryChanges::Carry) => {
                format!("Switches to {to} first and brings your uncommitted changes along.")
            }
            (true, CarryChanges::Stash) => {
                format!("Switches to {to} first and stashes your uncommitted changes.")
            }
        }
    }
}

/// Why the current branch cannot be deleted from here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Blocked {
    /// It is the default branch: there is nothing to switch to first.
    IsDefault,
    /// No default branch can be told (or it can no longer be found).
    NoDefault,
}

impl Blocked {
    /// The notice's sentence for the branch `name`.
    fn sentence(self, name: &str) -> String {
        match self {
            Blocked::IsDefault => {
                format!("{name} is the default branch. Switch to another branch to delete it.")
            }
            Blocked::NoDefault => format!(
                "Couldn't tell which branch to switch to first. Switch to another branch to \
                 delete {name}."
            ),
        }
    }
}

/// The switch before deleting the current branch `name`, with `plan` for its uncommitted
/// changes, or why there is none.
fn switch_first(
    snapshot: &RepoSnapshot,
    name: &str,
    default: Option<&DefaultBranch>,
    plan: SwitchPlan,
) -> Result<SwitchFirst, Blocked> {
    let default = default.ok_or(Blocked::NoDefault)?;
    let target = if let Some(local) = default.full_name.strip_prefix(b"refs/heads/") {
        if local == name.as_bytes() {
            return Err(Blocked::IsDefault);
        }
        CheckoutTarget::Branch(local.into())
    } else {
        // Only the remote-tracking branch exists: the switch creates the local one.
        let tracking = default
            .full_name
            .strip_prefix(b"refs/remotes/")
            .ok_or(Blocked::NoDefault)?;
        let (remote, branch) = split_remote_branch(snapshot, tracking).ok_or(Blocked::NoDefault)?;
        if branch == name.as_bytes() {
            return Err(Blocked::IsDefault);
        }
        CheckoutTarget::RemoteBranch { remote, branch }
    };
    let upstream = snapshot
        .branches
        .iter()
        .find(|branch| branch.kind == BranchKind::Local && branch.name == name.as_bytes())
        .and_then(|branch| branch.upstream.as_ref())
        .filter(|upstream| matches!(upstream.state, UpstreamState::Tracking(_)));
    let (carry, has_changes) = match plan {
        SwitchPlan::Go(carry) => (carry, ops::has_tracked_changes(&snapshot.status)),
        // The dialog is the question; its line says the changes come along.
        SwitchPlan::Ask => (CarryChanges::Carry, true),
    };
    Ok(SwitchFirst {
        to: default.name.to_string(),
        target,
        carry,
        has_changes,
        merged_into: upstream.map_or_else(
            || default.full_name.clone(),
            |upstream| upstream.full_name.clone(),
        ),
    })
}

/// Asks to delete the branch `model`'s repository is on: reads the default branch off the UI
/// thread, then opens the delete dialog, or posts why the branch cannot be deleted from
/// here. Nothing happens with a detached or unborn `HEAD`.
pub(crate) fn open(model: &Entity<RepositoryModel>, cx: &mut App) {
    let Some(repository) = model.read(cx).repository().cloned() else {
        return;
    };
    let repo = model.read(cx).id;
    let read = cx.background_spawn(async move { repository.default_branch() });
    let model = model.clone();
    cx.spawn(async move |cx| {
        let default = read.await;
        cx.update(|cx| {
            // The branch as it is now: the read took a moment.
            let Some(snapshot) = model.read(cx).snapshot().cloned() else {
                return;
            };
            let Some(name) = snapshot
                .head
                .oid()
                .and_then(|_| snapshot.head.branch_name())
                .map(ToString::to_string)
            else {
                return;
            };
            let default = match default {
                Ok(default) => default,
                Err(error) => {
                    notices::post(
                        NewNotice::error("Couldn't read the default branch")
                            .detail(error.to_string())
                            .scope(repo),
                        cx,
                    );
                    return;
                }
            };
            let plan = SwitchPlan::current(&snapshot, cx);
            match switch_first(&snapshot, &name, default.as_ref(), plan) {
                Ok(first) => {
                    in_main_window(cx, move |window, cx| {
                        Shell::open_dialog(window, cx, |window, cx| {
                            DeleteBranchDialog::current(model, name, first, window, cx)
                        });
                    });
                }
                Err(blocked) => {
                    notices::post(NewNotice::info(blocked.sentence(&name)).scope(repo), cx);
                }
            }
        });
    })
    .detach();
}

/// What the job did, before it is turned into what the dialog shows.
enum Ended {
    Deleted(DeleteOutcome),
    /// git refused to carry the changes over; nothing changed.
    InTheWay(Vec<BString>),
}

/// Switches as `first` says and deletes the branch `name`, which `HEAD` is on, in one job and
/// one oplog entry; with [`Unmerged::Delete`], also when its commits are not merged. A
/// deleted branch gets a toast with Undo, which also switches back.
///
/// Nothing changes for [`DeleteOutcome::NotMerged`] (checked before the switch) and when git
/// refuses to carry the uncommitted changes over, which comes back as the sentence naming
/// the files. Quiet: every failure comes back as a sentence for the dialog. Should git fail
/// to delete after it switched, the switch stands (and can be undone) and the sentence is
/// git's.
pub(crate) fn delete(
    model: &Entity<RepositoryModel>,
    name: String,
    first: SwitchFirst,
    unmerged: Unmerged,
    cx: &mut App,
) -> Task<Result<DeleteOutcome, SharedString>> {
    let scope = CaptureScope::checkout(&first.target, first.carry).with_branch(name.as_str());
    let to = first.to.clone();
    let job = {
        let name = name.clone();
        Job::local(format!("Deleting branch {name}"), move |job| {
            let repository = job.repository();
            if unmerged == Unmerged::Refuse {
                let merged =
                    repository.merged_branches(first.merged_into.as_bstr(), job.interrupt())?;
                if !merged.iter().any(|merged| merged.name == name.as_bytes()) {
                    return Ok(Ended::Deleted(DeleteOutcome::NotMerged));
                }
            }
            if let CheckoutOutcome::WouldOverwrite { paths } =
                repository.checkout(&first.target, first.carry)?
            {
                return Ok(Ended::InTheWay(paths));
            }
            // Merged by the rule above, or the user said to delete anyway: `HEAD` has moved,
            // so git's own check would now compare with another branch.
            repository
                .delete_branch(&name, Unmerged::Delete)
                .map(Ended::Deleted)
        })
        .destructive(OpKind::Checkout, scope)
        .quiet()
    };
    let repo = model.read(cx).id;
    let task = model.update(cx, |model, cx| model.enqueue(job, cx));
    cx.spawn(async move |cx| {
        let outcome = task
            .await
            .map_err(|error: JobError<RefError>| ops::ref_error_text(&error, "branch"))?;
        match outcome.value {
            Ended::Deleted(deleted) => {
                if let (DeleteOutcome::Deleted { .. }, Some(entry)) = (&deleted, outcome.oplog) {
                    cx.update(|cx| {
                        notices::post(
                            NewNotice::success(format!("Deleted branch {name}"))
                                .undo(entry)
                                .scope(repo),
                            cx,
                        );
                    });
                }
                Ok(deleted)
            }
            Ended::InTheWay(paths) => Err(in_the_way(&paths, &to).into()),
        }
    })
}

/// The sentence for changes git would not carry over to the branch `to`.
fn in_the_way(paths: &[BString], to: &str) -> String {
    let listed: Vec<String> = paths
        .iter()
        .take(LISTED_PATHS)
        .map(|path| path.to_str_lossy().into_owned())
        .collect();
    let more = match paths.len().saturating_sub(LISTED_PATHS) {
        0 => String::new(),
        more => format!(" and {more} more"),
    };
    format!(
        "Switching to {to} would overwrite your changes to {}{more}. Commit or stash them \
         first.",
        listed.join(", ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn first(has_changes: bool, carry: CarryChanges) -> SwitchFirst {
        SwitchFirst {
            to: "main".to_owned(),
            target: CheckoutTarget::Branch("main".into()),
            carry,
            has_changes,
            merged_into: "refs/heads/main".into(),
        }
    }

    #[test]
    fn the_extra_line_names_the_branch_and_what_happens_to_changes() {
        assert_eq!(
            first(false, CarryChanges::Stash).sentence(),
            "Switches to main first."
        );
        assert_eq!(
            first(true, CarryChanges::Carry).sentence(),
            "Switches to main first and brings your uncommitted changes along."
        );
        assert_eq!(
            first(true, CarryChanges::Stash).sentence(),
            "Switches to main first and stashes your uncommitted changes."
        );
    }

    #[test]
    fn files_in_the_way_are_named_up_to_four() {
        let paths: Vec<BString> = ["a", "b", "c", "d", "e", "f"]
            .into_iter()
            .map(BString::from)
            .collect();
        assert_eq!(
            in_the_way(&paths[..1], "main"),
            "Switching to main would overwrite your changes to a. Commit or stash them first."
        );
        assert_eq!(
            in_the_way(&paths, "main"),
            "Switching to main would overwrite your changes to a, b, c, d and 2 more. Commit \
             or stash them first."
        );
    }
}
