//! The History screen's dialogs: how far "Reset branch to here…" goes, which side a merge is
//! reverted against, the name of the branch commits move to, and the branch commits are
//! cherry-picked onto.

use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, Styled as _, Subscription, Window, div,
};
use lycoris_git::{BranchKind, Oid, ResetMode};
use lycoris_state::RepositoryModel;
use lycoris_theme::ActiveTheme as _;
use lycoris_ui::{
    Button, CheckState, Checkbox, Dialog, DialogWidth, Radio, StyledExt as _, Surface, TextInput,
    TextInputEvent,
};

use super::commit_actions;
use crate::Shell;
use crate::operations::{BranchPicker, Candidate, PickerEvent, candidates, rewrite};
use crate::screens::branches::sections::sanitize_branch_name;
use crate::shell::{close_dialog, dialog_handler};

/// The reset modes in the order the dialog lists them, with their one-line explanations.
const RESET_MODES: [(ResetMode, &str, &str); 3] = [
    (
        ResetMode::Soft,
        "Soft",
        "Keep the changes of the commits after it, staged",
    ),
    (
        ResetMode::Mixed,
        "Mixed",
        "Keep those changes, unstaged, with your local changes",
    ),
    (
        ResetMode::Hard,
        "Hard",
        "Discard those changes and your local changes to tracked files",
    ),
];

/// "Reset branch to here…": soft, mixed (the default) or hard, then the reset runs with an
/// Undo toast.
pub(crate) struct ResetDialog {
    focus_handle: FocusHandle,
    model: Entity<RepositoryModel>,
    target: Oid,
    /// The branch the dialog names; `None` with a detached HEAD.
    branch: Option<SharedString>,
    mode: ResetMode,
}

impl ResetDialog {
    /// Opens the dialog for resetting `branch` of `model` (`None`: a detached HEAD) to
    /// `target`.
    pub(crate) fn open(
        model: Entity<RepositoryModel>,
        target: Oid,
        branch: Option<SharedString>,
        window: &mut Window,
        cx: &mut App,
    ) {
        Shell::open_dialog(window, cx, |_, cx| ResetDialog {
            focus_handle: cx.focus_handle(),
            model,
            target,
            branch,
            mode: ResetMode::Mixed,
        });
    }

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        close_dialog(window, cx);
        commit_actions::reset(&self.model, self.branch.clone(), self.target, self.mode, cx);
    }

    #[expect(
        clippy::unused_self,
        reason = "the dialog's cancel handler takes the view"
    )]
    fn cancel(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        close_dialog(window, cx);
    }
}

impl std::fmt::Debug for ResetDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResetDialog")
            .field("target", &self.target)
            .field("mode", &self.mode)
            .finish_non_exhaustive()
    }
}

impl Focusable for ResetDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ResetDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let view = cx.entity().downgrade();
        let choices =
            RESET_MODES
                .iter()
                .zip(0usize..)
                .map(|(&(mode, name, explanation), index)| {
                    let view = view.clone();
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            Radio::new(("reset-mode", index), self.mode == mode)
                                .label(name)
                                .on_select(move |_, cx| {
                                    let _ = view.update(cx, |this, cx| {
                                        this.mode = mode;
                                        cx.notify();
                                    });
                                }),
                        )
                        .child(
                            div()
                                .pl_6()
                                .type_style(typography.sm())
                                .text_color(colors.text_tertiary)
                                .child(explanation),
                        )
                });
        let confirm = Button::new("reset-confirm", "Reset branch")
            .on_click(cx.listener(|this, _, window, cx| this.confirm(window, cx)));
        let confirm = if self.mode == ResetMode::Hard {
            confirm.danger()
        } else {
            confirm.primary()
        };
        Dialog::new(
            "history-reset",
            format!(
                "Reset {} to {}?",
                self.branch.as_ref().map_or("HEAD", AsRef::as_ref),
                super::short(self.target)
            ),
        )
        .on_confirm(dialog_handler(cx, Self::confirm))
        .on_cancel(dialog_handler(cx, Self::cancel))
        .child(
            div()
                .track_focus(&self.focus_handle)
                .debug_selector(|| "reset-dialog".into())
                .flex()
                .flex_col()
                .gap_3()
                .children(choices)
                .child(
                    div()
                        .type_style(typography.sm())
                        .text_color(colors.text_secondary)
                        .child("You can undo this."),
                ),
        )
        .footer(
            Button::new("reset-cancel", "Cancel")
                .ghost()
                .on_click(cx.listener(|this, _, window, cx| this.cancel(window, cx))),
        )
        .footer(confirm)
    }
}

