//! Go to anything (Ctrl+P): one field that finds a repository, branch, tag, commit,
//! file or open pull request and goes there.
//!
//! It is the palette overlay opened in its go-to mode (`palette::Mode::GoTo`): the shell
//! handles [`Toggle`], and the palette's search lists, grouped:
//!
//! - repositories (Enter switches to it), branches (checks it out), tags (checks it out with
//!   a detached `HEAD`), files of the index (opens it in the editor) and open pull requests
//!   from the cache (opens it on GitHub), matched fuzzily;
//! - a commit when the text reads as a revision: an id prefix, `HEAD~3`, `main^`, resolved by
//!   git (Enter shows it in History through `history::ShowCommit`);
//! - the item a pasted GitHub link names (`url`), when it is the active repository's.
//!
//! Tab lists the selected item's other actions. The palette's prefixes work here too, so
//! `:42` goes to line 42 of the focused diff and `#12` finds pull request 12.
//!
//! # Threading
//!
//! The index paths are read once per opening on the background executor, and every query is
//! matched there, a newer query stopping the older one (`palette::search`).

pub(crate) mod url;

use gpui::{App, actions};

use crate::commands::{Category, Command, CommandRegistry};

actions!(
    goto,
    [
        /// Opens go to anything, or closes it when it is open (Ctrl+P).
        Toggle,
    ]
);

/// Registers the palette command.
pub(crate) fn init(cx: &mut App) {
    CommandRegistry::register(
        Command::new(Toggle, "Go to anything", Category::View).synonyms(&[
            "find file",
            "open file",
            "jump",
            "go to commit",
        ]),
        cx,
    );
}
