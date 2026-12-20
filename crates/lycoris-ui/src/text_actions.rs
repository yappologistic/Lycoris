//! Actions and default key bindings of the text fields ([`TextInput`] and [`TextArea`]).
//!
//! The actions are named `text_input::*` in keymaps. [`TextInput`] binds them in the
//! `TextInput` key context and [`TextArea`] in `TextArea`, so they only fire while a field has
//! focus and never shadow the application's shortcuts elsewhere.
//!
//! [`Confirm`] (Enter in a single-line field, Ctrl+Enter in a text area) and [`Cancel`] (Esc)
//! emit an event and then let the keystroke continue, so a palette or dialog that binds the
//! same key in its own context still runs its action.
//!
//! [`TextInput`]: crate::TextInput
//! [`TextArea`]: crate::TextArea

use gpui::{KeyBinding, actions};

actions!(
    text_input,
    [
        /// Deletes the selection or the grapheme before the caret.
        Backspace,
        /// Deletes the selection or the grapheme after the caret.
        Delete,
        /// Deletes back to the start of the previous word.
        DeleteWordLeft,
        /// Deletes up to the end of the next word.
        DeleteWordRight,
        /// Moves the caret one grapheme left, or to the selection's start.
        Left,
        /// Moves the caret one grapheme right, or to the selection's end.
        Right,
        /// Moves the caret to the start of the previous word.
        WordLeft,
        /// Moves the caret to the end of the next word.
        WordRight,
        /// Extends the selection one grapheme left.
        SelectLeft,
        /// Extends the selection one grapheme right.
        SelectRight,
        /// Extends the selection to the start of the previous word.
        SelectWordLeft,
        /// Extends the selection to the end of the next word.
        SelectWordRight,
        /// Moves the caret to the start of the line.
        Home,
        /// Moves the caret to the end of the line.
        End,
        /// Extends the selection to the start of the line.
        SelectToHome,
        /// Extends the selection to the end of the line.
        SelectToEnd,
        /// Moves the caret to the start of the text.
        DocumentStart,
        /// Moves the caret to the end of the text.
        DocumentEnd,
        /// Extends the selection to the start of the text.
        SelectToDocumentStart,
        /// Extends the selection to the end of the text.
        SelectToDocumentEnd,
        /// Moves the caret one visual line up (text areas).
        Up,
        /// Moves the caret one visual line down (text areas).
        Down,
        /// Extends the selection one visual line up (text areas).
        SelectUp,
        /// Extends the selection one visual line down (text areas).
        SelectDown,
        /// Inserts a line break (text areas).
        Newline,
        /// Selects all text.
        SelectAll,
        /// Copies the selection.
        Copy,
        /// Cuts the selection.
        Cut,
        /// Pastes the clipboard.
        Paste,
        /// Undoes the last edit in the field.
        Undo,
        /// Redoes the last undone edit in the field.
        Redo,
        /// Submits the field (Enter; Ctrl+Enter in a text area).
        Confirm,
        /// Cancels (Esc).
        Cancel,
    ]
);

/// Bindings shared by both field kinds, in the given key context.
fn editing_bindings(context: &'static str) -> Vec<KeyBinding> {
    let context = Some(context);
    vec![
        KeyBinding::new("backspace", Backspace, context),
        KeyBinding::new("shift-backspace", Backspace, context),
        KeyBinding::new("delete", Delete, context),
        KeyBinding::new("ctrl-backspace", DeleteWordLeft, context),
        KeyBinding::new("ctrl-delete", DeleteWordRight, context),
        KeyBinding::new("left", Left, context),
        KeyBinding::new("right", Right, context),
        KeyBinding::new("ctrl-left", WordLeft, context),
        KeyBinding::new("ctrl-right", WordRight, context),
        KeyBinding::new("shift-left", SelectLeft, context),
        KeyBinding::new("shift-right", SelectRight, context),
        KeyBinding::new("ctrl-shift-left", SelectWordLeft, context),
        KeyBinding::new("ctrl-shift-right", SelectWordRight, context),
        KeyBinding::new("home", Home, context),
        KeyBinding::new("end", End, context),
        KeyBinding::new("shift-home", SelectToHome, context),
        KeyBinding::new("shift-end", SelectToEnd, context),
        KeyBinding::new("ctrl-home", DocumentStart, context),
        KeyBinding::new("ctrl-end", DocumentEnd, context),
        KeyBinding::new("ctrl-shift-home", SelectToDocumentStart, context),
        KeyBinding::new("ctrl-shift-end", SelectToDocumentEnd, context),
        KeyBinding::new("ctrl-a", SelectAll, context),
        KeyBinding::new("ctrl-c", Copy, context),
        KeyBinding::new("ctrl-insert", Copy, context),
        KeyBinding::new("ctrl-x", Cut, context),
        KeyBinding::new("shift-delete", Cut, context),
        KeyBinding::new("ctrl-v", Paste, context),
        KeyBinding::new("shift-insert", Paste, context),
        KeyBinding::new("ctrl-z", Undo, context),
        KeyBinding::new("ctrl-shift-z", Redo, context),
        KeyBinding::new("ctrl-y", Redo, context),
        KeyBinding::new("escape", Cancel, context),
    ]
}

/// The default bindings of both field kinds.
pub(crate) fn bindings() -> Vec<KeyBinding> {
    let mut bindings = editing_bindings("TextInput");
    bindings.push(KeyBinding::new("enter", Confirm, Some("TextInput")));

    bindings.extend(editing_bindings("TextArea"));
    let area = Some("TextArea");
    bindings.extend([
        KeyBinding::new("up", Up, area),
        KeyBinding::new("down", Down, area),
        KeyBinding::new("shift-up", SelectUp, area),
        KeyBinding::new("shift-down", SelectDown, area),
        KeyBinding::new("enter", Newline, area),
        KeyBinding::new("shift-enter", Newline, area),
        KeyBinding::new("ctrl-enter", Confirm, area),
    ]);
    bindings
}