/// One parent of a merge, as the revert dialog names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MergeSide {
    /// What the side is called: a branch name, or the parent's short SHA and summary.
    pub(crate) label: SharedString,
}

/// Reverting a merge: which parent's side to keep (git's `--mainline`), the first parent
/// (the branch merged into) by default.
pub(crate) struct RevertMergeDialog {
    focus_handle: FocusHandle,
    model: Entity<RepositoryModel>,
    merge: Oid,
    summary: SharedString,
    sides: Vec<MergeSide>,
    mainline: u32,
}

impl RevertMergeDialog {
    /// Opens the dialog for reverting `merge` (titled `summary`) with parents `sides`, in
    /// parent order.
    pub(crate) fn open(
        model: Entity<RepositoryModel>,
        merge: Oid,
        summary: SharedString,
        sides: Vec<MergeSide>,
        window: &mut Window,
        cx: &mut App,
    ) {
        Shell::open_dialog(window, cx, |_, cx| RevertMergeDialog {
            focus_handle: cx.focus_handle(),
            model,
            merge,
            summary,
            sides,
            mainline: 1,
        });
    }

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        close_dialog(window, cx);
        commit_actions::revert(
            &self.model,
            self.merge,
            Some(self.mainline),
            self.summary.clone(),
            window,
            cx,
        );
    }

    #[expect(
        clippy::unused_self,
        reason = "the dialog's cancel handler takes the view"
    )]
    fn cancel(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        close_dialog(window, cx);
    }
}

impl std::fmt::Debug for RevertMergeDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RevertMergeDialog")
            .field("merge", &self.merge)
            .field("mainline", &self.mainline)
            .finish_non_exhaustive()
    }
}

impl Focusable for RevertMergeDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for RevertMergeDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let view = cx.entity().downgrade();
        let choices = (1u32..)
            .zip(&self.sides)
            .zip(0usize..)
            .map(|((mainline, side), index)| {
                let view = view.clone();
                Radio::new(("revert-side", index), self.mainline == mainline)
                    .label(side.label.clone())
                    .on_select(move |_, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.mainline = mainline;
                            cx.notify();
                        });
                    })
            });
        Dialog::new("history-revert-merge", "Revert merge")
            .on_confirm(dialog_handler(cx, Self::confirm))
            .on_cancel(dialog_handler(cx, Self::cancel))
            .child(
                div()
                    .track_focus(&self.focus_handle)
                    .debug_selector(|| "revert-merge-dialog".into())
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(div().text_color(colors.text_secondary).child(format!(
                        "Reverting “{}” undoes the changes it brought in. Keep the side of:",
                        self.summary
                    )))
                    .children(choices)
                    .child(
                        div()
                            .type_style(typography.sm())
                            .text_color(colors.text_tertiary)
                            .child("Usually the branch that was merged into, listed first."),
                    ),
            )
            .footer(
                Button::new("revert-cancel", "Cancel")
                    .ghost()
                    .on_click(cx.listener(|this, _, window, cx| this.cancel(window, cx))),
            )
            .footer(
                Button::new("revert-confirm", "Revert")
                    .primary()
                    .on_click(cx.listener(|this, _, window, cx| this.confirm(window, cx))),
            )
    }
}

/// "N commits" as a dialog title writes it.
fn counted(count: usize) -> String {
    if count == 1 {
        "1 commit".to_owned()
    } else {
        format!("{count} commits")
    }
}

/// "Move to new branch…": the name of the branch the newest commits of the current branch
/// move to, and whether to switch to it (the default). Moving is one undo entry.
pub struct MoveToBranchDialog {
    model: Entity<RepositoryModel>,
    /// The commits to move, newest first.
    commits: Vec<Oid>,
    /// The current branch, which goes back to `below`.
    branch: SharedString,
    below: Oid,
    name: Entity<TextInput>,
    switch: bool,
    /// Why the name was refused, shown under the field until it is edited.
    refused: Option<SharedString>,
    _name_events: Subscription,
}

