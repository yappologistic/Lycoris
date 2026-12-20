//! Undo and redo of repository operations.

use gpui::actions;

actions!(
    undo,
    [
        /// Undoes the newest operation in the active repository (Ctrl+Z).
        Undo,
        /// Redoes the newest undo of this session in the active repository (Ctrl+Shift+Z).
        Redo,
    ]
);
