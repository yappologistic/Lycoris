//! The diff pane's actions. Their default bindings are in the `Diff` context of
//! `assets/keymap/default.toml`, so they work in every screen that hosts a [`DiffPane`]; the
//! view's own keys (cursor, selection, hunks, F3) belong to `lycoris_ui::diff_actions`.
//!
//! [`DiffPane`]: super::DiffPane

use gpui::actions;

actions!(
    diff_pane,
    [
        /// Opens the find field of the focused diff and selects its text.
        Find,
        /// Wraps long lines instead of scrolling them sideways (the `diff.wrap` setting).
        ToggleWrap,
        /// Switches between the unified and the split layout (the `diff.view` setting).
        ToggleLayout,
        /// Asks the screen to show the next file of its list.
        NextFile,
        /// Asks the screen to show the previous file of its list.
        PreviousFile,
    ]
);
