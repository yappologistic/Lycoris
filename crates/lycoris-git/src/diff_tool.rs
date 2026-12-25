//! The external diff tool: `git difftool --tool=<name>` on one file (the diff half;
//! [`Repository::run_merge_tool`] is the merge half).
//!
//! git does the work: it writes the old side to a temporary file and runs the tool (a
//! built-in such as `meld` or `kdiff3`, or one set up with `difftool.<name>.cmd`) on it and
//! the new side. The sides follow the diff on screen ([`DiffTarget`]): the unstaged and
//! staged changes, a commit against its first parent, a stash's untracked files, or two
//! commits. An untracked file has no old side, and a conflicted file belongs to the merge
//! tool: both are [`DiffToolOutcome::Unsupported`], refused before git runs.
//!
//! The run blocks until the tool exits, so it belongs in a job. It changes nothing in the
//! repository. Tool names follow the merge tool's rule (letters, digits, `.`, `_`, `-`, no
//! leading `.`), since git sources a script named after the tool.

use bstr::{BStr, BString, ByteSlice};

use crate::diff::EMPTY_TREE;
use crate::merge_tool::is_tool_name;
use crate::{DiffTarget, GitError, Interrupt, Repository};

/// How a diff tool run ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiffToolOutcome {
    /// The tool ran and was closed.
    Closed,
    /// This diff has no two sides a diff tool can open (an untracked or conflicted file).
    Unsupported,
    /// git or the tool failed: an unknown tool name, a tool that is not installed.
    Failed {
        /// git's exit code; `None` when it was stopped by a signal.
        code: Option<i32>,
        /// The last line git or the tool wrote to stderr (`Unknown diff tool meld2`), if any.
        message: Option<BString>,
    },
}

impl Repository {
    /// Opens `path` of the diff `target` in diff tool `tool` and waits for it to close
    /// (module docs). Reads only; blocks.
    pub fn run_diff_tool(
        &self,
        tool: &str,
        target: &DiffTarget,
        path: &BStr,
        interrupt: &Interrupt,
    ) -> Result<DiffToolOutcome, GitError> {
        if !is_tool_name(tool) {
            return Ok(DiffToolOutcome::Failed {
                code: None,
                message: Some(BString::from(format!("Not a diff tool name: {tool}"))),
            });
        }
        let sides: Vec<String> = match target {
            DiffTarget::Unstaged => Vec::new(),
            DiffTarget::Staged => vec!["--cached".to_owned()],
            DiffTarget::Untracked { .. } | DiffTarget::Conflict { .. } => {
                return Ok(DiffToolOutcome::Unsupported);
            }
            DiffTarget::Commit(oid) => vec![
                "--end-of-options".to_owned(),
                self.parent(*oid, 0)?
                    .unwrap_or_else(|| EMPTY_TREE.to_owned()),
                oid.to_string(),
            ],
            DiffTarget::StashUntracked(stash) => {
                let Some(untracked) = self.parent(*stash, 2)? else {
                    return Ok(DiffToolOutcome::Unsupported);
                };
                vec![
                    "--end-of-options".to_owned(),
                    EMPTY_TREE.to_owned(),
                    untracked,
                ]
            }
            DiffTarget::Range { from, to } => vec![
                "--end-of-options".to_owned(),
                from.to_string(),
                to.to_string(),
            ],
        };
        let output = self
            .literal_git()
            // As in `diff`: git finds nothing at a path in a folded folder otherwise.
            .args(["-c", "index.sparse=false", "difftool", "--no-prompt"])
            .arg(format!("--tool={tool}"))
            .args(sides)
            .arg("--")
            .arg(path.to_os_str_lossy())
            .run(interrupt)?;
        if output.success() {
            return Ok(DiffToolOutcome::Closed);
        }
        // git's own `error:` line names the cause ("difftool.x.cmd not set for tool 'x'");
        // its last line only says the tool died.
        let lines: Vec<&[u8]> = output
            .stderr
            .lines()
            .map(ByteSlice::trim)
            .filter(|line| !line.is_empty())
            .collect();
        let message = lines
            .iter()
            .find(|line| line.starts_with(b"error: "))
            .or(lines.last())
            .map(|line| BString::from(*line));
        Ok(DiffToolOutcome::Failed {
            code: output.code(),
            message,
        })
    }
}
