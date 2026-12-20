//! The stash actions. Their palette entries and application-wide handlers are registered in
//! [`super::init`]; the list's own actions are handled by the Stashes screen.

use gpui::actions;

actions!(
    stashes,
    [
        /// Shows the Stashes screen.
        Show,
        /// Stashes every change in the active repository, untracked files included.
        StashAll,
        /// Asks for a message, then stashes every change in the active repository.
        StashWithMessage,
        /// Applies the selected stash and keeps it.
        ApplySelected,
        /// Applies the selected stash and drops it when it applied cleanly.
        PopSelected,
        /// Drops the selected stash (undoable).
        DropSelected,
        /// Creates a branch from the selected stash and applies the stash on it.
        BranchFromSelected,
        /// Shows how the working tree differs from the selected stash, or goes back to the
        /// stash's own changes.
        CompareWithWorkingTree,
    ]
);
