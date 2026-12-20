//! Continue, Skip and Abort for the operation in progress, and the dialog that shows
//! why a commit failed.
//!
//! Each control is a job on the repository's queue; its outcome goes through
//! [`report_integration`], so a continue that stops at the next conflict updates the banner
//! and one that finishes posts its toast.
//!
//! # Undo
//!
//! An operation started in Lycoris that stopped keeps its oplog entry held by the state layer
//! until the operation ends; the continue or skip that finishes it completes that entry, and
//! Ctrl+Z takes the whole operation back. An operation started elsewhere has no entry, so the
//! continue or skip that finishes a merge, cherry-pick or revert records one instead
//! (`OpKind::Merge`, `CherryPick` or `Revert`, `HEAD` and the current branch): Ctrl+Z then
//! takes the branch back to before the merge commit. A rebase started elsewhere is not
//! recorded this way: while it runs `HEAD` is detached, and moving it back would leave the
//! branch on an intermediate commit.
//!
//! Abort asks first when it would throw away conflict resolutions
//! ([`abort_loses_work`]). Continue asks first when a staged file still contains conflict
//! markers ([`staged_files_with_markers`]): git would commit the markers as they are.

use std::rc::Rc;

use bstr::{BString, ByteSlice as _};
use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Task, Window, div,
};
use lycoris_git::{CaptureScope, Change, Interrupt, OpKind, Operation};
use lycoris_state::{Job, RepositoryModel};
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::{Button, Dialog, DialogWidth, StyledExt as _};

use super::describe::{OperationKind, Stop};
use super::dialog::ConfirmDialog;
use super::report::{Rerun, report_integration};
use super::tracker::{OperationTracker, abort_loses_work};
use crate::shell::close_dialog;
use crate::{AppState, Shell};

/// A control of the operation in progress.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    /// `git <op> --continue`.
    Continue,
    /// `git <op> --skip`.
    Skip,
    /// `git <op> --abort`.
    Abort,
}

/// The operation in progress in `model` and its conflicted file count, from the snapshot.
pub(crate) fn current(model: &Entity<RepositoryModel>, cx: &App) -> Option<(Operation, usize)> {
    let snapshot = model.read(cx).snapshot()?;
    let conflicts = snapshot
        .status
        .entries
        .iter()
        .filter(|entry| entry.conflict.is_some())
        .count();
    Some(((*snapshot.operation).clone(), conflicts))
}

/// Whether `control` applies to the operation in progress in `model` now: Continue needs every
/// conflict resolved, Skip a rebase, cherry-pick, revert or patch series, Abort anything.
pub(crate) fn is_available(model: &Entity<RepositoryModel>, control: Control, cx: &App) -> bool {
    let Some((operation, conflicts)) = current(model, cx) else {
        return false;
    };
    let Some(kind) = OperationKind::of(&operation) else {
        return false;
    };
    match control {
        Control::Continue => kind.can_continue() && conflicts == 0,
        Control::Skip => kind.can_skip(),
        Control::Abort => true,
    }
}

/// Runs `control` on the operation in progress in `model`. Abort asks first when conflicts
/// were resolved during the operation, since aborting throws the resolutions away; Continue
/// asks first when a staged file still contains conflict markers. Both are read in the
/// background first.
pub(crate) fn run(
    model: &Entity<RepositoryModel>,
    control: Control,
    window: &mut Window,
    cx: &mut App,
) {
    if !is_available(model, control, cx) {
        return;
    }
    let Some((operation, _)) = current(model, cx) else {
        return;
    };
    let Some(kind) = OperationKind::of(&operation) else {
        return;
    };
    match control {
        Control::Skip => step(model, kind, control, window, cx),
        Control::Continue => {
            let marked = staged_files_with_markers(model, cx);
            let (model, window_handle) = (model.clone(), window.window_handle());
            cx.spawn(async move |cx| {
                let marked = marked.await;
                let _ = window_handle.update(cx, |_, window, cx| {
                    if marked.is_empty() {
                        step(&model, kind, Control::Continue, window, cx);
                        return;
                    }
                    ConfirmDialog::open(
                        format!("Continue the {}?", kind.noun()),
                        markers_left(&marked),
                        "Continue anyway",
                        move |window, cx| step(&model, kind, Control::Continue, window, cx),
                        window,
                        cx,
                    );
                });
            })
            .detach();
        }
        Control::Abort => {
            let loses_work = abort_loses_work(model, cx);
            let (model, window_handle) = (model.clone(), window.window_handle());
            cx.spawn(async move |cx| {
                let loses_work = loses_work.await;
                let _ = window_handle.update(cx, |_, window, cx| {
                    if loses_work {
                        ConfirmDialog::open(
                            format!("Abort the {}?", kind.noun()),
                            "Conflicts you resolved will be lost, and the branch goes back to \
                             where it was before the operation started.",
                            kind.abort_label(),
                            move |window, cx| abort(&model, kind, window, cx),
                            window,
                            cx,
                        );
                    } else {
                        abort(&model, kind, window, cx);
                    }
                });
            })
            .detach();
        }
    }
}

