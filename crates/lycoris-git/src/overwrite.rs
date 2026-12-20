//! `parse_overwritten`: the files git names when it refuses to touch local changes.
//!
//! Checkout, merge, cherry-pick, revert, pull, `stash apply` and `reset --keep` all stop
//! before changing anything when the working tree holds changes the operation would clobber,
//! and print the paths. The messages come from git's `unpack-trees.c` and `stash.c` and are
//! stable under the `LC_MESSAGES=C` the runner sets. Two shapes exist:
//!
//! - a header line followed by one tab-indented path per line:
//!   `error: Your local changes to the following files would be overwritten by checkout:`,
//!   `… untracked working tree files would be overwritten by merge:`,
//!   `… untracked working tree files would be removed by checkout:`,
//!   `error: Updating the following directories would lose untracked files in them:`;
//! - one line per path: `error: Entry 'a.txt' not uptodate. Cannot merge.`,
//!   `error: Entry 'a.txt' would be overwritten by merge. Cannot merge.`,
//!   `error: Untracked working tree file 'n' would be overwritten by merge.`,
//!   `error: Updating 'd' would lose untracked files in it`, and `stash apply`'s
//!   `n already exists, no checkout`.
//!
//! Paths are printed raw, whatever bytes they hold: neither the lists nor the one-line
//! messages are C-quoted, under any `core.quotePath` (git 2.56.1: a file named `"q"` is listed
//! as `"q"`, quotes and all). A path read here is therefore exact unless it holds a newline,
//! which git prints as two lines that no reader of the text alone can tell from two paths;
//! [`Repository::paths_in_the_way`] settles those against the status.
//!
//! Some refusals name no files, or name them in a form that cannot be read back exactly:
//! cherry-pick's and revert's "your local changes would be overwritten", rebase's and
//! `pull --rebase`'s "You have unstaged changes" / "Your index contains uncommitted changes",
//! and merge's refusal of a dirty index, which joins the staged paths with spaces on one line
//! (`  a.txt sp ace.txt`). [`parse_overwritten`] returns `None` for those;
//! [`Repository::paths_in_the_way`] recognises them and reads the paths they are about from the
//! status instead, so every caller gets exact paths through one function.

use bstr::{BString, ByteSlice as _};

use crate::{Change, GitError, Interrupt, Repository};

/// Header lines that introduce a tab-indented list of paths, matched after an optional
/// `error: ` prefix. The operation name that ends most of them varies, so they are prefixes.
const LIST_HEADERS: &[&str] = &[
    "Your local changes to the following files would be overwritten by ",
    "The following untracked working tree files would be overwritten by ",
    "The following untracked working tree files would be removed by ",
    "Updating the following directories would lose untracked files in them:",
];

/// Single-line messages naming one path, as (prefix, suffix) around the path.
const LINE_MESSAGES: &[(&str, &str)] = &[
    ("Entry '", "' not uptodate. Cannot merge."),
    ("Entry '", "' would be overwritten by merge. Cannot merge."),
    (
        "Untracked working tree file '",
        "' would be overwritten by merge.",
    ),
    ("Updating '", "' would lose untracked files in it"),
];

/// The suffix `git stash apply` prints for an untracked file of the stash that already exists.
const STASH_EXISTS: &str = " already exists, no checkout";

/// Refusals to start because of local changes whose paths [`parse_overwritten`] cannot give
/// (see the module docs), each with the changes it is about. Matched anywhere in stderr.
const UNLISTED_REFUSALS: &[(&str, Blocking)] = &[
    // Merge (and a merging pull) with staged changes: the staged paths follow, space-joined.
    (
        "Your local changes to the following files would be overwritten by merge:\n  ",
        Blocking::Staged,
    ),
    (
        "your local changes would be overwritten by cherry-pick",
        Blocking::Staged,
    ),
    (
        "your local changes would be overwritten by revert",
        Blocking::Staged,
    ),
    (
        "cannot rebase: You have unstaged changes",
        Blocking::Tracked,
    ),
    (
        "cannot rebase: Your index contains uncommitted changes",
        Blocking::Tracked,
    ),
    (
        "cannot pull with rebase: You have unstaged changes",
        Blocking::Tracked,
    ),
    (
        "cannot pull with rebase: Your index contains uncommitted changes",
        Blocking::Tracked,
    ),
];

/// Which local changes a refusal from [`UNLISTED_REFUSALS`] is about.
#[derive(Clone, Copy, Debug)]
enum Blocking {
    /// Every change to a tracked file, staged or not (a rebase needs a clean tree).
    Tracked,
    /// Staged changes only (cherry-pick, revert and merge need the index to match `HEAD`).
    Staged,
}

