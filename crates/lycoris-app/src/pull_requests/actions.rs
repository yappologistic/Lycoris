//! The pull request actions. `Create` and `Preview` are tier-1 items other features dispatch
//! (a branch's secondary actions in the palette); all four are palette commands.
//! [`OpenPullRequest`] opens any pull request's detail: the list, the Inbox, the title-bar
//! indicator and search dispatch it with data.

use gpui::{Action, actions};
use lycoris_git::RemoteRepo;

actions!(
    pull_requests,
    [
        /// Opens the create-pull-request dialog for the current branch on its Write tab
        /// (Ctrl+R).
        Create,
        /// Opens the create-pull-request dialog on its Changes tab: the commits and the diff
        /// the pull request would contain (Ctrl+Alt+P).
        Preview,
        /// Opens the current branch's pull request on GitHub.
        OpenOnGitHub,
        /// Opens the checks popover under the title-bar indicator, or closes it. In a pull
        /// request's detail it shows the Checks tab instead (Alt+3).
        ShowChecks,
        /// Shows the Conversation tab of the pull request detail (Alt+1).
        ShowConversation,
        /// Shows the Commits tab of the pull request detail (Alt+2).
        ShowCommits,
        /// Edits the title of the pull request the detail shows (F2).
        EditTitle,
        /// Opens the merge confirmation of the pull request the detail shows; offered while
        /// GitHub lets it merge.
        Merge,
        /// Marks the draft the detail shows ready for review.
        MarkReady,
        /// Converts the open pull request the detail shows to a draft.
        ConvertToDraft,
        /// Opens the base branch picker of the open pull request the detail shows.
        ChangeBase,
        /// Checks out the pull request the detail shows, merges its base in and opens the
        /// conflicts; offered while GitHub says it conflicts.
        ResolveConflicts,
        /// Opens the pull request above the one the detail shows in its stack
        /// (Alt+Shift+Up).
        StackUp,
        /// Opens the pull request below the one the detail shows in its stack
        /// (Alt+Shift+Down).
        StackDown,
        /// Puts the pull request the detail shows on the stack of the open one whose branch it
        /// is based on.
        LinkToStack,
        /// Takes the stack of the pull request the detail shows apart, after a confirmation.
        Unstack,
        /// Copies the link of the pull request the detail shows, or the one selected in the
        /// list.
        CopyLink,
        /// Leaves the pull request detail for the list (Esc).
        Back,
        /// Closes the pull request the detail shows, without merging.
        Close,
        /// Reopens the closed pull request the detail shows.
        Reopen,
        /// Focuses the comment composer of the pull request the detail shows (`c`);
        /// Ctrl+Enter there posts.
        Comment,
    ]
);

/// Shows pull request `number` of `repo` in the Pull requests screen's detail: header,
/// conversation, commits and checks. The repository need not be added to Lycoris; features
/// that need a local clone say so in the detail.
///
/// Dispatched in code only (it carries data), so it cannot be built from a keymap file.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Action)]
#[action(namespace = pull_requests, no_json)]
pub struct OpenPullRequest {
    /// The hosted repository: host, owner and name.
    pub repo: RemoteRepo,
    /// The pull request's number.
    pub number: u64,
}