/// The staged files of `model` whose working-tree content still contains a conflict block,
/// read in the background with one batched check (`files_with_conflict_markers`, which
/// judges each file as the conflicts panel's `has_conflict_markers` does).
pub(super) fn staged_files_with_markers(
    model: &Entity<RepositoryModel>,
    cx: &App,
) -> Task<Vec<BString>> {
    let model = model.read(cx);
    let (Some(repository), Some(snapshot)) = (model.repository().cloned(), model.snapshot()) else {
        return Task::ready(Vec::new());
    };
    let staged: Vec<BString> = snapshot
        .status
        .entries
        .iter()
        .filter(|entry| entry.submodule.is_none())
        .filter(|entry| entry.index.is_some_and(|change| change != Change::Deleted))
        .map(|entry| entry.path.clone())
        .collect();
    cx.background_spawn(async move {
        repository
            .files_with_conflict_markers(&staged, &Interrupt::new())
            .unwrap_or_else(|error| {
                tracing::warn!(%error, "couldn't look for conflict markers");
                Vec::new()
            })
    })
}

/// The warning for staged files that still contain conflict markers: the first three by name.
fn markers_left(files: &[BString]) -> String {
    const NAMED: usize = 3;
    let mut names: Vec<String> = files
        .iter()
        .take(NAMED)
        .map(|path| path.to_str_lossy().into_owned())
        .collect();
    if files.len() > NAMED {
        names.push(format!("{} more", files.len() - NAMED));
    }
    let subject = match files {
        [_] => "This staged file still contains",
        _ => "These staged files still contain",
    };
    format!(
        "{subject} conflict markers, which would be committed as they are: {}.",
        names.join(", ")
    )
}

/// Continues or skips, reporting the outcome.
fn step(
    model: &Entity<RepositoryModel>,
    kind: OperationKind,
    control: Control,
    window: &mut Window,
    cx: &mut App,
) {
    let label = match control {
        Control::Skip => format!("Skipping a commit of the {}", kind.noun()),
        _ => kind.continuing(),
    };
    let skip = control == Control::Skip;
    let mut job = Job::local(label, move |job| {
        if skip {
            job.repository().skip_step()
        } else {
            job.repository().continue_operation()
        }
    });
    // The job that started the operation holds an entry Undo takes back whole; only an
    // operation started elsewhere needs one of its own.
    let held = model.read(cx).holds_operation_entry();
    if let Some(recorded) = recorded_kind(kind).filter(|_| !held) {
        job = job.destructive(recorded, CaptureScope::new());
    }
    let task = model.update(cx, |model, cx| model.enqueue(job, cx));
    let rerun: Rerun = {
        let model = model.clone();
        Rc::new(move |window, cx| run(&model, control, window, cx))
    };
    let (model, window_handle) = (model.clone(), window.window_handle());
    // The job runs in the queue whatever happens to this task; the task only reports.
    cx.spawn(async move |cx| {
        let Ok(outcome) = task.await else {
            return;
        };
        let _ = window_handle.update(cx, |_, window, cx| {
            report_integration(&model, kind.finished(), &outcome, Some(rerun), window, cx);
        });
    })
    .detach();
}

