//! The dialog layer: the one way to open and close a dialog on the main window.
//!
//! Only one dialog shows at a time. Opening one remembers which element had
//! focus *before* the dialog was built, because building a dialog usually focuses its first
//! field; closing it puts focus back there, so keys go on working where the user was (Ctrl+Z
//! right after a confirmed delete). A dialog that replaces another returns focus to where
//! the first one was opened from.
//!
//! Code that runs outside the main window (a global action handler, a notice button, a
//! background completion) wraps the call in [`crate::navigation::in_main_window`].
//!
//! One exception to "the newest dialog shows": while git's credential question is on screen
//! ([`PromptSheet`]), a dialog opened meanwhile waits behind it and shows once it is answered.

use gpui::{
    AnyView, App, AppContext as _, Context, Entity, EntityId, FocusHandle, Focusable, Render,
    Window,
};

use super::{OpenDialog, Shell};
use crate::AppState;
use crate::accounts::PromptSheet;

impl Shell {
    /// Builds a dialog with `build` and opens it over the main window, replacing the dialog
    /// already open (dialogs never stack). Returns the dialog's view, or `None` when the main
    /// window is not open. `window` must be the main window.
    ///
    /// The element focused before `build` runs gets focus back when the dialog closes. If
    /// `build` focused nothing (it usually focuses its first field), the dialog's own focus
    /// handle takes focus, so its Enter and Escape bindings work at once.
    ///
    /// The view's root element must be the `lycoris_ui::Dialog` itself: its scrim fills its
    /// parent, so a wrapper element would shrink it to the wrapper's size. The view closes
    /// itself from its confirm and cancel handlers with `close_dialog`.
    pub fn open_dialog<V: Render + Focusable>(
        window: &mut Window,
        cx: &mut App,
        build: impl FnOnce(&mut Window, &mut Context<'_, V>) -> V,
    ) -> Option<Entity<V>> {
        let shell = AppState::global(cx).shell()?;
        debug_assert!(
            AppState::global(cx).main_window() == Some(window.window_handle()),
            "dialogs open on the main window"
        );
        let origin = window.focused(cx);
        let view = cx.new(|cx| build(window, cx));
        let focus = view.read(cx).focus_handle(cx);
        if window.focused(cx) == origin {
            focus.focus(window, cx);
        }
        shell.update(cx, |shell, cx| {
            shell.set_dialog(view.clone().into(), origin, Some(focus), window, cx);
        });
        Some(view)
    }

    /// Shows `view`, a dialog that already exists, as the open dialog, without building or
    /// focusing anything: the credential prompt sheet brings back the dialog it covered this
    /// way (and focuses it itself). Focus returns on close to where it is now, or where the
    /// dialog this one replaces would have returned it. New dialogs open with
    /// [`Shell::open_dialog`].
    pub fn show_dialog_view(
        &mut self,
        view: AnyView,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let origin = window.focused(cx);
        self.set_dialog(view, origin, None, window, cx);
    }

    /// Makes `view` the open dialog. `origin` is where focus goes when it closes, unless a
    /// dialog is already open: then the first dialog's origin is kept. `focus` is the
    /// dialog's own focus, which takes over if nothing in the window has focus.
    ///
    /// While the credential sheet asks a question git waits for, `view` waits behind it
    /// instead ([`PromptSheet::cover`]) and shows when the sheet closes: replacing the sheet
    /// would leave git waiting with nothing on screen.
    fn set_dialog(
        &mut self,
        view: AnyView,
        origin: Option<FocusHandle>,
        focus: Option<FocusHandle>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.palette.is_some() {
            self.close_palette(window, cx);
        }
        let asking = self
            .dialog
            .as_ref()
            .and_then(|open| open.view.clone().downcast::<PromptSheet>().ok())
            .filter(|sheet| sheet.read(cx).is_asking() && sheet.entity_id() != view.entity_id());
        if let Some(sheet) = asking {
            // The element the new dialog's build focused comes back with it.
            let built_focus = window.focused(cx).or(focus);
            sheet.update(cx, |sheet, cx| sheet.cover(view, built_focus, window, cx));
            return;
        }
        let origin = match self.dialog.take() {
            Some(open) => open.origin,
            None => origin,
        };
        self.dialog = Some(OpenDialog {
            view,
            origin,
            focus,
        });
        cx.notify();
    }

    /// Closes the open dialog, if any, and gives focus back to the element that had it before
    /// the dialog was built.
    pub fn close_dialog(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(open) = self.dialog.take() else {
            return;
        };
        if let Some(origin) = &open.origin {
            origin.focus(window, cx);
        }
        cx.notify();
    }

    /// The open dialog's view, if any.
    pub fn dialog(&self) -> Option<&AnyView> {
        self.dialog.as_ref().map(|open| &open.view)
    }
}

/// Closes the dialog the main window shows, giving focus back to where it was. Shaped to be a
/// `lycoris_ui::Dialog` cancel handler as is.
pub(crate) fn close_dialog(window: &mut Window, cx: &mut App) {
    if let Some(shell) = AppState::global(cx).shell() {
        shell.update(cx, |shell, cx| shell.close_dialog(window, cx));
    }
}

/// Closes `dialog`, whose work has ended, wherever it is: on screen, or waiting behind git's
/// credential question. A dialog that took its place stays, and so does the question, which
/// git waits for.
pub(crate) fn close_if_shown(dialog: EntityId, window: &mut Window, cx: &mut App) {
    let Some(shell) = AppState::global(cx).shell() else {
        return;
    };
    let Some(shown) = shell.read(cx).dialog().cloned() else {
        return;
    };
    if shown.entity_id() == dialog {
        shell.update(cx, |shell, cx| shell.close_dialog(window, cx));
    } else if let Ok(sheet) = shown.downcast::<PromptSheet>() {
        sheet.update(cx, |sheet, _| sheet.uncover(dialog));
    }
}

/// Whether `dialog` is still open: on screen, or waiting behind git's credential question.
pub(crate) fn is_open(dialog: EntityId, cx: &App) -> bool {
    let Some(shell) = AppState::global(cx).shell() else {
        return false;
    };
    let Some(shown) = shell.read(cx).dialog().cloned() else {
        return false;
    };
    shown.entity_id() == dialog
        || shown
            .downcast::<PromptSheet>()
            .is_ok_and(|sheet| sheet.read(cx).covers(dialog))
}

/// A `lycoris_ui::Dialog` confirm or cancel handler that runs `f` on the dialog's view, for
/// as long as the view exists.
pub(crate) fn dialog_handler<V: 'static>(
    cx: &Context<'_, V>,
    f: impl Fn(&mut V, &mut Window, &mut Context<'_, V>) + 'static,
) -> impl Fn(&mut Window, &mut App) + 'static {
    let view = cx.entity().downgrade();
    move |window, cx| {
        // A view that is gone has nothing left to confirm or cancel.
        let _ = view.update(cx, |view, cx| f(view, window, cx));
    }
}