/// The paths git refuses to overwrite or remove, in the order printed and without
/// duplicates, or `None` when `stderr` names no such path. Never `Some` of an empty list.
///
/// Refusals that name no files, or name them ambiguously (merge's refusal of a dirty index
/// joins the staged paths with spaces), give `None` here. The engine's own outcomes
/// (`WouldOverwrite` of checkout, stash, merge, rebase, cherry-pick, revert and pull) cover
/// those too, with the paths read from the status.
///
/// ```
/// let stderr = b"error: Your local changes to the following files would be overwritten by checkout:\n\
///                \ta.txt\n\
///                Please commit your changes or stash them before you switch branches.\n\
///                Aborting\n";
/// let paths = lycoris_git::parse_overwritten(stderr).unwrap();
/// assert_eq!(paths, ["a.txt"]);
/// ```
pub fn parse_overwritten(stderr: &[u8]) -> Option<Vec<BString>> {
    let mut paths: Vec<BString> = Vec::new();
    let mut push = |path: BString| {
        if !paths.contains(&path) {
            paths.push(path);
        }
    };
    let mut in_list = false;
    // Split on `\n` alone: a path is every byte git printed, a trailing `\r` included.
    for raw in stderr.split(|byte| *byte == b'\n') {
        if in_list {
            if let Some(path) = raw.strip_prefix(b"\t") {
                push(BString::from(path));
                continue;
            }
            in_list = false;
        }
        let line = raw.strip_prefix(b"error: ").unwrap_or(raw);
        if LIST_HEADERS
            .iter()
            .any(|header| line.starts_with(header.as_bytes()))
        {
            in_list = true;
            continue;
        }
        if let Some(path) = single_path(line) {
            push(BString::from(path));
        }
    }
    (!paths.is_empty()).then_some(paths)
}

impl Repository {
    /// The local changes that made git refuse to start an operation, read from its `stderr`:
    /// git's own list when it printed one ([`parse_overwritten`]), otherwise, for a refusal
    /// that names no files or names them ambiguously, the staged or changed tracked paths it
    /// is about, from the status. `None` when `stderr` holds no such refusal.
    ///
    /// A listed name that holds a newline reads as two paths in the text, so a refusal that
    /// names paths is checked against the status (one read, only on this failure path): a
    /// changed path with a newline that git printed replaces the pieces it was read as.
    pub(crate) fn paths_in_the_way(
        &self,
        stderr: &[u8],
        interrupt: &Interrupt,
    ) -> Result<Option<Vec<BString>>, GitError> {
        let parsed = parse_overwritten(stderr);
        if parsed.is_some() || names_one_path(stderr) {
            let status = self.status(interrupt)?;
            let changed: Vec<&BString> = status.entries.iter().map(|entry| &entry.path).collect();
            let paths = settle_split_names(parsed.unwrap_or_default(), stderr, &changed);
            if !paths.is_empty() {
                return Ok(Some(paths));
            }
        }
        let Some(&(_, blocking)) = UNLISTED_REFUSALS
            .iter()
            .find(|(message, _)| stderr.contains_str(message))
        else {
            return Ok(None);
        };
        let paths = self
            .status(interrupt)?
            .entries
            .into_iter()
            .filter(|entry| {
                let tracked_change = entry
                    .worktree
                    .is_some_and(|change| change != Change::Untracked);
                match blocking {
                    Blocking::Tracked => entry.index.is_some() || tracked_change,
                    Blocking::Staged => entry.index.is_some(),
                }
            })
            .map(|entry| entry.path)
            .collect();
        Ok(Some(paths))
    }
}

/// The path of a one-line message, if `line` is one.
fn single_path(line: &[u8]) -> Option<&[u8]> {
    LINE_MESSAGES
        .iter()
        .find_map(|(prefix, suffix)| {
            line.strip_prefix(prefix.as_bytes())?
                .strip_suffix(suffix.as_bytes())
        })
        .or_else(|| line.strip_suffix(STASH_EXISTS.as_bytes()))
}

/// Whether `stderr` holds the fixed end of a one-line message, wherever its path began: a
/// name with a newline spreads such a message over two lines, which [`single_path`] cannot
/// read.
fn names_one_path(stderr: &[u8]) -> bool {
    LINE_MESSAGES
        .iter()
        .any(|(_, suffix)| stderr.contains_str(suffix))
        || stderr.contains_str(STASH_EXISTS)
}

