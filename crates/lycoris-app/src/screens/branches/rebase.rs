//! "Rebase current branch onto…" (Ctrl+Shift+E): pick a branch (the same filterable
//! [`BranchPicker`] as "Merge into current"), read what the rebase would involve
//! ([`lycoris_git::RebasePreview`]) in the background, then rebase.
//!
//! The dialog says "Rebase 5 commits onto main; main is 12 ahead", warns when the commits
//! are already pushed (a force push follows) or include merges (they are flattened), offers
//! to move dependent branches along, and stashes uncommitted changes around the rebase. The
//! rebase is recorded for Undo; a conflict hands over to the operations feature's banner.

use bstr::ByteSlice as _;
use gpui::{
    AppContext as _, AsyncApp, Context, Entity, FocusHandle, Focusable, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, Styled as _, Subscription, Task,
    WeakEntity, Window, div, prelude::FluentBuilder as _,
};
use lycoris_git::{CaptureScope, OpKind, RebasePreview, RebaseRequest};
use lycoris_state::{Job, RepositoryModel};
use lycoris_theme::ActiveTheme as _;
use lycoris_ui::{Button, CheckState, Checkbox, Dialog, DialogWidth, StyledExt as _};

use super::ops::has_tracked_changes;
use crate::Shell;
use crate::navigation::in_main_window;
use crate::operations::{BranchPicker, Candidate, PickerEvent, candidates};
use crate::shell::{close_dialog, dialog_handler};

/// The preview of the chosen branch.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Preview {
    Loading,
    Ready(RebasePreview),
    Failed(SharedString),
}

/// The rebase dialog.
pub struct RebaseDialog {
    model: Entity<RepositoryModel>,
    current: String,
    picker: Entity<BranchPicker>,
    /// The picker's selection, copied when it changes.
    choice: Option<Candidate>,
    preview: Option<Preview>,
    update_refs: bool,
    autostash: bool,
    load: Option<Task<()>>,
    _picker_events: Subscription,
}

/// "Rebase 5 commits onto main; main is 12 ahead."
pub(crate) fn summary(current: &str, onto: &str, preview: &RebasePreview) -> String {
    let commits = |count: usize| {
        if count == 1 {
            "1 commit".to_owned()
        } else {
            format!("{count} commits")
        }
    };
    match (preview.commits, preview.onto_ahead) {
        (_, 0) => format!("{current} already contains everything on {onto}; nothing to do."),
        (0, ahead) => {
            format!("{current} has no commits of its own; it moves {ahead} ahead to {onto}.")
        }
        (count, ahead) => format!(
            "Rebase {} onto {onto}; {onto} is {ahead} ahead.",
            commits(count)
        ),
    }
}

/// What the dialog warns about before rebasing: commits that are already pushed (a force
/// push follows) and merge commits (the rebase flattens them).
pub(crate) fn warnings(preview: &RebasePreview) -> Vec<SharedString> {
    let mut warnings = Vec::new();
    if preview.already_pushed {
        warnings.push(
            "Some of these commits are already pushed. After the rebase, publishing them needs \
             a force push."
                .into(),
        );
    }
    match preview.merges {
        0 => {}
        1 => warnings
            .push("1 merge commit in the range will be flattened into a straight line.".into()),
        n => warnings.push(
            format!("{n} merge commits in the range will be flattened into a straight line.")
                .into(),
        ),
    }
    warnings
}

impl std::fmt::Debug for RebaseDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RebaseDialog")
            .field("current", &self.current)
            .finish_non_exhaustive()
    }
}

impl RebaseDialog {
    /// Opens the dialog over the main window, with `onto` chosen when given.
    pub fn open(model: Entity<RepositoryModel>, onto: Option<String>, cx: &mut gpui::App) {
        in_main_window(cx, move |window, cx| {
            Shell::open_dialog(window, cx, |window, cx| {
                RebaseDialog::new(model, onto.as_deref(), window, cx)
            });
        });
    }

