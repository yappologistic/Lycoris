//! The sync feature's actions: what the sync button and its menu run.

use gpui::actions;

actions!(
    sync,
    [
        /// Pushes the current branch to its upstream, or publishes it when it has none
        /// (Ctrl+Shift+↑).
        Push,
        /// Pulls the current branch from its upstream the way the repository is configured
        /// (Ctrl+Shift+↓).
        Pull,
        /// Pulls the current branch, joining diverged commits with a merge.
        PullMerge,
        /// Pulls the current branch, replaying local commits on the upstream.
        PullRebase,
        /// Fetches every remote (Ctrl+Shift+T).
        Fetch,
        /// Opens the force-push confirmation for the current branch.
        ForcePush,
        /// Pushes the current branch to a remote and makes it the upstream.
        PublishBranch,
        /// Stops the running fetch, pull or push.
        Cancel,
        /// Opens the create-branch dialog to move uncommitted work off a branch that takes no
        /// direct pushes; the switch brings the changes along.
        BranchOff,
        /// Opens "Push to…" for the current branch: another remote or branch name.
        PushTo,
        /// Commits the last commit again as the configured identity, keeping its message and
        /// changes: the fix for a commit GitHub refused for its private email address.
        ReauthorLast,
    ]
);