/// Whether git printed `path` in `stderr` as one of the paths it refuses to touch: as a list
/// item (a line of a tab and the path), inside a one-line message, or before `stash apply`'s
/// suffix. Unlike reading line by line, this finds a path that holds newlines.
fn is_named(stderr: &[u8], path: &[u8]) -> bool {
    let around = |before: &[u8], after: &[u8]| {
        let needle = [before, path, after].concat();
        stderr.contains_str(&needle)
    };
    around(b"\n\t", b"\n")
        || LINE_MESSAGES
            .iter()
            .any(|(prefix, suffix)| around(prefix.as_bytes(), suffix.as_bytes()))
        || around(b"\n", STASH_EXISTS.as_bytes())
        || stderr.starts_with(&[path, STASH_EXISTS.as_bytes()].concat())
}

/// `parsed` (the paths read line by line from `stderr`) with names that hold a newline put
/// back together: when git printed a `changed` path with a newline, the pieces it was read as
/// go, and every changed path git printed is listed (a list read line by line ends at such a
/// name's second line, losing the items after it). Without such a name, `parsed` as it is.
fn settle_split_names(parsed: Vec<BString>, stderr: &[u8], changed: &[&BString]) -> Vec<BString> {
    let split: Vec<&BString> = changed
        .iter()
        .copied()
        .filter(|path| path.contains(&b'\n') && is_named(stderr, path))
        .collect();
    if split.is_empty() {
        return parsed;
    }
    let is_piece = |candidate: &BString| {
        split.iter().any(|path| {
            path.split(|byte| *byte == b'\n').any(|line| {
                line == candidate.as_slice() || line.strip_prefix(b"\t") == Some(candidate)
            })
        })
    };
    let mut paths: Vec<BString> = parsed.into_iter().filter(|path| !is_piece(path)).collect();
    for path in changed {
        if is_named(stderr, path) && !paths.contains(path) {
            paths.push((*path).clone());
        }
    }
    paths
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Real stderr captured from git 2.56.1 (`LC_MESSAGES=C`), one sample per command that
    /// can refuse, with the paths each one names.
    #[test]
    fn real_messages_name_exactly_the_refused_paths() {
        let cases: &[(&str, &[u8], &[&str])] = &[
            (
                "checkout / switch",
                b"error: Your local changes to the following files would be overwritten by checkout:\n\
                  \ta.txt\n\
                  \tb.txt\n\
                  Please commit your changes or stash them before you switch branches.\n\
                  error: The following untracked working tree files would be overwritten by checkout:\n\
                  \tnew.txt\n\
                  Please move or remove them before you switch branches.\n\
                  Aborting\n",
                &["a.txt", "b.txt", "new.txt"],
            ),
            (
                "merge",
                b"error: Your local changes to the following files would be overwritten by merge:\n\
                  \ta.txt\n\
                  \tb.txt\n\
                  Please commit your changes or stash them before you merge.\n\
                  error: The following untracked working tree files would be overwritten by merge:\n\
                  \tnew.txt\n\
                  Please move or remove them before you merge.\n\
                  Aborting\n\
                  Updating 8c58893..ab4219b\n",
                &["a.txt", "b.txt", "new.txt"],
            ),
            (
                "cherry-pick",
                b"error: Your local changes to the following files would be overwritten by merge:\n\
                  \ta.txt\n\
                  Please commit your changes or stash them before you merge.\n\
                  error: The following untracked working tree files would be overwritten by merge:\n\
                  \tnew.txt\n\
                  Please move or remove them before you merge.\n\
                  Aborting\n\
                  fatal: cherry-pick failed\n",
                &["a.txt", "new.txt"],
            ),
            (
                "stash apply, tracked and untracked",
                b"error: Your local changes to the following files would be overwritten by merge:\n\
                  \ta.txt\n\
                  \tb.txt\n\
                  Please commit your changes or stash them before you merge.\n\
                  Aborting\n\
                  new.txt already exists, no checkout\n\
                  error: could not restore untracked files from stash\n",
                &["a.txt", "b.txt", "new.txt"],
            ),
            (
                "pull (fast-forward)",
                b"From /tmp/remote\n   a78d121..8536b7e  main       -> origin/main\n\
                  error: Your local changes to the following files would be overwritten by merge:\n\
                  \td/f\n\
                  Please commit your changes or stash them before you merge.\n\
                  Aborting\n\
                  Updating a78d121..8536b7e\n",
                &["d/f"],
            ),
            (
                "checkout replacing a directory that holds untracked files",
                b"error: Updating the following directories would lose untracked files in them:\n\
                  \td\n\
                  \n\
                  Aborting\n",
                &["d"],
            ),
            (
                "reset --keep, modified file",
                b"error: Entry 'a' not uptodate. Cannot merge.\n\
                  fatal: Could not reset index file to revision 'HEAD~1'.\n",
                &["a"],
            ),
            (
                "reset --keep, untracked file",
                b"error: Untracked working tree file 'n' would be overwritten by merge.\n\
                  fatal: Could not reset index file to revision 'ORIG_HEAD'.\n",
                &["n"],
            ),
            (
                "paths are raw: a tab, non-ASCII bytes, a backslash, spaces and double quotes",
                "error: Your local changes to the following files would be overwritten by checkout:\n\
                  \ttab\there \u{e9}.txt\n\
                  \tback\\slash\n\
                  \tsp ace.txt\n\
                  \t\"q\"\n\
                  Aborting\n"
                    .as_bytes(),
                &["tab\there \u{e9}.txt", "back\\slash", "sp ace.txt", "\"q\""],
            ),
            (
                "reset --keep, a file named in double quotes",
                b"error: Entry '\"q\"' not uptodate. Cannot merge.\n\
                  fatal: Could not reset index file to revision 'main'.\n",
                &["\"q\""],
            ),
        ];
        for (name, stderr, expected) in cases {
            let paths = parse_overwritten(stderr);
            let expected: Vec<BString> = expected.iter().map(|path| BString::from(*path)).collect();
            assert_eq!(paths, Some(expected), "{name}");
        }
    }

    #[test]
    fn other_failures_are_not_overwrites() {
        let cases: &[&[u8]] = &[
            b"",
            b"error: cannot pull with rebase: You have unstaged changes.\nerror: Please commit or stash them.\n",
            b"CONFLICT (content): Merge conflict in a.txt\nAutomatic merge failed; fix conflicts and then commit the result.\n",
            b"fatal: invalid reference: nope\n",
            // Merge's dirty-index refusal joins the staged paths with spaces, so a path with
            // a space cannot be told apart; `paths_in_the_way` reads them from the status.
            b"error: Your local changes to the following files would be overwritten by merge:\n  a.txt sp ace.txt\nMerge with strategy ort failed.\n",
            b"error: your local changes would be overwritten by cherry-pick.\nhint: commit your changes or stash them to proceed.\nfatal: cherry-pick failed\n",
        ];
        for stderr in cases {
            assert_eq!(parse_overwritten(stderr), None, "{}", stderr.as_bstr());
        }
    }

    /// git 2.56.1 prints a name holding a newline as two lines; the status puts it back.
    #[test]
    fn a_name_with_a_newline_is_put_back_together_from_the_status() {
        let stderr =
            b"error: Your local changes to the following files would be overwritten by checkout:\n\
                       \tnew\n\
                       line\n\
                       \tt\tb\n\
                       Please commit your changes or stash them before you switch branches.\n\
                       Aborting\n";
        let parsed = parse_overwritten(stderr).unwrap();
        assert_eq!(parsed, [BString::from("new")], "read line by line");
        let changed = [
            BString::from("b"),
            BString::from("new\nline"),
            BString::from("t\tb"),
        ];
        let changed: Vec<&BString> = changed.iter().collect();
        assert_eq!(
            settle_split_names(parsed, stderr, &changed),
            [BString::from("new\nline"), BString::from("t\tb")],
            "`b` changed too but was not printed as an item of its own"
        );

        let one_line = b"error: Entry 'new\nline' not uptodate. Cannot merge.\n";
        assert_eq!(parse_overwritten(one_line), None);
        assert!(names_one_path(one_line));
        assert_eq!(
            settle_split_names(Vec::new(), one_line, &changed),
            [BString::from("new\nline")]
        );
    }

    /// Without a newline in a printed name the status changes nothing: a directory git names
    /// (`d`) stays, though the status lists the files in it.
    #[test]
    fn names_without_newlines_are_left_as_read() {
        let stderr =
            b"error: Updating the following directories would lose untracked files in them:\n\
                       \td\n\
                       \n\
                       Aborting\n";
        let changed = [BString::from("d/new\nline"), BString::from("d/x")];
        let changed: Vec<&BString> = changed.iter().collect();
        let parsed = parse_overwritten(stderr).unwrap();
        assert_eq!(
            settle_split_names(parsed, stderr, &changed),
            [BString::from("d")]
        );
    }

    #[test]
    fn repeated_paths_are_listed_once() {
        let stderr = b"error: Entry 'a' not uptodate. Cannot merge.\n\
                       error: Entry 'a' would be overwritten by merge. Cannot merge.\n";
        assert_eq!(parse_overwritten(stderr), Some(vec![BString::from("a")]));
    }
}
