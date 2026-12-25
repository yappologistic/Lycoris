//! The one confirmation dialog this feature needs (rewriting pushed history, aborting with
//! resolutions made, continuing with conflict markers left in staged files).

use std::rc::Rc;

use gpui::{
    App, Context, FocusHandle, Focusable, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, SharedString, Styled as _, Window, div,
};
use lycoris_theme::ActiveTheme as _;
use lycoris_ui::{Button, Dialog};

use crate::Shell;
use crate::shell::close_dialog;

/// What a confirmation runs when the user agrees.
type OnConfirm = Rc<dyn Fn(&mut Window, &mut App)>;

/// A confirmation that names the consequence: a sentence, Cancel, and a danger
/// button saying what happens.
pub(crate) struct ConfirmDialog {
    focus_handle: FocusHandle,
    title: SharedString,
    body: SharedString,
    confirm: SharedString,
    on_confirm: OnConfirm,
}

impl ConfirmDialog {
    /// Opens a confirmation titled `title` explaining `body`, whose danger button `confirm`
    /// closes the dialog and runs `on_confirm`.
    pub(crate) fn open(
        title: impl Into<SharedString>,
        body: impl Into<SharedString>,
        confirm: impl Into<SharedString>,
        on_confirm: impl Fn(&mut Window, &mut App) + 'static,
        window: &mut Window,
        cx: &mut App,
    ) {
        Shell::open_dialog(window, cx, |_, cx| ConfirmDialog {
            focus_handle: cx.focus_handle(),
            title: title.into(),
            body: body.into(),
            confirm: confirm.into(),
            on_confirm: Rc::new(on_confirm),
        });
    }
}

impl std::fmt::Debug for ConfirmDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConfirmDialog")
            .field("title", &self.title)
            .finish_non_exhaustive()
    }
}

impl Focusable for ConfirmDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ConfirmDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let colors = cx.theme().colors;
        let confirm = self.on_confirm.clone();
        let accept = move |window: &mut Window, cx: &mut App| {
            close_dialog(window, cx);
            confirm(window, cx);
        };
        let accept = Rc::new(accept);
        let (on_key, on_click) = (accept.clone(), accept);
        Dialog::new("operations-confirm", self.title.clone())
            .on_confirm(move |window, cx| on_key(window, cx))
            .on_cancel(close_dialog)
            .child(
                div()
                    .track_focus(&self.focus_handle)
                    .debug_selector(|| "confirm-dialog".into())
                    .text_color(colors.text_secondary)
                    .child(self.body.clone()),
            )
            .footer(
                Button::new("confirm-cancel", "Cancel")
                    .ghost()
                    .on_click(|_, window, cx| {
                        close_dialog(window, cx);
                    }),
            )
            .footer(
                Button::new("confirm-accept", self.confirm.clone())
                    .danger()
                    .on_click(move |_, window, cx| on_click(window, cx)),
            )
    }
}
