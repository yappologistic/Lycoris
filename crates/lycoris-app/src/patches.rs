//! Writing other commits' work into the working tree, and commits out as patch files:
//! restoring one file from a commit and patch files.
//!
//! Every entry point (the diff pane's menu, the Changes file menu, History's menu, the
//! palette) goes through the functions here, so each write is one [`Job`] on the
//! repository's queue, recorded in the oplog and offered for undo the same way wherever it
//! started:
//!
//! - [`restore_file`]: `git restore --source=<commit> --staged --worktree -- <path>`,
//!   recorded as [`OpKind::RestoreFile`] (undone by writing the captured paths back).
//!   "Restore from commit…" picks the commit from the file's history ([`restore_picker`]).
//! - **Save as patch… / Copy as patch** ([`export`]): History's selected commits through
//!   `git format-patch --stdout`, off the UI thread; the file or the clipboard is written
//!   when it is done.
//! - **Apply patch…** ([`apply`]): a file chosen in the file chooser, previewed (its commits
//!   and files with line counts, `git apply --numstat`) before anything is written, then
//!   applied as one Job recorded as [`OpKind::ApplyPatch`]: a mailbox with
//!   `git am --3way` (a conflict stops in the operation banner, Abort returns to the old
//!   `HEAD`), a plain diff with `git apply --index --3way`.
//!
//! Patch actions are global: they act on the active repository, and the History ones on its
//! selected commits, so the menu entry, the palette command and a key run the same code.

mod apply;
mod export;
pub(crate) mod restore_picker;

use bstr::{BStr, BString, ByteSlice as _};
use gpui::{App, Entity, Global, Task, actions};
use lycoris_git::{CaptureScope, Oid, OpKind, RestoreOutcome};
use lycoris_state::{Job, NewNotice, RepositoryModel};

use crate::commands::{Category, Command, CommandRegistry};
use crate::navigation::in_main_window;
use crate::screens::history::HistoryScreen;
use crate::{AppState, Screen, notices};

actions!(
    patches,
    [
        /// Writes History's selected commits to a patch file chosen in a save dialog.
        SaveAsPatch,
        /// Copies History's selected commits to the clipboard as one patch.
        CopyAsPatch,
        /// Asks for a patch file, previews it and applies it to the active repository.
        ApplyPatch,
        /// Restores the file History's diff shows as the selected commit has it.
        RestoreShownFile,
    ]
);

/// The palette's and the menus' name for [`SaveAsPatch`].
pub(crate) const SAVE_AS_PATCH: &str = "Save as patch…";
/// The palette's and the menus' name for [`CopyAsPatch`].
pub(crate) const COPY_AS_PATCH: &str = "Copy as patch";
/// The palette's and the menus' name for [`ApplyPatch`].
pub(crate) const APPLY_PATCH: &str = "Apply patch…";
/// The Changes file menu's name for [`restore_picker`].
pub(crate) const RESTORE_FROM_COMMIT: &str = "Restore from commit…";
/// History's name for [`RestoreShownFile`].
pub(crate) const RESTORE_SHOWN_FILE: &str = "Restore file from this commit";

/// The latest export and the latest apply; a new one replaces (and so cancels) the one
/// before. Restores are not here: each reports by itself ([`restore_file`]).
#[derive(Default)]
struct Running {
    export: Option<Task<()>>,
    apply: Option<Task<()>>,
}

impl Global for Running {}

/// Registers the patch actions and their palette commands.
pub(crate) fn init(cx: &mut App) {
    cx.set_global(Running::default());
    cx.on_action(|_: &CopyAsPatch, cx| {
        if let Some((model, commits)) = history_selection(cx) {
            let task = export::copy_as_patch(&model, commits, cx);
            cx.global_mut::<Running>().export = Some(task);
        }
    });
    cx.on_action(|_: &SaveAsPatch, cx| {
        if let Some((model, commits)) = history_selection(cx) {
            let task = export::save_as_patch(&model, commits, cx);
            cx.global_mut::<Running>().export = Some(task);
        }
    });
    cx.on_action(|_: &ApplyPatch, cx| {
        if let Some(model) = crate::operations::active_model(cx) {
            let task = apply::choose_and_preview(model, cx);
            cx.global_mut::<Running>().apply = Some(task);
        }
    });
    cx.on_action(|_: &RestoreShownFile, cx| restore_shown_file(cx));
    let commands = [
        Command::new(SaveAsPatch, SAVE_AS_PATCH, Category::History).synonyms(&[
            "format-patch",
            "export patch",
            "patch file",
        ]),
        Command::new(CopyAsPatch, COPY_AS_PATCH, Category::History).synonyms(&[
            "format-patch",
            "copy patch",
            "mailbox",
        ]),
        Command::new(ApplyPatch, APPLY_PATCH, Category::Changes).synonyms(&[
            "git am",
            "git apply",
            "import patch",
            "mailbox",
        ]),
        Command::new(RestoreShownFile, RESTORE_SHOWN_FILE, Category::History).synonyms(&[
            "restore file",
            "checkout file from commit",
            "revert file",
        ]),
    ];
    for command in commands {
        CommandRegistry::register(command, cx);
    }
}

