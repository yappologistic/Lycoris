//! What a stash row shows, derived from git's stash message and time.
//!
//! git records `WIP on <branch>: <short oid> <subject>` for a stash made without a message and
//! `On <branch>: <message>` for one with a message (`(no branch)` when `HEAD` was detached).
//! The row shows the message, or "WIP on `<branch>`" in a quieter colour for git's automatic
//! one, and the branch, the age and the number of files on the meta line.

use bstr::ByteSlice as _;
use gpui::SharedString;
use lycoris_git::{Oid, Stash};

/// One stash as the list shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StashEntry {
    /// Its position: 0 is the newest (`stash@{0}`).
    pub index: usize,
    /// The stash commit.
    pub oid: Oid,
    /// The message the user gave, or "WIP on `<branch>`" for git's automatic one.
    pub title: SharedString,
    /// Whether `title` is git's automatic message rather than one the user wrote.
    pub automatic: bool,
    /// The branch the stash was made on; `None` when `HEAD` was detached or the message is
    /// not in git's format (a stash made by another tool).
    pub branch: Option<SharedString>,
    /// When it was made, in seconds since the Unix epoch.
    pub time: i64,
    /// Whether it holds untracked files (in its third parent).
    pub has_untracked: bool,
}

impl StashEntry {
    /// The entry for `stash`.
    pub fn new(stash: &Stash) -> StashEntry {
        let message = stash.message.to_str_lossy();
        let message = message.trim();
        let (title, automatic, branch) = if let Some(rest) = message.strip_prefix("WIP on ") {
            let branch = rest.split_once(": ").map_or(rest, |(branch, _)| branch);
            (format!("WIP on {branch}"), true, branch_name(branch))
        } else if let Some((branch, text)) = message
            .strip_prefix("On ")
            .and_then(|rest| rest.split_once(": "))
        {
            (text.to_owned(), false, branch_name(branch))
        } else {
            (message.to_owned(), false, None)
        };
        StashEntry {
            index: stash.index,
            oid: stash.oid,
            title: title.into(),
            automatic,
            branch,
            time: stash.time,
            has_untracked: stash.has_untracked,
        }
    }
}

/// The branch from a stash message, or `None` for git's `(no branch)`.
fn branch_name(branch: &str) -> Option<SharedString> {
    (!branch.is_empty() && branch != "(no branch)").then(|| SharedString::from(branch.to_owned()))
}

/// "1 file", "4 files".
pub(crate) fn file_count(count: usize) -> String {
    if count == 1 {
        "1 file".to_owned()
    } else {
        format!("{count} files")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stash(message: &str) -> Stash {
        Stash {
            index: 2,
            oid: "1a2b3c4d5e6f708192a3b4c5d6e7f80910111213"
                .parse()
                .expect("a valid object id"),
            message: message.into(),
            time: 1_700_000_000,
            has_untracked: false,
        }
    }

    #[test]
    fn automatic_messages_show_wip_on_the_branch() {
        let entry = StashEntry::new(&stash("WIP on fetch-scheduler: 1a2b3c4 Add the scheduler"));
        assert_eq!(entry.title, "WIP on fetch-scheduler");
        assert!(entry.automatic);
        assert_eq!(entry.branch.as_deref(), Some("fetch-scheduler"));
        assert_eq!(entry.index, 2);
    }

    #[test]
    fn user_messages_keep_the_message_and_the_branch() {
        let entry = StashEntry::new(&stash("On main: half-done: the parser"));
        assert_eq!(entry.title, "half-done: the parser");
        assert!(!entry.automatic);
        assert_eq!(entry.branch.as_deref(), Some("main"));
    }

    #[test]
    fn detached_head_and_foreign_messages_have_no_branch() {
        let detached = StashEntry::new(&stash("WIP on (no branch): 1a2b3c4 subject"));
        assert_eq!(detached.title, "WIP on (no branch)");
        assert_eq!(detached.branch, None);
        let foreign = StashEntry::new(&stash("autostash"));
        assert_eq!(foreign.title, "autostash");
        assert!(!foreign.automatic);
        assert_eq!(foreign.branch, None);
    }

    #[test]
    fn file_counts_are_pluralised() {
        assert_eq!(file_count(0), "0 files");
        assert_eq!(file_count(1), "1 file");
        assert_eq!(file_count(12), "12 files");
    }
}
