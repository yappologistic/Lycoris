//! The issue actions. [`OpenIssue`] is the tier-1 item other features dispatch with data (the
//! Inbox, search); the rest are palette commands and key bindings, handled in
//! [`super::init`] or by the Issues screen's list.

use gpui::{Action, actions};
use lycoris_git::RemoteRepo;

actions!(
    screens,
    [
        /// Shows the Issues screen (Ctrl+4).
        Issues,
    ]
);

actions!(
    issues,
    [
        /// Opens the new-issue sheet for the active repository (Ctrl+I).
        Create,
        /// Opens the selected issue of the list (Enter).
        Open,
        /// Focuses the list's filter field (`/`, Ctrl+F).
        Filter,
        /// Takes the highlighted (or first) suggestion of the filter field (Tab).
        AcceptCompletion,
        /// Goes back from an issue or the new-issue sheet to the list (Esc).
        Back,
        /// Creates the issue the new-issue sheet describes (Ctrl+Enter).
        SubmitIssue,
        /// Opens the issue shown, or the selected one, on GitHub.
        OpenOnGitHub,
        /// Copies the link of the issue shown, or the selected one.
        CopyLink,
        /// Creates a branch for the issue shown, or the selected one, and checks it out.
        CreateBranch,
        /// Closes the issue shown as completed.
        Close,
        /// Closes the issue shown as not planned.
        CloseNotPlanned,
        /// Reopens the issue shown.
        Reopen,
        /// Focuses the comment composer of the issue shown (`c`); Ctrl+Enter there posts.
        Comment,
        /// Pins the issue shown above the repository's issue list.
        Pin,
        /// Unpins the issue shown.
        Unpin,
        /// Edits the title of the issue shown (F2), when the viewer may edit it.
        EditTitle,
    ]
);

/// Shows issue `number` of `repo` in the Issues screen's detail: header, conversation,
/// linked pull requests and sub-issue progress.
///
/// The repository need not be the active one, nor added to Lycoris: the detail names its
/// repository when it differs from the active one, and Esc returns to the active
/// repository's list. Creating a branch needs the issue's repository to be the active one.
/// Without an active GitHub repository there is no Issues screen to show it in, so the
/// issue opens on GitHub instead.
///
/// Dispatched in code only (it carries data), so it cannot be built from a keymap file.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Action)]
#[action(namespace = issues, no_json)]
pub struct OpenIssue {
    /// The hosted repository: host, owner and name.
    pub repo: RemoteRepo,
    /// The issue's number.
    pub number: u64,
}
