//! Browsing a repository's files: the pieces of the
//! Code screen (`screens::code`) and the one way to open it on a place, [`OpenCode`].
//!
//! - `actions`: the `browse::*` actions.
//! - `tree`: the lazily read file tree as data.
//! - `viewer`: [`FileViewer`], one file of a commit (text, Markdown, images, binary notes).
//! - `overview`: [`Overview`], the README and the About column shown while no file is open.
//! - `search`: [`CodeSearch`], the search of a commit's text (`git grep`, streamed).
//! - `pick`: [`CodePicker`], the "Go to file" and "Switch revision" dialogs.
//! - `permalink`: the link `Ctrl+Alt+C` copies.
//! - `image_proxy`: the images on other hosts in a shown Markdown file, through GitHub's
//!   image proxy.
//!
//! # Opening a place
//!
//! [`OpenCode`] names a repository (by its working directory), a revision, a path and a
//! line. Its handler makes that repository the active one when it is not, shows the Code
//! screen and hands it the place; the screen carries it out as soon as the repository is
//! open, so the action works from a cold start (`lycoris <file>`) as well as from History's
//! "Browse files at this commit".
//!
//! The repository is found by its working directory as the workspace lists it. A path that
//! names the same directory another way (through a symbolic link, with `..` in it) is
//! resolved in the background and then found; a directory the workspace does not hold is
//! said in a toast, so the action never ends in silence.
//!
//! # Threading
//!
//! The handlers here run on the UI thread and only look up views and models; every read is
//! the screen's or the viewer's, in the background. Resolving a linked path touches the
//! disk, so it runs on the background executor; a newer [`OpenCode`] replaces it.

pub mod actions;
mod image_proxy;
pub mod overview;
mod permalink;
pub mod pick;
pub mod search;
pub(crate) mod tree;
pub mod viewer;

use std::path::PathBuf;
use std::rc::Rc;

use gpui::{App, AppContext as _, Global, Task};
use lycoris_state::NewNotice;
use lycoris_store::RepoId;

pub use actions::OpenCode;
pub use overview::{Overview, ReadmeState};
pub(crate) use permalink::tree_link;
pub use pick::{CodePicker, PickKind};
pub use search::{CodeSearch, SearchState};
pub use viewer::{Bar, FileContent, FileViewer};

use crate::commands::{Availability, Category, Command, CommandRegistry};
use crate::navigation::in_main_window;
use crate::screens::code::CodeScreen;
use crate::screens::history::HistoryScreen;
use crate::{AppState, Screen};

/// The History menu's and the palette's name for [`actions::BrowseCommit`].
pub(crate) const BROWSE_COMMIT: &str = "Browse files at this commit";

/// Characters of a short commit id, as the Code screen writes one.
pub(crate) const SHORT_ID: usize = 7;