impl MoveToBranchDialog {
    /// Opens the dialog for moving `commits` (newest first) off `branch`, which goes back to
    /// `below`.
    pub(crate) fn open(
        model: Entity<RepositoryModel>,
        commits: Vec<Oid>,
        branch: SharedString,
        below: Oid,
        window: &mut Window,
        cx: &mut App,
    ) {
        Shell::open_dialog(window, cx, |window, cx| {
            let name = cx.new(|cx| {
                TextInput::new(window, cx)
                    .surface(Surface::Raised)
                    .placeholder("Branch name")
            });
            name.focus_handle(cx).focus(window, cx);
            let name_events = cx.subscribe(&name, |this: &mut Self, input, event, cx| {
                if matches!(event, TextInputEvent::Changed) {
                    this.refused = None;
                    input.update(cx, |input, cx| input.set_error(None, cx));
                    cx.notify();
                }
            });
            MoveToBranchDialog {
                model,
                commits,
                branch,
                below,
                name,
                switch: true,
                refused: None,
                _name_events: name_events,
            }
        });
    }

    /// The name field; a name that exists shows its error here.
    pub fn name_field(&self) -> &Entity<TextInput> {
        &self.name
    }

    /// Why the name was refused, while the field shows it.
    pub fn refusal(&self) -> Option<&SharedString> {
        self.refused.as_ref()
    }

    /// Whether the move also switches to the new branch.
    pub fn switches(&self) -> bool {
        self.switch
    }

    /// Sets whether the move also switches to the new branch.
    pub fn set_switch(&mut self, switch: bool, cx: &mut Context<'_, Self>) {
        self.switch = switch;
        cx.notify();
    }

    fn sanitized(&self, cx: &App) -> String {
        sanitize_branch_name(self.name.read(cx).text())
    }

    /// Moves the commits and closes; a name that is taken stays open with the error.
    pub fn confirm(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let name = self.sanitized(cx);
        if name.is_empty() {
            return;
        }
        let taken = self.model.read(cx).snapshot().is_some_and(|snapshot| {
            snapshot
                .branches
                .iter()
                .any(|branch| branch.kind == BranchKind::Local && branch.name == name.as_bytes())
        });
        if taken {
            let error: SharedString = format!("A branch named “{name}” already exists.").into();
            self.refused = Some(error.clone());
            self.name
                .update(cx, |input, cx| input.set_error(Some(error), cx));
            cx.notify();
            return;
        }
        close_dialog(window, cx);
        rewrite::move_to_new_branch(
            &self.model,
            name,
            self.commits.clone(),
            self.switch,
            window,
            cx,
        );
    }
}

impl std::fmt::Debug for MoveToBranchDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MoveToBranchDialog")
            .field("commits", &self.commits)
            .field("switch", &self.switch)
            .finish_non_exhaustive()
    }
}

impl Focusable for MoveToBranchDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.name.focus_handle(cx)
    }
}

impl Render for MoveToBranchDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let typed = self.name.read(cx).text().trim().to_owned();
        let name = self.sanitized(cx);
        let mut notes = Vec::new();
        if !name.is_empty() && name != typed {
            notes.push(format!("Will be created as {name}"));
        }
        notes.push(format!(
            "{} goes back to {}. You can undo this.",
            self.branch,
            super::short(self.below)
        ));
        let on_check = cx.entity().downgrade();
        Dialog::new(
            "history-move-to-branch",
            format!("Move {} to a new branch", counted(self.commits.len())),
        )
        .on_confirm(dialog_handler(cx, Self::confirm))
        .on_cancel(close_dialog)
        .child(
            div()
                .debug_selector(|| "move-to-branch-dialog".into())
                .flex()
                .flex_col()
                .gap_2()
                .child(self.name.clone())
                .children(notes.into_iter().map(|note| {
                    div()
                        .type_style(typography.sm())
                        .text_color(colors.text_tertiary)
                        .child(note)
                }))
                .child(
                    Checkbox::new("move-to-branch-switch", CheckState::from(self.switch))
                        .label("Switch to the new branch")
                        .on_change(move |state, _, cx| {
                            on_check
                                .update(cx, |dialog, cx| {
                                    dialog.set_switch(state == CheckState::Checked, cx);
                                })
                                .ok();
                        }),
                ),
        )
        .footer(
            Button::new("move-to-branch-cancel", "Cancel")
                .ghost()
                .on_click(|_, window, cx| close_dialog(window, cx)),
        )
        .footer(
            Button::new("move-to-branch-confirm", "Move commits")
                .primary()
                .disabled(name.is_empty())
                .on_click(cx.listener(|this, _, window, cx| this.confirm(window, cx))),
        )
    }
}

