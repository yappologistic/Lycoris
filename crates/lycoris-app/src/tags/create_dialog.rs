//! "Create tag": a name and an optional message. With a message the tag is
//! annotated (and signed when `tag.gpgSign` is set); a failed signature is shown under the
//! message with git's own words, and nothing is created.

use gpui::{
    AppContext as _, Context, Entity, FocusHandle, Focusable, IntoElement, ParentElement as _,
    Render, SharedString, Styled as _, Subscription, Task, Window, div,
    prelude::FluentBuilder as _,
};
use lycoris_git::{NewTag, Oid};
use lycoris_state::RepositoryModel;
use lycoris_theme::ActiveTheme as _;
use lycoris_ui::{Button, Dialog, StyledExt as _, Surface, TextArea, TextInput, TextInputEvent};

use super::ops::{self, CreateError};
use crate::shell::{close_dialog, close_if_shown, dialog_handler};

/// The create-tag dialog.
pub struct CreateTagDialog {
    model: Entity<RepositoryModel>,
    target: Oid,
    /// What is tagged, as shown ("main", "3f2a9c1").
    on: SharedString,
    name: Entity<TextInput>,
    message: Entity<TextArea>,
    signing_error: Option<SharedString>,
    task: Option<Task<()>>,
    _name_events: Subscription,
}

impl std::fmt::Debug for CreateTagDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreateTagDialog")
            .field("target", &self.target)
            .finish_non_exhaustive()
    }
}

impl CreateTagDialog {
    /// A dialog tagging `target`, shown as `on`.
    pub fn new(
        model: Entity<RepositoryModel>,
        target: Oid,
        on: SharedString,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let name = cx.new(|cx| {
            TextInput::new(window, cx)
                .surface(Surface::Raised)
                .placeholder("Tag name, like v1.2.0")
        });
        let message = cx.new(|cx| {
            TextArea::new(cx)
                .surface(Surface::Raised)
                .placeholder("Message (optional; makes an annotated tag)")
                .rows(3, 8)
        });
        name.focus_handle(cx).focus(window, cx);
        let name_events = cx.subscribe(&name, |_, input, event, cx| {
            if matches!(event, TextInputEvent::Changed) {
                input.update(cx, |input, cx| input.set_error(None, cx));
                cx.notify();
            }
        });
        CreateTagDialog {
            model,
            target,
            on,
            name,
            message,
            signing_error: None,
            task: None,
            _name_events: name_events,
        }
    }

    /// The name field; a refused name shows its error here.
    pub fn name_field(&self) -> &Entity<TextInput> {
        &self.name
    }

    /// The message field; with a message the tag is annotated.
    pub fn message_field(&self) -> &Entity<TextArea> {
        &self.message
    }

    /// git's output when signing the tag failed.
    pub fn signing_error(&self) -> Option<&SharedString> {
        self.signing_error.as_ref()
    }

    /// Creates the tag; closes on success.
    pub fn create(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let name = self.name.read(cx).text().trim().to_owned();
        if name.is_empty() || self.task.is_some() {
            return;
        }
        let message = self.message.read(cx).text().trim().to_owned();
        let tag = NewTag {
            name,
            target: self.target,
            message: (!message.is_empty()).then_some(message),
        };
        self.signing_error = None;
        let task = ops::create(&self.model, tag, cx);
        let window_handle = window.window_handle();
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            cx.update_window(window_handle, |_, window, cx| {
                this.update(cx, |this, cx| {
                    this.task = None;
                    match result {
                        Ok(()) => close_if_shown(cx.entity_id(), window, cx),
                        Err(CreateError::Name(error)) => {
                            this.name
                                .update(cx, |input, cx| input.set_error(Some(error), cx));
                        }
                        Err(CreateError::Signing(output)) => this.signing_error = Some(output),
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

impl Focusable for CreateTagDialog {
    fn focus_handle(&self, cx: &gpui::App) -> FocusHandle {
        self.name.focus_handle(cx)
    }
}

impl Render for CreateTagDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let empty = self.name.read(cx).text().trim().is_empty();
        Dialog::new("create-tag", format!("Create tag on {}", self.on))
            .on_confirm(dialog_handler(cx, Self::create))
            .on_cancel(close_dialog)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(self.name.clone())
                    .child(self.message.clone())
                    .when_some(self.signing_error.clone(), |column, output| {
                        column.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .type_style(theme.typography.sm())
                                        .text_color(colors.danger)
                                        .child("Signing the tag failed, so it was not created."),
                                )
                                .child(
                                    div()
                                        .type_style(theme.typography.code_sm())
                                        .text_color(colors.text_secondary)
                                        .child(output),
                                ),
                        )
                    }),
            )
            .footer(
                Button::new("create-tag-cancel", "Cancel")
                    .ghost()
                    .on_click(|_, window, cx| close_dialog(window, cx)),
            )
            .footer(
                Button::new("create-tag-confirm", "Create tag")
                    .primary()
                    .disabled(empty)
                    .loading(self.task.is_some())
                    .on_click(cx.listener(|this, _, window, cx| this.create(window, cx))),
            )
    }
}
