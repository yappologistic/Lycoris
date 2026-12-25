//! Running without a window: "Keep running after the window closes" and "Start
//! in the background at login" (`[background]` in `settings.toml`, both off by default).
//!
//! # Keep running
//!
//! With `keep_running` off, closing the last window quits, as users expect on Linux. With
//! it on the process stays: `window_closed` tells the GitHub scopes and the sync service
//! that nothing is visible and holds background fetching, so the only thing that still asks
//! GitHub anything is the inbox (its listing, at the interval GitHub sets, usually a
//! minute). Desktop notifications keep arriving. [`show_main_window`] opens a new main
//! window through the same path the first one took ([`crate::open_main_window`]); a click
//! on a notification and a second launch call it. Quit stays Ctrl+Q and the app menu.
//!
//! Turning the setting off while no window is open quits: nothing would show that Lycoris
//! is still there.
//!
//! # Quitting
//!
//! Every way to quit (Ctrl+Q, closing the last window) goes through `request_quit`, which
//! lets work that must not be cut off half way end first
//! ([`TaskCenter::holding_quit`](lycoris_state::TaskCenter::holding_quit)).
//!
//! # Start at login
//!
//! `start_at_login` counts only while `keep_running` is on
//! ([`BackgroundSettings::starts_at_login`](lycoris_store::BackgroundSettings::starts_at_login)).
//! It writes the desktop's autostart entry ([`Paths::autostart_file`]) from
//! `assets/linux/dev.lycoris.Lycoris.autostart.desktop`, atomically; turning either setting
//! off removes the file. `init` also brings the file in line with the settings once at
//! start, so an edit of `settings.toml` while Lycoris was not running takes effect. The
//! file is written and removed off the UI thread, and never without [`Paths`] (tests place
//! them under a temporary directory).
//!
//! The entry runs `lycoris --background` ([`BACKGROUND_FLAG`]): [`start_hidden`] makes that
//! launch skip the window, but only while `keep_running` is on. A second launch with the
//! flag never opens or raises a window.

use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

use gpui::{
    App, AppContext as _, Context, EntityId, FocusHandle, Focusable, Global,
    InteractiveElement as _, IntoElement, ParentElement as _, QuitMode, Render, SharedString,
    Styled as _, Subscription, Task, Window, div,
};
use lycoris_state::{TaskId, TaskState};
use lycoris_store::Paths;
use lycoris_theme::ActiveTheme as _;
use lycoris_ui::{Button, Dialog, StyledExt as _};

use crate::shell::close_dialog;
use crate::sync::SyncController;
use crate::{AppState, Shell};

/// How often a quit looks whether the work it waits for is done.
const QUIT_POLL: Duration = Duration::from_millis(50);
/// How long a quit waits before it says what for.
const QUIT_GRACE: Duration = Duration::from_millis(600);
/// How long a quit waits when there is no window to say so in.
const QUIT_UNSEEN: Duration = Duration::from_mins(1);
/// How many running tasks [`QuitDialog`] names.
const QUIT_NAMED: usize = 4;

/// The argument of a launch that should not open a window (the autostart entry's).
pub const BACKGROUND_FLAG: &str = "--background";

/// The autostart entry, as written.
pub const AUTOSTART_ENTRY: &str =
    include_str!("../../../assets/linux/dev.lycoris.Lycoris.autostart.desktop");

/// What this module remembers between events.
#[derive(Default)]
struct Background {
    /// Whether the app runs without a window on purpose (the window was closed with keep
    /// running on, or the launch was `--background`).
    hidden: bool,
    /// Whether the autostart entry should exist, as last applied.
    autostart: Option<bool>,
    /// The write or removal in flight (latest wins).
    autostart_task: Option<Task<()>>,
    /// Whether this module asked the app to quit (the last window closed with keep running
    /// off). Tests read it: the test platform's quit does nothing.
    quit_requested: bool,
    /// Waits for running work before quitting ([`request_quit`]).
    quitting: Option<Task<()>>,
}

