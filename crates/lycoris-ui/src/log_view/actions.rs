//! The log viewer's actions, bound in the `LogView` key context that
//! [`LogView`](super::LogView) sets.
//!
//! [`Find`] (Ctrl+F) and [`NextError`] (Ctrl+E) are the application's to bind (the
//! default keymap allocates them). Enter and F3 step to the next match, Shift+Enter and
//! Shift+F3 to the previous one, and Ctrl+C copies the marked line, with the diff view's and
//! the text fields' actions; [`bindings`] binds those.

use gpui::{KeyBinding, actions};

use crate::diff_actions::{NextMatch, PreviousMatch};
use crate::text_actions::Copy;

actions!(
    log_view,
    [
        /// Opens the find field above the log and moves focus into it.
        Find,
        /// Jumps to the next `##[error]` line (the first one on the first press), or to the
        /// next warning when there are no errors.
        NextError,
    ]
);

/// The component's own bindings in the `LogView` context.
pub(crate) fn bindings() -> Vec<KeyBinding> {
    let context = Some("LogView");
    vec![
        KeyBinding::new("enter", NextMatch, context),
        KeyBinding::new("shift-enter", PreviousMatch, context),
        KeyBinding::new("f3", NextMatch, context),
        KeyBinding::new("shift-f3", PreviousMatch, context),
        KeyBinding::new("ctrl-c", Copy, context),
        KeyBinding::new("ctrl-insert", Copy, context),
    ]
}
