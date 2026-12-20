//! The Changes screen's actions. Default bindings are in the `# Changes` section of
//! `assets/keymap/default.toml`. Those that make sense from anywhere are also palette
//! commands (`changes::init`); the file list's own keys (staging, selection, moving into the
//! diff, discarding, recalling the last message) work only inside the list, and the palette
//! coverage test (`tests/it/palette.rs`, `LIST_LOCAL`) names each of them.

use gpui::actions;

actions!(
    changes,
    [
        /// Shows the Changes screen (Ctrl+1).
        Show,
        /// Stages the selected files, or unstages them when they are all staged, then moves
        /// to the next file (Space).
        ToggleStage,
        /// Moves the keyboard into the diff of the selected file (Enter).
        FocusDiff,
        /// Selects every file in the list (Ctrl+A).
        SelectAll,
        /// Extends the selection to the next file (Shift+↓).
        ExtendNext,
        /// Extends the selection to the previous file (Shift+↑).
        ExtendPrevious,
        /// Stages every change (Ctrl+Alt+A).
        StageAll,
        /// Unstages everything (Ctrl+Alt+Shift+A).
        UnstageAll,
        /// Discards every local change, undoably (Ctrl+Shift+Backspace).
        DiscardAll,
        /// Discards the selected files, or in the diff the selected lines or the hunk under
        /// the cursor, undoably (Delete, Backspace).
        Discard,
        /// Shows and focuses the file filter (Ctrl+L).
        Filter,
        /// Moves the keyboard into the commit summary (Ctrl+G).
        FocusSummary,
        /// Commits what is staged (Ctrl+Enter).
        Commit,
        /// Commits what is staged, then pushes (Ctrl+Shift+Enter).
        CommitAndPush,
        /// Puts an earlier commit message into an empty summary (Alt+↑).
        RecallMessage,
        /// Shows or hides the line-selection gutter of the diff (L).
        ToggleLineSelection,
        /// Loads the last commit's message and replaces that commit on the next commit.
        AmendLastCommit,
        /// Undoes the last commit, keeping its changes staged and its message in the composer.
        UndoLastCommit,
        /// Switches between the simple list and the staged and unstaged sections.
        ToggleStagingMode,
        /// Switches the file list between a flat list and folders.
        ToggleTree,
    ]
);
