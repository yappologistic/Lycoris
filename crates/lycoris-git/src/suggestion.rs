//! Suggested changes in review comments: reading and writing ```` ```suggestion ````
//! blocks, and applying one to the checked-out head of a pull request as a commit.
//!
//! GitHub has no API that applies a suggestion. Lycoris either commits it locally
//! ([`Repository::apply_suggestion`], then the user pushes) or through `lycoris-github`'s
//! `createCommitOnBranch` with the file contents [`apply_to_text`] computes.
//!
//! # Applying locally
//!
//! The suggestion replaces lines `start_line..=end_line` (1-based, the new side of the diff) of
//! one file at `HEAD` with its text, and commits only that file (`git commit --only`, so other
//! staged changes stay staged and out of the commit) with the reviewer as a `Co-authored-by`
//! trailer. Hooks and signing run as for any commit. It refuses, as outcomes, when `HEAD` is not
//! the head the suggestion was made on, when the file has local changes, and when the lines are
//! no longer there.
//!
//! The path comes from GitHub and is untrusted: it must be a plain relative path inside the
//! working tree (no `..`, no absolute path, nothing under `.git`), or the request is refused.
//!
//! Not destructive; the write queue records [`OpKind::Commit`](crate::OpKind::Commit) first
//! (capture scope: the commit, as for [`Repository::create_commit`]) so it can be undone.

use std::path::{Component, Path};

use bstr::ByteSlice as _;

use crate::resolve::{permissions_of, write_whole};
use crate::{CoAuthor, GitError, Interrupt, Oid, Repository};

/// The info string that marks a suggestion block.
const SUGGESTION: &str = "suggestion";

/// A suggested change to lines of one file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Suggestion {
    /// The file, relative to the repository root, with `/` separators (as GitHub reports it).
    pub path: String,
    /// The first line replaced (1-based).
    pub start_line: usize,
    /// The last line replaced (1-based, inclusive).
    pub end_line: usize,
    /// The lines that replace them, without line breaks. None deletes them, and `[""]` is one
    /// blank line: GitHub tells an empty suggestion block from one holding an empty line.
    pub replacement: Vec<String>,
}

/// The commit an applied suggestion becomes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SuggestionCommit {
    /// The message (GitHub's default is "Apply suggestions from code review").
    pub message: String,
    /// The reviewers who suggested it, as `Co-authored-by` trailers.
    pub co_authors: Vec<CoAuthor>,
}

/// What [`Repository::apply_suggestion`] did. Only the first variant made a commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SuggestionOutcome {
    /// The commit exists and `HEAD` points at it.
    Committed {
        /// The new commit.
        oid: Oid,
    },
    /// `HEAD` is not the commit the suggestion was made on (another branch is checked out, or
    /// the branch moved): nothing was changed.
    HeadMoved {
        /// What `HEAD` points at, if anything.
        head: Option<Oid>,
    },
    /// The file has uncommitted changes; applying would mix them into the commit.
    LocalChanges,
    /// The file or the lines are not there at `HEAD` any more, or the path is not a regular
    /// tracked file (a symlink, a submodule, an ignored file).
    LinesGone,
    /// A hook rejected the commit; the file was restored. `output` is what it printed.
    HookRejected {
        /// The hook's output.
        output: String,
    },
    /// Signing failed; the file was restored. `output` is git's stderr.
    SigningFailed {
        /// git's stderr.
        output: String,
    },
}

/// The lines of the suggestion blocks in a comment body, in order: fenced code blocks (three or
/// more backticks or tildes) whose info string is `suggestion`. An empty block (no lines)
/// suggests deleting the lines; a block holding one empty line suggests one blank line. Every
/// other fenced block is followed to its end too, so a suggestion fence inside one (a Markdown
/// example in a block opened with four backticks) is its text, not a suggestion. An unclosed block runs to
/// the end of the body, as in `CommonMark`.
pub fn suggestions_in(body: &str) -> Vec<Vec<String>> {
    /// An open fence: its character and length, and the lines of a suggestion block (`None`
    /// for any other block, whose lines are skipped).
    struct Open<'a> {
        fence: char,
        length: usize,
        lines: Option<Vec<&'a str>>,
    }
    let mut found = Vec::new();
    let mut open: Option<Open<'_>> = None;
    for line in body.lines() {
        let trimmed = line.trim_start_matches(' ');
        let indent = line.len() - trimmed.len();
        if let Some(block) = &mut open {
            let closing = indent <= 3
                && trimmed.chars().take_while(|c| *c == block.fence).count() >= block.length
                && trimmed.trim_start_matches(block.fence).trim().is_empty();
            if closing {
                found.extend(open.take().and_then(|block| block.lines).map(owned));
            } else if let Some(lines) = &mut block.lines {
                lines.push(line);
            }
            continue;
        }
        if indent > 3 {
            continue;
        }
        let Some(fence) = trimmed.chars().next().filter(|c| *c == '`' || *c == '~') else {
            continue;
        };
        let length = trimmed.chars().take_while(|c| *c == fence).count();
        let info = trimmed.trim_start_matches(fence).trim();
        // A backtick fence's info string has no backtick (`CommonMark`); "```a`" is inline code.
        if length < 3 || (fence == '`' && info.contains('`')) {
            continue;
        }
        open = Some(Open {
            fence,
            length,
            lines: (info == SUGGESTION).then(Vec::new),
        });
    }
    found.extend(open.and_then(|block| block.lines).map(owned));
    found
}

