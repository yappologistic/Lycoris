//! The conflict editor's actions. They work while the editor has focus; the palette offers
//! them there. Default bindings are in the `# Conflicts` section of
//! `assets/keymap/default.toml`, in the `ConflictEditor` key context.

use gpui::actions;

actions!(
    conflict_editor,
    [
        /// Moves to the next conflict block (F7).
        NextConflict,
        /// Moves to the previous conflict block (Shift+F7).
        PreviousConflict,
        /// Resolves the current block with git's "ours" side, the current one (Alt+1).
        TakeOurs,
        /// Resolves the current block with git's "theirs" side, the incoming one (Alt+2).
        TakeTheirs,
        /// Resolves the current block with both sides, the current one first (Alt+3).
        TakeBoth,
        /// Resolves the current block with both sides, the incoming one first.
        TakeBothTheirsFirst,
        /// Edits the current block's text by hand (Enter).
        EditBlock,
        /// Shows or hides the common ancestor beside the two sides.
        ToggleBase,
        /// Takes back the last choice made in the editor (Ctrl+Z).
        UndoChoice,
        /// Makes the last choice taken back again (Ctrl+Shift+Z).
        RedoChoice,
        /// Saves the result and marks the file resolved (Ctrl+S).
        SaveResolution,
        /// Closes the editor; asks first when choices would be lost (Esc).
        CloseEditor,
    ]
);