/// Registers the browse actions that work from anywhere and the palette commands.
pub(crate) fn init(cx: &mut App) {
    cx.on_action(|_: &actions::Show, cx| {
        crate::navigate(Screen::Code, cx);
    });
    cx.on_action(|action: &OpenCode, cx| {
        let action = action.clone();
        in_main_window(cx, move |window, cx| open_code(&action, window, cx));
    });
    // History's "Browse files at this commit": the selected commit's tree.
    cx.on_action(|_: &actions::BrowseCommit, cx| {
        in_main_window(cx, |_, cx| browse_selected_commit(cx));
    });
    // The Code screen's own commands: they show the screen first, so they work from the
    // palette on any screen.
    cx.on_action(|_: &actions::GoToFile, cx| {
        on_code_screen(cx, CodeScreen::go_to_file);
    });
    cx.on_action(|_: &actions::SearchCode, cx| {
        on_code_screen(cx, CodeScreen::search_code);
    });
    cx.on_action(|_: &actions::PickRevision, cx| {
        on_code_screen(cx, CodeScreen::pick_revision);
    });
    cx.on_action(|_: &actions::ShowOverview, cx| {
        on_code_screen(cx, CodeScreen::show_overview);
    });
    let has_repository = Availability::When(Rc::new(|_, cx| {
        AppState::global(cx).workspace.read(cx).active(cx).is_some()
    }));
    let commands = [
        Command::new(actions::Show, "Show code", Category::View)
            .synonyms(&["files", "browse", "tree", "source", "readme"])
            .available(has_repository.clone()),
        Command::new(actions::GoToFile, "Go to file…", Category::View)
            .synonyms(&["open file", "find file", "browse file"])
            .available(has_repository.clone()),
        Command::new(actions::SearchCode, "Search code…", Category::View)
            .synonyms(&["grep", "find in files", "search files", "search text"])
            .available(has_repository.clone()),
        Command::new(
            actions::PickRevision,
            "Browse another branch, tag or commit…",
            Category::View,
        )
        .synonyms(&["switch revision", "files at tag", "files at branch", "ref"])
        .available(has_repository.clone()),
        Command::new(
            actions::ShowOverview,
            "Show README and About",
            Category::View,
        )
        .synonyms(&["overview", "readme", "about", "repository home"])
        .available(has_repository.clone()),
        // Offered where the keyboard is in a view that handles them: the Code screen, with a
        // file open for the first two.
        Command::new(actions::Find, "Find in file", Category::View)
            .synonyms(&["search in file", "find text"])
            .available(Availability::InFocus),
        Command::new(actions::GoToLine, "Go to line…", Category::View)
            .synonyms(&["jump to line", "line number"])
            .available(Availability::InFocus),
        Command::new(actions::OpenOnGitHub, "Open file on GitHub", Category::View)
            .synonyms(&["browser", "web", "view file on github", "tree on github"])
            .available(Availability::InFocus),
        Command::new(actions::BrowseCommit, BROWSE_COMMIT, Category::History)
            .synonyms(&["files at commit", "tree at commit", "browse commit"])
            .available(has_repository),
    ];
    for command in commands {
        CommandRegistry::register(command, cx);
    }
}

/// Whether code draws its font's ligatures (the `appearance.ligatures` setting, off by
/// default): one answer for the file viewer and the search results.
pub(crate) fn code_ligatures(cx: &App) -> bool {
    AppState::global(cx)
        .settings
        .read(cx)
        .settings()
        .appearance
        .ligatures
}

