//! Merge into current: the branch picker with its preview line and the `--no-ff`
//! option, and the merge job. The same picker in its squash form (no `--no-ff` option, a
//! note on what a squash does) starts a squash merge (`super::squash`).
//!
//! The [`BranchPicker`] lists the local branches other than the current one (most recent
//! first), then the remote-tracking branches, filtered as the user types. Moving the selection
//! reads `merge_preview` for that branch in the background ("3 commits, no conflicts expected", "2 files will conflict: a.txt, b.txt"); the
//! latest selection wins. Merging runs `git merge --no-edit` as a destructive job
//! (`OpKind::Merge`), so a finished merge is undoable, and its outcome goes through
//! [`report_integration`]: conflicts raise the operation banner.

use std::rc::Rc;

use bstr::ByteSlice as _;
use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, Styled as _, Subscription, Task, Window,
    div,
};
use lycoris_git::{CaptureScope, MergePreview, MergeRequest, OpKind};
use lycoris_state::{Job, RepositoryModel};
use lycoris_theme::ActiveTheme as _;
use lycoris_ui::{Button, CheckState, Checkbox, Dialog, DialogWidth, StyledExt as _};

use super::branch_picker::{BranchPicker, Candidate, PickerEvent, candidates};
use super::describe::current_name;
use super::report::{Rerun, report_integration};
use crate::Shell;
use crate::shell::close_dialog;

/// How many conflicted file names the preview line lists.
const LISTED_CONFLICTS: usize = 3;

/// What the preview line knows about the selected branch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreviewState {
    /// Being read.
    Loading,
    /// What merging it would do.
    Ready(MergePreview),
    /// The preview could not be read (unrelated histories, a git failure).
    Failed(SharedString),
}

/// The text of the preview line for `preview`.
pub fn preview_line(preview: &MergePreview) -> String {
    let commits = |count: usize| {
        if count == 1 {
            "1 commit".to_owned()
        } else {
            format!("{count} commits")
        }
    };
    match preview {
        MergePreview::UpToDate => "Already up to date; nothing to merge".to_owned(),
        MergePreview::FastForward { commits: count } => {
            format!("Fast-forward: {}, no conflicts", commits(*count))
        }
        MergePreview::Clean { commits: count } => {
            format!("{}, no conflicts expected", commits(*count))
        }
        MergePreview::Conflicts { paths } => {
            let names: Vec<String> = paths
                .iter()
                .take(LISTED_CONFLICTS)
                .map(|path| path.to_str_lossy().into_owned())
                .collect();
            let more = paths.len().saturating_sub(LISTED_CONFLICTS);
            let files = if paths.len() == 1 {
                "1 file will conflict".to_owned()
            } else {
                format!("{} files will conflict", paths.len())
            };
            if more > 0 {
                format!("{files}: {} and {more} more", names.join(", "))
            } else {
                format!("{files}: {}", names.join(", "))
            }
        }
    }
}

/// The text of the preview line for `preview` of a squash merge: nothing fast-forwards, the
/// commits are squashed.
pub fn squash_preview_line(preview: &MergePreview) -> String {
    match preview {
        MergePreview::FastForward { commits: 1 } | MergePreview::Clean { commits: 1 } => {
            "1 commit will be squashed, no conflicts expected".to_owned()
        }
        MergePreview::FastForward { commits } | MergePreview::Clean { commits } => {
            format!("{commits} commits will be squashed, no conflicts expected")
        }
        MergePreview::UpToDate | MergePreview::Conflicts { .. } => preview_line(preview),
    }
}

/// The merge picker dialog.
pub struct MergePicker {
    model: Entity<RepositoryModel>,
    picker: Entity<BranchPicker>,
    current: SharedString,
    /// Squash the branch into staged changes rather than merge it.
    squash: bool,
    /// The picker's selection, copied when it changes.
    selection: Option<Candidate>,
    no_ff: bool,
    preview: Option<PreviewState>,
    preview_task: Option<Task<()>>,
    _picker_events: Subscription,
}

impl std::fmt::Debug for MergePicker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MergePicker")
            .field("current", &self.current)
            .field("selection", &self.selection)
            .finish_non_exhaustive()
    }
}

impl MergePicker {
    /// Opens the picker for `model`'s repository with `branch` selected when it is listed,
    /// else the first branch.
    pub(crate) fn open(
        model: &Entity<RepositoryModel>,
        branch: Option<&str>,
        window: &mut Window,
        cx: &mut App,
    ) {
        Self::open_as(model, branch, false, window, cx);
    }

    /// Opens the picker in its squash form: confirming stages the branch's changes as one
    /// commit to write.
    pub(crate) fn open_squash(
        model: &Entity<RepositoryModel>,
        branch: Option<&str>,
        window: &mut Window,
        cx: &mut App,
    ) {
        Self::open_as(model, branch, true, window, cx);
    }

