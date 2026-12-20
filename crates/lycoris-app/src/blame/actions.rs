//! The blame sheet's actions. [`Open`] runs from anywhere; the rest work while the sheet has
//! focus, and the palette offers them there. Default bindings are in the `# Blame` section of
//! `assets/keymap/default.toml`, in the `Blame` key context (single letters and Enter only
//! while the file itself has focus: `Blame > CodeView`).

use gpui::actions;

actions!(
    blame,
    [
        /// Asks for a file of the active repository and opens its blame at `HEAD`.
        Open,
        /// Shows the commit of the line under the cursor in History (Enter).
        ShowCommit,
        /// Blames the file as it was just before the commit of the line under the cursor (B).
        BlamePrior,
        /// Opens the history of the selected lines (L).
        LineHistory,
        /// Returns to the blame shown before the last "blame prior" (Alt+Left).
        Back,
        /// Copies a link to the selected lines at the blamed commit (Ctrl+Alt+C).
        CopyPermalink,
        /// Opens the find field (Ctrl+F).
        Find,
        /// Opens the go-to-line field (Ctrl+G).
        GoToLine,
        /// Closes the sheet (Esc).
        Close,
    ]
);
