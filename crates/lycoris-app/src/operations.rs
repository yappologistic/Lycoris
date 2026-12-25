//! Operations that integrate history and the operation in progress.
//!
//! - [`report_integration`]: every package shows an [`IntegrationOutcome`] through it: a toast
//!   (with Undo) when the operation finished, the operation banner when it stopped, a banner
//!   with "Stash and retry" when local changes were in the way.
//! - The operation banner: one banner notice per repository while a merge, rebase,
//!   cherry-pick, revert or patch series is in progress or files are conflicted, derived from
//!   the snapshot by [`OperationTracker`], so it survives restarts and covers operations
//!   started in a terminal. Its buttons ([`BannerAction`]: resolve, continue, skip, abort,
//!   show a failed commit's output) are handled here, in `register_banner_buttons`.
//! - [`Continue`], [`Skip`] and [`Abort`]: palette commands (and the conflict panel's
//!   buttons) that control the operation in progress as jobs. Continue is also Ctrl+Enter in
//!   the changes list and the conflicts panel while an operation can continue; Skip and Abort
//!   drop work, so they have no key.
//! - [`MergeIntoCurrent`] (Ctrl+Shift+M): the branch picker with the merge preview.
//! - [`SquashMerge`] (Ctrl+Shift+H): the same picker, staging the branch as one commit.
//! - [`UpdateFromDefault`] (Ctrl+Shift+U): fetch the default branch and merge it in or
//!   rebase onto it.
//! - [`BranchPicker`]: the filterable branch list of the merge and rebase dialogs.
//! - [`run_history_edit`]: carries out a planned history edit for the rebase editor and the
//!   history list's quick actions, asking first when it rewrites pushed commits.
//! - [`rewrite`]: the rewrites of more than one git step, each one job and one undo entry:
//!   revert several commits, amend an older commit, move commits to a new branch,
//!   cherry-pick onto another branch.
//!
//! # Threading
//!
//! Everything here runs on the UI thread; git work happens in jobs on the repository's write
//! queue and in background reads (`merge_preview`, `rebase_preview`).
//!
//! [`IntegrationOutcome`]: lycoris_git::IntegrationOutcome

mod actions;
mod branch_picker;
mod control;
mod describe;
pub(crate) mod dialog;
mod history_edit;
mod index_lock;
mod merge;
mod report;
pub mod rewrite;
mod squash;
mod tracker;
mod update_from_default;

use std::rc::Rc;

use gpui::{App, Window};
use lycoris_git::{GitError, Repository};
use lycoris_state::{Notice, NoticeAction, RepositoryModel};

pub use actions::{Abort, Continue, MergeIntoCurrent, Skip};
pub(crate) use branch_picker::list_height;
pub use branch_picker::{BranchPicker, Candidate, PickerEvent, candidates};
pub use control::Control;
pub use describe::{BannerAction, BannerSpec, OperationKind, Stop, banner, conflict_count};
pub use history_edit::{
    PUSHED_HISTORY_WARNING, Refusal, describe_plan, run_history_edit, todo_error_message,
};
pub use index_lock::{
    GIT_STILL_RUNNING, LOCK_CHANGED_RECENTLY, LOCK_HELD_OPEN, LOCK_NOT_A_FILE, LOCK_NOT_CHECKED,
    LOCK_QUIET, LockStamp, Removal, check_lock, check_lock_in, git_process_in, remove_if_unchanged,
};
pub use merge::{MergePicker, PreviewState, preview_line, squash_preview_line};
pub use report::{Rerun, STASH_AND_RETRY, overwrite_title, report_integration};
pub use squash::{SquashMerge, squash_message};
pub use tracker::OperationTracker;
pub use update_from_default::{UpdateFromDefault, source_remote, update_from_default};

pub(crate) use control::{active_model, is_available, run as run_control};
pub(crate) use describe::current_name;

use crate::commands::{Availability, Category, Command, CommandRegistry};
use crate::navigation::in_main_window;
use crate::notices::{self, HandlerKind};
use crate::{AppState, navigate, screens};

/// Refuses a job meant for `branch` (`None`: a detached `HEAD`) when something else is checked
/// out by the time it runs: the user switched while a fetch ran, or a terminal did. `done` is
/// what did not happen to anything ("reset"). For jobs that change whatever `HEAD` is on.
pub(crate) fn still_checked_out(
    repository: &Repository,
    branch: Option<&str>,
    done: &str,
) -> Result<(), GitError> {
    let head = repository.head()?;
    let now = head.branch_name().map(ToString::to_string);
    if now.as_deref() == branch {
        return Ok(());
    }
    Err(GitError::Refused {
        reason: format!(
            "{} is no longer checked out ({} is). Nothing was {done}.",
            branch.unwrap_or("A detached HEAD"),
            now.as_deref().unwrap_or("a detached HEAD")
        ),
    })
}

