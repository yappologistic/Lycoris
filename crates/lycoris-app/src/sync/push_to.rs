//! "Push to…": pushing a local branch to another remote, or to a branch of
//! another name.
//!
//! The dialog picks the remote and the branch name there (the local name by default) and
//! shows the command it amounts to before anything runs
//! ([`PushRequest::preview`](lycoris_git::PushRequest::preview): the refspec git receives).
//! It never forces: a remote branch that is ahead refuses the push, which shows as the
//! usual push-rejected banner.

use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, Styled as _, Subscription, Window, div,
};
use lycoris_git::PushRequest;
use lycoris_state::RepositoryModel;
use lycoris_theme::ActiveTheme as _;
use lycoris_ui::{
    Button, CheckState, Checkbox, Dialog, Select, StyledExt as _, Surface, TextInput,
    TextInputEvent,
};

use super::verb::default_remote;
use crate::Shell;
use crate::navigation::in_main_window;
use crate::screens::branches::ops;
use crate::shell::{close_dialog, dialog_handler};

/// The name of the command, as the palette and the menus say it.
pub(crate) const PUSH_TO: &str = "Push to…";

/// Opens "Push to…" for the local branch `branch` of `model`'s repository. Does nothing
/// without a remote.
pub(crate) fn open(model: &Entity<RepositoryModel>, branch: String, cx: &mut App) {
    let has_remote = model
        .read(cx)
        .snapshot()
        .is_some_and(|snapshot| !snapshot.remotes.is_empty());
    if !has_remote {
        return;
    }
    let model = model.clone();
    in_main_window(cx, move |window, cx| {
        Shell::open_dialog(window, cx, |window, cx| {
            PushToDialog::new(model, branch, window, cx)
        });
    });
}

/// "Push to…": a remote, the branch name there, and whether it becomes the upstream.
pub struct PushToDialog {
    model: Entity<RepositoryModel>,
    /// The local branch pushed.
    branch: String,
    /// The remotes' names, in the snapshot's order.
    remotes: Vec<String>,
    /// The chosen index into `remotes`.
    remote: usize,
    destination: Entity<TextInput>,
    set_upstream: bool,
    focus: FocusHandle,
    _destination_events: Subscription,
}

impl std::fmt::Debug for PushToDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PushToDialog")
            .field("branch", &self.branch)
            .finish_non_exhaustive()
    }
}

impl PushToDialog {
    fn new(
        model: Entity<RepositoryModel>,
        branch: String,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let (remotes, remote) = model.read(cx).snapshot().map_or_else(
            || (Vec::new(), 0),
            |snapshot| {
                let names: Vec<String> = snapshot
                    .remotes
                    .iter()
                    .map(|remote| remote.name.to_string())
                    .collect();
                let default = default_remote(&snapshot.remotes)
                    .and_then(|default| names.iter().position(|name| default.name == *name))
                    .unwrap_or(0);
                (names, default)
            },
        );
        let destination = cx.new(|cx| {
            TextInput::new(window, cx)
                .surface(Surface::Raised)
                .placeholder("Branch name on the remote")
                .with_text(&branch)
        });
        let events = cx.subscribe(&destination, |_, _, event, cx| {
            if matches!(event, TextInputEvent::Changed) {
                cx.notify();
            }
        });
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        PushToDialog {
            model,
            branch,
            remotes,
            remote,
            destination,
            set_upstream: false,
            focus,
            _destination_events: events,
        }
    }

    /// The destination field (tests type the branch name here).
    pub fn destination_field(&self) -> &Entity<TextInput> {
        &self.destination
    }

    /// The remotes offered, in the picker's order.
    pub fn remotes(&self) -> &[String] {
        &self.remotes
    }

    /// Chooses the remote at `index` of [`remotes`](Self::remotes).
    pub fn choose_remote(&mut self, index: usize, cx: &mut Context<'_, Self>) {
        if index < self.remotes.len() {
            self.remote = index;
            cx.notify();
        }
    }

    /// Ticks or unticks "Make it the upstream".
    pub fn set_upstream(&mut self, on: bool, cx: &mut Context<'_, Self>) {
        self.set_upstream = on;
        cx.notify();
    }

    /// What would be pushed now; `None` while the destination is empty.
    pub fn request(&self, cx: &App) -> Option<PushRequest> {
        let destination = self.destination.read(cx).text().trim().to_owned();
        if destination.is_empty() {
            return None;
        }
        Some(PushRequest {
            remote: self.remotes.get(self.remote)?.clone(),
            branch: Some(self.branch.clone()),
            destination: Some(destination),
            set_upstream: self.set_upstream,
            ..PushRequest::default()
        })
    }

    /// The command line the dialog shows: exactly what the push amounts to.
    pub fn preview(&self, cx: &App) -> Option<String> {
        self.request(cx).and_then(|request| request.preview())
    }

    /// Pushes as shown and closes.
    pub fn push(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(request) = self.request(cx) else {
            return;
        };
        close_dialog(window, cx);
        let label = format!(
            "Pushing {} to {}/{}",
            self.branch,
            request.remote,
            request.destination.as_deref().unwrap_or_default()
        );
        ops::run_push(&self.model, label, request, cx).detach();
    }
}

impl Focusable for PushToDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for PushToDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let view = cx.entity().downgrade();
        let remotes = self
            .remotes
            .iter()
            .fold(
                Select::new("push-to-remote").surface(Surface::Raised),
                |select, remote| select.option(remote.clone()),
            )
            .selected(Some(self.remote))
            .on_select(move |index, _, cx| {
                view.update(cx, |this, cx| this.choose_remote(index, cx))
                    .ok();
            });
        let preview = self.preview(cx);
        let ready = preview.is_some();
        let upstream = cx.entity().downgrade();
        Dialog::new("push-to", format!("Push {} to…", self.branch))
            .on_confirm(dialog_handler(cx, Self::push))
            .on_cancel(close_dialog)
            .child(
                div()
                    .id("push-to-body")
                    .track_focus(&self.focus)
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(remotes)
                    .child(self.destination.clone())
                    .child(
                        Checkbox::new("push-to-upstream", CheckState::from(self.set_upstream))
                            .label(format!("Make it the upstream of {}", self.branch))
                            .on_change(move |state, _, cx| {
                                upstream
                                    .update(cx, |this, cx| {
                                        this.set_upstream(state == CheckState::Checked, cx);
                                    })
                                    .ok();
                            }),
                    )
                    .child(
                        div()
                            .debug_selector(|| "push-to-preview".into())
                            .font_family(theme.typography.code_family.clone())
                            .type_style(theme.typography.code_sm())
                            .text_color(colors.text_secondary)
                            .child(preview.unwrap_or_else(|| "Name the branch to push to.".into())),
                    ),
            )
            .footer(
                Button::new("push-to-cancel", "Cancel")
                    .ghost()
                    .on_click(|_, window, cx| close_dialog(window, cx)),
            )
            .footer(
                Button::new("push-to-confirm", "Push")
                    .primary()
                    .disabled(!ready)
                    .on_click(cx.listener(|this, _, window, cx| this.push(window, cx))),
            )
    }
}
