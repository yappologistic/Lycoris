//! The external merge tool: `git mergetool --tool=<name>` on one conflicted file.
//!
//! git does the work: it writes the base, ours and theirs versions next to the file, runs
//! the tool (a built-in such as `meld` or `kdiff3`, or one set up with
//! `mergetool.<name>.cmd`), and stages the file when the tool reports success. Whether the
//! file was resolved is read from the index afterwards, not from the exit code alone: git
//! asks "Was the merge successful?" when it cannot trust a tool's exit code, and with no
//! terminal to answer that counts as no.
//!
//! The run blocks until the tool exits, so it belongs in a job; a graphical tool is the
//! useful kind (a terminal tool such as `vimdiff` has no terminal to draw on). git's
//! `.orig` backups are turned off for the run (`mergetool.keepBackup=false`), so nothing is
//! left next to the file.
//!
//! git's `mergetool` sources a script named after the tool from its own directory, so a name
//! is accepted only as letters, digits, `.`, `_` and `-` with no leading `.` (every built-in
//! and any sensible `mergetool.<name>.cmd`): a name holding `/` or starting with `..` could
//! make it run a file from anywhere. Anything else is refused before git runs.

use bstr::{BStr, BString, ByteSlice};

use crate::{GitError, Interrupt, Repository};

/// How a merge tool run ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MergeToolOutcome {
    /// The file is resolved and staged.
    Resolved,
    /// The file had no conflict (resolved meanwhile); the tool was not started.
    NotConflicted,
    /// The file is still conflicted: the tool failed, was closed without saving, or git
    /// does not know it.
    Unresolved {
        /// git's exit code; `None` when it was stopped by a signal.
        code: Option<i32>,
        /// The last line git or the tool wrote to stderr (`Unknown merge tool meld2`), if any.
        message: Option<BString>,
    },
}

impl Repository {
    /// Runs merge tool `tool` on the conflicted `path` and waits for it (module docs). A
    /// path that is not conflicted (resolved meanwhile) starts nothing. Blocks.
    pub fn run_merge_tool(
        &self,
        tool: &str,
        path: &BStr,
        interrupt: &Interrupt,
    ) -> Result<MergeToolOutcome, GitError> {
        if !is_tool_name(tool) {
            return Ok(MergeToolOutcome::Unresolved {
                code: None,
                message: Some(BString::from(format!("Not a merge tool name: {tool}"))),
            });
        }
        if !self.has_unmerged_stages(path)? {
            return Ok(MergeToolOutcome::NotConflicted);
        }
        let output = self
            .literal_git()
            .config("mergetool.keepBackup", "false")
            .args(["mergetool", "--no-prompt"])
            .arg(format!("--tool={tool}"))
            .arg("--")
            .arg(path.to_os_str_lossy())
            .run(interrupt)?;
        if !self.has_unmerged_stages(path)? {
            return Ok(MergeToolOutcome::Resolved);
        }
        let message = output
            .stderr
            .lines()
            .map(ByteSlice::trim)
            .rfind(|line| !line.is_empty())
            .map(BString::from);
        Ok(MergeToolOutcome::Unresolved {
            code: output.code(),
            message,
        })
    }
}

/// Whether `tool` may name a merge tool (module docs): `[A-Za-z0-9._-]+`, not starting with
/// a `.`.
pub(crate) fn is_tool_name(tool: &str) -> bool {
    !tool.is_empty()
        && !tool.starts_with('.')
        && tool
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

#[cfg(test)]
mod tests {
    use super::is_tool_name;

    #[test]
    fn tool_names_are_plain_words() {
        for name in ["meld", "kdiff3", "vscode", "my-tool_2", "tortoise.merge"] {
            assert!(is_tool_name(name), "{name}");
        }
        for name in [
            "",
            "../../evil",
            "/tmp/pwn.sh",
            "a/b",
            ".hidden",
            "..",
            "meld --x",
            "m\nx",
        ] {
            assert!(!is_tool_name(name), "{name:?}");
        }
    }
}
