//! The commit message template (`commit.template`), as the composer pre-fills it.
//!
//! git reads the template only when it opens an editor; Lycoris has its own editor, so it
//! reads the file the same way git would and removes the lines git would treat as comments.
//! The comment prefix follows `core.commentChar` and `core.commentString` (git 2.45+ reads
//! the latter; whichever is set last wins, as in git). With `auto`, git picks a character
//! that starts no line of the message, so no template line counts as a comment and the
//! template is kept whole.

use std::path::PathBuf;

use bstr::ByteSlice as _;

use crate::{GitError, Interrupt, Output, Repository};

/// git's comment prefix when nothing configures one.
const DEFAULT_COMMENT: &str = "#";

/// How git marks comment lines in a message being edited.
#[derive(Clone, Debug, PartialEq, Eq)]
enum CommentPrefix {
    /// Lines starting with this text.
    Text(String),
    /// `auto`: no template line is a comment (module docs).
    Auto,
}

impl Repository {
    /// The commit template's text without comment lines and trailing blank lines, or `None`
    /// when no template is configured or nothing but comments is left.
    ///
    /// The path is expanded as git does (`git config --type=path`: a leading `~/`, `~user/`
    /// or `%(prefix)/`); a relative path is relative to the working tree, where git runs. A
    /// configured template that cannot be read is an error, as it is for `git commit`. A
    /// background read; blocks.
    pub fn commit_template(&self) -> Result<Option<String>, GitError> {
        let output = self
            .git()
            .args([
                "config",
                "--type=path",
                "--get",
                "--end-of-options",
                "commit.template",
            ])
            .background_read()
            .run(&Interrupt::new())?;
        if not_set(&output) {
            return Ok(None);
        }
        let output = output.ensure_success()?;
        let configured = output.stdout.trim_end_with(|c| c == '\n');
        if configured.is_empty() {
            return Ok(None);
        }
        let path = self
            .work_dir()
            .join(PathBuf::from(configured.to_os_str_lossy().into_owned()));
        let bytes = std::fs::read(&path).map_err(|source| GitError::ReadFile { path, source })?;
        let text = String::from_utf8_lossy(&bytes);
        let kept = match self.comment_prefix()? {
            CommentPrefix::Auto => text.lines().collect::<Vec<_>>(),
            CommentPrefix::Text(prefix) => text
                .lines()
                .filter(|line| !line.starts_with(prefix.as_str()))
                .collect(),
        };
        let template = kept.join("\n").trim_end().to_owned();
        Ok((!template.trim().is_empty()).then_some(template))
    }

    /// The comment prefix from `core.commentChar` / `core.commentString`, the last one set
    /// winning; `#` when neither is set or the value is empty (git refuses an empty one).
    fn comment_prefix(&self) -> Result<CommentPrefix, GitError> {
        let output = self
            .git()
            .args([
                "config",
                "-z",
                "--get-regexp",
                "--end-of-options",
                r"^core\.comment(char|string)$",
            ])
            .background_read()
            .run(&Interrupt::new())?;
        if not_set(&output) {
            return Ok(CommentPrefix::Text(DEFAULT_COMMENT.to_owned()));
        }
        let output = output.ensure_success()?;
        // `key\nvalue\0` per entry, in the order git reads them.
        let value = output
            .stdout
            .split_str("\0")
            .filter(|entry| !entry.is_empty())
            .filter_map(|entry| entry.split_once_str("\n").map(|(_, value)| value))
            .last()
            .unwrap_or_default()
            .to_str_lossy();
        Ok(match value.as_ref() {
            "auto" => CommentPrefix::Auto,
            "" => CommentPrefix::Text(DEFAULT_COMMENT.to_owned()),
            prefix => CommentPrefix::Text(prefix.to_owned()),
        })
    }
}

/// Whether `git config --get` (or `--get-regexp`) found nothing: exit code 1 with nothing on
/// stderr (an invalid key also exits 1, but says why).
fn not_set(output: &Output) -> bool {
    output.code() == Some(1) && output.stderr.trim_ascii().is_empty()
}
