//! Opening things in other programs: the editor, a terminal, the
//! file manager and the desktop's default application for a file.
//!
//! Features call [`open_in_editor`], [`open_terminal`], [`reveal_in_file_manager`] and
//! [`open_with_default_app`] (the changes list's file menu, a conflict's "Open in editor");
//! the actions in `actions` apply the first three to the active repository's folder
//! (Ctrl+Shift+A, ``Ctrl+` ``, Ctrl+Shift+F). [`editors`] and [`terminals`] list the known
//! programs and which of them are installed, for the Settings pickers.
//!
//! # Which program
//!
//! `integrations.editor` and `integrations.terminal` name a known program (Zed, VS Code,
//! Ptyxis, Konsole, …), hold a command template with `{path}`, `{line}` and `{dir}`, or are
//! empty, which means the first known program installed. Programs are looked up on `PATH` at
//! each launch, so installing one takes effect at once. Terminal editors (Neovim, Helix) run
//! inside the chosen terminal. The file manager is asked over D-Bus to show the item selected
//! (`org.freedesktop.FileManager1`); without it the folder opens with the desktop's default
//! application.
//!
//! # The default application
//!
//! [`open_with_default_app`] runs `xdg-open <path>` (freedesktop xdg-utils), which hands the
//! file to the desktop's own opener (`gio open`, `kde-open`, …) and, inside a sandbox, to the
//! `org.freedesktop.portal.OpenURI` portal. The portal is not called directly: its `OpenURI`
//! method refuses `file://` URIs, and its `OpenFile` method takes a file descriptor, which a
//! D-Bus command-line client cannot pass.
//!
//! A file the desktop may run or interpret rather than show (an execute bit, a script, any
//! type but plain text, data, images, audio, video and PDF; `launcher::runs_when_opened`) is
//! opened only after the user confirms: a repository's files are anyone's,
//! and some desktops run such a file when it is opened.
//!
//! # Failure
//!
//! A launch that fails posts one error toast with the command or the reason, and the returned
//! task resolves to the same error; callers usually detach it.
//!
//! # Threading
//!
//! The lookup and the launch run on the background executor; the functions return at once.

mod actions;
mod catalog;
mod launcher;

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::{App, AppContext as _, AsyncApp, Task};
use lycoris_state::NewNotice;

use crate::AppState;
use crate::commands::{Availability, Category, Command, CommandRegistry};
use crate::operations::dialog::ConfirmDialog;
use launcher::{Choices, Installed, Launch};

pub use actions::{OpenInEditor, OpenInTerminal, RevealInFileManager};
pub use launcher::LaunchError;

/// One program of the catalog, as [`editors`] and [`terminals`] list it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Program {
    /// The value that names it in `integrations.editor` or `integrations.terminal`.
    pub id: &'static str,
    /// Its name as the user knows it: "Visual Studio Code".
    pub name: &'static str,
    /// Whether one of its programs is on `PATH` now.
    pub installed: bool,
    /// An editor that runs inside the chosen terminal (Neovim, Helix); always `false` for
    /// terminals.
    pub runs_in_terminal: bool,
}

/// Every known editor in order of preference, each marked installed or not. An empty
/// `integrations.editor` uses the first installed one. Looks programs up on the background
/// executor; a failed lookup lists them all as not installed.
pub fn editors(cx: &mut App) -> Task<Vec<Program>> {
    let installed = detect(cx);
    cx.background_spawn(async move {
        let installed = installed.await;
        catalog::EDITORS
            .iter()
            .map(|editor| Program {
                id: editor.id,
                name: editor.name,
                installed: installed.any(editor.programs),
                runs_in_terminal: editor.in_terminal,
            })
            .collect()
    })
}