/// Registers the actions' handlers, the banner buttons and the palette commands, and starts
/// the operation tracker. Called from [`crate::init`] before the keymap loads.
pub(crate) fn init(cx: &mut App) {
    OperationTracker::install(cx);
    // Continue is also Ctrl+Enter in the changes list and the conflicts panel, where Ctrl+Enter
    // otherwise commits: while an operation that can continue is in progress the key
    // continues it (or does nothing while files are conflicted) rather than committing in the
    // middle of it. Otherwise it passes on to the next binding (Commit).
    cx.on_action(|_: &Continue, cx| {
        if active_model(cx).is_some_and(|model| continuable(&model, cx)) {
            control_active(Control::Continue, cx);
        } else {
            cx.propagate();
        }
    });
    cx.on_action(|_: &Skip, cx| control_active(Control::Skip, cx));
    cx.on_action(|_: &Abort, cx| control_active(Control::Abort, cx));
    cx.on_action(|action: &MergeIntoCurrent, cx| {
        let branch = action.branch.clone();
        in_main_window(cx, move |window, cx| {
            if let Some(model) = active_model(cx) {
                MergePicker::open(&model, branch.as_deref(), window, cx);
            }
        });
    });
    register_banner_buttons(cx);
    rewrite::init(cx);
    squash::init(cx);
    update_from_default::init(cx);
    for (command, control) in [
        (
            Command::new(Continue, "Continue operation", Category::Operations).synonyms(&[
                "continue merge",
                "continue rebase",
                "continue cherry-pick",
            ]),
            Control::Continue,
        ),
        (
            Command::new(Skip, "Skip commit", Category::Operations).synonyms(&["skip rebase step"]),
            Control::Skip,
        ),
        (
            Command::new(Abort, "Abort operation", Category::Operations).synonyms(&[
                "abort merge",
                "abort rebase",
                "cancel merge",
            ]),
            Control::Abort,
        ),
    ] {
        CommandRegistry::register(
            command.available(Availability::When(Rc::new(move |_, cx| {
                active_model(cx).is_some_and(|model| is_available(&model, control, cx))
            }))),
            cx,
        );
    }
    CommandRegistry::register(
        Command::new(
            MergeIntoCurrent::default(),
            "Merge into current branch…",
            Category::Operations,
        )
        .synonyms(&["merge branch"])
        .available(Availability::When(Rc::new(|_, cx| {
            active_model(cx).is_some_and(|model| model.read(cx).snapshot().is_some())
        }))),
        cx,
    );
}

/// Whether `model` is in an operation git can continue, conflicts aside.
fn continuable(model: &gpui::Entity<RepositoryModel>, cx: &App) -> bool {
    model.read(cx).snapshot().is_some_and(|snapshot| {
        OperationKind::of(&snapshot.operation).is_some_and(OperationKind::can_continue)
    })
}

/// Runs `control` on the active repository's operation in the main window.
fn control_active(control: Control, cx: &mut App) {
    in_main_window(cx, move |window, cx| {
        if let Some(model) = active_model(cx) {
            run_control(&model, control, window, cx);
        }
    });
}

/// Registers the handlers of the operation banner's buttons and the overwrite banner's
/// "Stash and retry". The banner's buttons are identified by their label
/// ([`BannerAction::label`]); each runs on the repository the banner is scoped to.
fn register_banner_buttons(cx: &mut App) {
    for button in BannerAction::all() {
        let run = button.clone();
        notices::register(
            HandlerKind::Custom(button.label().into()),
            move |notice, _, window, cx| run_banner_action(&run, notice, window, cx),
            cx,
        );
    }
    notices::register(
        HandlerKind::Custom(lycoris_state::REMOVE_LOCK_AND_RETRY.into()),
        |notice, action, window, cx| {
            if matches!(action, NoticeAction::Custom(_)) {
                index_lock::remove_lock_and_retry(notice, window, cx);
            }
        },
        cx,
    );
    notices::register(
        HandlerKind::Custom(STASH_AND_RETRY.into()),
        |notice, action, window, cx| {
            if matches!(action, NoticeAction::Custom(_)) {
                report::stash_and_retry(notice, window, cx);
            }
        },
        cx,
    );
}

/// What the operation banner's `button` does for the repository `notice` is about. Abort asks
/// first when it would throw away resolved conflicts.
fn run_banner_action(button: &BannerAction, notice: &Notice, window: &mut Window, cx: &mut App) {
    let control = match button {
        BannerAction::Resolve => {
            navigate(screens::home_screen(), cx);
            return;
        }
        BannerAction::ShowDetails => {
            if let Some(model) = scoped_model(notice, cx) {
                control::show_details(&model, window, cx);
            }
            return;
        }
        BannerAction::Continue(_) => Control::Continue,
        BannerAction::Skip(_) => Control::Skip,
        BannerAction::Abort(_) => Control::Abort,
    };
    if let Some(model) = scoped_model(notice, cx) {
        run_control(&model, control, window, cx);
    }
}

/// The repository a notice is about.
fn scoped_model(notice: &Notice, cx: &App) -> Option<gpui::Entity<RepositoryModel>> {
    let repo = notice.scope?;
    AppState::global(cx)
        .workspace
        .read(cx)
        .repository(repo, cx)
        .cloned()
}
