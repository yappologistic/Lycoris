//! "Discard all changes" and its bulk-safety question.
//!
//! Discarding is undoable, so it normally runs at once. Discarding everything when that is
//! more than [`CONFIRM_FILES`] files or [`CONFIRM_BYTES`] of content asks once first: a stray
//! Ctrl+Shift+Backspace over a large build should not need the undo to be noticed. The size
//! is measured off the UI thread from the changed files' current content (what the discard
//! throws away).

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt as _;
use std::path::PathBuf;

use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, Styled as _, Task, Window, div,
};
use lycoris_git::Discard;
use lycoris_state::RepositoryModel;
use lycoris_theme::ActiveTheme as _;
use lycoris_ui::{Button, Dialog, StyledExt as _};

use super::staging;
use crate::Shell;
use crate::shell::{close_dialog, dialog_handler};

/// Discard all asks first when more files than this changed.
pub(crate) const CONFIRM_FILES: usize = 50;
/// Discard all asks first when the changed files hold more bytes than this.
pub(crate) const CONFIRM_BYTES: u64 = 10 * 1024 * 1024;

/// Discards every change of `model`, asking first when there are more than
/// [`CONFIRM_FILES`] files (`files`, as the list counts them) or more than [`CONFIRM_BYTES`].
/// The returned task measures the size; dropping it cancels the discard.
pub(crate) fn discard_all(
    model: &Entity<RepositoryModel>,
    files: usize,
    window: &mut Window,
    cx: &mut App,
) -> Option<Task<()>> {
    if files > CONFIRM_FILES {
        DiscardAllDialog::open(model.clone(), files, window, cx);
        return None;
    }
    let read = model.read(cx);
    let (Some(repository), Some(snapshot)) = (read.repository().cloned(), read.snapshot()) else {
        return None;
    };
    let paths: Vec<PathBuf> = snapshot
        .status
        .entries
        .iter()
        .map(|entry| repository.work_dir().join(OsStr::from_bytes(&entry.path)))
        .collect();
    let size = cx.background_spawn(async move { content_size(&paths) });
    let model = model.clone();
    let window = window.window_handle();
    Some(cx.spawn(async move |cx| {
        let bytes = size.await;
        // The window may have closed meanwhile; then there is nothing to discard from.
        let _ = window.update(cx, |_, window, cx| {
            if bytes > CONFIRM_BYTES {
                DiscardAllDialog::open(model, files, window, cx);
            } else {
                staging::discard(&model, Discard::All, "Discarded all changes", cx);
            }
        });
    }))
}

/// The bytes the regular files at `paths` hold (missing files and directories count 0).
fn content_size(paths: &[PathBuf]) -> u64 {
    paths
        .iter()
        .filter_map(|path| std::fs::symlink_metadata(path).ok())
        .filter(std::fs::Metadata::is_file)
        .map(|metadata| metadata.len())
        .sum()
}

/// The question: "Discard all changes?" with the file count, Cancel and Discard.
pub(crate) struct DiscardAllDialog {
    focus_handle: FocusHandle,
    model: Entity<RepositoryModel>,
    files: usize,
}

impl DiscardAllDialog {
    fn open(model: Entity<RepositoryModel>, files: usize, window: &mut Window, cx: &mut App) {
        Shell::open_dialog(window, cx, |_, cx| DiscardAllDialog {
            focus_handle: cx.focus_handle(),
            model,
            files,
        });
    }

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        close_dialog(window, cx);
        staging::discard(&self.model, Discard::All, "Discarded all changes", cx);
    }

    #[expect(
        clippy::unused_self,
        reason = "the dialog's cancel handler takes the view"
    )]
    fn cancel(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        close_dialog(window, cx);
    }
}

impl std::fmt::Debug for DiscardAllDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DiscardAllDialog")
            .field("files", &self.files)
            .finish_non_exhaustive()
    }
}

impl Focusable for DiscardAllDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for DiscardAllDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let files = staging::files(self.files);
        Dialog::new("discard-all", "Discard all changes?")
            .on_confirm(dialog_handler(cx, Self::confirm))
            .on_cancel(dialog_handler(cx, Self::cancel))
            .child(
                div()
                    .track_focus(&self.focus_handle)
                    .debug_selector(|| "discard-all-dialog".into())
                    .type_style(theme.typography.md())
                    .text_color(theme.colors.text_secondary)
                    .child(format!(
                        "This puts {files} back as they were in the last commit and deletes \
                         untracked files. You can undo this."
                    )),
            )
            .footer(
                Button::new("discard-all-cancel", "Cancel")
                    .ghost()
                    .on_click(cx.listener(|this, _, window, cx| this.cancel(window, cx))),
            )
            .footer(
                Button::new("discard-all-confirm", format!("Discard {files}"))
                    .danger()
                    .on_click(cx.listener(|this, _, window, cx| this.confirm(window, cx))),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_counts_regular_files_only() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a"), vec![0u8; 300]).unwrap();
        std::fs::write(dir.path().join("b"), vec![0u8; 20]).unwrap();
        std::fs::create_dir(dir.path().join("d")).unwrap();
        let paths = ["a", "b", "d", "missing"].map(|name| dir.path().join(name));
        assert_eq!(content_size(&paths), 320);
    }
}
