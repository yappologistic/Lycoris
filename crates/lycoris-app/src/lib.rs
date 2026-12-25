//! The Lycoris application: the window, its shell, navigation, commands and the keymap.
//!
//! `main.rs` stays thin: it prepares the directories and the log file ([`Startup`]), starts
//! logging and the panic hook, and calls [`init`] and [`open_main_window`] inside the GPUI
//! application. Everything else lives here so tests can drive the real views.
//!
//! # Startup
//!
//! `Paths::from_env` → rotate and open the log file → logging → [`AppServices::desktop`]
//! (databases, keyring, HTTPS, watcher) → [`init`]: bundled fonts, [`AppState`] (the
//! workspace starts loading the repository list, the session the stored accounts),
//! `settings.toml` applied (theme preference and typography), actions, palette commands,
//! screens, the keymap (defaults merged with the user's `keymap.toml`) → the main window.
//! An invalid settings file loads defaults, an unwritable log directory logs to stderr, and
//! databases that cannot open in the data directory fall back to session-only ones; only a
//! temporary directory that cannot hold a database stops the app.
//!
//! # Pieces
//!
//! - [`AppState`]: the long-lived models (workspace, notices, tasks, session, settings, sync).
//! - [`Shell`]: the client-decorated window frame (title bar, sidebar or rail, the sheet with
//!   the current [`Screen`], status bar), routing, the toast and dialog layers, and the slots
//!   feature modules fill. [`navigate`] shows a screen from anywhere.
//! - [`ActiveRepository`]: how a repository screen follows the active repository.
//! - [`history`]: the History screen: the commit list with its graph, the commit detail, and
//!   the commands on commits (revert, cherry-pick, reset, quick history edits).
//! - [`changes`]: the Changes screen, the home screen: the changed files, staging (files,
//!   hunks and lines), discard with undo, the commit composer and undoing a commit.
//! - [`DiffPane`]: one file's diff from any [`DiffSource`], loaded off the UI thread; the
//!   Changes, History, Stashes and pull request screens show their diffs through it.
//! - [`git_jobs`]: queuing network jobs that authenticate through Lycoris.
//! - [`avatar_images`]: the one bounded cache of decoded avatars every screen draws through.
//! - [`repositories`]: adding, cloning, creating and publishing repositories, the repository
//!   switcher, the first-run steps' actions and the gate a screen shows while the active
//!   repository can't be read.
//! - [`integrations`]: opening a repository or file in an editor, a terminal or the file
//!   manager.
//! - `drag`: dragging rows within a list (History, the rebase editor, the repository
//!   switcher): the drop place from row index × row height, the edge autoscroll, the ghost
//!   and the drop line; every drop does what a key does.
//! - [`notices`]: banners, inline messages and notice actions.
//! - `github_status`: what the GitHub screens show besides their content (loading, empty,
//!   signed out, no access) and the shared words and buttons for a GitHub problem.
//! - [`inbox`]: the Inbox (Ctrl+6): GitHub notifications with their reasons and filters, mark
//!   read, done with undo, save and subscriptions, and the cross-repository pull request
//!   dashboard as its second segment. [`desktop_notifications`] announces new activity while
//!   the window is in the background.
//! - [`CommandRegistry`]: every palette command with its title and availability.
//! - [`palette`]: the command palette (Ctrl+K, or the title-bar trigger) and, in its go-to
//!   mode, [`goto`] (Ctrl+P): commands, repositories, branches, tags, commits, files and pull
//!   requests, matched off the UI thread, with Tab for a row's other actions.
//! - [`panes`]: pane registration, F6/Shift+F6 focus cycling, Ctrl+9/Ctrl+8 resizing and the
//!   focused list's context menu (Shift+F10, Menu).
//! - [`task_center`]: the status bar's background-work indicator and the task popover.
//! - [`shortcuts`]: the keyboard shortcut sheet (Ctrl+/). The application menu (F10), full
//!   screen (F11) and "Show logs" have no control of their own.
//! - [`keymap`]: the keymap file format, the loader and keycap labels.
//! - Zoom (Ctrl+=, Ctrl+-, Ctrl+0) changes the interface size live and saves it through the
//!   settings model.
//! - [`ui_state`]: what comes back at the next launch without being a setting (the window's
//!   size and place, the collapsed sidebar, each repository's last screen), read from memory
//!   at launch and saved in the background.
//!
//! # Boundary
//!
//! The only crate that knows about windows, actions and keybindings. Screens read state
//! through `lycoris-state` entities and draw with `lycoris-ui` components; they never call
//! an engine directly and never block the UI thread.

