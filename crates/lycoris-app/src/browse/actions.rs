//! The Code screen's actions (`browse::*`). Their default keys are in the `# Code` section
//! of `assets/keymap/default.toml`.
//!
//! `Show` and the commands that open something ("Go to file…", "Search code…", "Browse
//! another branch, tag or commit…", "Show README and About", "Find in file", "Go to
//! line…", "Open file on GitHub") are palette commands. Moving
//! in the tree, in a picker and in the search results works only inside those lists, the
//! file commands act on the file under the keyboard, and [`OpenCode`] carries where to go,
//! so it is dispatched in code only. The palette coverage test (`tests/it/palette.rs`)
//! names each one that is not a command.

use std::path::PathBuf;

use bstr::BString;
use gpui::{Action, actions};

actions!(
    browse,
    [
        /// Shows the Code screen.
        Show,
        /// Opens "Go to file": the files of the shown revision, narrowed by typing.
        GoToFile,
        /// Opens the code search over the shown revision (`git grep`).
        SearchCode,
        /// Opens the ref picker: show the files of another branch, tag or commit.
        PickRevision,
        /// Moves the tree's selection to the next row.
        SelectNext,
        /// Moves the tree's selection to the previous row.
        SelectPrevious,
        /// Expands the selected folder, or moves into it when it is open.
        Expand,
        /// Collapses the selected folder, or moves to its parent.
        Collapse,
        /// Opens the selected file, or opens and closes the selected folder.
        Open,
        /// Moves focus from the file back to the tree.
        Back,
        /// Copies a link to the shown file on GitHub at the shown commit, with the cursor's
        /// lines.
        CopyPermalink,
        /// Opens the shown file in the editor, at the cursor's line.
        OpenInEditor,
        /// Opens the blame of the shown file at the shown commit.
        Blame,
        /// Opens the history of the shown file, from the shown commit back.
        FileHistory,
        /// Switches a Markdown file between its rendering and its source.
        TogglePreview,
        /// Shows the repository's README and About again (closes the shown file).
        ShowOverview,
        /// Moves the search's selection to the next result.
        NextResult,
        /// Moves the search's selection to the previous result.
        PreviousResult,
        /// Searches as a regular expression, or as plain text again.
        ToggleRegex,
        /// Makes the search match letter case, or ignore it again.
        ToggleCase,
        /// Shows the files of the commit selected in History.
        BrowseCommit,
        /// Opens the find field of the shown file (`Ctrl+F` in the file): every match is
        /// marked, Enter and `F3` go to the next one, Shift+Enter and Shift+`F3` to the
        /// previous one, Esc closes.
        Find,
        /// Opens the line field of the shown file (`Ctrl+G` in the file): Enter moves the
        /// cursor to the typed line.
        GoToLine,
        /// Opens what the Code screen shows on GitHub (`Ctrl+Shift+G` in the screen): the
        /// open file at the shown commit and the cursor's lines, else the commit's tree.
        OpenOnGitHub,
    ]
);

/// Opens the Code screen on a place in a repository: the tree at `rev`, with `path` shown
/// (a file in the viewer, scrolled to `line`; a folder expanded and selected).
///
/// - `repo_path` is the repository's working directory. A repository of the workspace that
///   is not the active one becomes active first. A path that reaches a listed repository
///   through a symbolic link is resolved (in the background) and opens it; a path the
///   workspace does not hold is said in a toast.
/// - `rev` is anything git resolves to a commit (a branch, a tag, an id, `HEAD~2`); `None`
///   is `HEAD`, which the screen then follows as it moves. A revision that names nothing
///   is told in a toast and the screen stays where it was.
/// - `path` is relative to the repository's root; empty is the root.
/// - `line` is 1-based and only means something for a file.
///
/// Sent by the History menu ("Browse files at this commit"), by links to a file on GitHub
/// and by `lycoris <file>` on the command line. Dispatched in code only (it carries a
/// place), so it cannot be built from a keymap file.
#[derive(Clone, Debug, PartialEq, Eq, Action)]
#[action(namespace = browse, no_json)]
pub struct OpenCode {
    /// The repository's working directory.
    pub repo_path: PathBuf,
    /// The revision to browse; `None` follows `HEAD`.
    pub rev: Option<String>,
    /// The file or folder, relative to the repository's root; empty for the root.
    pub path: BString,
    /// The 1-based line to show in a file.
    pub line: Option<u32>,
}
