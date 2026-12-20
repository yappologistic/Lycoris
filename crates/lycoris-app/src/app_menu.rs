//! The application menu (F10) and the application commands that have no control of
//! their own: full screen (F11) and "Show logs".
//!
//! The menu adds no visible control: F10 opens it under the title bar's palette trigger,
//! with the commands a menu bar would hold (adding, cloning and creating a repository,
//! Settings, the shortcut sheet, the logs, Quit), each showing its shortcut from the active
//! keymap. The shell owns the open menu and anchors it; this module builds it.
//!
//! "Show logs" opens the folder holding `lycoris.log` and the previous run's
//! `lycoris.log.1` with the desktop's default application (the file manager).

use gpui::{Action, App, Entity, Window};
use lycoris_ui::{Menu, MenuEntry};

use crate::actions::{ApplicationMenu, Quit, ShowLogs, ToggleFullScreen};
use crate::commands::{Availability, Category, Command, CommandRegistry};
use crate::{AppState, integrations, keymap, repositories, settings_screen, shortcuts};

/// Why "Show logs" is unavailable: the app runs without a state directory, so it logs to
/// stderr only.
const NO_LOG_FOLDER: &str = "Lycoris has no log folder in this session";

/// Registers the palette commands and the global "Show logs" handler.
pub(crate) fn init(cx: &mut App) {
    cx.on_action(|_: &ShowLogs, cx| show_logs(cx));
    for command in [
        Command::new(
            ApplicationMenu,
            "Open application menu",
            Category::Application,
        )
        .synonyms(&["menu bar", "file menu"])
        .available(Availability::InFocus),
        Command::new(ToggleFullScreen, "Toggle full screen", Category::View)
            .synonyms(&["fullscreen", "maximize"])
            .available(Availability::InFocus),
        Command::new(ShowLogs, "Show logs", Category::Application)
            .synonyms(&["log file", "debug", "diagnostics"])
            .available(Availability::Unless(std::rc::Rc::new(|_, cx| {
                log_folder(cx).is_none().then(|| NO_LOG_FOLDER.into())
            }))),
    ] {
        CommandRegistry::register(command, cx);
    }
}

/// Builds the application menu and focuses it. Its commands run from the element that had
/// focus before it opened, as their shortcuts would.
pub(crate) fn build(window: &mut Window, cx: &mut App) -> Entity<Menu> {
    let entry = |label: &'static str, action: Box<dyn Action>, window: &Window, cx: &App| {
        let shortcut = keymap::shown_binding(action.as_ref(), None, window, cx)
            .map(|binding| keymap::shortcut_text(&binding));
        let entry = MenuEntry::new(label, move |window, cx| {
            window.dispatch_action(action.boxed_clone(), cx);
        });
        match shortcut {
            Some(shortcut) => entry.shortcut(shortcut),
            None => entry,
        }
    };
    let entries = [
        entry(
            repositories::names::ADD_LOCAL,
            Box::new(repositories::AddLocal),
            window,
            cx,
        ),
        entry(
            repositories::names::CLONE,
            Box::new(repositories::Clone),
            window,
            cx,
        ),
        entry(
            repositories::names::CREATE,
            Box::new(repositories::Create),
            window,
            cx,
        ),
        entry("Settings", Box::new(settings_screen::Show), window, cx),
        entry("Keyboard shortcuts", Box::new(shortcuts::Show), window, cx),
        entry("Show logs", Box::new(ShowLogs), window, cx),
        entry("Quit", Box::new(Quit), window, cx),
    ];
    let has_logs = log_folder(cx).is_some();
    Menu::build(window, cx, move |menu| {
        let [add, clone, create, settings, shortcuts, logs, quit] = entries;
        menu.entry(add)
            .entry(clone)
            .entry(create)
            .separator()
            .entry(settings)
            .entry(shortcuts)
            .entry(logs.disabled(!has_logs))
            .separator()
            .entry(quit)
    })
}

/// The folder holding the log files, when the app has a state directory.
fn log_folder(cx: &App) -> Option<std::path::PathBuf> {
    AppState::global(cx)
        .paths
        .as_ref()
        .map(lycoris_store::Paths::log_dir)
}

/// Opens the log folder with the default application; a failure is reported by
/// [`integrations::open_with_default_app`].
fn show_logs(cx: &mut App) {
    match log_folder(cx) {
        Some(folder) => integrations::open_with_default_app(&folder, cx).detach(),
        None => {
            crate::notices::post(lycoris_state::NewNotice::info(NO_LOG_FOLDER), cx);
        }
    }
}