/// Every known terminal in order of preference, each marked installed or not, like
/// [`editors`].
pub fn terminals(cx: &mut App) -> Task<Vec<Program>> {
    let installed = detect(cx);
    cx.background_spawn(async move {
        let installed = installed.await;
        catalog::TERMINALS
            .iter()
            .map(|terminal| Program {
                id: terminal.id,
                name: terminal.name,
                installed: installed.any(terminal.programs),
                runs_in_terminal: false,
            })
            .collect()
    })
}

/// Looks up every known program on the background executor.
fn detect(cx: &mut App) -> Task<Installed> {
    let choices = choices(cx);
    cx.background_spawn(async move {
        Installed::find_for(&choices).unwrap_or_else(|error| {
            tracing::warn!(%error, "couldn't look up the installed programs");
            Installed::default()
        })
    })
}

/// Opens `path` with the desktop's default application for its type (`xdg-open`, see the
/// module docs). A file the desktop may run is opened only after the user confirms; declined,
/// the task resolves to `Ok` with nothing opened. A failure (no `xdg-open`, no application for
/// the type) posts one error toast and resolves the task to the error.
pub fn open_with_default_app(path: &Path, cx: &mut App) -> Task<Result<(), LaunchError>> {
    let path = path.to_owned();
    let search_path = choices(cx).search_path;
    let notices = AppState::global(cx).notices.clone();
    cx.spawn(async move |cx| {
        let checked = path.clone();
        let runs = cx
            .background_spawn(async move { launcher::runs_when_opened(&checked) })
            .await;
        if runs && !confirmed_to_open(&path, cx).await {
            return Ok(());
        }
        let result = cx
            .background_spawn(async move {
                launcher::open_with_default_app(&path, search_path.as_deref())
            })
            .await;
        if let Err(error) = &result {
            cx.update(|cx| post_failure(&notices, "Couldn't open the file", error, cx));
        }
        result
    })
}

/// Asks in the main window before opening `path`, which the desktop may run as a program.
/// Resolves to the answer: Cancel, Escape, a closed dialog or no window at all mean no.
async fn confirmed_to_open(path: &Path, cx: &mut AsyncApp) -> bool {
    let (answer, answered) = futures::channel::oneshot::channel::<()>();
    let answer = Rc::new(Cell::new(Some(answer)));
    // The name as written: a right-to-left override could make `run.exe` read as a picture.
    let name = lycoris_git::display_safe(
        &path
            .file_name()
            .map_or_else(|| path.to_string_lossy(), |name| name.to_string_lossy()),
    )
    .into_owned();
    cx.update(|cx| {
        crate::navigation::in_main_window(cx, move |window, cx| {
            ConfirmDialog::open(
                "Open this file?",
                format!(
                    "\u{201c}{name}\u{201d} can run as a program, and the default app may run it \
                     rather than show it."
                ),
                "Open",
                move |_, _| {
                    if let Some(answer) = answer.take() {
                        let _ = answer.send(());
                    }
                },
                window,
                cx,
            );
        })
    });
    answered.await.is_ok()
}

/// Registers the actions' handlers and palette commands.
pub(crate) fn init(cx: &mut App) {
    cx.on_action(|_: &OpenInEditor, cx| {
        if let Some(dir) = active_folder(cx) {
            open_in_editor(&dir, None, cx).detach();
        }
    });
    cx.on_action(|_: &OpenInTerminal, cx| {
        if let Some(dir) = active_folder(cx) {
            open_terminal(&dir, cx).detach();
        }
    });
    cx.on_action(|_: &RevealInFileManager, cx| {
        if let Some(dir) = active_folder(cx) {
            reveal_in_file_manager(&dir, cx).detach();
        }
    });
    let with_repository = || {
        Availability::When(Rc::new(|_: &gpui::Window, cx: &App| {
            active_folder(cx).is_some()
        }))
    };
    for command in [
        Command::new(OpenInEditor, "Open in editor", Category::Repository)
            .synonyms(&["edit", "code", "zed"]),
        Command::new(OpenInTerminal, "Open in terminal", Category::Repository).synonyms(&[
            "shell",
            "console",
            "command line",
        ]),
        Command::new(
            RevealInFileManager,
            "Show in file manager",
            Category::Repository,
        )
        .synonyms(&["reveal", "folder", "files", "explorer"]),
    ] {
        CommandRegistry::register(command.available(with_repository()), cx);
    }
}