/// `lines` as owned strings.
fn owned(lines: Vec<&str>) -> Vec<String> {
    lines.into_iter().map(str::to_owned).collect()
}

/// A suggestion block for `text` (the selected lines as they should read), fenced with more
/// backticks than any run inside it so the text cannot close the block early.
pub fn suggestion_block(text: &str) -> String {
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest.max(2) + 1);
    let text = text.strip_suffix('\n').unwrap_or(text);
    format!("{fence}{SUGGESTION}\n{text}\n{fence}")
}

/// `contents` with `suggestion`'s lines replaced, or `None` when the lines are not there. Line
/// endings follow the replaced lines (CRLF stays CRLF), and a file that ended without a line
/// break still does when its last line is replaced.
pub fn apply_to_text(contents: &[u8], suggestion: &Suggestion) -> Option<Vec<u8>> {
    let lines: Vec<&[u8]> = contents.split_inclusive(|byte| *byte == b'\n').collect();
    // 1-based and inclusive; a range that is empty or past the end is not there.
    let start = suggestion.start_line.checked_sub(1)?;
    let end = suggestion.end_line;
    let before = lines.get(..start)?;
    let after = lines.get(end..)?;
    let replaced = lines.get(start..end)?;
    let crlf = replaced.first()?.ends_with(b"\r\n");
    let last_has_break = replaced.last()?.ends_with(b"\n");
    let newline: &[u8] = if crlf { b"\r\n" } else { b"\n" };
    let mut out = Vec::with_capacity(contents.len());
    for line in before {
        out.extend_from_slice(line);
    }
    let new_lines = &suggestion.replacement;
    for (index, line) in new_lines.iter().enumerate() {
        out.extend_from_slice(line.strip_suffix('\r').unwrap_or(line).as_bytes());
        if index + 1 < new_lines.len() || last_has_break {
            out.extend_from_slice(newline);
        }
    }
    for line in after {
        out.extend_from_slice(line);
    }
    Some(out)
}

/// A failed write as a sentence for the user: what was `attempted`, why it failed and how the
/// file is `now`. Any other error stays as it is.
fn with_cause(error: GitError, attempted: &str, now: &str) -> GitError {
    let GitError::WriteFile { source, .. } = error else {
        return error;
    };
    let cause = source.to_string();
    // Without the number the system knows it by, "(os error 28)".
    let cause = cause.split(" (os error").next().unwrap_or_default();
    GitError::Refused {
        reason: format!("{attempted}: {cause}. {now}"),
    }
}

/// Whether `path` is a plain relative path that stays inside the working tree and outside
/// `.git`.
fn is_safe_path(path: &str) -> bool {
    let path = Path::new(path);
    !path.as_os_str().is_empty()
        && path
            .components()
            .all(|component| matches!(component, Component::Normal(_)))
        && path
            .components()
            .next()
            .is_some_and(|first| first.as_os_str() != ".git")
}