/// Shows the Code screen and runs `f` on it.
fn on_code_screen(
    cx: &mut App,
    f: impl FnOnce(&mut CodeScreen, &mut gpui::Window, &mut gpui::Context<'_, CodeScreen>) + 'static,
) {
    in_main_window(cx, move |window, cx| {
        let Some(shell) = AppState::global(cx).shell() else {
            return;
        };
        let view = shell.update(cx, |shell, cx| {
            shell.navigate(Screen::Code, window, cx);
            (shell.screen() == Screen::Code)
                .then(|| shell.screen_view(Screen::Code))
                .flatten()
        });
        if let Some(screen) = view.and_then(|view| view.downcast::<CodeScreen>().ok()) {
            screen.update(cx, |screen, cx| f(screen, window, cx));
        }
    });
}

/// The lookup of an [`OpenCode`] whose path is not listed as written (module docs): the
/// latest one, so an older lookup never opens its place over a newer request.
#[derive(Default)]
struct LinkedOpen(Option<Task<()>>);

impl Global for LinkedOpen {}

/// Shows the Code screen on the place `action` names (module docs). A repository the
/// workspace lists under another spelling of the same directory is found in the
/// background; one it does not hold is said in a toast.
fn open_code(action: &OpenCode, window: &mut gpui::Window, cx: &mut App) {
    let listed: Vec<(RepoId, PathBuf)> = AppState::global(cx)
        .workspace
        .read(cx)
        .repositories()
        .iter()
        .map(|model| {
            let model = model.read(cx);
            (model.id, model.path().to_owned())
        })
        .collect();
    if let Some((id, _)) = listed.iter().find(|(_, path)| *path == action.repo_path) {
        // A newer request wins over a lookup still on its way.
        cx.default_global::<LinkedOpen>().0 = None;
        show_place(*id, action, window, cx);
        return;
    }
    // Not listed as written: the same directory may be listed through a symbolic link (or
    // the other way round). Resolving both sides reads the disk, so not on this thread.
    let asked = action.repo_path.clone();
    let resolving = cx.background_spawn(async move {
        let wanted = std::fs::canonicalize(&asked).ok()?;
        listed
            .into_iter()
            .find(|(_, path)| std::fs::canonicalize(path).is_ok_and(|real| real == wanted))
    });
    let action = action.clone();
    let lookup = cx.spawn(async move |cx| {
        let found = resolving.await;
        cx.update(|cx| {
            in_main_window(cx, move |window, cx| {
                let Some((id, path)) = found else {
                    tracing::debug!("OpenCode for a repository the workspace does not hold");
                    crate::notices::post(
                        NewNotice::warning(format!(
                            "{} isn't one of your repositories",
                            action.repo_path.display()
                        ))
                        .detail("Add the repository first, then open the file again."),
                        cx,
                    );
                    return;
                };
                // The screen waits for the repository under the path it is listed by.
                let action = OpenCode {
                    repo_path: path,
                    ..action
                };
                show_place(id, &action, window, cx);
            });
        });
    });
    cx.default_global::<LinkedOpen>().0 = Some(lookup);
}

/// Makes repository `id` the active one, shows the Code screen and hands it `action`'s
/// place.
fn show_place(id: RepoId, action: &OpenCode, window: &mut gpui::Window, cx: &mut App) {
    let state = AppState::global(cx);
    let workspace = state.workspace.clone();
    let Some(shell) = state.shell() else {
        return;
    };
    let active = workspace.read(cx).active(cx).map(|model| model.read(cx).id);
    if active != Some(id) {
        workspace.update(cx, |workspace, cx| workspace.activate(id, cx));
    }
    let view = shell.update(cx, |shell, cx| {
        shell.navigate(Screen::Code, window, cx);
        (shell.screen() == Screen::Code)
            .then(|| shell.screen_view(Screen::Code))
            .flatten()
    });
    if let Some(screen) = view.and_then(|view| view.downcast::<CodeScreen>().ok()) {
        screen.update(cx, |screen, cx| screen.open(action, window, cx));
    }
}

/// Sends [`OpenCode`] for the commit selected in History, at the root of its tree.
fn browse_selected_commit(cx: &mut App) {
    let state = AppState::global(cx);
    let Some(shell) = state.shell() else {
        return;
    };
    let Some(repo_path) = state
        .workspace
        .read(cx)
        .active(cx)
        .map(|model| model.read(cx).path().to_owned())
    else {
        return;
    };
    let commit = shell
        .read(cx)
        .screen_view(Screen::History)
        .and_then(|view| view.downcast::<HistoryScreen>().ok())
        .and_then(|history| history.read(cx).selected_commits(cx).first().copied());
    let Some(commit) = commit else {
        crate::notices::post(
            NewNotice::info("Select a commit in History to browse its files"),
            cx,
        );
        return;
    };
    cx.dispatch_action(&OpenCode {
        repo_path,
        rev: Some(commit.to_string()),
        path: bstr::BString::default(),
        line: None,
    });
}

/// `bytes` as a size a person reads ("6.1 KB", "12 MB"), in powers of 1024 like a file
/// manager.
pub(crate) fn size_text(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} {}", if bytes == 1 { "byte" } else { "bytes" });
    }
    // Tenths of the unit, in integers: no float rounding surprises at the boundaries.
    let mut tenths = bytes.saturating_mul(10) / 1024;
    let mut unit = 0;
    while tenths >= 10_240 && unit + 1 < UNITS.len() {
        tenths /= 1024;
        unit += 1;
    }
    let label = UNITS.get(unit).copied().unwrap_or("TB");
    if tenths >= 1000 || tenths.is_multiple_of(10) {
        format!("{} {label}", tenths / 10)
    } else {
        format!("{}.{} {label}", tenths / 10, tenths % 10)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_read_in_the_largest_unit_with_one_decimal_at_most() {
        assert_eq!(size_text(0), "0 bytes");
        assert_eq!(size_text(1), "1 byte");
        assert_eq!(size_text(1023), "1023 bytes");
        assert_eq!(size_text(1024), "1 KB");
        assert_eq!(size_text(6_246), "6 KB");
        assert_eq!(size_text(6_300), "6.1 KB");
        assert_eq!(size_text(5 * 1024 * 1024), "5 MB");
        assert_eq!(size_text(12_900_000), "12.3 MB");
        assert_eq!(size_text(3 * 1024 * 1024 * 1024), "3 GB");
        assert_eq!(size_text(200 * 1024 * 1024), "200 MB");
    }
}