/// Opens `path` (a file or a folder) in the editor, at `line` when given. Honours the
/// repository's per-repository editor override (`DataDb::repository_editor`) before the global
/// `integrations.editor` setting, reading the override off the UI thread.
///
/// A failure is a notice. When the editor that is not installed is the repository's own, the
/// notice says so and points at the repository's settings, where that editor is named; the
/// app-wide setting would be the wrong place to look.
pub fn open_in_editor(
    path: &Path,
    line: Option<u32>,
    cx: &mut App,
) -> Task<Result<(), LaunchError>> {
    let path = path.to_owned();
    let repo_id = repository_for_path(&path, cx);
    let db = AppState::global(cx)
        .workspace
        .read(cx)
        .services()
        .db
        .clone();
    let mut choices = choices(cx);
    let notices = AppState::global(cx).notices.clone();
    let started = cx.background_executor().spawn(async move {
        let mut own_editor = false;
        if let Some(id) = repo_id {
            match db.repository_editor(id) {
                Ok(Some(override_editor)) if !override_editor.trim().is_empty() => {
                    choices.editor = override_editor;
                    own_editor = true;
                }
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(%error, "couldn't read per-repository editor override");
                }
            }
        }
        let launch = || {
            let installed = Installed::find_for(&choices)?;
            launcher::editor_launch(&choices, &installed, &path, line)?.spawn()?;
            Ok::<(), LaunchError>(())
        };
        (launch(), own_editor)
    });
    cx.spawn(async move |cx| {
        let (result, own_editor) = started.await;
        if let Err(error) = &result {
            cx.update(|cx| match error {
                LaunchError::NotInstalled { name } if own_editor => {
                    let notice = NewNotice::error(format!("{name} isn't installed")).detail(
                        "This repository names its own editor. Choose another under \
                         Account and editor in the repository's settings.",
                    );
                    notices.update(cx, |notices, cx| {
                        notices.post(notice, cx);
                    });
                }
                _ => post_failure(&notices, "Couldn't open the editor", error, cx),
            });
        }
        result
    })
}

/// The listed repository whose working folder is the longest prefix of `path`, read from
/// memory without touching the disk.
fn repository_for_path(path: &Path, cx: &App) -> Option<lycoris_store::RepoId> {
    let workspace = AppState::global(cx).workspace.read(cx);
    workspace
        .repositories()
        .iter()
        .filter_map(|model| {
            let model = model.read(cx);
            let repo_path = model.path();
            path.starts_with(repo_path)
                .then_some((repo_path.as_os_str().len(), model.id))
        })
        .max_by_key(|(len, _)| *len)
        .map(|(_, id)| id)
}

/// Opens a terminal in `dir`.
pub fn open_terminal(dir: &Path, cx: &mut App) -> Task<Result<(), LaunchError>> {
    let dir = dir.to_owned();
    launch(cx, "Couldn't open a terminal", move |choices, installed| {
        launcher::terminal_launch(choices, installed, &dir)
    })
}

/// Shows `path` selected in the file manager, or opens its folder with the desktop's default
/// application when the file manager cannot be asked.
pub fn reveal_in_file_manager(path: &Path, cx: &mut App) -> Task<Result<(), LaunchError>> {
    let path = path.to_owned();
    let choices = choices(cx);
    let notices = AppState::global(cx).notices.clone();
    let shown = cx.background_spawn(async move {
        let installed = Installed::find(
            [launcher::FILE_MANAGER_CLIENT],
            choices.search_path.as_deref(),
        )?;
        // Waits for the reply: a running file manager answers at once, and a failure falls
        // back to opening the folder with the default application.
        let shown = launcher::file_manager_launch(&installed, &path)
            .is_some_and(|launch| run_to_completion(&launch));
        if shown {
            return Ok(());
        }
        let folder = if path.is_dir() {
            path
        } else {
            path.parent().map_or_else(|| path.clone(), Path::to_owned)
        };
        launcher::open_with_default_app(&folder, choices.search_path.as_deref())
    });
    cx.spawn(async move |cx| {
        let result = shown.await;
        if let Err(error) = &result {
            cx.update(|cx| post_failure(&notices, "Couldn't open the file manager", error, cx));
        }
        result
    })
}

