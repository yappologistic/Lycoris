//! The conflicts panel's actions. They act on the panel's selected file, so they work only
//! while the panel has focus (F6 reaches it); the palette offers them there. Default bindings
//! are in the `# Operations, conflicts, history editing and undo` section of
//! `assets/keymap/default.toml`.

use gpui::actions;

actions!(
    conflicts,
    [
        /// Resolves the selected file with git's "ours" side, the current one (Alt+1).
        UseOurs,
        /// Resolves the selected file with git's "theirs" side, the incoming one (Alt+2).
        UseTheirs,
        /// Stages the selected file as edited, once its conflict markers are gone (Alt+3).
        MarkResolved,
        /// Deletes the selected file to resolve its conflict (Shift+Delete).
        DeleteFile,
        /// Opens the selected file in the conflict editor (Enter).
        OpenEditor,
        /// Opens the selected file in the external merge tool set in Settings
        /// (`git mergetool`).
        OpenMergeTool,
    ]
);