impl Repository {
    /// Applies `suggestion` to the working tree at `HEAD` and commits only that file as
    /// `commit` says (module docs), provided `HEAD` is `expected_head`. `interrupt` cancels the
    /// commit, whose hooks can take long. On a refused or cancelled commit, or one git could
    /// not run, the file is put back as it was. Blocking.
    #[tracing::instrument(skip_all)]
    pub fn apply_suggestion(
        &self,
        expected_head: Oid,
        suggestion: &Suggestion,
        commit: &SuggestionCommit,
        interrupt: &Interrupt,
    ) -> Result<SuggestionOutcome, GitError> {
        if !is_safe_path(&suggestion.path) {
            return Err(GitError::Refused {
                reason: format!(
                    "The suggestion names {:?}, which is not a file in this repository.",
                    suggestion.path
                ),
            });
        }
        let head = self.head()?.oid();
        if head != Some(expected_head) {
            return Ok(SuggestionOutcome::HeadMoved { head });
        }
        let status = self
            .git()
            .args([
                "--literal-pathspecs",
                "status",
                "--porcelain=v1",
                "-z",
                "--",
            ])
            .arg(&suggestion.path)
            .run(&Interrupt::new())?
            .ensure_success()?;
        if !status.stdout.is_empty() {
            return Ok(SuggestionOutcome::LocalChanges);
        }
        // Only a regular tracked file: writing through a tracked symlink could reach outside
        // the working tree, and an ignored file is not part of the pull request. With the path
        // clean, the index entry is what `HEAD` and the working tree have (a symlink or a
        // directory in its place would show as a change). A directory lists the files under
        // it, so exactly one entry, for this very path.
        let staged = self
            .git()
            .args([
                "--literal-pathspecs",
                "ls-files",
                "-v",
                "--stage",
                "-z",
                "--",
            ])
            .arg(&suggestion.path)
            .run(&Interrupt::new())?
            .ensure_success()?;
        let mut entries = staged
            .stdout
            .split(|byte| *byte == 0)
            .filter(|entry| !entry.is_empty());
        let entry = entries.next();
        // The letter in front says that git was told not to look at the file. It then sees
        // neither local lines, which would go into the commit, nor a link in the place of the
        // file or of a folder above it, through which the write would leave the project.
        let flag = match entry.and_then(|entry| entry.first()) {
            Some(b'S' | b's') => Some("skip-worktree"),
            Some(letter) if letter.is_ascii_lowercase() => Some("assume-unchanged"),
            _ => None,
        };
        if let Some(flag) = flag {
            let path = &suggestion.path;
            let on_disk = std::fs::symlink_metadata(self.work_dir().join(path)).is_ok();
            let reason = if flag == "skip-worktree" && !on_disk {
                // Outside a sparse checkout. Taking the flag away would make the file count as
                // deleted.
                format!(
                    "{path} is not checked out here, so the suggestion can't be committed. Add \
                     its folder to the sparse checkout, then try again."
                )
            } else {
                format!(
                    "Git was told to ignore changes to {path}, so your own could be committed \
                     unseen. Run `git update-index --no-{flag}` on it, then try again."
                )
            };
            return Err(GitError::Refused { reason });
        }
        let entry = entry.and_then(|entry| entry.get(2..));
        let regular = match (entry, entries.next()) {
            (Some(entry), None) => entry.split_once_str("\t").is_some_and(|(meta, path)| {
                (meta.starts_with(b"100644 ") || meta.starts_with(b"100755 "))
                    && path == suggestion.path.as_bytes()
            }),
            _ => false,
        };
        let file = self.work_dir().join(&suggestion.path);
        if !regular {
            return Ok(SuggestionOutcome::LinesGone);
        }
        let before = std::fs::read(&file).map_err(|source| GitError::ReadFile {
            path: file.clone(),
            source,
        })?;
        let Some(after) = apply_to_text(&before, suggestion) else {
            return Ok(SuggestionOutcome::LinesGone);
        };
        // Whole or not at all: a full disk must not leave the file cut off.
        let mode = permissions_of(&file)?;
        write_whole(&file, &after, mode).map_err(|error| {
            let attempted = format!("Couldn't write {}", suggestion.path);
            with_cause(error, &attempted, "The file is unchanged.")
        })?;
        // Also when the hook that refused the commit removed the file.
        let put_back = || {
            write_whole(&file, &before, mode).map_err(|error| {
                let attempted = format!(
                    "The suggestion was not committed, and {} couldn't be put back",
                    suggestion.path
                );
                with_cause(error, &attempted, "Look at the file before you go on.")
            })
        };
        let mut command = self.git().args([
            "--literal-pathspecs",
            "commit",
            "--quiet",
            "--cleanup=whitespace",
            "-F",
            "-",
        ]);
        for co_author in &commit.co_authors {
            command = command.arg(format!(
                "--trailer=Co-authored-by: {} <{}>",
                co_author.name, co_author.email
            ));
        }
        let run = command
            // `--only` is git's default with paths; spelled out because staged changes to
            // other files must stay out of this commit.
            .args(["--only", "--"])
            .arg(&suggestion.path)
            .stdin(commit.message.as_bytes())
            .run(interrupt);
        let output = match run {
            Ok(output) => output,
            Err(error) => {
                // Cancelled or never run: nothing was committed, so the file goes back too.
                put_back()?;
                return Err(error);
            }
        };
        if output.success() {
            let oid = self.head()?.oid().ok_or_else(|| GitError::NotFound {
                what: "the new commit".to_owned(),
            })?;
            return Ok(SuggestionOutcome::Committed { oid });
        }
        // Nothing was committed: the file goes back to what `HEAD` has.
        put_back()?;
        let stderr = String::from_utf8_lossy(&output.stderr)
            .trim_end()
            .to_owned();
        let raw = output.stderr.as_bstr();
        if raw.contains_str("failed to sign")
            || (raw.contains_str("failed to write commit object")
                && self.config_flag("commit.gpgSign")?)
        {
            return Ok(SuggestionOutcome::SigningFailed { output: stderr });
        }
        if output.code() == Some(1) {
            let mut combined = String::from_utf8_lossy(&output.stdout).into_owned();
            combined.push_str(&stderr);
            return Ok(SuggestionOutcome::HookRejected {
                output: combined.trim_end().to_owned(),
            });
        }
        Err(output.into_failure())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn suggestion(start: usize, end: usize, replacement: &[&str]) -> Suggestion {
        Suggestion {
            path: "a.txt".into(),
            start_line: start,
            end_line: end,
            replacement: owned(replacement.to_vec()),
        }
    }

    #[test]
    fn suggestion_blocks_are_found_by_their_info_string_only() {
        let body = "Nit:\n```suggestion\nlet x = 1;\nlet y = 2;\n```\n```rust\nnot this\n```\n\
                    ~~~~suggestion\n```inner```\n~~~~\n```suggestion\n```\n";
        assert_eq!(
            suggestions_in(body),
            [
                vec!["let x = 1;", "let y = 2;"],
                vec!["```inner```"],
                vec![]
            ]
        );
        assert_eq!(suggestions_in("```suggestion\nrest"), [["rest"]]);
        assert_eq!(
            suggestions_in("    ```suggestion\nindented code\n    ```"),
            Vec::<Vec<String>>::new()
        );
    }

    /// A suggestion fence inside another fenced block is that block's text, and
    /// a block with one empty line is not the empty block that deletes.
    #[test]
    fn only_suggestion_blocks_outside_other_blocks_count_and_a_blank_line_is_a_line() {
        let example = "Like this:\n````markdown\n```suggestion\nnot a suggestion\n```\n````\n\
                       ~~~\n```suggestion\nnor this\n~~~\n";
        assert_eq!(suggestions_in(example), Vec::<Vec<String>>::new());
        assert_eq!(
            suggestions_in("````text\nstill open\n```suggestion\nx\n```\n"),
            Vec::<Vec<String>>::new(),
            "an unclosed outer block runs to the end"
        );
        assert_eq!(
            suggestions_in("```suggestion\n\n```\n```suggestion\n```"),
            [vec![String::new()], vec![]],
            "one blank line, then delete"
        );
        assert_eq!(
            suggestions_in("```a`\n```suggestion\nreal\n```"),
            [["real"]],
            "```a` is inline code, not a fence"
        );
    }

    #[test]
    fn a_built_block_reads_back_as_the_same_text() {
        for (text, lines) in [
            ("one\ntwo", vec!["one", "two"]),
            ("has ``` inside", vec!["has ``` inside"]),
            ("", vec![""]),
            ("trailing\n", vec!["trailing"]),
        ] {
            let block = suggestion_block(text);
            assert_eq!(suggestions_in(&block), [lines], "{block}");
        }
    }

    #[test]
    fn lines_are_replaced_keeping_line_endings() {
        let text = b"one\ntwo\nthree\n";
        assert_eq!(
            apply_to_text(text, &suggestion(2, 2, &["TWO", "2"])).unwrap(),
            b"one\nTWO\n2\nthree\n"
        );
        assert_eq!(
            apply_to_text(text, &suggestion(1, 3, &[])).unwrap(),
            b"",
            "an empty suggestion deletes the lines"
        );
        assert_eq!(
            apply_to_text(text, &suggestion(2, 2, &[""])).unwrap(),
            b"one\n\nthree\n",
            "one empty line is a blank line, not a deletion"
        );
        assert_eq!(
            apply_to_text(b"a\r\nb\r\n", &suggestion(2, 2, &["B"])).unwrap(),
            b"a\r\nB\r\n"
        );
        assert_eq!(
            apply_to_text(b"a\nlast", &suggestion(2, 2, &["LAST"])).unwrap(),
            b"a\nLAST",
            "no line break added at the end"
        );
        assert_eq!(apply_to_text(text, &suggestion(3, 4, &["x"])), None);
        assert_eq!(apply_to_text(text, &suggestion(0, 1, &["x"])), None);
        assert_eq!(
            apply_to_text(text, &suggestion(2, 1, &["x"])),
            None,
            "an empty range"
        );
    }

    #[test]
    fn only_plain_paths_inside_the_tree_are_accepted() {
        for path in ["src/a.rs", "a.txt", "dir/.gitignore"] {
            assert!(is_safe_path(path), "{path}");
        }
        for path in [
            "",
            "/etc/passwd",
            "../outside",
            "a/../../b",
            ".git/config",
            "./a",
        ] {
            assert!(!is_safe_path(path), "{path}");
        }
    }
}