/// Runs a short-lived launch (the D-Bus call) and reports whether it succeeded.
fn run_to_completion(launch: &Launch) -> bool {
    let result = lycoris_git::ToolCommand::new(&launch.program)
        .args(&launch.args)
        .current_dir(&launch.dir)
        .run(&lycoris_git::Interrupt::new());
    match result {
        Ok(output) if output.success() => true,
        Ok(output) => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            tracing::warn!(%stderr, "the file manager refused to show the item");
            false
        }
        Err(error) => {
            tracing::warn!(%error, "couldn't ask the file manager");
            false
        }
    }
}

/// Plans a launch with `plan` in the background, starts it, and posts `failure` when either
/// step fails.
fn launch(
    cx: &mut App,
    failure: &'static str,
    plan: impl FnOnce(&Choices, &Installed) -> Result<Launch, LaunchError> + Send + 'static,
) -> Task<Result<(), LaunchError>> {
    let choices = choices(cx);
    let notices = AppState::global(cx).notices.clone();
    let started = cx.background_executor().spawn(async move {
        let installed = Installed::find_for(&choices)?;
        let launch = plan(&choices, &installed)?;
        launch.spawn()?;
        Ok::<(), LaunchError>(())
    });
    cx.spawn(async move |cx| {
        let result = started.await;
        if let Err(error) = &result {
            cx.update(|cx| post_failure(&notices, failure, error, cx));
        }
        result
    })
}

/// The settings and search path a launch uses.
fn choices(cx: &App) -> Choices {
    let state = AppState::global(cx);
    let integrations = &state.settings.read(cx).settings().integrations;
    let search_path = match state.workspace.read(cx).services().options.env.var("PATH") {
        Some(Some(path)) => Some(path.to_owned()),
        _ => None,
    };
    Choices {
        editor: integrations.editor.clone(),
        terminal: integrations.terminal.clone(),
        search_path,
    }
}

/// Posts the toast for a failed launch, with a plain reason and what to do next.
fn post_failure(
    notices: &gpui::Entity<lycoris_state::NoticeCenter>,
    title: &'static str,
    error: &LaunchError,
    cx: &mut App,
) {
    let notice = match error {
        LaunchError::NoEditor => NewNotice::error("No editor found")
            .detail("Install a supported editor, or name one in Settings under Integrations."),
        LaunchError::NoTerminal => NewNotice::error("No terminal found")
            .detail("Install a supported terminal, or name one in Settings under Integrations."),
        LaunchError::NotInstalled { name } => NewNotice::error(format!("{name} isn't installed"))
            .detail("Choose another program in Settings under Integrations."),
        LaunchError::NoOpener => NewNotice::error(title)
            .detail("xdg-open isn't installed. Install xdg-utils to open files from Lycoris."),
        LaunchError::NoApplication { output } => NewNotice::error(title).detail(format!(
            "No application opens this kind of file.\n\n{output}"
        )),
        LaunchError::Process(_) => NewNotice::error(title).caused_by(error),
    };
    notices.update(cx, |notices, cx| {
        notices.post(notice, cx);
    });
}

/// The active repository's working folder, when one is active.
fn active_folder(cx: &App) -> Option<PathBuf> {
    let workspace = AppState::global(cx).workspace.read(cx);
    workspace
        .active(cx)
        .map(|model| model.read(cx).path().to_owned())
}
