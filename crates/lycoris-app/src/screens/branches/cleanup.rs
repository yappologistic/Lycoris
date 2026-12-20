//! "Clean up branches…": deleting the local branches whose work is done, together.
//!
//! Candidates are the local branches merged into the default branch
//! ([`Repository::merged_branches`](lycoris_git::Repository::merged_branches), one
//! `for-each-ref` read off the UI thread) and those whose upstream is gone from its remote
//! (known from the snapshot); never the current or the default branch. The dialog lists
//! every one by name with a checkbox. Merged branches start ticked; a branch whose upstream
//! is gone but whose commits are not in the default branch starts unticked and says why,
//! since deleting it is the only way here to lose commits.
//!
//! Deleting is one job and one transaction
//! ([`Repository::delete_branches`](lycoris_git::Repository::delete_branches)): every ticked
//! branch goes, or, when one of them moved since the list was read, none does and the dialog
//! says which. The job is one oplog entry, so the toast's Undo (and Ctrl+Z) brings all of
//! them back with their settings.

use std::sync::Arc;

use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, Styled as _, Task, Window, div,
    prelude::FluentBuilder as _,
};
use lycoris_git::{
    BranchKind, CaptureScope, DefaultBranch, DeleteBranchesOutcome, Interrupt, MergedBranch, Oid,
    OpKind, UpstreamState,
};
use lycoris_state::{Job, NewNotice, RepoSnapshot, RepositoryModel};
use lycoris_theme::ActiveTheme as _;
use lycoris_ui::{Button, CheckState, Checkbox, Dialog, DialogWidth, StyledExt as _};

use crate::navigation::in_main_window;
use crate::shell::close_dialog;
use crate::{Shell, notices};

/// The name of the command, as the palette and the Branches header say it.
pub(crate) const CLEAN_UP: &str = "Clean up branches…";

/// A branch the cleanup offers to delete.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Candidate {
    /// The short name.
    pub(crate) name: String,
    /// Its tip when the list was read: what the deletion expects it to still be.
    pub(crate) oid: Oid,
    /// Its commits are all in the default branch.
    pub(crate) merged: bool,
    /// Its upstream was deleted on the remote.
    pub(crate) gone: bool,
}

impl Candidate {
    /// Whether deleting it loses no commit: it starts ticked.
    pub(crate) fn safe(&self) -> bool {
        self.merged
    }

    /// Why it is listed, and for a branch that is not safe what deleting it would lose.
    pub(crate) fn reason(&self, default: &str) -> String {
        match (self.merged, self.gone) {
            (true, true) => format!("Merged into {default}, upstream gone"),
            (true, false) => format!("Merged into {default}"),
            (false, _) => format!("Upstream gone; has commits that aren't in {default}"),
        }
    }
}

/// The branches of `snapshot` to offer: local, not checked out, not the `default` branch,
/// and either among `merged` at the same commit or with a gone upstream. In the snapshot's
/// (name) order.
pub(crate) fn candidates(
    snapshot: &RepoSnapshot,
    default: &DefaultBranch,
    merged: &[MergedBranch],
) -> Vec<Candidate> {
    snapshot
        .branches
        .iter()
        .filter(|branch| branch.kind == BranchKind::Local && !branch.is_head)
        .filter(|branch| branch.name != default.name)
        .filter_map(|branch| {
            // A branch that moved between the snapshot and the read is judged by neither.
            let merged = merged
                .iter()
                .any(|merged| merged.name == branch.name && merged.oid == branch.oid);
            let gone = branch
                .upstream
                .as_ref()
                .is_some_and(|upstream| upstream.state == UpstreamState::Gone);
            (merged || gone).then(|| Candidate {
                name: branch.name.to_string(),
                oid: branch.oid,
                merged,
                gone,
            })
        })
        .collect()
}

/// What the read behind the dialog found.
struct Found {
    default: DefaultBranch,
    merged: Vec<MergedBranch>,
}

/// Reads the candidates of `model`'s repository off the UI thread and opens the dialog with
/// them; says so instead when there is no default branch to compare with or nothing to
/// clean up.
pub(crate) fn open(model: &Entity<RepositoryModel>, cx: &mut App) {
    let (Some(snapshot), Some(repository)) = (
        model.read(cx).snapshot().cloned(),
        model.read(cx).repository().cloned(),
    ) else {
        return;
    };
    let repo = model.read(cx).id;
    let read = cx.background_spawn(async move {
        let Some(default) = repository.default_branch()? else {
            return Ok(None);
        };
        let merged = repository.merged_branches(default.full_name.as_ref(), &Interrupt::new())?;
        Ok::<_, lycoris_git::GitError>(Some(Found { default, merged }))
    });
    let model = model.clone();
    cx.spawn(async move |cx| {
        let found = read.await;
        cx.update(|cx| {
            let found = match found {
                Ok(Some(found)) => found,
                Ok(None) => {
                    notices::post(
                        NewNotice::info(
                            "Couldn't tell which branch is the default one, so nothing is \
                             offered for cleanup.",
                        )
                        .scope(repo),
                        cx,
                    );
                    return;
                }
                Err(error) => {
                    notices::post(
                        NewNotice::error("Couldn't read the merged branches")
                            .detail(error.to_string())
                            .scope(repo),
                        cx,
                    );
                    return;
                }
            };
            let list = candidates(&snapshot, &found.default, &found.merged);
            if list.is_empty() {
                notices::post(NewNotice::info("No branches to clean up").scope(repo), cx);
                return;
            }
            let default = found.default.name.to_string();
            in_main_window(cx, move |window, cx| {
                Shell::open_dialog(window, cx, |window, cx| {
                    CleanupDialog::new(model, default, list, window, cx)
                });
            });
        });
    })
    .detach();
}