/// "Cherry-pick onto…": the local branch the selected commits are applied to, without
/// touching the checkout.
pub struct PickOntoDialog {
    model: Entity<RepositoryModel>,
    /// The commits to pick, in any order.
    commits: Vec<Oid>,
    picker: Entity<BranchPicker>,
    /// The picker's selection, copied when it changes.
    selection: Option<Candidate>,
    _picker_events: Subscription,
}

impl PickOntoDialog {
    /// Opens the dialog over `model`'s local branches other than the current one.
    pub(crate) fn open(
        model: &Entity<RepositoryModel>,
        commits: Vec<Oid>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(snapshot) = model.read(cx).snapshot().cloned() else {
            return;
        };
        let model = model.clone();
        let local: Vec<Candidate> = candidates(&snapshot.branches)
            .into_iter()
            .filter(|candidate| !candidate.remote)
            .collect();
        Shell::open_dialog(window, cx, |window, cx| {
            let picker =
                cx.new(|cx| BranchPicker::new("pick-onto-branch", local, Some(0), window, cx));
            let subscription =
                cx.subscribe(&picker, |this: &mut Self, picker, _: &PickerEvent, cx| {
                    this.selection = picker.read(cx).selection().cloned();
                    cx.notify();
                });
            let selection = picker.read(cx).selection().cloned();
            PickOntoDialog {
                model,
                commits,
                picker,
                selection,
                _picker_events: subscription,
            }
        });
    }

    /// The selected branch.
    pub fn selection(&self) -> Option<&Candidate> {
        self.selection.as_ref()
    }

    /// The branch list.
    pub fn picker(&self) -> &Entity<BranchPicker> {
        &self.picker
    }

    /// Cherry-picks onto the selected branch and closes.
    pub fn confirm(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(candidate) = self.selection.clone() else {
            return;
        };
        close_dialog(window, cx);
        rewrite::cherry_pick_onto(
            &self.model,
            self.commits.clone(),
            candidate.name,
            window,
            cx,
        );
    }
}

impl std::fmt::Debug for PickOntoDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PickOntoDialog")
            .field("commits", &self.commits)
            .field("selection", &self.selection)
            .finish_non_exhaustive()
    }
}

impl Focusable for PickOntoDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.picker.focus_handle(cx)
    }
}

impl Render for PickOntoDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let label = self.selection.as_ref().map_or_else(
            || "Cherry-pick".to_owned(),
            |candidate| format!("Cherry-pick onto {}", candidate.name),
        );
        let note = if self.picker.read(cx).is_empty() {
            "There is no other local branch to cherry-pick onto"
        } else {
            "Your files stay as they are. The branch moves only if every commit applies              without conflicts."
        };
        Dialog::new(
            "history-pick-onto",
            format!("Cherry-pick {} onto…", counted(self.commits.len())),
        )
        .width(DialogWidth::Md)
        .on_confirm(dialog_handler(cx, Self::confirm))
        .on_cancel(close_dialog)
        .child(self.picker.clone())
        .child(
            div()
                .debug_selector(|| "pick-onto-note".into())
                .type_style(typography.sm())
                .text_color(colors.text_tertiary)
                .child(note),
        )
        .footer(
            Button::new("pick-onto-cancel", "Cancel")
                .ghost()
                .on_click(|_, window, cx| close_dialog(window, cx)),
        )
        .footer(
            Button::new("pick-onto-confirm", label)
                .primary()
                .disabled(self.selection.is_none())
                .on_click(cx.listener(|this, _, window, cx| this.confirm(window, cx))),
        )
    }
}
