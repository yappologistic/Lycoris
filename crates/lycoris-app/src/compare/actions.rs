//! The compare view's actions. [`Open`] and [`CompareWith`] run from anywhere; the rest work
//! while the view has focus, and the palette offers them there. Default bindings are in the
//! `# History` section of `assets/keymap/default.toml`: the list's keys in the `CompareList`
//! key context; Left, Right and Esc in `Compare`.

use gpui::{Action, actions};

actions!(
    compare,
    [
        /// Asks for a branch, tag or commit and compares the current branch with it
        /// (Ctrl+Shift+B).
        Open,
        /// Selects the next (older) commit (Down).
        SelectNext,
        /// Selects the previous (newer) commit (Up).
        SelectPrevious,
        /// Selects the newest commit (Home).
        SelectFirst,
        /// Selects the oldest commit listed (End).
        SelectLast,
        /// Shows the next tab: Behind, Ahead, Files (Right).
        NextTab,
        /// Shows the previous tab (Left).
        PreviousTab,
        /// Shows the selected commit in History (Enter).
        ShowCommit,
        /// Opens the merge dialog for the compared branch (the header's "Merge into
        /// current").
        MergeIntoCurrent,
        /// Leaves the comparison (Esc).
        Close,
    ]
);

/// Compares the current branch with the branch, tag or commit `name`. The Branches screen and
/// the branch switcher send it for a branch.
///
/// Dispatched in code only (it carries a name), so it cannot be built from a keymap file.
#[derive(Clone, Debug, PartialEq, Eq, Action)]
#[action(namespace = compare, no_json)]
pub struct CompareWith {
    /// What to compare with, as git resolves it: `main`, `origin/main`, `v1.0`, a commit id.
    pub name: String,
}