pub mod accounts;
mod actions;
mod active_repository;
mod app_menu;
mod app_state;
pub mod avatar_images;
mod branch_switcher;
pub mod checks;
pub mod cli;
pub mod clock;
mod commands;
pub mod conflicts;
pub mod conversation;
pub mod custom_commands;
mod desktop_accent;
pub mod desktop_notifications;
mod diff_pane;
mod drag;
mod fuzzy;
pub mod git_jobs;
mod github_status;
pub mod maintenance;
// `[git] hidden_refs` applied to every repository.
mod hidden_refs;
// Running without a window, starting at login; the desktop's power saver and its "reduce
// motion" setting.
pub mod background;
mod power_saver;
pub use power_saver::{PowerSaver, watch_power_saver};
mod reduced_motion;
pub use reduced_motion::watch_reduced_motion;
pub mod goto;
mod hovercards;
// The Search screen.
mod inline_text;
pub mod integrations;
mod item_row;
pub mod keymap;
mod logging;
pub mod markdown;
mod navigation;
pub mod notices;
pub mod numbers;
pub mod operations;
pub mod palette;
pub mod panes;
pub mod pull_requests;
pub mod rebase_editor;
pub mod repositories;
pub mod review;
mod screens;
pub mod search;
mod settings;
mod shell;
pub mod shortcuts;
pub mod single_instance;
mod startup;
pub mod sync;
pub mod tags;
pub mod task_center;
pub mod undo;
// Blame, file history and line history sheets.
pub mod blame;
pub mod file_history;
// The current branch compared with another branch, a tag or a commit.
pub mod compare;
// Forks: fork and push, sync fork.
pub mod forks;
// Watch a repository and app-icon unread badge.
pub mod launcher_badge;
pub mod watch;
// What `main` starts inside the GPUI application after `init`.
pub mod launch;
// Browsing a repository's files (the Code screen's pieces and `OpenCode`).
pub mod browse;
// Commit attribution and signing checks.
mod identity;
// Git LFS banners; worktrees.
pub mod lfs;
pub mod worktrees;
// Restoring a file from a commit and patch files.
mod patches;
// Opens the Apply patch preview for a file (the screen survey uses it).
pub use patches::preview_patch_file;
// Interface state remembered across restarts (the window, the sidebar, last screens).
pub mod ui_state;

use anyhow::Context as _;
use gpui::{App, AppContext as _, TitlebarOptions, WindowDecorations, WindowHandle, WindowOptions};
use lycoris_store::Paths;
use lycoris_theme::metrics;

pub use actions::{ApplicationMenu, Quit, ResetZoom, ShowLogs, ToggleFullScreen, ZoomIn, ZoomOut};
pub use active_repository::ActiveRepository;
pub use app_state::{AppServices, AppState};
pub use commands::{
    Availability, AvailabilityPredicate, Category, Command, CommandRegistry, ReasonPredicate,
};
pub use desktop_accent::{DesktopAccent, watch_desktop_accent};
pub use diff_pane::{
    CompareMode, DiffContext, DiffFile, DiffPane, DiffPaneEvent, DiffSource, DrawnBox, MediaKind,
    MediaLoads, MediaView, PullMedia, media_loads,
};
pub use hovercards::{HOVER_DELAY, HoverCard, model as hovercards_model, shown as shown_hovercard};
pub use launcher_badge::watch_launcher_badge;
pub use logging::{init_logging, open_log_file};
pub use navigation::watched_len as navigation_watched_len;
pub use navigation::{GoBack, GoForward, SELECTION_REST, history_len, navigate};
pub use palette::{Palette, PaletteEvent, Toggle as TogglePalette};
pub use screens::actions as actions_screen;
pub use screens::branches;
pub use screens::changes;
pub use screens::history;
pub use screens::inbox;
pub use screens::issues;
pub use screens::pull_requests as pull_request_list;
pub use screens::{
    FirstRun, Screen, SidebarBadge, SidebarEntry, SidebarGroup, active_github_repository,
    home_screen,
};
pub use screens::{settings as settings_screen, stashes};
// The Code screen.
pub use screens::code;
pub use screens::releases;
pub use settings::{UnderlineLinks, Zoom, zoom};
pub use shell::{
    ForceClientDecorations, Refresh, Shell, SidebarMode, StatusSlot, TitlebarSlot, ToggleSidebar,
};
pub use startup::{DisplayEnvironment, Measurement, Startup, Timeline, milestone, watch_startup};

