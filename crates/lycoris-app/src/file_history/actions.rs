//! The file history sheet's actions. [`Open`] runs from anywhere; the rest work while the
//! sheet has focus, and the palette offers them there. Default bindings are in the `# Blame`
//! section of `assets/keymap/default.toml`: the list's keys in the `FileHistoryList` key
//! context, Esc in `FileHistory`, the file picker's arrows in `FilePicker`.

use gpui::actions;

actions!(
    file_history,
    [
        /// Asks for a file of the active repository and opens its history from `HEAD`.
        Open,
        /// Selects the next (older) commit (Down).
        SelectNext,
        /// Selects the previous (newer) commit (Up).
        SelectPrevious,
        /// Selects the newest commit (Home).
        SelectFirst,
        /// Selects the oldest commit read so far (End).
        SelectLast,
        /// Shows the selected commit in History (Enter).
        ShowCommit,
        /// Blames the file as it was at the selected commit (B).
        Blame,
        /// Turns following the file across renames on or off (the header's "Follow renames").
        ToggleFollow,
        /// Closes the sheet (Esc).
        Close,
        /// Highlights the next file in the file picker (Down).
        PickNext,
        /// Highlights the previous file in the file picker (Up).
        PickPrevious,
    ]
);