/// Aborts the operation; the banner goes away with the refresh that follows.
fn abort(model: &Entity<RepositoryModel>, kind: OperationKind, _: &mut Window, cx: &mut App) {
    let job = Job::local(kind.aborting(), |job| job.repository().abort_operation());
    // Expected states are none; failures are posted by the queue.
    let task = model.update(cx, |model, cx| model.enqueue(job, cx));
    task.detach();
}

/// The oplog kind a continue or skip records (module docs), if any.
fn recorded_kind(kind: OperationKind) -> Option<OpKind> {
    match kind {
        OperationKind::Merge => Some(OpKind::Merge),
        OperationKind::CherryPick => Some(OpKind::CherryPick),
        OperationKind::Revert => Some(OpKind::Revert),
        OperationKind::Rebase | OperationKind::ApplyMailbox | OperationKind::Bisect => None,
    }
}

/// Opens the dialog with the output of the commit that failed in `model`'s operation.
pub(crate) fn show_details(model: &Entity<RepositoryModel>, window: &mut Window, cx: &mut App) {
    let repo = model.read(cx).id;
    let output =
        OperationTracker::global(cx).and_then(|tracker| match tracker.read(cx).stop(repo) {
            Some(Stop::CommitFailed(output)) => Some(output.clone()),
            _ => None,
        });
    let Some(output) = output else {
        return;
    };
    let Some((operation, _)) = current(model, cx) else {
        return;
    };
    let Some(kind) = OperationKind::of(&operation) else {
        return;
    };
    let model = model.clone();
    Shell::open_dialog(window, cx, |_, cx| CommitFailedDialog {
        focus_handle: cx.focus_handle(),
        model,
        kind,
        output: output.into(),
    });
}

/// git's output for a commit that failed during an operation, with Continue (after fixing the
/// cause) and Abort.
struct CommitFailedDialog {
    focus_handle: FocusHandle,
    model: Entity<RepositoryModel>,
    kind: OperationKind,
    output: SharedString,
}

impl Focusable for CommitFailedDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for CommitFailedDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let kind = self.kind;
        let (continue_model, abort_model, key_model) =
            (self.model.clone(), self.model.clone(), self.model.clone());
        Dialog::new("commit-failed", "The commit failed")
            .width(DialogWidth::Md)
            .on_confirm(move |window, cx| {
                close_dialog(window, cx);
                run(&key_model, Control::Continue, window, cx);
            })
            .on_cancel(close_dialog)
            .child(
                div()
                    .track_focus(&self.focus_handle)
                    .text_color(colors.text_secondary)
                    .child(
                        "A hook or the signing program refused the commit. Fix the cause, then \
                         continue.",
                    ),
            )
            .child(
                div()
                    .id("commit-failed-output")
                    .max_h_64()
                    .overflow_y_scroll()
                    .p_2()
                    .rounded(metrics::RADIUS_MD)
                    .bg(colors.bg_inset)
                    .font_family(theme.typography.code_family.clone())
                    .type_style(theme.typography.code_sm())
                    .text_color(colors.text_primary)
                    .child(self.output.clone()),
            )
            .footer(
                Button::new("commit-failed-close", "Close").on_click(|_, window, cx| {
                    close_dialog(window, cx);
                }),
            )
            .footer(
                Button::new("commit-failed-abort", kind.abort_label()).on_click(
                    move |_, window, cx| {
                        close_dialog(window, cx);
                        run(&abort_model, Control::Abort, window, cx);
                    },
                ),
            )
            .footer(
                Button::new("commit-failed-continue", kind.continue_label())
                    .primary()
                    .on_click(move |_, window, cx| {
                        close_dialog(window, cx);
                        run(&continue_model, Control::Continue, window, cx);
                    }),
            )
    }
}

/// The model of the active repository, if one is active.
pub(crate) fn active_model(cx: &App) -> Option<Entity<RepositoryModel>> {
    AppState::global(cx).workspace.read(cx).active(cx).cloned()
}