/// The application ID: the Wayland `app_id`, the X11 `WM_CLASS` and the desktop file name.
pub const APP_ID: &str = "dev.lycoris.Lycoris";

/// One-time application setup, shared by `main` and the tests: fonts, the application
/// state over `services`, settings and theme, actions, commands, screens and the keymap.
/// Without paths (no XDG directories) the app runs on default settings and saves none.
pub fn init(services: AppServices, cx: &mut App) {
    if let Err(error) = lycoris_theme::load_bundled_fonts(cx) {
        tracing::error!(%error, "failed to load the bundled fonts; falling back to system fonts");
    }
    let keymap_file = services.paths.as_ref().map(Paths::keymap_file);
    // What the last run remembered, from memory, before anything draws.
    ui_state::init(services.data.clone(), cx);
    let state = AppState::new(services, cx);
    let settings_model = state.settings.clone();
    cx.set_global(state);
    settings::init(&settings_model, cx);
    hidden_refs::init(&settings_model, cx);
    actions::init(cx);
    commands::init(cx);
    screens::init(cx);
    diff_pane::init(cx);
    accounts::init(cx);
    operations::init(cx);
    conflicts::init(cx);
    rebase_editor::init(cx);
    sync::init(cx);
    tags::init(cx);
    branch_switcher::init(cx);
    undo::init(cx);
    integrations::init(cx);
    repositories::init(cx);
    panes::init(cx);
    goto::init(cx);
    task_center::init(cx);
    app_menu::init(cx);
    shortcuts::init(cx);
    pull_requests::init(cx);
    review::threads::init(cx);
    review::submit::init(cx);
    // The pull request Files tab's commands.
    screens::pull_requests::detail::files::init(cx);
    desktop_notifications::init(cx);
    // Back and forward through the places the window showed; hover cards.
    navigation::init(cx);
    hovercards::init(cx);
    search::init(cx);
    // Blame and file history commands.
    blame::init(cx);
    file_history::init(cx);
    // Compare commands.
    compare::init(cx);
    forks::init(cx);
    cli::init(cx);
    watch::init(cx);
    // The Code screen's commands and `browse::OpenCode`.
    browse::init(cx);
    releases::init(cx);
    // The account identities the commit box checks against.
    identity::init(cx);
    // Patch files and restoring a file from a commit.
    patches::init(cx);
    // Worktrees and the Git LFS banners.
    worktrees::init(cx);
    lfs::init(cx);
    // The user's own commands, last: the palette lists them after the app's.
    custom_commands::init(cx);
    keymap::init(keymap_file, cx);
    // Closing the last window quits, as users expect on Linux, unless the user asked
    // Lycoris to keep running.
    background::init(cx);
}

/// Opens the main window with the application shell, where the last run left it
/// ([`ui_state::launch_window_bounds`]: its size, its place and whether it was maximized,
/// fitted to the displays connected now), or centred at the default size on a first run.
/// The remembered place is read from memory, so this waits on nothing.
pub fn open_main_window(cx: &mut App) -> anyhow::Result<WindowHandle<Shell>> {
    let options = WindowOptions {
        window_bounds: Some(ui_state::launch_window_bounds(cx)),
        titlebar: Some(TitlebarOptions {
            title: Some("Lycoris".into()),
            ..Default::default()
        }),
        window_decorations: Some(WindowDecorations::Client),
        window_min_size: Some(metrics::WINDOW_MIN_SIZE),
        app_id: Some(APP_ID.into()),
        ..Default::default()
    };
    let window = cx
        .open_window(options, |window, cx| cx.new(|cx| Shell::new(window, cx)))
        .context("failed to open the main window")?;
    // Settings shows every theme at once; the window needed only its own.
    cx.background_spawn(async { lycoris_theme::ThemeId::resolve_all() })
        .detach();
    Ok(window)
}
