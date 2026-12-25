//! Repositories: adding, cloning, creating, publishing, switching and removing them,
//! and the gate repository screens
//! put around their content.
//!
//! # Pieces
//!
//! - [`RepositoryGate`]: what a repository screen shows while the active repository is
//!   missing, untrusted, failed or opening for the first time.
//! - The title bar's [`RepositorySwitcher`] (in
//!   [`TitlebarSlot::RepositorySwitcher`](crate::TitlebarSlot::RepositorySwitcher)): the
//!   switcher (Ctrl+T) once a repository is listed, "Add repository" before that. It lists
//!   every repository grouped by owner, filters as you type, and has a context menu per row.
//!   Repositories can be pinned to a group on top and put in any order by drag or
//!   Alt+↑/↓, and given an alias shown instead of the folder name. While the list is empty the
//!   status bar shows the account and git version.
//! - Dialogs: clone (Ctrl+Shift+O; your GitHub repositories or a URL, a branch and whether
//!   to include submodules, with progress and Cancel), create (Ctrl+N; `git init`, starter files, optionally published), publish
//!   ([`PublishRepository`]), and "not a git repository, create one here?".
//! - Add (Ctrl+O, or folders dropped anywhere on the window), Locate… for a missing folder,
//!   Remove (Ctrl+Backspace; files untouched, Undo in the toast), Open on GitHub
//!   (Ctrl+Shift+G).
//! - New repository from a template ([`template_dialog`]): created on GitHub from
//!   one of your template repositories, then cloned through the usual clone path.
//! - Scan a folder ([`scan`]): every repository under a chosen folder, streamed
//!   into a checklist, added in one go.
//! - Repository settings ([`settings`]: remotes, identity, account and editor,
//!   submodules), from the palette and the switcher's context menu, and the
//!   out-of-date-submodules banner ([`submodules`]).
//! - A clone reports to the task centre as an external task, so the status bar's
//!   background-work indicator shows it and the task popover can cancel or retry it.
//!
//! # Where new repositories go
//!
//! Clones and new repositories go into the clone folder (`git.clone_folder`, first `~/Desktop`),
//! which then remembers the last folder used.
//!
//! # Threading
//!
//! Opening, cloning, `git init` and file checks run on the background executor; GitHub
//! requests are the session client's futures. Views keep their running task in a field
//! (latest wins); one clone runs at a time, owned by the [`Clones`] entity so it
//! outlives its dialog.

mod actions;
mod add;
mod alias_dialog;
pub(crate) mod clone_dialog;
pub(crate) mod cloning;
mod create_dialog;
mod folders;
mod gate;
pub(crate) mod git_check;
mod not_a_repository;
// The typed-path fallback for the folder chooser.
mod path_dialog;
mod publish_dialog;
mod remove;
pub(crate) mod repo_list_view;
pub mod scan;
pub mod settings;
pub mod submodules;
mod switcher;
mod switcher_popover;
pub mod template_dialog;
pub mod template_picker;
mod templates;

use std::path::PathBuf;

use gpui::{App, Entity, EntityId, Window};
use lycoris_state::{NewNotice, Workspace, github_remote};

use crate::commands::{Availability, Category, Command, CommandRegistry};
use crate::shell::close_dialog;
use crate::{AppState, Shell, notices};

pub use actions::{
    AddLocal, Clone, Create, CreateFromTemplate, MoveRepositoryDown, MoveRepositoryUp,
    OpenOnGitHub, PublishRepository, Remove, ScanFolder, Settings, Switch,
};
pub use add::chosen_or_typed_folder;
pub use alias_dialog::AliasDialog;
pub use clone_dialog::{CloneDialog, Source as CloneSource};
pub use cloning::{CloneEvent, CloneFailure, CloneRequest, CloneRun, CloneState, Clones};
pub use create_dialog::CreateDialog;
pub use gate::RepositoryGate;
pub use not_a_repository::NotARepositoryDialog;
pub use path_dialog::{FolderPathDialog, NO_FOLDER};
pub use publish_dialog::PublishDialog;
pub use switcher::{RepositorySwitcher, main_switcher};
pub use switcher_popover::{SwitcherPopover, SwitcherRow};