    fn new(
        model: Entity<RepositoryModel>,
        onto: Option<&str>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let snapshot = model.read(cx).snapshot().cloned();
        let current = snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.head.branch_name().map(ToString::to_string))
            .unwrap_or_else(|| "HEAD".to_owned());
        let choices = snapshot
            .as_ref()
            .map_or_else(Vec::new, |snapshot| candidates(&snapshot.branches));
        let autostash = snapshot
            .as_ref()
            .is_some_and(|snapshot| has_tracked_changes(&snapshot.status));
        // Nothing is chosen until the user types, moves or named a branch.
        let preselected = onto.and_then(|onto| {
            choices
                .iter()
                .position(|choice| choice.name.as_ref() == onto)
        });
        let picker =
            cx.new(|cx| BranchPicker::new("rebase-onto", choices, preselected, window, cx));
        let subscription = cx.subscribe(&picker, |this: &mut Self, _, _: &PickerEvent, cx| {
            this.selection_changed(cx);
        });
        let mut dialog = RebaseDialog {
            model,
            current,
            picker,
            choice: None,
            preview: None,
            update_refs: true,
            autostash,
            load: None,
            _picker_events: subscription,
        };
        dialog.selection_changed(cx);
        dialog
    }

    /// Takes the picker's new selection and reads its preview (latest wins).
    fn selection_changed(&mut self, cx: &mut Context<'_, Self>) {
        self.choice = self.picker.read(cx).selection().cloned();
        cx.notify();
        let Some(choice) = self.choice.clone() else {
            self.preview = None;
            self.load = None;
            return;
        };
        self.preview = Some(Preview::Loading);
        let repository = self.model.read(cx).repository().cloned();
        let read = cx.background_spawn(async move {
            let repository =
                repository.ok_or_else(|| SharedString::from("The repository isn't open."))?;
            repository
                .rebase_preview(choice.oid)
                .map_err(|error| SharedString::from(error.to_string()))
        });
        self.load = Some(
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let preview = read.await;
                this.update(cx, |this, cx| {
                    this.preview = Some(match preview {
                        Ok(preview) => Preview::Ready(preview),
                        Err(error) => Preview::Failed(error),
                    });
                    cx.notify();
                })
                .ok();
            }),
        );
    }

    /// What rebasing onto the chosen branch involves, once read.
    pub fn preview(&self) -> Option<&RebasePreview> {
        match &self.preview {
            Some(Preview::Ready(preview)) => Some(preview),
            _ => None,
        }
    }

    /// The warnings the dialog shows for the chosen branch, once its preview is read.
    pub fn warnings(&self) -> Vec<SharedString> {
        self.preview().map_or_else(Vec::new, warnings)
    }

    /// Rebases onto the chosen branch and closes; nothing happens before the preview is read.
    pub fn rebase(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let (Some(choice), Some(preview)) = (self.choice.clone(), self.preview().cloned()) else {
            return;
        };
        if preview.onto_ahead == 0 {
            return;
        }
        close_dialog(window, cx);
        let update_refs = self.update_refs && !preview.dependent_branches.is_empty();
        let mut scope = CaptureScope::new();
        if self.current != "HEAD" {
            scope = scope.with_branch(self.current.as_str());
        }
        if update_refs {
            for branch in &preview.dependent_branches {
                scope = scope.with_branch(branch.clone());
            }
        }
        let request = RebaseRequest {
            onto: choice.oid,
            update_refs,
            autostash: self.autostash,
        };
        let label = format!("Rebasing {} onto {}", self.current, choice.name);
        let done = format!("Rebased {} onto {}", self.current, choice.name);
        let job = Job::local(label, move |job| job.repository().rebase(&request))
            .destructive(OpKind::Rebase, scope);
        let model = self.model.clone();
        let task = model.update(cx, |model, cx| model.enqueue(job, cx));
        cx.spawn(async move |_, cx: &mut AsyncApp| {
            let Ok(outcome) = task.await else {
                return;
            };
            cx.update(|cx| {
                in_main_window(cx, move |window, cx| {
                    crate::operations::report_integration(&model, done, &outcome, None, window, cx);
                });
            });
        })
        .detach();
    }
}

