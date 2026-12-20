//! Actions and default key bindings of the diff view, bound in the `Diff`
//! key context that [`DiffView`](crate::DiffView) sets. The find keys and copying selected
//! text (`Ctrl+C` and `Ctrl+Insert`, with the text fields'
//! [`Copy`](struct@crate::text_actions::Copy) action) are also bound in
//! the `CodeView` context of [`CodeView`](crate::CodeView).
//!
//! Find (`Ctrl+F`), wrap (`Alt+Z`), layout (`Ctrl+Alt+V`) and next file (`Ctrl+Alt+↓`) belong
//! to the screen that hosts the view, which owns the find field and the settings.

use gpui::{KeyBinding, actions};

use crate::text_actions::Copy;

actions!(
    diff,
    [
        /// Moves the line cursor down one line.
        CursorDown,
        /// Moves the line cursor up one line.
        CursorUp,
        /// Moves the line cursor down a page.
        PageDown,
        /// Moves the line cursor up a page.
        PageUp,
        /// Moves the line cursor to the first line.
        CursorFirst,
        /// Moves the line cursor to the last line.
        CursorLast,
        /// Extends the line selection down from where it started.
        ExtendDown,
        /// Extends the line selection up from where it started.
        ExtendUp,
        /// Selects or deselects the lines under the cursor.
        ToggleLine,
        /// Runs the hunk action (stage or unstage) on the hunk under the cursor.
        HunkAction,
        /// Runs the file action (stage or unstage the whole file).
        FileAction,
        /// Moves the cursor to the next hunk.
        NextHunk,
        /// Moves the cursor to the previous hunk.
        PreviousHunk,
        /// Moves to the next find match.
        NextMatch,
        /// Moves to the previous find match.
        PreviousMatch,
    ]
);

/// The default bindings in the `Diff` and `CodeView` contexts. A diff's keys never act
/// while a text area inside it has focus (a review comment composer under a line): `space`,
/// `[` and `]` would otherwise be taken from what is typed.
pub(crate) fn bindings() -> Vec<KeyBinding> {
    let context = Some("Diff && !TextArea");
    let code = Some("CodeView");
    vec![
        KeyBinding::new("down", CursorDown, context),
        KeyBinding::new("up", CursorUp, context),
        KeyBinding::new("pagedown", PageDown, context),
        KeyBinding::new("pageup", PageUp, context),
        KeyBinding::new("home", CursorFirst, context),
        KeyBinding::new("end", CursorLast, context),
        KeyBinding::new("shift-down", ExtendDown, context),
        KeyBinding::new("shift-up", ExtendUp, context),
        KeyBinding::new("space", ToggleLine, context),
        KeyBinding::new("enter", HunkAction, context),
        KeyBinding::new("shift-enter", FileAction, context),
        KeyBinding::new("alt-down", NextHunk, context),
        KeyBinding::new("alt-up", PreviousHunk, context),
        KeyBinding::new("]", NextHunk, context),
        KeyBinding::new("[", PreviousHunk, context),
        KeyBinding::new("f3", NextMatch, context),
        KeyBinding::new("shift-f3", PreviousMatch, context),
        KeyBinding::new("f3", NextMatch, code),
        KeyBinding::new("shift-f3", PreviousMatch, code),
        // Copying selected text, with the text fields' action.
        KeyBinding::new("ctrl-c", Copy, context),
        KeyBinding::new("ctrl-insert", Copy, context),
        KeyBinding::new("ctrl-c", Copy, code),
        KeyBinding::new("ctrl-insert", Copy, code),
    ]
}