/// Shows the Apply patch preview for the patch file at `path` in the active repository,
/// as "Apply patch…" does once a file is chosen. Nothing is written until the preview's
/// Apply; a file that isn't a patch gets a notice instead.
pub fn preview_patch_file(path: std::path::PathBuf, cx: &mut App) {
    let Some(model) = crate::operations::active_model(cx) else {
        return;
    };
    let Some(repository) = model.read(cx).repository().cloned() else {
        return;
    };
    let task = apply::preview(model, repository, path, cx);
    cx.global_mut::<Running>().apply = Some(task);
}

/// The active repository and History's selected commits, newest first. Without a
/// selection, says so in a notice and returns `None`.
fn history_selection(cx: &mut App) -> Option<(Entity<RepositoryModel>, Vec<Oid>)> {
    let model = crate::operations::active_model(cx)?;
    let commits =
        history(cx).map_or_else(Vec::new, |history| history.read(cx).selected_commits(cx));
    if commits.is_empty() {
        notices::post(
            NewNotice::info("Select commits in History to make a patch of them"),
            cx,
        );
        return None;
    }
    Some((model, commits))
}

/// History's screen, once it has been shown.
fn history(cx: &App) -> Option<Entity<HistoryScreen>> {
    AppState::global(cx)
        .shell()?
        .read(cx)
        .screen_view(Screen::History)?
        .downcast::<HistoryScreen>()
        .ok()
}

/// History's "Restore file from this commit": the file its diff shows, as the selected
/// commit has it.
fn restore_shown_file(cx: &mut App) {
    let Some(history) = history(cx) else {
        return;
    };
    let pane = history.read(cx).diff_pane(cx);
    if !pane.read(cx).can_restore_version(cx) {
        notices::post(
            NewNotice::info("Select a file of one commit in History to restore it"),
            cx,
        );
        return;
    }
    pane.update(cx, crate::DiffPane::restore_version);
}

/// The last segment of `path`, as notices name a file.
pub(crate) fn file_name(path: &BStr) -> String {
    let name = path.rsplit_str("/").next().unwrap_or(path);
    name.to_str_lossy().into_owned()
}

/// Writes `path` as it is in `commit` to the index and the working tree (a file the commit
/// lacks is left alone and said so), and posts the outcome, with Undo on success.
///
/// The report is not a task to keep: a restore is queued the moment it is asked for and
/// nothing takes it back, so every restore says how it ended. A second restore started
/// before the first reported (another file, another entry point) leaves the first one's
/// Undo notice alone.
pub(crate) fn restore_file(
    model: &Entity<RepositoryModel>,
    commit: Oid,
    path: BString,
    cx: &mut App,
) {
    let repo = model.read(cx).id;
    let name = file_name(path.as_bstr());
    let short = commit.short(7);
    let scope = CaptureScope::restore_file(path.clone());
    let job = Job::local(format!("Restoring {name} from {short}"), move |job| {
        job.repository().restore_path(commit, path.as_bstr())
    })
    .destructive(OpKind::RestoreFile, scope);
    let task = model.update(cx, |model, cx| model.enqueue(job, cx));
    cx.spawn(async move |cx| {
        // Failures to run git at all are posted by the queue.
        let Ok(outcome) = task.await else {
            return;
        };
        let notice = match outcome.value {
            RestoreOutcome::Restored => {
                let notice = NewNotice::success(format!("Restored {name} from {short}"));
                match outcome.oplog {
                    Some(entry) => notice.undo(entry),
                    None => notice,
                }
            }
            RestoreOutcome::NotInCommit => {
                NewNotice::info(format!("{name} isn't in {short}; nothing was restored"))
            }
        };
        cx.update(|cx| notices::post(notice.scope(repo), cx));
    })
    .detach();
}

/// Runs `f` on the main window (dialogs open there).
fn on_main_window(f: impl FnOnce(&mut gpui::Window, &mut App) + 'static, cx: &mut App) {
    in_main_window(cx, f);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notices_name_a_file_by_its_last_segment() {
        assert_eq!(file_name(BStr::new("src/ui/main.rs")), "main.rs");
        assert_eq!(file_name(BStr::new("README.md")), "README.md");
    }
}
