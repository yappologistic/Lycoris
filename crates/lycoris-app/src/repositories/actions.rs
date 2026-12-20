//! The repositories feature's actions (`repositories::*`). Their default keys are in
//! `assets/keymap/default.toml`, their palette commands in [`super::init`].

use gpui::actions;

actions!(
    repositories,
    [
        /// Opens the repository switcher in the title bar (Ctrl+T).
        Switch,
        /// Opens the "Create a new repository" dialog (Ctrl+N).
        Create,
        /// Asks for a folder and adds the repository in it (Ctrl+O).
        AddLocal,
        /// Opens the clone dialog (Ctrl+Shift+O).
        Clone,
        /// Removes the active repository from the list; its files stay on disk (Ctrl+Backspace).
        Remove,
        /// Opens the active repository's page on GitHub (Ctrl+Shift+G).
        OpenOnGitHub,
        /// Opens the "Publish repository" dialog for the active repository, which has no GitHub
        /// remote yet (the sync button's "Publish repository" state dispatches it).
        PublishRepository,
        /// Moves the repository highlighted in the switcher up within its group: the manual
        /// order, saved for the next run (Alt+Up).
        MoveRepositoryUp,
        /// Moves the highlighted repository down within its group (Alt+Down).
        MoveRepositoryDown,
        /// Opens "New repository from template": one of your template repositories on
        /// GitHub becomes a new repository, which is then cloned.
        CreateFromTemplate,
        /// Asks for a folder and lists every repository under it, to add several at once.
        ScanFolder,
        /// Opens the active repository's settings sheet: remotes, identity, account and
        /// editor, submodules.
        Settings,
    ]
);
