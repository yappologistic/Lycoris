//! The question before a resolution that needs a clean working tree: the user's uncommitted
//! changes are stashed only after they say so.

use std::rc::Rc;

use gpui::{
    App, Context, FocusHandle, Focusable, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, Styled as _, Window, div,
};
use lycoris_theme::ActiveTheme as _;
use lycoris_ui::{Button, Dialog, StyledExt as _};

use crate::Shell;
use crate::navigation::in_main_window;
use crate::shell::{close_dialog, dialog_handler};

/// Asks to stash the uncommitted changes before resolving the conflicts of pull request
/// `number`; `go_on` runs when the user agrees.
pub(super) fn ask(number: u64, go_on: impl Fn(&mut App) + 'static, cx: &mut App) {
    in_main_window(cx, move |window, cx| {
        Shell::open_dialog(window, cx, |window, cx| {
            let focus = cx.focus_handle();
            focus.focus(window, cx);
            StashFirst {
                number,
                go_on: Rc::new(go_on),
                focus,
            }
        });
    });
}

/// "Stash your changes and resolve the conflicts of #7?"
struct StashFirst {
    number: u64,
    go_on: Rc<dyn Fn(&mut App)>,
    focus: FocusHandle,
}

impl StashFirst {
    fn accept(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        close_dialog(window, cx);
        (self.go_on)(cx);
    }
}

impl Focusable for StashFirst {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for StashFirst {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        Dialog::new(
            "resolve-stash-first",
            format!("Stash your changes to resolve #{}?", self.number),
        )
        .on_confirm(dialog_handler(cx, Self::accept))
        .on_cancel(close_dialog)
        .child(
            div()
                .track_focus(&self.focus)
                .type_style(theme.typography.md())
                .text_color(theme.colors.text_secondary)
                .child(
                    "Merging the base branch needs a clean working tree. Your uncommitted \
                     changes, untracked files included, go into a stash, and Lycoris offers \
                     them back afterwards.",
                ),
        )
        .footer(
            Button::new("resolve-stash-cancel", "Cancel")
                .ghost()
                .on_click(|_, window, cx| close_dialog(window, cx)),
        )
        .footer(
            Button::new("resolve-stash-accept", "Stash and resolve")
                .primary()
                .on_click(cx.listener(|this, _, window, cx| this.accept(window, cx))),
        )
    }
}