impl Global for Background {}

/// Decides what closing the last window does, and keeps the autostart entry in line with
/// the settings from now on. Called from [`crate::init`].
pub(crate) fn init(cx: &mut App) {
    cx.set_global(Background::default());
    // GPUI would quit by itself when the last window closes; that decision is made here.
    cx.set_quit_mode(QuitMode::Explicit);
    cx.on_window_closed(|cx, _| window_closed(cx)).detach();
    let settings = AppState::global(cx).settings.clone();
    cx.observe(&settings, |_, cx| settings_changed(cx)).detach();
    apply_autostart(cx);
}

fn settings(cx: &App) -> lycoris_store::BackgroundSettings {
    AppState::global(cx)
        .settings
        .read(cx)
        .settings()
        .background
        .clone()
}

/// Whether Lycoris runs without a window on purpose right now.
pub fn is_hidden(cx: &App) -> bool {
    cx.try_global::<Background>()
        .is_some_and(|background| background.hidden)
}

/// Whether closing the last window (or turning keep running off without one) asked the app
/// to quit.
pub fn quit_requested(cx: &App) -> bool {
    cx.try_global::<Background>()
        .is_some_and(|background| background.quit_requested)
}

fn quit(cx: &mut App) {
    cx.default_global::<Background>().quit_requested = true;
    cx.quit();
}

/// A window closed: quit when it was the last one, unless the user asked Lycoris to keep
/// running; then go quiet instead (module docs).
fn window_closed(cx: &mut App) {
    if !cx.windows().is_empty() {
        return;
    }
    if settings(cx).keep_running {
        hide(cx);
    } else {
        request_quit(cx);
    }
}

/// Whether a window may close now. The last one stays while work that quitting would cut off
/// runs: closing it quits, once that work is done ([`request_quit`]).
pub(crate) fn may_close_window(cx: &mut App) -> bool {
    let quits = cx.windows().len() <= 1 && !settings(cx).keep_running;
    if quits && is_working(cx) {
        request_quit(cx);
        return false;
    }
    true
}

/// Whether something runs that quitting would leave half done.
fn is_working(cx: &App) -> bool {
    let tasks = AppState::global(cx).tasks.read(cx);
    tasks.holding_quit().next().is_some()
}

/// Quits, at once when nothing runs. A commit, a push, a rebase or a clone that still runs is
/// waited for: most end within [`QUIT_GRACE`], and for the others [`QuitDialog`] says what is
/// waited for and offers to quit now or not at all. One that fails keeps Lycoris open, so
/// that its notice is read.
pub(crate) fn request_quit(cx: &mut App) {
    if !is_working(cx) {
        quit(cx);
        return;
    }
    let mut watched: HashSet<TaskId> = HashSet::new();
    let mut waited = Duration::ZERO;
    let mut idle = false;
    let mut asked: Option<EntityId> = None;
    let mut step = move |cx: &mut App| -> bool {
        let tasks = AppState::global(cx).tasks.read(cx);
        let failed = watched.iter().any(|id| {
            tasks
                .get(*id)
                .is_some_and(|task| matches!(task.state, TaskState::Failed { .. }))
        });
        let known = watched.len();
        watched.extend(tasks.holding_quit().map(|task| task.id));
        let working = tasks.holding_quit().next().is_some();
        if let Some(dialog) = asked
            && !crate::repositories::is_showing(dialog, cx)
        {
            // Closed by the user, or something else asks now.
            return true;
        }
        if failed {
            if let Some(dialog) = asked {
                crate::repositories::close_if_showing(dialog, cx);
            }
            return true;
        }
        if !working {
            // One job often starts the next (commit and push): idle twice in a row is done.
            if idle && watched.len() == known {
                quit(cx);
                return true;
            }
            idle = true;
            return false;
        }
        idle = false;
        waited += QUIT_POLL;
        if waited > QUIT_GRACE && asked.is_none() {
            asked = QuitDialog::open(cx);
        }
        // Without a window nobody can say "Quit now", so a hook that hangs must not keep
        // Lycoris running unseen.
        let unseen = asked.is_none() && waited > QUIT_UNSEEN;
        if unseen {
            quit(cx);
        }
        unseen
    };
    step(cx);
    let waiting = cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(QUIT_POLL).await;
            if cx.update(&mut step) {
                return;
            }
        }
    });
    cx.default_global::<Background>().quitting = Some(waiting);
}