impl Focusable for RebaseDialog {
    fn focus_handle(&self, cx: &gpui::App) -> FocusHandle {
        self.picker.focus_handle(cx)
    }
}

impl Render for RebaseDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let line = |text: String, color| {
            div()
                .type_style(theme.typography.md())
                .text_color(color)
                .child(text)
        };
        let onto = self.choice.as_ref().map(|choice| choice.name.to_string());
        let mut body = div()
            .id("rebase-onto-body")
            .flex()
            .flex_col()
            .gap_2()
            .child(self.picker.clone());
        match (&self.preview, &onto) {
            (Some(Preview::Loading), _) => {
                body = body.child(line("Counting commits…".to_owned(), colors.text_tertiary));
            }
            (Some(Preview::Failed(error)), _) => {
                body = body.child(line(error.to_string(), colors.danger));
            }
            (Some(Preview::Ready(preview)), Some(onto)) => {
                body = body
                    .child(line(
                        summary(&self.current, onto, preview),
                        colors.text_primary,
                    ))
                    .children(
                        warnings(preview)
                            .into_iter()
                            .map(|warning| line(warning.to_string(), colors.warning)),
                    )
                    .when(!preview.dependent_branches.is_empty(), |body| {
                        let names = preview
                            .dependent_branches
                            .iter()
                            .map(|name| name.to_str_lossy().into_owned())
                            .collect::<Vec<_>>()
                            .join(", ");
                        let view = cx.entity().downgrade();
                        body.child(
                            Checkbox::new("rebase-update-refs", CheckState::from(self.update_refs))
                                .label(format!("Update dependent branches ({names})"))
                                .on_change(move |state, _, cx| {
                                    view.update(cx, |this, cx| {
                                        this.update_refs = state == CheckState::Checked;
                                        cx.notify();
                                    })
                                    .ok();
                                }),
                        )
                    });
            }
            _ => {}
        }
        if self.autostash {
            body = body.child(line(
                "Your uncommitted changes are stashed first and put back afterwards.".to_owned(),
                colors.text_tertiary,
            ));
        }
        let can_rebase = self.preview().is_some_and(|preview| preview.onto_ahead > 0);
        Dialog::new(
            "rebase-onto-dialog",
            format!("Rebase {} onto…", self.current),
        )
        .width(DialogWidth::Md)
        .on_confirm(dialog_handler(cx, Self::rebase))
        .on_cancel(close_dialog)
        .child(body)
        .footer(
            Button::new("rebase-cancel", "Cancel")
                .ghost()
                .on_click(|_, window, cx| close_dialog(window, cx)),
        )
        .footer(
            Button::new("rebase-confirm", "Rebase")
                .primary()
                .disabled(!can_rebase)
                .on_click(cx.listener(|this, _, window, cx| this.rebase(window, cx))),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn preview(commits: usize, onto_ahead: usize) -> RebasePreview {
        RebasePreview {
            commits,
            onto_ahead,
            merges: 0,
            already_pushed: false,
            dependent_branches: Vec::new(),
        }
    }

    #[test]
    fn the_summary_counts_both_sides() {
        assert_eq!(
            summary("topic", "main", &preview(5, 12)),
            "Rebase 5 commits onto main; main is 12 ahead."
        );
        assert_eq!(
            summary("topic", "main", &preview(1, 1)),
            "Rebase 1 commit onto main; main is 1 ahead."
        );
        assert_eq!(
            summary("topic", "main", &preview(3, 0)),
            "topic already contains everything on main; nothing to do."
        );
        assert!(summary("topic", "main", &preview(0, 4)).contains("moves 4 ahead"));
    }
}
