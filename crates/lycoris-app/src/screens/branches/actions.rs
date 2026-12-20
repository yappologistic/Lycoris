//! The branches feature's actions: the screen, the switcher shortcut, branch writes on the
//! current branch (`Workspace` keys) and on the selected row (`BranchList` keys), and
//! [`CreateBranch`], which other screens dispatch with a start commit.

use gpui::{Action, actions};
use lycoris_git::Oid;

actions!(
    branches,
    [
        /// Shows the Branches screen.
        Show,
        /// Opens the branch switcher in the title bar (Ctrl+B).
        Switch,
        /// Opens the create-branch dialog based on the current branch (Ctrl+Shift+N).
        New,
        /// Opens the rename dialog for the current branch (Ctrl+Shift+R).
        Rename,
        /// Opens the rebase picker for the current branch (Ctrl+Shift+E).
        RebaseCurrent,
        /// Checks out the branch selected in the Branches list (Enter).
        CheckoutSelected,
        /// Renames the branch selected in the Branches list (F2).
        RenameSelected,
        /// Deletes the branch selected in the Branches list (Delete).
        DeleteSelected,
        /// Opens the current branch's comparison with its base on GitHub (Ctrl+Shift+C).
        CompareOnGitHub,
        /// Opens the current branch's files on GitHub (Ctrl+Alt+B).
        OpenBranchOnGitHub,
        /// Opens "Clean up branches": the merged branches and those whose upstream is gone,
        /// to delete together.
        CleanUp,
        /// Asks to delete the current branch, switching to the default branch first
        /// (Ctrl+Shift+D).
        DeleteCurrent,
        /// Copies the current branch's name.
        CopyCurrentName,
    ]
);

/// Opens the create-branch dialog starting at `start` ("Create branch here…" in History),
/// or at the current branch when `start` is `None`.
///
/// Dispatched in code only (it carries a commit), so it cannot be built from a keymap file.
#[derive(Clone, Debug, Default, PartialEq, Eq, Action)]
#[action(namespace = branches, no_json)]
pub struct CreateBranch {
    /// The commit the new branch points at; `None` for `HEAD`.
    pub start: Option<Oid>,
}