/// Says what Lycoris waits for before it quits (see [`request_quit`]).
struct QuitDialog {
    focus_handle: FocusHandle,
    _tasks: Subscription,
}

impl QuitDialog {
    /// Opens the dialog in the main window and returns its id; `None` without a window.
    fn open(cx: &mut App) -> Option<EntityId> {
        let window = AppState::global(cx).main_window()?;
        window
            .update(cx, |_, window, cx| {
                Shell::open_dialog(window, cx, |window, cx| {
                    let focus_handle = cx.focus_handle();
                    focus_handle.focus(window, cx);
                    let tasks = AppState::global(cx).tasks.clone();
                    QuitDialog {
                        focus_handle,
                        _tasks: cx.observe(&tasks, |_, _, cx| cx.notify()),
                    }
                });
            })
            .ok()?;
        let shell = AppState::global(cx).shell()?;
        Some(shell.read(cx).dialog()?.entity_id())
    }
}

impl Focusable for QuitDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for QuitDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let tasks = AppState::global(cx).tasks.read(cx);
        let running: Vec<SharedString> = tasks
            .holding_quit()
            .map(|task| task.label.clone())
            .collect();
        Dialog::new("quit-waits", "Finishing before quitting")
            .on_cancel(close_dialog)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .track_focus(&self.focus_handle)
                    .type_style(theme.typography.md())
                    .text_color(theme.colors.text_secondary)
                    .child(
                        "Lycoris quits as soon as this ends. Quitting now can leave it half done.",
                    )
                    .children(running.into_iter().take(QUIT_NAMED).map(|label| {
                        div()
                            .truncate()
                            .text_color(theme.colors.text_primary)
                            .child(label)
                    })),
            )
            .footer(
                Button::new("quit-cancel", "Don't quit")
                    .ghost()
                    .on_click(|_, window, cx| close_dialog(window, cx)),
            )
            .footer(Button::new("quit-now", "Quit now").on_click(|_, _, cx| quit(cx)))
    }
}

fn settings_changed(cx: &mut App) {
    apply_autostart(cx);
    if is_hidden(cx) && cx.windows().is_empty() && !settings(cx).keep_running {
        tracing::info!("keep running was turned off while no window was open; quitting");
        request_quit(cx);
    }
}

/// Goes quiet: nothing is visible, so only the inbox keeps asking GitHub.
fn hide(cx: &mut App) {
    cx.default_global::<Background>().hidden = true;
    set_visible(false, cx);
    tracing::info!("running in the background; only the inbox is checked");
}

/// Tells everything that polls for a window whether there is one.
fn set_visible(visible: bool, cx: &mut App) {
    let state = AppState::global(cx);
    let (activity, sync) = (state.github.activity.clone(), state.sync.clone());
    activity.update(cx, |activity, cx| activity.set_visible(visible, cx));
    sync.update(cx, |sync, cx| sync.set_visible(visible, cx));
    if let Some(controller) = SyncController::global(cx) {
        controller.update(cx, |controller, cx| {
            controller.set_window_open(visible, cx);
        });
    }
}

/// For a launch with `args`: whether it should run without a window. True for
/// `--background` while keep running is on, and then the app is quiet from the start. With
/// keep running off the flag is ignored and the window opens: a hidden Lycoris that
/// nothing can bring back or quit would be worse than a window nobody asked for.
pub fn start_hidden(args: &[std::ffi::OsString], cx: &mut App) -> bool {
    let asked = args.iter().any(|arg| arg == BACKGROUND_FLAG);
    if !asked {
        return false;
    }
    if !settings(cx).keep_running {
        tracing::info!("--background ignored: keep running is off");
        return false;
    }
    hide(cx);
    true
}

