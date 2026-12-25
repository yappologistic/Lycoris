//! Removing a repository from the list: immediate, files untouched, with an Undo
//! toast that brings it back as it was.
//!
//! The toast is the undo feature's ([`crate::undo::post_with_undo`]), so it follows the same
//! rules as every other undo offer: one at a time, and its Undo works only while it shows.
//!
//! "Move to trash…" goes further: after a confirmation it moves the folder itself to the
//! freedesktop trash (`$XDG_DATA_HOME/Trash`, next to the app's data directory) and then
//! removes it from the list. There is no Undo toast; the file manager's trash restores it.
//! While Lycoris runs a job that changes the repository or a listed worktree of it, the folder
//! stays and a notice says why. Commands run in it by others, a terminal for one, are not seen.

use futures::channel::oneshot;
use gpui::{App, Window};
use lycoris_state::{NewNotice, TaskScope};
use lycoris_store::RepoId;

use crate::AppState;
use crate::operations::dialog::ConfirmDialog;

/// What "Move to trash…" warns about before the folder goes.
const TRASH_BODY: &str = "The whole folder goes to the trash, uncommitted changes and stashes \
                          included. You can restore it from the trash.";

/// Removes repository `id` from the list and offers to undo it. The folder is not touched.
///
/// What Lycoris keeps for the repository (its undo history, name, account, pins and commit
/// draft) is deleted only once the toast is gone, so Undo brings all of it back.
pub(crate) fn remove(id: RepoId, cx: &mut App) {
    let state = AppState::global(cx);
    let (workspace, notices) = (state.workspace.clone(), state.notices.clone());
    let Some(name) = workspace
        .read(cx)
        .repository(id, cx)
        .map(|model| model.read(cx).name().clone())
    else {
        return;
    };
    let Some(removal) = workspace.update(cx, |workspace, cx| workspace.put_aside(id, cx)) else {
        return;
    };
    // The toast owns the sender: gone with it, there is nothing left to undo.
    let (undo, undone) = oneshot::channel();
    crate::undo::post_with_undo(
        NewNotice::info(format!("Removed {name} from the list")),
        move |_, _| {
            let _ = undo.send(());
        },
        cx,
    );
    cx.spawn(async move |cx| {
        if undone.await.is_ok() {
            workspace.update(cx, |workspace, cx| workspace.bring_back(removal, cx));
            return;
        }
        let removing = workspace.update(cx, |workspace, cx| workspace.forget(removal, cx));
        if let Err(error) = removing.await {
            notices.update(cx, |notices, cx| {
                notices.post(
                    NewNotice::error("Couldn't save the repository list").caused_by(&error),
                    cx,
                );
            });
        }
    })
    .detach();
}

/// Whether "Move to trash…" can work: the trash sits next to the app's data directory, so
/// without the user's directories there is none.
pub(crate) fn can_trash(cx: &App) -> bool {
    trash_root(cx).is_some()
}

fn trash_root(cx: &App) -> Option<std::path::PathBuf> {
    let paths = AppState::global(cx).paths.as_ref()?;
    Some(paths.data.parent()?.join("Trash"))
}

/// Asks before moving repository `id`'s folder to the trash.
pub(crate) fn confirm_trash(id: RepoId, window: &mut Window, cx: &mut App) {
    let state = AppState::global(cx);
    let Some(name) = state
        .workspace
        .read(cx)
        .repository(id, cx)
        .map(|model| model.read(cx).name().clone())
    else {
        return;
    };
    ConfirmDialog::open(
        format!("Move {name} to the trash?"),
        TRASH_BODY,
        "Move to trash",
        move |_, cx| trash(id, cx),
        window,
        cx,
    );
}

/// Moves repository `id`'s folder to the trash, then removes it from the list.
fn trash(id: RepoId, cx: &mut App) {
    let state = AppState::global(cx);
    let (workspace, notices) = (state.workspace.clone(), state.notices.clone());
    let Some((name, path)) = workspace.read(cx).repository(id, cx).map(|model| {
        let model = model.read(cx);
        (model.name().clone(), model.path().to_owned())
    }) else {
        return;
    };
    let Some(root) = trash_root(cx) else {
        return;
    };
    // Moved from under a commit, a push or a rebase, the repository would stop half way. A
    // linked worktree keeps its git data in the main repository's folder.
    let list = workspace.read(cx);
    let running = state
        .tasks
        .read(cx)
        .writing()
        .find(|task| match task.repo {
            TaskScope::Repository(repo) => repo == id || list.main_worktree(repo, cx) == Some(id),
            TaskScope::App => false,
        })
        .map(|task| task.label.clone());
    if let Some(running) = running {
        crate::notices::post(
            NewNotice::warning(format!("{name} was not moved to the trash")).detail(format!(
                "Lycoris is still working in it: {running}. Try again once that is done."
            )),
            cx,
        );
        return;
    }
    let now = chrono::Local::now().naive_local();
    let moving = cx
        .background_executor()
        .spawn(async move { lycoris_state::move_to_trash(&path, &root, now) });
    cx.spawn(async move |cx| {
        if let Err(error) = moving.await {
            notices.update(cx, |notices, cx| {
                notices.post(
                    NewNotice::error(format!("Couldn't move {name} to the trash"))
                        .caused_by(&error),
                    cx,
                );
            });
            return;
        }
        let removing = workspace.update(cx, |workspace, cx| workspace.remove(id, cx));
        notices.update(cx, |notices, cx| {
            notices.post(NewNotice::info(format!("Moved {name} to the trash")), cx);
        });
        if let Err(error) = removing.await {
            notices.update(cx, |notices, cx| {
                notices.post(
                    NewNotice::error("Couldn't save the repository list").caused_by(&error),
                    cx,
                );
            });
        }
    })
    .detach();
}
