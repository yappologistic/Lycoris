//! The two stash dialogs: a message for "Stash with message…" and a branch name for "Create
//! branch from stash…".

use gpui::{
    AppContext as _, Context, Entity, FocusHandle, Focusable, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, Styled as _, Subscription, Task, Window, div,
    prelude::FluentBuilder as _,
};
use lycoris_git::Oid;
use lycoris_state::RepositoryModel;
use lycoris_theme::ActiveTheme as _;
use lycoris_ui::{Button, Dialog, StyledExt as _, Surface, TextInput, TextInputEvent};

use super::{entry, write};
use crate::shell::{close_dialog, close_if_shown, dialog_handler};

/// "Stash with message…": an optional message, then every change is stashed.
pub struct StashMessageDialog {
    model: Entity<RepositoryModel>,
    message: Entity<TextInput>,
    files: usize,
}

impl std::fmt::Debug for StashMessageDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StashMessageDialog")
            .field("files", &self.files)
            .finish_non_exhaustive()
    }
}

impl StashMessageDialog {
    /// A dialog stashing `model`'s changes, with the message field focused.
    pub fn new(
        model: Entity<RepositoryModel>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let message = cx.new(|cx| {
            TextInput::new(window, cx)
                .surface(Surface::Raised)
                .placeholder("Message (optional)")
        });
        message.focus_handle(cx).focus(window, cx);
        let files = model
            .read(cx)
            .snapshot()
            .map_or(0, |snapshot| snapshot.status.entries.len());
        Self {
            model,
            message,
            files,
        }
    }

    fn stash(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let text = self.message.read(cx).text().trim().to_owned();
        let message = (!text.is_empty()).then_some(text);
        close_dialog(window, cx);
        write::stash_all(&self.model, message, cx);
    }

    #[expect(
        clippy::unused_self,
        reason = "the dialog's cancel handler takes the view"
    )]
    fn cancel(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        close_dialog(window, cx);
    }
}

impl Focusable for StashMessageDialog {
    fn focus_handle(&self, cx: &gpui::App) -> FocusHandle {
        self.message.focus_handle(cx)
    }
}

impl Render for StashMessageDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let colors = cx.theme().colors;
        let typography = cx.theme().typography.clone();
        Dialog::new("stash-message", "Stash all changes")
            .on_confirm(dialog_handler(cx, Self::stash))
            .on_cancel(dialog_handler(cx, Self::cancel))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(self.message.clone())
                    .child(
                        div()
                            .type_style(typography.sm())
                            .text_color(colors.text_tertiary)
                            .child("Untracked files are included."),
                    ),
            )
            .footer(
                Button::new("stash-message-cancel", "Cancel")
                    .ghost()
                    .on_click(cx.listener(|this, _, window, cx| this.cancel(window, cx))),
            )
            .footer(
                Button::new(
                    "stash-message-confirm",
                    format!("Stash {}", entry::file_count(self.files)),
                )
                .primary()
                .disabled(self.files == 0)
                .on_click(cx.listener(|this, _, window, cx| this.stash(window, cx))),
            )
    }
}

/// "Create branch from stash…": a branch name; the branch starts at the commit the stash was
/// made on and gets the stash applied.
pub struct BranchFromStashDialog {
    model: Entity<RepositoryModel>,
    stash: Oid,
    name: Entity<TextInput>,
    error: Option<SharedString>,
    task: Option<Task<()>>,
    _name_events: Subscription,
}

impl std::fmt::Debug for BranchFromStashDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BranchFromStashDialog")
            .field("stash", &self.stash)
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

impl BranchFromStashDialog {
    /// A dialog creating a branch from the stash `stash` in `model`'s repository, with the
    /// name field focused.
    pub fn new(
        model: Entity<RepositoryModel>,
        stash: Oid,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let name = cx.new(|cx| {
            TextInput::new(window, cx)
                .surface(Surface::Raised)
                .placeholder("Branch name")
        });
        name.focus_handle(cx).focus(window, cx);
        let name_events = cx.subscribe(&name, |this, _, event, cx| {
            if matches!(event, TextInputEvent::Changed) && this.error.take().is_some() {
                cx.notify();
            }
        });
        Self {
            model,
            stash,
            name,
            error: None,
            task: None,
            _name_events: name_events,
        }
    }

    /// The message under the name field, after a failed attempt.
    pub fn error(&self) -> Option<&SharedString> {
        self.error.as_ref()
    }

    /// The branch name field.
    pub fn name_field(&self) -> &Entity<TextInput> {
        &self.name
    }

    /// Creates the branch with the typed name; a failure shows under the field.
    pub fn create(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.task.is_some() {
            return;
        }
        let name = self.name.read(cx).text().trim().to_owned();
        if name.is_empty() {
            self.error = Some("Enter a name for the branch.".into());
            cx.notify();
            return;
        }
        let task = write::branch_from(&self.model, self.stash, name, cx);
        self.task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.task = None;
                match result {
                    Ok(()) => close_if_shown(cx.entity_id(), window, cx),
                    Err(error) => this.error = Some(error.into()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    #[expect(
        clippy::unused_self,
        reason = "the dialog's cancel handler takes the view"
    )]
    fn cancel(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        close_dialog(window, cx);
    }
}

impl Focusable for BranchFromStashDialog {
    fn focus_handle(&self, cx: &gpui::App) -> FocusHandle {
        self.name.focus_handle(cx)
    }
}

impl Render for BranchFromStashDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let colors = cx.theme().colors;
        let typography = cx.theme().typography.clone();
        let working = self.task.is_some();
        Dialog::new("stash-branch", "Create branch from stash")
            .on_confirm(dialog_handler(cx, Self::create))
            .on_cancel(dialog_handler(cx, Self::cancel))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(div().text_color(colors.text_secondary).child(
                        "The branch starts at the commit the stash was made on, and the \
                             stash is applied there.",
                    ))
                    .child(self.name.clone())
                    .when_some(self.error.clone(), |body, error| {
                        body.child(
                            div()
                                .debug_selector(|| "stash-branch-error".into())
                                .type_style(typography.sm())
                                .text_color(colors.danger)
                                .child(error),
                        )
                    }),
            )
            .footer(
                Button::new("stash-branch-cancel", "Cancel")
                    .ghost()
                    .on_click(cx.listener(|this, _, window, cx| this.cancel(window, cx))),
            )
            .footer(
                Button::new("stash-branch-confirm", "Create branch")
                    .primary()
                    .loading(working)
                    .on_click(cx.listener(|this, _, window, cx| this.create(window, cx))),
            )
    }
}
