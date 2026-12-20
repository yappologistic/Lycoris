//! The integrations' actions (`integrations::*`), applied to the active repository's folder.
//! Their default keys are in `assets/keymap/default.toml`.

use gpui::actions;

actions!(
    integrations,
    [
        /// Opens the active repository in the editor (Ctrl+Shift+A).
        OpenInEditor,
        /// Opens a terminal in the active repository's folder (Ctrl+`).
        OpenInTerminal,
        /// Shows the active repository's folder in the file manager (Ctrl+Shift+F).
        RevealInFileManager,
    ]
);
