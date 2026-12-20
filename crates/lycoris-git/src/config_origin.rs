//! Where a configuration value comes from: the value git uses for a key together with the
//! file and scope that set it (`git config --show-origin --show-scope`), for the identity
//! section of repository settings: "user.email from ~/.gitconfig".
//!
//! git answers, so includes, conditional includes (`includeIf`), the environment and the
//! command line all count exactly as they do for a commit.
//!
//! # Threading
//!
//! One short subprocess per read: call from a background task.

use std::path::PathBuf;

use bstr::ByteSlice as _;

use crate::{GitError, Interrupt, Repository};

/// The scope git reports for a value (`git config --show-scope`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ConfigOriginScope {
    /// The system-wide file (`/etc/gitconfig`).
    System,
    /// The user's global file, or a file it includes.
    Global,
    /// The repository's own file (`.git/config`), or a file it includes.
    Local,
    /// The worktree's file (`config.worktree`).
    Worktree,
    /// The command line or the environment (`GIT_CONFIG_COUNT`, `-c`).
    Command,
}

/// A configuration value as git uses it, and where it is set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigOrigin {
    /// The value.
    pub value: String,
    /// The scope that set it.
    pub scope: ConfigOriginScope,
    /// The file that set it, as an absolute path; `None` when it comes from the command line
    /// or the environment.
    pub file: Option<PathBuf>,
}

impl Repository {
    /// The value git uses for `key` in this repository and where it comes from; `None` when
    /// nothing sets it. With several values the last one wins, as in git. Blocks.
    pub fn config_origin(&self, key: &str) -> Result<Option<ConfigOrigin>, GitError> {
        let output = self
            .git()
            .args([
                "config",
                "--show-origin",
                "--show-scope",
                "-z",
                "--get",
                "--end-of-options",
                key,
            ])
            .background_read()
            .run(&Interrupt::new())?;
        match output.code() {
            Some(0) => parse_origin(&output.stdout)
                .map(|mut origin| {
                    // git names the repository's own file relative to where it ran.
                    origin.file = origin.file.map(|file| self.work_dir().join(file));
                    Some(origin)
                })
                .ok_or_else(|| GitError::Parse {
                    command: output.command.clone(),
                    detail: "not `scope NUL origin NUL value NUL`".to_owned(),
                }),
            // Exit code 1 with nothing on stderr means "not set".
            Some(1) if output.stderr.trim_ascii().is_empty() => Ok(None),
            _ => Err(output.into_failure()),
        }
    }
}

/// Parses `<scope> NUL <origin> NUL <value> NUL`, where the origin is `file:<path>`,
/// `command line:` or another `<type>:<name>`.
fn parse_origin(stdout: &[u8]) -> Option<ConfigOrigin> {
    let mut fields = stdout.splitn_str(3, "\0");
    let scope = match fields.next()? {
        b"system" => ConfigOriginScope::System,
        b"global" => ConfigOriginScope::Global,
        b"local" => ConfigOriginScope::Local,
        b"worktree" => ConfigOriginScope::Worktree,
        b"command" => ConfigOriginScope::Command,
        _ => return None,
    };
    let origin = fields.next()?;
    let value = fields.next()?;
    let value = value.strip_suffix(b"\0").unwrap_or(value);
    let file = origin
        .strip_prefix(b"file:")
        .map(|path| path.to_path_lossy().into_owned());
    Some(ConfigOrigin {
        value: value.to_str_lossy().into_owned(),
        scope,
        file,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origins_are_a_scope_a_file_and_a_value() {
        assert_eq!(
            parse_origin(b"global\0file:/home/u/.gitconfig\0Ada L\0"),
            Some(ConfigOrigin {
                value: "Ada L".to_owned(),
                scope: ConfigOriginScope::Global,
                file: Some(PathBuf::from("/home/u/.gitconfig")),
            })
        );
        assert_eq!(
            parse_origin(b"command\0command line:\0a@b.c\0"),
            Some(ConfigOrigin {
                value: "a@b.c".to_owned(),
                scope: ConfigOriginScope::Command,
                file: None,
            })
        );
        assert_eq!(parse_origin(b"elsewhere\0file:x\0v\0"), None);
        assert_eq!(parse_origin(b"local\0file:.git/config"), None);
    }
}