    fn open_as(
        model: &Entity<RepositoryModel>,
        branch: Option<&str>,
        squash: bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(snapshot) = model.read(cx).snapshot().cloned() else {
            return;
        };
        let model = model.clone();
        let candidates = candidates(&snapshot.branches);
        let current: SharedString = current_name(&snapshot.head).into();
        let preselected = branch
            .and_then(|branch| {
                candidates
                    .iter()
                    .position(|candidate| candidate.name.as_ref() == branch)
            })
            .or(Some(0));
        Shell::open_dialog(window, cx, |window, cx| {
            let picker =
                cx.new(|cx| BranchPicker::new("merge-branch", candidates, preselected, window, cx));
            let subscription = cx.subscribe(&picker, |this: &mut Self, _, _: &PickerEvent, cx| {
                this.selection_changed(cx);
            });
            let mut dialog = MergePicker {
                model,
                picker,
                current,
                squash,
                selection: None,
                no_ff: false,
                preview: None,
                preview_task: None,
                _picker_events: subscription,
            };
            dialog.selection_changed(cx);
            dialog
        });
    }

    /// The selected branch.
    pub fn selection(&self) -> Option<&Candidate> {
        self.selection.as_ref()
    }

    /// What the preview line shows.
    pub fn preview(&self) -> Option<&PreviewState> {
        self.preview.as_ref()
    }

    /// Whether the picker starts a squash merge.
    pub fn is_squash(&self) -> bool {
        self.squash
    }

    /// Whether "Create a merge commit even if fast-forward is possible" is on.
    pub fn no_ff(&self) -> bool {
        self.no_ff
    }

    /// Turns the `--no-ff` option on or off.
    pub fn set_no_ff(&mut self, no_ff: bool, cx: &mut Context<'_, Self>) {
        self.no_ff = no_ff;
        cx.notify();
    }

    /// Whether the merge button can run: a branch is selected and has something to merge.
    pub fn can_merge(&self) -> bool {
        self.selection().is_some()
            && !matches!(
                self.preview,
                Some(PreviewState::Ready(MergePreview::UpToDate))
            )
    }

    /// Takes the picker's new selection and reads its preview (latest wins).
    fn selection_changed(&mut self, cx: &mut Context<'_, Self>) {
        self.selection = self.picker.read(cx).selection().cloned();
        cx.notify();
        let (Some(candidate), Some(repository)) = (
            self.selection.clone(),
            self.model.read(cx).repository().cloned(),
        ) else {
            self.preview = None;
            self.preview_task = None;
            return;
        };
        self.preview = Some(PreviewState::Loading);
        let read = cx.background_spawn(async move { repository.merge_preview(candidate.oid) });
        self.preview_task = Some(cx.spawn(async move |this, cx| {
            let preview = match read.await {
                Ok(preview) => PreviewState::Ready(preview),
                Err(error) => {
                    PreviewState::Failed(format!("Can't preview this merge: {error}").into())
                }
            };
            this.update(cx, |picker, cx| {
                picker.preview = Some(preview);
                cx.notify();
            })
            .ok();
        }));
    }

    /// Merges the selected branch and closes the picker.
    pub fn merge(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if !self.can_merge() {
            return;
        }
        let Some(candidate) = self.selection().cloned() else {
            return;
        };
        if self.squash {
            close_dialog(window, cx);
            super::squash::start_squash(&self.model, candidate, &self.current, window, cx);
            return;
        }
        let request = MergeRequest {
            theirs: candidate.full_name.clone(),
            no_ff: self.no_ff,
            squash: false,
        };
        close_dialog(window, cx);
        let names = (candidate.name, self.current.clone());
        start_merge(&self.model, request, names, window, cx);
    }
}

/// Queues the merge of `request` and reports its outcome with `names`, the short names of the
/// merged and the current branch; "Stash and retry" queues it again.
fn start_merge(
    model: &Entity<RepositoryModel>,
    request: MergeRequest,
    names: (SharedString, SharedString),
    window: &mut Window,
    cx: &mut App,
) {
    let (theirs, current) = names.clone();
    let job_request = request.clone();
    let job = Job::local(format!("Merging {theirs} into {current}"), move |job| {
        job.repository().merge(&job_request)
    })
    .destructive(OpKind::Merge, CaptureScope::new());
    let task = model.update(cx, |model, cx| model.enqueue(job, cx));
    let rerun: Rerun = {
        let model = model.clone();
        Rc::new(move |window, cx| start_merge(&model, request.clone(), names.clone(), window, cx))
    };
    let (model, window_handle) = (model.clone(), window.window_handle());
    // The job runs in the queue whatever happens to this task; the task only reports.
    cx.spawn(async move |cx| {
        let Ok(outcome) = task.await else {
            return;
        };
        let _ = window_handle.update(cx, |_, window, cx| {
            let label = format!("Merged {theirs} into {current}");
            report_integration(&model, label, &outcome, Some(rerun), window, cx);
        });
    })
    .detach();
}

