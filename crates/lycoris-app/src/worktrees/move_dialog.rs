//! "Move worktree": one field with the worktree's folder, to edit into where it should go.
//!
//! A relative path is taken relative to the folder the worktree is in now. What git
//! refuses (a folder that exists, a locked worktree) is said under the field and nothing
//! moves.

use std::path::PathBuf;

use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, IntoElement, ParentElement as _,
    Render, Styled as _, Task, Window, div,
};
use lycoris_state::RepositoryModel;
use lycoris_theme::ActiveTheme as _;
use lycoris_ui::{Button, Dialog, StyledExt as _, Surface, TextInput};

use crate::Shell;
use crate::navigation::in_main_window;
use crate::repositories::{close_if_showing, destination_in};
use crate::shell::{close_dialog, dialog_handler};

/// Opens the dialog for the worktree at `path`, moved by a job of `model`.
pub(super) fn open(model: Entity<RepositoryModel>, path: PathBuf, cx: &mut App) {
    in_main_window(cx, move |window, cx| {
        Shell::open_dialog(window, cx, |window, cx| {
            MoveWorktreeDialog::new(model, path, window, cx)
        });
    });
}

/// The dialog.
pub struct MoveWorktreeDialog {
    model: Entity<RepositoryModel>,
    from: PathBuf,
    field: Entity<TextInput>,
    /// The running move; the button shows progress while it is set.
    moving: Option<Task<()>>,
}

impl std::fmt::Debug for MoveWorktreeDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MoveWorktreeDialog")
            .field("from", &self.from)
            .finish_non_exhaustive()
    }
}

impl MoveWorktreeDialog {
    fn new(
        model: Entity<RepositoryModel>,
        from: PathBuf,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let shown = super::shown_path(&from, cx);
        let field = cx.new(|cx| {
            TextInput::new(window, cx)
                .surface(Surface::Raised)
                .with_text(&shown)
        });
        field.focus_handle(cx).focus(window, cx);
        MoveWorktreeDialog {
            model,
            from,
            field,
            moving: None,
        }
    }

    /// The destination field.
    pub fn field(&self) -> &Entity<TextInput> {
        &self.field
    }

    /// Moves the worktree to the folder in the field; closes when git moved it, and says
    /// under the field why when it did not.
    pub fn save(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) {
        if self.moving.is_some() {
            return;
        }
        let base = self.from.parent().unwrap_or(&self.from).to_owned();
        let to = destination_in(self.field.read(cx).text(), &base, cx);
        if to == self.from {
            self.field.update(cx, |field, cx| {
                field.set_error(Some("That is where it is now".into()), cx);
            });
            return;
        }
        let run = super::ops::move_to(&self.model, self.from.clone(), to, cx);
        let dialog = cx.entity_id();
        self.moving = Some(cx.spawn(async move |this, cx| {
            let outcome = run.await;
            this.update(cx, |this, cx| {
                this.moving = None;
                let refusal = match &outcome {
                    Some(outcome) => super::ops::move_refusal(outcome),
                    // The job failed and said so in the notice centre.
                    None => Some("Couldn't move the worktree".to_owned()),
                };
                match refusal {
                    Some(refusal) => this.field.update(cx, |field, cx| {
                        field.set_error(Some(refusal.into()), cx);
                    }),
                    None => close_if_showing(dialog, cx),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }
}

impl Focusable for MoveWorktreeDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.field.focus_handle(cx)
    }
}

impl Render for MoveWorktreeDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let note = div()
            .type_style(theme.typography.sm())
            .text_color(theme.colors.text_tertiary)
            .child("The folder moves with everything in it; its branch stays checked out.");
        Dialog::new("worktree-move-dialog", "Move worktree")
            .on_confirm(dialog_handler(cx, Self::save))
            .on_cancel(close_dialog)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(self.field.clone())
                    .child(note),
            )
            .footer(
                Button::new("worktree-move-cancel", "Cancel")
                    .ghost()
                    .on_click(|_, window, cx| close_dialog(window, cx)),
            )
            .footer(
                Button::new("worktree-move-save", "Move worktree")
                    .primary()
                    .loading(self.moving.is_some())
                    .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
            )
    }
}