/// Deletes `branches` (name and expected tip) of `model`'s repository in one job: one
/// transaction, one oplog entry. Quiet: the outcome is the caller's to show.
pub(crate) fn delete_branches(
    model: &Entity<RepositoryModel>,
    branches: Vec<(String, Oid)>,
    cx: &mut App,
) -> Task<Result<DeleteBranchesOutcome, SharedString>> {
    let scope = branches
        .iter()
        .fold(CaptureScope::new(), |scope, (name, _)| {
            scope.with_branch(name.as_str())
        });
    let count = branches.len();
    let label = format!("Deleting {}", branch_count(count));
    let branches: Arc<[(String, Oid)]> = branches.into();
    let job = Job::local(label, move |job| {
        job.repository().delete_branches(&branches)
    })
    .destructive(OpKind::BranchDelete, scope)
    .quiet();
    let repo = model.read(cx).id;
    let task = model.update(cx, |model, cx| model.enqueue(job, cx));
    cx.spawn(async move |cx| {
        let outcome = task
            .await
            .map_err(|error| super::ops::ref_error_text(&error, "branch"))?;
        if let (DeleteBranchesOutcome::Deleted, Some(entry)) = (&outcome.value, outcome.oplog) {
            cx.update(|cx| {
                notices::post(
                    NewNotice::success(format!("Deleted {}", branch_count(count)))
                        .undo(entry)
                        .scope(repo),
                    cx,
                );
            });
        }
        Ok(outcome.value)
    })
}

/// "1 branch", "3 branches".
fn branch_count(count: usize) -> String {
    if count == 1 {
        "1 branch".to_owned()
    } else {
        format!("{count} branches")
    }
}

/// The sentence for a deletion that changed nothing.
fn refusal(outcome: &DeleteBranchesOutcome) -> Option<SharedString> {
    let (names, what) = match outcome {
        DeleteBranchesOutcome::Deleted => return None,
        DeleteBranchesOutcome::Moved { names } => (names, "changed since this list was read"),
        DeleteBranchesOutcome::CheckedOut { names } => (names, "is checked out"),
    };
    let what = if names.len() > 1 {
        what.replacen("is ", "are ", 1)
    } else {
        what.to_owned()
    };
    Some(format!("Nothing was deleted: {} {what}.", names.join(", ")).into())
}

/// "Clean up branches": the candidates with a checkbox each, and "Delete N branches".
pub struct CleanupDialog {
    model: Entity<RepositoryModel>,
    /// The default branch's name, for the reasons.
    default: String,
    rows: Vec<(Candidate, bool)>,
    error: Option<SharedString>,
    task: Option<Task<()>>,
    focus: FocusHandle,
}

impl std::fmt::Debug for CleanupDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CleanupDialog")
            .field("rows", &self.rows)
            .finish_non_exhaustive()
    }
}

impl CleanupDialog {
    fn new(
        model: Entity<RepositoryModel>,
        default: String,
        candidates: Vec<Candidate>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        CleanupDialog {
            model,
            default,
            rows: candidates
                .into_iter()
                .map(|candidate| {
                    let ticked = candidate.safe();
                    (candidate, ticked)
                })
                .collect(),
            error: None,
            task: None,
            focus,
        }
    }

    /// The listed branches with whether each is ticked, in order (tests).
    pub fn rows(&self) -> Vec<(String, bool)> {
        self.rows
            .iter()
            .map(|(candidate, ticked)| (candidate.name.clone(), *ticked))
            .collect()
    }

    /// The sentence shown after a deletion that changed nothing (tests).
    pub fn error(&self) -> Option<SharedString> {
        self.error.clone()
    }

    /// Ticks or unticks the branch at `index`.
    pub fn set_ticked(&mut self, index: usize, ticked: bool, cx: &mut Context<'_, Self>) {
        if let Some(row) = self.rows.get_mut(index) {
            row.1 = ticked;
            self.error = None;
            cx.notify();
        }
    }

