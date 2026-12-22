//! The History screen's actions (`history::*`). Their default keys are in the `# History`
//! section of `assets/keymap/default.toml`. The actions on the selected commits are also
//! palette commands; moving in the commit list and between it and a commit's files work
//! only inside the list, and `ShowCommit` (it carries a commit) runs from go to anything.
//! The palette coverage test (`tests/it/palette.rs`) names each one that is not a command.
//!
//! The list's movement actions are handled by the commit list itself; everything that acts
//! on the selected commits is handled by the screen, so the same action runs from a key, a
//! context menu item, the floating action bar or the palette.

use gpui::{Action, actions};
use lycoris_git::Oid;

actions!(
    history,
    [
        /// Shows the History screen.
        Show,
        /// Moves the selection to the next (older) commit.
        SelectNext,
        /// Moves the selection to the previous (newer) commit.
        SelectPrevious,
        /// Extends the selection to the next (older) commit.
        ExtendNext,
        /// Extends the selection to the previous (newer) commit.
        ExtendPrevious,
        /// Selects the commit `HEAD` points at.
        JumpToHead,
        /// Copies the selected commit's full SHA.
        CopySha,
        /// Copies the selected commit's short SHA.
        CopyShortSha,
        /// Copies the selected commit's message.
        CopyMessage,
        /// Moves focus from the list to the selected commit's files.
        OpenFiles,
        /// Moves focus from the files back to the commit list.
        Back,
        /// Gives the selected commit a new message, in an editor in the detail pane.
        Reword,
        /// Melds the selected commit into its parent with a combined message; with several
        /// commits selected, melds them into one.
        SquashIntoParent,
        /// Melds the selected commit into its parent, keeping the parent's message; with
        /// several commits selected, melds them into the oldest one.
        FixupIntoParent,
        /// Leaves the selected commits out of the branch.
        Drop,
        /// Moves the selected commits above the newer commit next to them.
        MoveUp,
        /// Moves the selected commits below the older commit next to them.
        MoveDown,
        /// Opens the history editor with every commit from the selected one up to `HEAD`.
        EditHistoryFromHere,
        /// Creates a branch at the selected commit.
        CreateBranchHere,
        /// Creates a tag at the selected commit.
        CreateTagHere,
        /// Switches to the selected commit without a branch.
        CheckoutCommit,
        /// Creates a commit that undoes the selected commit.
        RevertCommit,
        /// Applies the selected commits on top of the current branch.
        CherryPick,
        /// Applies the selected commits on top of another local branch, picked from a list,
        /// without touching the checkout.
        CherryPickOnto,
        /// Folds the staged changes into the selected commit of the current branch.
        AmendWithStaged,
        /// Moves the selected commits, the newest unpushed ones of the current branch, to a
        /// new branch.
        MoveToNewBranch,
        /// Opens the split editor, which makes two commits of the selected one.
        SplitCommit,
        /// Resets the current branch to the selected commit (soft, mixed or hard).
        ResetToHere,
        /// Opens the selected commit on GitHub.
        ViewOnGitHub,
        /// Shows or hides the graph column.
        ToggleGraph,
    ]
);

/// Shows the History screen with commit `oid` selected and its detail open, reading pages
/// until the commit is loaded or the history ends. A commit outside the shown scope (on
/// another branch) widens the list to every branch and tag. Go to anything sends it for a
/// commit; nothing happens without an active repository.
///
/// Dispatched in code only (it carries a commit), so it cannot be built from a keymap file.
#[derive(Clone, Debug, PartialEq, Eq, Action)]
#[action(namespace = history, no_json)]
pub struct ShowCommit {
    /// The commit to show.
    pub oid: Oid,
}
