//! What a launch starts inside the GPUI application once [`crate::init`] has run: the one
//! function `main` calls there, so the wiring is the same code the tests drive.
//!
//! [`start`], in order:
//!
//! 1. serves the hand-overs of second launches ([`crate::single_instance::serve`]);
//! 2. starts what runs for the whole session: the desktop's accent colour and power saver
//!    (through the portal), the config directory watch that reloads `keymap.toml` and
//!    `settings.toml` live ([`crate::keymap::watch_config`]) and the unread badge on the app
//!    icon ([`crate::launcher_badge`]);
//! 3. unless the launch starts hidden (`--background` with keep running on), opens the main
//!    window, records the startup milestones and carries out a measurement run, and routes
//!    the command line ([`crate::cli::route_os_args`]: a path, a GitHub link, `clone`, `pr`,
//!    `issue`), exactly as a second launch's arguments are routed.
//!
//! # Threading
//!
//! Called on the UI thread, before the first frame; nothing here waits on the disk, the
//! network or the session bus: each service starts its own background work.
//!
//! # Tests
//!
//! [`Desktop`] names what belongs to the user's real session (the portal, the session bus),
//! so a test starts the same wiring without reaching either.

use std::ffi::OsString;
use std::path::Path;
use std::sync::Arc;

use gpui::{App, WindowHandle};

use crate::launcher_badge::LauncherBus;
use crate::single_instance::Handoffs;
use crate::startup::{Measurement, Timeline, milestone, watch_startup};
use crate::{Shell, background, cli, keymap, launcher_badge, single_instance};

/// One launch of the app, as `main` knows it.
pub struct Launch<'a> {
    /// The command-line arguments after the program name.
    pub args: &'a [OsString],
    /// The directory the launch was started in, for relative paths and `pr`/`issue` numbers.
    pub cwd: Option<&'a Path>,
    /// The hand-overs of second launches, when this is the primary instance.
    pub handoffs: Option<Handoffs>,
    /// The startup milestones so far; [`start`] adds the app's.
    pub timeline: &'a Timeline,
    /// The measurement the command line asked for, if any.
    pub measurement: Measurement,
    /// Receives a measurement's report when it ends (the app then quits).
    pub report: Box<dyn FnOnce(String)>,
}

impl std::fmt::Debug for Launch<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Launch")
            .field("args", &self.args)
            .field("cwd", &self.cwd)
            .field("measurement", &self.measurement)
            .finish_non_exhaustive()
    }
}

/// The parts of the user's desktop session a launch talks to.
pub struct Desktop {
    /// Whether to follow the accent colour and the power saver through the desktop portal.
    pub portal: bool,
    /// Where the unread count for the app icon is sent.
    pub launcher: Arc<dyn LauncherBus>,
}

impl Desktop {
    /// The real session: the desktop portal and the D-Bus session bus.
    pub fn session() -> Desktop {
        Desktop {
            portal: true,
            launcher: launcher_badge::session_bus(),
        }
    }
}

impl std::fmt::Debug for Desktop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Desktop")
            .field("portal", &self.portal)
            .finish_non_exhaustive()
    }
}

/// Starts the session's services and shows the launch (module docs). Returns the main window,
/// or `None` when the launch starts hidden or the window could not open (logged; the app
/// then quits).
pub fn start(launch: Launch<'_>, desktop: Desktop, cx: &mut App) -> Option<WindowHandle<Shell>> {
    let Launch {
        args,
        cwd,
        handoffs,
        timeline,
        measurement,
        report,
    } = launch;
    if let Some(handoffs) = handoffs {
        single_instance::serve(handoffs, cx);
    }
    if desktop.portal {
        crate::watch_desktop_accent(cx);
        crate::watch_power_saver(cx);
        crate::watch_reduced_motion(cx);
    }
    keymap::watch_config(cx);
    launcher_badge::watch_launcher_badge_with(desktop.launcher, cx);
    timeline.mark(milestone::GPUI_INIT);
    // The autostart entry's launch (`--background`, with keep running on) has no window: one
    // opens when a notification is clicked or Lycoris is started again.
    if background::start_hidden(args, cx) {
        return None;
    }
    match crate::open_main_window(cx) {
        Ok(window) => {
            timeline.mark(milestone::FIRST_WINDOW);
            watch_startup(&window, timeline, measurement, report, cx);
            cx.activate(true);
            cli::route_os_args(args, cwd, cx);
            Some(window)
        }
        Err(error) => {
            tracing::error!("{error:#}");
            cx.quit();
            None
        }
    }
}