pub(crate) use add::{add_dropped, add_path, folder_name};
pub(crate) use folders::{clone_folder, destination_in, home_dir, shown_path};

/// The names of the commands that add a repository. The palette, the application menu, the
/// switcher and first run all show these, so each command has one name everywhere and the
/// palette finds what the menus show (04 D). The ellipsis says a dialog asks for more.
pub(crate) mod names {
    /// [`Clone`](super::Clone).
    pub(crate) const CLONE: &str = "Clone repository…";
    /// [`AddLocal`](super::AddLocal).
    pub(crate) const ADD_LOCAL: &str = "Add local repository…";
    /// [`Create`](super::Create).
    pub(crate) const CREATE: &str = "New repository…";
}

/// Registers the actions, their palette commands, the Undo handler of the "Removed" toast,
/// and the title-bar and status-bar views of every main window.
pub(crate) fn init(cx: &mut App) {
    cx.on_action(|_: &Switch, cx| switcher::toggle(cx));
    cx.on_action(|_: &Create, cx| create_dialog::open(cx));
    cx.on_action(|_: &AddLocal, cx| add::add_local(cx));
    cx.on_action(|_: &Clone, cx| clone_dialog::open(cx));
    cx.on_action(|_: &Remove, cx| {
        if let Some(id) = active_id(cx) {
            remove::remove(id, cx);
        }
    });
    cx.on_action(|_: &OpenOnGitHub, cx| open_on_github(cx));
    cx.on_action(|_: &CreateFromTemplate, cx| template_dialog::open(cx));
    cx.on_action(|_: &ScanFolder, cx| scan::choose_and_scan(cx));
    cx.on_action(|_: &Settings, cx| {
        if let Some(id) = active_id(cx) {
            settings::open(id, cx);
        }
    });
    submodules::init(cx);
    cloning::init(cx);
    cx.on_action(|_: &PublishRepository, cx| publish_dialog::open(cx));

    let with_repository = || {
        Availability::When(std::rc::Rc::new(|_: &Window, cx: &App| {
            active_id(cx).is_some()
        }))
    };
    let on_github = Availability::When(std::rc::Rc::new(|_: &Window, cx: &App| {
        github_url(cx).is_some()
    }));
    let can_publish = Availability::When(std::rc::Rc::new(|_: &Window, cx: &App| {
        publish_dialog::can_publish(cx)
    }));
    for command in [
        Command::new(Switch, "Switch repository", Category::Repository)
            .synonyms(&["open repository", "repositories"])
            .available(Availability::Always),
        Command::new(Clone, names::CLONE, Category::Repository)
            .synonyms(&["download", "checkout"])
            .available(Availability::Always),
        Command::new(AddLocal, names::ADD_LOCAL, Category::Repository)
            .synonyms(&["open folder", "import"])
            .available(Availability::Always),
        Command::new(Create, names::CREATE, Category::Repository)
            .synonyms(&["init", "create repository"])
            .available(Availability::Always),
        Command::new(
            PublishRepository,
            "Publish repository",
            Category::Repository,
        )
        .synonyms(&["upload", "github", "create on github"])
        .available(can_publish),
        Command::new(
            OpenOnGitHub,
            "View repository on GitHub",
            Category::Repository,
        )
        .synonyms(&["browser", "web", "open on github"])
        .available(on_github),
        Command::new(
            CreateFromTemplate,
            "New repository from template…",
            Category::Repository,
        )
        .synonyms(&["template", "generate", "create from template"])
        .available(Availability::Always),
        Command::new(
            ScanFolder,
            "Scan folder for repositories…",
            Category::Repository,
        )
        .synonyms(&["find repositories", "import", "add many"])
        .available(Availability::Always),
        Command::new(Settings, "Repository settings…", Category::Repository)
            .synonyms(&["remotes", "identity", "submodules", "editor", "account"])
            .available(with_repository()),
        Command::new(Remove, "Remove repository from list", Category::Repository)
            .synonyms(&["close repository", "forget"])
            .available(with_repository()),
    ] {
        CommandRegistry::register(command, cx);
    }

    // Every main window gets the title-bar control.
    cx.observe_new(|shell: &mut Shell, window: Option<&mut Window>, cx| {
        if let Some(window) = window {
            switcher::install(shell, window, cx);
        }
    })
    .detach();
}