impl Focusable for MergePicker {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.picker.focus_handle(cx)
    }
}

impl Render for MergePicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = &theme.typography;
        let theirs = self
            .selection()
            .map_or_else(SharedString::default, |candidate| candidate.name.clone());
        let squash = self.squash;
        let title = if squash {
            format!("Squash merge into {}", self.current)
        } else {
            format!("Merge into {}", self.current)
        };
        let merge_label = match (squash, theirs.is_empty()) {
            (false, true) => "Merge".to_owned(),
            (false, false) => format!("Merge {theirs} into {}", self.current),
            (true, true) => "Squash".to_owned(),
            (true, false) => format!("Squash {theirs} into {}", self.current),
        };
        let (preview_text, preview_color) = match &self.preview {
            None => (
                if self.picker.read(cx).is_empty() {
                    "There are no other branches to merge".to_owned()
                } else {
                    "No branch matches the filter".to_owned()
                },
                colors.text_tertiary,
            ),
            Some(PreviewState::Loading) => ("Checking the merge…".to_owned(), colors.text_tertiary),
            Some(PreviewState::Ready(preview)) => (
                if squash {
                    squash_preview_line(preview)
                } else {
                    preview_line(preview)
                },
                if matches!(preview, MergePreview::Conflicts { .. }) {
                    colors.warning
                } else {
                    colors.text_secondary
                },
            ),
            Some(PreviewState::Failed(message)) => (message.to_string(), colors.danger),
        };
        let no_ff = self.no_ff;
        let can_merge = self.can_merge();
        let (on_confirm, on_check) = (cx.entity().downgrade(), cx.entity().downgrade());
        Dialog::new("merge-picker", title)
            .width(DialogWidth::Md)
            .on_confirm(move |window, cx| {
                on_confirm
                    .update(cx, |picker, cx| picker.merge(window, cx))
                    .ok();
            })
            .on_cancel(close_dialog)
            .child(self.picker.clone())
            .child(
                div()
                    .debug_selector(|| "merge-preview".into())
                    .type_style(typography.sm())
                    .text_color(preview_color)
                    .child(preview_text),
            )
            .child(if squash {
                div()
                    .debug_selector(|| "squash-note".into())
                    .type_style(typography.sm())
                    .text_color(colors.text_tertiary)
                    .child(
                        "Stages the branch's changes as one commit for you to write. The branch \
                         itself is not marked as merged.",
                    )
                    .into_any_element()
            } else {
                Checkbox::new("merge-no-ff", CheckState::from(no_ff))
                    .label("Create a merge commit even if fast-forward is possible")
                    .on_change(move |state, _, cx| {
                        on_check
                            .update(cx, |picker, cx| {
                                picker.set_no_ff(state == CheckState::Checked, cx);
                            })
                            .ok();
                    })
                    .into_any_element()
            })
            .footer(
                Button::new("merge-cancel", "Cancel")
                    .ghost()
                    .on_click(|_, window, cx| {
                        close_dialog(window, cx);
                    }),
            )
            .footer(
                Button::new("merge-confirm", merge_label)
                    .primary()
                    .disabled(!can_merge)
                    .on_click(cx.listener(|picker, _, window, cx| picker.merge(window, cx))),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_preview_line_says_what_the_merge_would_do() {
        assert_eq!(
            preview_line(&MergePreview::Clean { commits: 3 }),
            "3 commits, no conflicts expected"
        );
        assert_eq!(
            preview_line(&MergePreview::FastForward { commits: 1 }),
            "Fast-forward: 1 commit, no conflicts"
        );
        assert_eq!(
            preview_line(&MergePreview::Conflicts {
                paths: vec!["a.txt".into(), "b.txt".into()]
            }),
            "2 files will conflict: a.txt, b.txt"
        );
        assert_eq!(
            preview_line(&MergePreview::Conflicts {
                paths: (1..=5).map(|n| format!("f{n}").into()).collect()
            }),
            "5 files will conflict: f1, f2, f3 and 2 more"
        );
    }

    #[test]
    fn a_squash_preview_never_speaks_of_a_fast_forward() {
        assert_eq!(
            squash_preview_line(&MergePreview::FastForward { commits: 3 }),
            "3 commits will be squashed, no conflicts expected"
        );
        assert_eq!(
            squash_preview_line(&MergePreview::Clean { commits: 1 }),
            "1 commit will be squashed, no conflicts expected"
        );
        assert_eq!(
            squash_preview_line(&MergePreview::UpToDate),
            "Already up to date; nothing to merge"
        );
    }
}
