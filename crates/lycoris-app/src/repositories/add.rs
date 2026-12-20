//! Adding a repository that is already on disk and pointing a missing one at its
//! new folder ("Locate…").
//!
//! Both ask for a folder with the desktop's folder chooser (the XDG portal; where the desktop
//! has none, a dialog takes the path as text: [`super::path_dialog`]), then hand it to
//! the workspace, which opens it off the UI thread. A folder inside a repository adds the top
//! level and says so; a folder that is not a repository offers to create one there; one that
//! is already listed just becomes active.
//!
//! Folders dropped anywhere on the window ([`add_dropped`]) are added the same way, each in
//! turn; a dropped file says to drop a folder instead.

use std::path::PathBuf;

use gpui::{App, AppContext as _, AsyncApp, PathPromptOptions, SharedString};
use lycoris_state::{AddError, Added, NewNotice};
use lycoris_store::RepoId;

use crate::AppState;
use crate::notices::post;

/// Asks for a folder and adds the repository in it.
pub(crate) fn add_local(cx: &mut App) {
    let chosen = cx.prompt_for_paths(folder_prompt("Add repository"));
    cx.spawn(async move |cx| {
        if let Some(path) = chosen_or_typed_folder(chosen.await, "Add repository", cx).await {
            cx.update(|cx| add_path(path, cx));
        }
    })
    .detach();
}

/// What a drop that holds no folder says.
pub(crate) const DROP_A_FOLDER: &str = "Drop a folder to add a repository";

/// Adds every folder among `paths` (dropped on the window), the last one ending up active.
/// Paths that are not folders are skipped, with a note when nothing else was dropped. Which
/// paths are folders is checked on the background executor.
pub(crate) fn add_dropped(paths: Vec<PathBuf>, cx: &mut App) {
    let checked = cx.background_spawn(async move {
        paths
            .into_iter()
            .partition::<Vec<PathBuf>, _>(|path| path.is_dir())
    });
    cx.spawn(async move |cx| {
        let (folders, others) = checked.await;
        cx.update(|cx| {
            if folders.is_empty() && !others.is_empty() {
                post(NewNotice::info(DROP_A_FOLDER), cx);
            }
            for folder in folders {
                add_path(folder, cx);
            }
        });
    })
    .detach();
}

/// Adds the repository containing `path` (a chosen or dropped folder) and makes it active.
pub(crate) fn add_path(path: PathBuf, cx: &mut App) {
    let workspace = AppState::global(cx).workspace.clone();
    let adding = workspace.update(cx, |workspace, cx| workspace.add(path, cx));
    cx.spawn(async move |cx| {
        let result = adding.await;
        cx.update(|cx| report_added(result, cx));
    })
    .detach();
}

/// Asks for the folder repository `id` moved to and points the list at it.
pub(crate) fn locate(id: RepoId, cx: &mut App) {
    let chosen = cx.prompt_for_paths(folder_prompt("Locate repository"));
    cx.spawn(async move |cx| {
        let Some(path) = chosen_or_typed_folder(chosen.await, "Locate repository", cx).await else {
            return;
        };
        let locating = cx.update(|cx| {
            let workspace = AppState::global(cx).workspace.clone();
            workspace.update(cx, |workspace, cx| workspace.locate(id, path, cx))
        });
        if let Err(error) = locating.await {
            cx.update(|cx| post(add_error_notice(&error, "Couldn't use that folder"), cx));
        }
    })
    .detach();
}

/// Tells the user what adding did, where it needs saying: the top level was added for a
/// subfolder, a folder that is not a repository may become one, and failures.
fn report_added(result: Result<Added, AddError>, cx: &mut App) {
    match result {
        Ok(added) if added.from_subfolder => {
            let name = AppState::global(cx)
                .workspace
                .read(cx)
                .repository(added.id, cx)
                .map_or_default(|model| model.read(cx).name().clone());
            post(
                NewNotice::info(format!(
                    "That folder is inside {name}; added the whole repository"
                )),
                cx,
            );
        }
        Ok(_) => {}
        Err(AddError::NotARepository { path }) => super::not_a_repository::open(path, cx),
        Err(error) => {
            post(add_error_notice(&error, "Couldn't add the repository"), cx);
        }
    }
}

/// The notice for a failed add or locate.
fn add_error_notice(error: &AddError, title: &'static str) -> NewNotice {
    match error {
        AddError::NotARepository { path } => {
            NewNotice::error(format!("{} isn't a git repository", folder_name(path)))
        }
        AddError::Bare { path } => NewNotice::error(format!(
            "{} is a bare repository; Lycoris needs one with a working folder",
            folder_name(path)
        )),
        AddError::Open(_) | AddError::Store(_) => NewNotice::error(title).caused_by(error),
    }
}

/// The last component of `path`, for messages.
pub(crate) fn folder_name(path: &std::path::Path) -> SharedString {
    path.file_name()
        .map_or_else(
            || path.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        )
        .into()
}

/// The folder chooser's options: one folder.
pub(crate) fn folder_prompt(title: &'static str) -> PathPromptOptions {
    PathPromptOptions {
        files: false,
        directories: true,
        multiple: false,
        prompt: Some(title.into()),
    }
}

/// The folder the chooser returned. A chooser that could not open is reported; a cancelled
/// one is not.
pub(crate) fn chosen_folder(
    answer: Result<anyhow::Result<Option<Vec<PathBuf>>>, futures::channel::oneshot::Canceled>,
    cx: &mut AsyncApp,
) -> Option<PathBuf> {
    match answer {
        Ok(Ok(Some(paths))) => paths.into_iter().next(),
        Ok(Ok(None)) | Err(_) => None,
        Ok(Err(error)) => {
            tracing::warn!(%error, "the folder chooser failed");
            cx.update(|cx| {
                post(
                    NewNotice::error("Couldn't open the folder chooser")
                        .detail(format!("{error:#}")),
                    cx,
                );
            });
            None
        }
    }
}

/// Like `chosen_folder`, but a chooser that could not open (no portal on this desktop)
/// asks for the path as text in a dialog titled `title` (`path_dialog`) instead of
/// reporting the failure. Only for flows with no other dialog open: the fallback replaces it.
pub async fn chosen_or_typed_folder(
    answer: Result<anyhow::Result<Option<Vec<PathBuf>>>, futures::channel::oneshot::Canceled>,
    title: &'static str,
    cx: &mut AsyncApp,
) -> Option<PathBuf> {
    let error = match answer {
        Ok(Err(error)) => error,
        answer => return chosen_folder(answer, cx),
    };
    tracing::warn!(%error, "the folder chooser failed; asking for the path as text");
    let typed = cx.update(|cx| {
        let (sender, typed) = futures::channel::oneshot::channel();
        let opened = crate::navigation::in_main_window(cx, move |window, cx| {
            let _ = sender.send(super::path_dialog::ask(title.into(), window, cx));
        });
        opened.then_some(typed)
    });
    let Some(typed) = typed else {
        // No window to ask in: report it as before.
        return chosen_folder(Ok(Err(error)), cx);
    };
    typed.await.ok()?.await.ok()
}
