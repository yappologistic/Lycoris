//! The pull request list's actions: showing the screen (`Workspace` keys), and acting on the
//! selected row and the filter (`PullRequestList` and `PullRequestFilter` keys), and moving
//! between the tabs (the dashboard's sections too).

use gpui::actions;

actions!(
    screens,
    [
        /// Shows the Pull requests screen (Ctrl+3).
        PullRequests,
    ]
);

actions!(
    pull_requests,
    [
        /// Opens the selected pull request's detail (Enter).
        Open,
        /// Checks out the selected pull request's branch (Ctrl+Enter).
        Checkout,
        /// Moves the focus to the list's filter field (`/`, Ctrl+F).
        Filter,
        /// Accepts the highlighted filter completion (Tab while completions show).
        AcceptCompletion,
        /// Shows the next tab, after the last the first (Ctrl+Tab); the dashboard's next
        /// section.
        NextTab,
        /// Shows the previous tab, before the first the last (Ctrl+Shift+Tab); the
        /// dashboard's previous section.
        PreviousTab,
    ]
);
