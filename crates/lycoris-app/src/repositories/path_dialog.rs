//! The typed-path fallback for the folder chooser.
//!
//! The folder chooser is the desktop's file-chooser portal. Some desktops have none (bare
//! tiling window managers often don't), and then Add, Locate and Scan used to stop at "Couldn't
//! open the folder chooser". This dialog takes the folder's path as text instead: a leading
//! `~` is the home folder, and Save checks that the folder exists before closing.
//!
//! Clone and Create don't use it: their dialogs already have a path field to type in.

use std::path::{Path, PathBuf};

use futures::channel::oneshot;
use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, IntoElement, ParentElement as _,
    Render, SharedString, Styled as _, Window, div,
};
use lycoris_theme::ActiveTheme as _;
use lycoris_ui::{Button, Dialog, StyledExt as _, Surface, TextInput, TextInputEvent};

use crate::Shell;
use crate::shell::{close_dialog, dialog_handler};

/// What the dialog says about why it shows.
const NOTE: &str = "The folder chooser isn't available on this desktop. Type the folder's path.";
/// Shown under the field when Save finds no folder at the typed path.
pub const NO_FOLDER: &str = "There's no folder at that path.";

/// Opens the dialog titled `title` in `window`. The answer is the folder typed, or `None`
/// when the dialog is cancelled or replaced.
pub(crate) fn ask(
    title: SharedString,
    window: &mut Window,
    cx: &mut App,
) -> oneshot::Receiver<PathBuf> {
    let (answer, typed) = oneshot::channel();
    Shell::open_dialog(window, cx, move |window, cx| {
        FolderPathDialog::new(title, answer, window, cx)
    });
    typed
}

/// The dialog.
pub struct FolderPathDialog {
    title: SharedString,
    field: Entity<TextInput>,
    /// Where Save sends the folder; dropped unanswered on Cancel.
    answer: Option<oneshot::Sender<PathBuf>>,
    /// Set when Save found no folder at the typed path.
    problem: Option<SharedString>,
}

impl std::fmt::Debug for FolderPathDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FolderPathDialog")
            .field("title", &self.title)
            .field("problem", &self.problem)
            .finish_non_exhaustive()
    }
}

impl FolderPathDialog {
    fn new(
        title: SharedString,
        answer: oneshot::Sender<PathBuf>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let field = cx.new(|cx| {
            TextInput::new(window, cx)
                .surface(Surface::Raised)
                .placeholder("~/projects/widgets")
        });
        cx.subscribe(&field, |dialog: &mut Self, _, event, cx| {
            if let TextInputEvent::Changed = event
                && dialog.problem.take().is_some()
            {
                cx.notify();
            }
        })
        .detach();
        field.focus_handle(cx).focus(window, cx);
        FolderPathDialog {
            title,
            field,
            answer: Some(answer),
            problem: None,
        }
    }

    /// The path field.
    pub fn field(&self) -> &Entity<TextInput> {
        &self.field
    }

    /// Why Save didn't close, if it didn't.
    pub fn problem(&self) -> Option<&SharedString> {
        self.problem.as_ref()
    }

    /// Answers with the typed folder and closes, or says there is no such folder.
    pub fn save(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let text = self.field.read(cx).text().trim().to_owned();
        let path = expand_home(&text, super::home_dir(cx).as_deref());
        if !path.is_absolute() || !path.is_dir() {
            self.problem = Some(NO_FOLDER.into());
            cx.notify();
            return;
        }
        if let Some(answer) = self.answer.take() {
            let _ = answer.send(path);
        }
        close_dialog(window, cx);
    }
}

/// `text` with a leading `~` replaced by `home`.
fn expand_home(text: &str, home: Option<&Path>) -> PathBuf {
    match (text.strip_prefix('~'), home) {
        (Some(""), Some(home)) => home.to_owned(),
        (Some(rest), Some(home)) if rest.starts_with('/') => {
            home.join(rest.trim_start_matches('/'))
        }
        _ => PathBuf::from(text),
    }
}

impl Focusable for FolderPathDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.field.focus_handle(cx)
    }
}

impl Render for FolderPathDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (text, color) = match &self.problem {
            Some(problem) => (problem.clone(), theme.colors.danger),
            None => (NOTE.into(), theme.colors.text_tertiary),
        };
        let note = div()
            .type_style(theme.typography.sm())
            .text_color(color)
            .child(text);
        Dialog::new("repository-folder-path", self.title.clone())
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
                Button::new("repository-folder-path-cancel", "Cancel")
                    .ghost()
                    .on_click(|_, window, cx| close_dialog(window, cx)),
            )
            .footer(
                Button::new("repository-folder-path-open", "Open")
                    .primary()
                    .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_leading_tilde_is_the_home_folder() {
        let home = Path::new("/home/ada");
        assert_eq!(expand_home("~", Some(home)), PathBuf::from("/home/ada"));
        assert_eq!(
            expand_home("~/src/widgets", Some(home)),
            PathBuf::from("/home/ada/src/widgets")
        );
        assert_eq!(expand_home("~bob/x", Some(home)), PathBuf::from("~bob/x"));
        assert_eq!(
            expand_home("/srv/repo", Some(home)),
            PathBuf::from("/srv/repo")
        );
        assert_eq!(expand_home("~/x", None), PathBuf::from("~/x"));
    }
}
