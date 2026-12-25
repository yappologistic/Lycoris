//! Application-wide actions: quit, zoom, the application menu, full screen and the log
//! folder. Their key bindings live in the keymap (`assets/keymap/default.toml`). Quit and
//! zoom have their palette entries in [`crate::commands`] and their handlers here; the
//! others belong to [`crate::app_menu`] (commands, the "Show logs" handler) and the shell
//! (the menu and full screen act on the main window).

use gpui::{App, actions};

use crate::settings::{self, Zoom};

actions!(
    app,
    [
        /// Quits the application.
        Quit,
        /// Makes the interface text one point larger.
        ZoomIn,
        /// Makes the interface text one point smaller.
        ZoomOut,
        /// Restores the default interface text size.
        ResetZoom,
        /// Opens the application menu under the palette trigger (F10).
        ApplicationMenu,
        /// Enters or leaves full screen (F11).
        ToggleFullScreen,
        /// Opens the folder holding the log files ("Show logs").
        ShowLogs,
    ]
);

/// Registers the quit and zoom handlers. They run when no view handles the action first.
pub(crate) fn init(cx: &mut App) {
    cx.on_action(|_: &Quit, cx| crate::background::request_quit(cx));
    cx.on_action(|_: &ZoomIn, cx| settings::zoom(Zoom::In, cx));
    cx.on_action(|_: &ZoomOut, cx| settings::zoom(Zoom::Out, cx));
    cx.on_action(|_: &ResetZoom, cx| settings::zoom(Zoom::Reset, cx));
}
