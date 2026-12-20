//! The dialog shown when a chosen or dropped folder is not a git repository: it offers to
//! create one there.

use std::path::PathBuf;

use gpui::{
    App, Context, FocusHandle, Focusable, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, Styled as _, Window, div,
};
use lycoris_theme::ActiveTheme as _;
use lycoris_ui::{Button, Dialog};

use super::{add::folder_name, create_dialog};
use crate::Shell;
use crate::navigation::in_main_window;
use crate::shell::close_dialog;

/// "“notes” isn't a git repository." with "Create a repository here".
pub struct NotARepositoryDialog {
    path: PathBuf,
    focus_handle: FocusHandle,
}

/// Opens the dialog for `path` in the main window.
pub(crate) fn open(path: PathBuf, cx: &mut App) {
    in_main_window(cx, move |window, cx| {
        Shell::open_dialog(window, cx, |_, cx| NotARepositoryDialog {
            path,
            focus_handle: cx.focus_handle(),
        });
    });
}

impl NotARepositoryDialog {
    /// The folder that isn't a repository.
    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    /// Replaces this dialog with the create dialog for the folder.
    pub fn create_here(&self, cx: &mut App) {
        create_dialog::open_in(self.path.clone(), cx);
    }
}

impl std::fmt::Debug for NotARepositoryDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NotARepositoryDialog")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl Focusable for NotARepositoryDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for NotARepositoryDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let name = folder_name(&self.path);
        let colors = cx.theme().colors;
        let (confirm_path, button_path) = (self.path.clone(), self.path.clone());
        Dialog::new(
            "not-a-repository",
            format!("\u{201c}{name}\u{201d} isn't a git repository"),
        )
        .child(
            div()
                .track_focus(&self.focus_handle)
                .text_color(colors.text_secondary)
                .child(
                    "Create a repository in this folder to start tracking its files. The files \
                     already in it stay as they are.",
                ),
        )
        .footer(
            Button::new("not-a-repository-cancel", "Cancel")
                .ghost()
                .on_click(|_, window, cx| close_dialog(window, cx)),
        )
        .footer(
            Button::new("not-a-repository-create", "Create a repository here")
                .primary()
                .on_click(move |_, _, cx| create_dialog::open_in(button_path.clone(), cx)),
        )
        .on_confirm(move |_, cx| create_dialog::open_in(confirm_path.clone(), cx))
        .on_cancel(close_dialog)
    }
}