    fn ticked(&self) -> Vec<(String, Oid)> {
        self.rows
            .iter()
            .filter(|(_, ticked)| *ticked)
            .map(|(candidate, _)| (candidate.name.clone(), candidate.oid))
            .collect()
    }

    /// Deletes the ticked branches; closes when they are gone, else says why none went.
    pub fn delete(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let branches = self.ticked();
        if branches.is_empty() || self.task.is_some() {
            return;
        }
        let task = delete_branches(&self.model, branches, cx);
        let window_handle = window.window_handle();
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            cx.update_window(window_handle, |_, window, cx| {
                this.update(cx, |this, cx| {
                    this.task = None;
                    match result {
                        // Only this dialog: a prompt sheet covering it stays.
                        Ok(DeleteBranchesOutcome::Deleted) => {
                            crate::file_history::close_if_shown(cx.entity_id(), window, cx);
                        }
                        Ok(outcome) => this.error = refusal(&outcome),
                        Err(error) => this.error = Some(error),
                    }
                    cx.notify();
                })
                .ok();
            })
            .ok();
        }));
        cx.notify();
    }
}

impl Focusable for CleanupDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for CleanupDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let view = cx.entity().downgrade();
        let count = self.rows.iter().filter(|(_, ticked)| *ticked).count();
        let rows = self
            .rows
            .iter()
            .enumerate()
            .map(|(index, (candidate, ticked))| {
                let view = view.clone();
                let name = candidate.name.clone();
                div()
                    .debug_selector(move || format!("cleanup-row-{name}"))
                    .flex()
                    .flex_col()
                    .child(
                        Checkbox::new(("cleanup-branch", index), CheckState::from(*ticked))
                            .label(candidate.name.clone())
                            .on_change(move |state, _, cx| {
                                view.update(cx, |this, cx| {
                                    this.set_ticked(index, state == CheckState::Checked, cx);
                                })
                                .ok();
                            }),
                    )
                    .child(
                        div()
                            .pl_6()
                            .type_style(theme.typography.sm())
                            .text_color(if candidate.safe() {
                                colors.text_tertiary
                            } else {
                                colors.warning
                            })
                            .child(candidate.reason(&self.default)),
                    )
            })
            .collect::<Vec<_>>();
        // No Enter shortcut: deleting several branches takes the button (Tab, then Enter).
        Dialog::new("cleanup-branches", "Clean up branches")
            .width(DialogWidth::Md)
            .on_cancel(close_dialog)
            .child(
                div()
                    .id("cleanup-branches-body")
                    .track_focus(&self.focus)
                    .flex()
                    .flex_col()
                    .gap_3()
                    .type_style(theme.typography.md())
                    .text_color(colors.text_secondary)
                    .child(
                        "The ticked branches are deleted together. You can undo this with \
                         Ctrl+Z.",
                    )
                    .child(div().flex().flex_col().gap_2().children(rows))
                    .when_some(self.error.clone(), |column, error| {
                        column.child(
                            div()
                                .debug_selector(|| "cleanup-error".into())
                                .type_style(theme.typography.sm())
                                .text_color(colors.danger)
                                .child(error),
                        )
                    }),
            )
            .footer(
                Button::new("cleanup-cancel", "Cancel")
                    .ghost()
                    .on_click(|_, window, cx| close_dialog(window, cx)),
            )
            .footer(
                Button::new("cleanup-confirm", format!("Delete {}", branch_count(count)))
                    .danger()
                    .disabled(count == 0)
                    .loading(self.task.is_some())
                    .on_click(cx.listener(|this, _, window, cx| this.delete(window, cx))),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refusals_name_the_branches_and_say_nothing_was_deleted() {
        assert_eq!(refusal(&DeleteBranchesOutcome::Deleted), None);
        assert_eq!(
            refusal(&DeleteBranchesOutcome::Moved {
                names: vec!["topic".to_owned()]
            })
            .unwrap(),
            "Nothing was deleted: topic changed since this list was read."
        );
        assert_eq!(
            refusal(&DeleteBranchesOutcome::CheckedOut {
                names: vec!["a".to_owned(), "b".to_owned()]
            })
            .unwrap(),
            "Nothing was deleted: a, b are checked out."
        );
        assert_eq!(branch_count(1), "1 branch");
        assert_eq!(branch_count(3), "3 branches");
    }

    #[test]
    fn reasons_say_what_deleting_would_lose() {
        let candidate = |merged, gone| Candidate {
            name: "x".to_owned(),
            oid: "11".repeat(20).parse().unwrap(),
            merged,
            gone,
        };
        assert_eq!(candidate(true, false).reason("main"), "Merged into main");
        assert!(candidate(true, true).safe());
        let risky = candidate(false, true);
        assert!(!risky.safe(), "its commits are nowhere else");
        assert_eq!(
            risky.reason("main"),
            "Upstream gone; has commits that aren't in main"
        );
    }
}