/// Adds the folder at `path` to the list and makes it active, as Add local… does with the
/// folder the user chose: a subfolder adds its repository (with a note), a folder that isn't a
/// repository offers to create one, a listed one is only activated.
pub fn add_folder(path: PathBuf, cx: &mut App) {
    add_path(path, cx);
}

/// The active repository's id.
fn active_id(cx: &App) -> Option<lycoris_store::RepoId> {
    let workspace = AppState::global(cx).workspace.read(cx);
    workspace.active(cx).map(|model| model.read(cx).id)
}

/// The web page of the active repository's GitHub remote.
fn github_url(cx: &App) -> Option<String> {
    let workspace: &Workspace = AppState::global(cx).workspace.read(cx);
    let snapshot = workspace.active(cx)?.read(cx).snapshot()?.clone();
    let remote = github_remote(&snapshot.remotes)?;
    Some(format!(
        "https://{}/{}/{}",
        remote.host, remote.owner, remote.name
    ))
}

/// Opens the active repository's page on GitHub, or says why there is none.
fn open_on_github(cx: &mut App) {
    if let Some(url) = github_url(cx) {
        crate::github_status::open_web(&url, cx);
        return;
    }
    if active_id(cx).is_some() {
        notices::post(
            NewNotice::info("This repository has no GitHub remote")
                .detail("Publish it to GitHub first, or add a remote that points there."),
            cx,
        );
    }
}

/// Whether the main window still shows `dialog`. Work a dialog starts (creating,
/// publishing) outlives it, because stopping half way could leave a repository created on
/// GitHub without its remote; when the work ends it reports to the dialog only while that
/// still shows, and with a notice otherwise.
pub(crate) fn is_showing(dialog: EntityId, cx: &App) -> bool {
    AppState::global(cx).shell().is_some_and(|shell| {
        shell
            .read(cx)
            .dialog()
            .is_some_and(|view| view.entity_id() == dialog)
    })
}

/// Closes `dialog` when the main window still shows it; a dialog the user opened since stays
/// open.
pub(crate) fn close_if_showing(dialog: EntityId, cx: &mut App) {
    if !is_showing(dialog, cx) {
        return;
    }
    let Some(handle) = AppState::global(cx).main_window() else {
        return;
    };
    // The window may have closed meanwhile; then there is nothing to close.
    let _ = handle.update(cx, |_, window, cx| close_dialog(window, cx));
}

/// Resolves to whether `model` opened: `true` once it is open, `false` when it ends up
/// missing, untrusted or failed. Starts opening it when it is idle.
pub(crate) fn opened(
    model: &Entity<lycoris_state::RepositoryModel>,
    cx: &mut App,
) -> gpui::Task<bool> {
    use lycoris_state::RepoState;
    fn settled(state: &RepoState) -> Option<bool> {
        match state {
            RepoState::Open => Some(true),
            RepoState::Missing | RepoState::Untrusted { .. } | RepoState::Failed { .. } => {
                Some(false)
            }
            RepoState::Idle | RepoState::Opening => None,
        }
    }
    if let Some(open) = settled(model.read(cx).state()) {
        return gpui::Task::ready(open);
    }
    model.update(cx, lycoris_state::RepositoryModel::load);
    let (sender, receiver) = futures::channel::oneshot::channel();
    let mut sender = Some(sender);
    let subscription = cx.observe(model, move |model, cx| {
        if let Some(open) = settled(model.read(cx).state())
            && let Some(sender) = sender.take()
        {
            // The receiver waits below for as long as the subscription lives.
            let _ = sender.send(open);
        }
    });
    cx.spawn(async move |_| {
        let open = receiver.await.unwrap_or(false);
        drop(subscription);
        open
    })
}