/// Brings the main window forward, opening a new one when there is none (the app was
/// running in the background). Returns whether there is a main window afterwards.
pub fn show_main_window(cx: &mut App) -> bool {
    let open = AppState::global(cx)
        .main_window()
        .filter(|window| cx.windows().contains(window));
    if let Some(window) = open {
        let _ = window.update(cx, |_, window, _| window.activate_window());
        return true;
    }
    match crate::open_main_window(cx) {
        Ok(_) => {
            cx.default_global::<Background>().hidden = false;
            set_visible(true, cx);
            cx.activate(true);
            true
        }
        Err(error) => {
            tracing::error!("{error:#}");
            false
        }
    }
}

/// Writes or removes the autostart entry when what the settings ask for changed (and once
/// at start), off the UI thread.
fn apply_autostart(cx: &mut App) {
    let wanted = settings(cx).starts_at_login();
    let Some(file) = AppState::global(cx)
        .paths
        .as_ref()
        .and_then(Paths::autostart_file)
    else {
        return;
    };
    let background = cx.default_global::<Background>();
    if background.autostart == Some(wanted) {
        return;
    }
    background.autostart = Some(wanted);
    let write = cx.background_spawn(async move {
        if let Err(error) = set_autostart(&file, wanted) {
            tracing::warn!(%error, wanted, "the autostart entry could not be updated");
        }
    });
    cx.default_global::<Background>().autostart_task = Some(write);
}

/// Makes the autostart entry at `file` exist with exactly [`AUTOSTART_ENTRY`], or not
/// exist. Writes nothing when it is already as wanted.
fn set_autostart(file: &Path, wanted: bool) -> Result<(), lycoris_store::StoreError> {
    let current = std::fs::read(file).ok();
    if wanted {
        if current.as_deref() != Some(AUTOSTART_ENTRY.as_bytes()) {
            lycoris_store::write_atomic(file, AUTOSTART_ENTRY.as_bytes())?;
        }
    } else if current.is_some() {
        remove(file)?;
    }
    Ok(())
}

fn remove(file: &Path) -> Result<(), lycoris_store::StoreError> {
    match std::fs::remove_file(file) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(lycoris_store::StoreError::Io {
            action: "remove",
            path: file.to_owned(),
            source,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_autostart_entry_is_written_exactly_and_removed_again() {
        let root = tempfile::tempdir().unwrap();
        let file = Paths::under(root.path()).autostart_file().unwrap();

        // Off with no file: nothing to do, and no directory is made for it.
        set_autostart(&file, false).unwrap();
        assert!(!file.parent().unwrap().exists());

        set_autostart(&file, true).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), AUTOSTART_ENTRY);
        // No temporary file is left next to it.
        let names: Vec<_> = std::fs::read_dir(file.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, ["dev.lycoris.Lycoris.desktop"]);

        // An entry someone edited is put back as shipped.
        std::fs::write(&file, "[Desktop Entry]\nExec=something-else\n").unwrap();
        set_autostart(&file, true).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), AUTOSTART_ENTRY);

        set_autostart(&file, false).unwrap();
        assert!(!file.exists());
        set_autostart(&file, false).unwrap();
    }

    #[test]
    fn the_entry_starts_lycoris_in_the_background_without_a_window() {
        assert!(
            AUTOSTART_ENTRY
                .lines()
                .any(|line| line == "Exec=lycoris --background"),
            "{AUTOSTART_ENTRY}"
        );
        assert!(AUTOSTART_ENTRY.starts_with("[Desktop Entry]\n"));
        assert!(
            AUTOSTART_ENTRY
                .lines()
                .any(|line| line == "Type=Application")
        );
        assert_eq!(BACKGROUND_FLAG, "--background");
    }
}
