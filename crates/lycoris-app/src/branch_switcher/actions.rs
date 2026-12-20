//! The branch switcher's own keys, bound in its `BranchSwitcher` key context.

use gpui::actions;

actions!(
    branch_switcher,
    [
        /// Checks out the selected branch or tag, or creates the branch the filter names
        /// (Enter).
        Checkout,
        /// Moves to the next tab: Branches, Pull requests (with a GitHub remote and an
        /// account), Tags (Ctrl+Tab).
        NextTab,
        /// Checks out the selected pull request (Ctrl+Enter on the Pull requests tab).
        CheckoutPullRequest,
    ]
);
