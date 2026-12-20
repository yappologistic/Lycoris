//! The user's login-shell environment, for git and the hooks, credential helpers and signers
//! it runs.
//!
//! Started from a desktop launcher, Lycoris inherits the session's environment, not the one
//! the user's shell builds: a `PATH` extended in `~/.profile`, `~/.zshrc` or `config.fish`
//! (version managers, `~/.local/bin`, `node_modules/.bin` tools) is missing, so a pre-commit
//! hook that works in a terminal fails with "command not found". [`LoginShell`] asks the shell
//! once, `$SHELL -l -i -c 'env -0'`, keeps the answer for the rest of the run, and
//! [`GitEnv::with_login_shell`](super::GitEnv::with_login_shell) lays it under every git run
//! (the runner's own overlay still wins).
//!
//! - **Once:** the first git run waits for the shell (at most [`READ_LIMIT`]); every later run
//!   reuses the answer. [`LoginShell::warm`] starts the read early on a background thread.
//! - **Only what the shell adds or changes:** variables equal to Lycoris's own, the shell's
//!   bookkeeping (`PWD`, `SHLVL`, `_`) and git's repository-local variables are left out.
//! - **Noise:** what rc files print is ignored; only the text between two markers is read.
//! - **Failure:** a shell that fails, prints no markers or runs past the limit gives an empty
//!   environment, so git runs as before. Values are never logged.

use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use super::{Interrupt, ToolCommand};

/// How long the login shell may take to print its environment.
pub const READ_LIMIT: Duration = Duration::from_secs(5);

/// Brackets the environment in the shell's output, so whatever rc files print is skipped.
const MARKER: &[u8] = b"\x1eLYCORIS-LOGIN-ENV\x1e";

/// What the shell is asked to run: the marker, the environment NUL-separated, the marker.
const SCRIPT: &str =
    "printf '\\036LYCORIS-LOGIN-ENV\\036'; env -0; printf '\\036LYCORIS-LOGIN-ENV\\036'";

/// Variables of the shell itself, never carried over.
const SHELL_OWN: &[&str] = &["PWD", "OLDPWD", "SHLVL", "_"];

/// A login shell whose environment is read once, on first need.
pub struct LoginShell {
    shell: PathBuf,
    read: OnceLock<Vec<(OsString, OsString)>>,
}

impl LoginShell {
    /// The user's shell (`$SHELL`, when it is an absolute path).
    #[expect(
        clippy::disallowed_methods,
        reason = "the login shell is named by the environment the app inherited; nothing else \
                  configures it"
    )]
    pub fn of_user() -> Option<Arc<LoginShell>> {
        let shell = PathBuf::from(std::env::var_os("SHELL")?);
        shell.is_absolute().then(|| LoginShell::new(shell))
    }

    /// The shell at `shell`, run as `shell -l -i -c <script>`.
    pub fn new(shell: PathBuf) -> Arc<LoginShell> {
        Arc::new(LoginShell {
            shell,
            read: OnceLock::new(),
        })
    }

    /// Starts reading the environment on a background thread, so the first git run does not
    /// wait for the shell.
    pub fn warm(self: &Arc<Self>) {
        let shell = Arc::clone(self);
        std::thread::spawn(move || {
            shell.environment();
        });
    }

    /// The variables the login shell adds or changes, read on the first call (blocking, at
    /// most [`READ_LIMIT`]) and kept.
    pub fn environment(&self) -> &[(OsString, OsString)] {
        self.read.get_or_init(|| read(&self.shell))
    }
}

impl std::fmt::Debug for LoginShell {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Values may hold secrets the user exported: only the count is shown.
        f.debug_struct("LoginShell")
            .field("shell", &self.shell)
            .field("variables", &self.read.get().map(Vec::len))
            .finish()
    }
}

/// Runs `shell` and reads what its environment adds to or changes in this process's.
#[expect(
    clippy::disallowed_methods,
    reason = "only what differs from the environment git inherits is kept, so it is compared \
              with that environment"
)]
fn read(shell: &Path) -> Vec<(OsString, OsString)> {
    let output = ToolCommand::new(shell)
        .args(["-l", "-i", "-c", SCRIPT])
        .deadline(READ_LIMIT)
        .run(&Interrupt::new());
    let stdout = match output {
        Ok(output) if output.success() => output.stdout,
        Ok(output) => {
            tracing::warn!(code = ?output.code(), "the login shell failed; git keeps the app's environment");
            return Vec::new();
        }
        Err(error) => {
            tracing::warn!(%error, "the login shell could not be read; git keeps the app's environment");
            return Vec::new();
        }
    };
    let variables = parse(&stdout, |name| std::env::var_os(name));
    tracing::debug!(
        count = variables.len(),
        "read the login shell's environment"
    );
    variables
}

/// The variables between the two markers of `stdout` whose value differs from `current`'s,
/// without the shell's own and git's repository-local ones. Empty without both markers.
pub(crate) fn parse(
    stdout: &[u8],
    current: impl Fn(&OsStr) -> Option<OsString>,
) -> Vec<(OsString, OsString)> {
    let Some(start) = find(stdout, MARKER).map(|at| at + MARKER.len()) else {
        return Vec::new();
    };
    let Some(rest) = stdout.get(start..) else {
        return Vec::new();
    };
    let Some(end) = find(rest, MARKER) else {
        return Vec::new();
    };
    rest.get(..end)
        .unwrap_or_default()
        .split(|&byte| byte == 0)
        .filter_map(|entry| {
            let equals = entry.iter().position(|&byte| byte == b'=')?;
            let name = OsStr::from_bytes(entry.get(..equals)?);
            let value = OsStr::from_bytes(entry.get(equals + 1..)?);
            let skipped = name.is_empty()
                || SHELL_OWN.iter().any(|own| name == *own)
                || super::env::is_repository_local(name);
            let unchanged = current(name).as_deref() == Some(value);
            (!skipped && !unchanged).then(|| (name.to_owned(), value.to_owned()))
        })
        .collect()
}

/// Where `needle` first occurs in `haystack`.
fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_lies_between_the_markers_and_differs_is_kept() {
        let mut stdout = b"welcome from .zshrc\n".to_vec();
        stdout.extend_from_slice(MARKER);
        for entry in [
            "PATH=/home/u/.local/bin:/usr/bin",
            "HOME=/home/u",
            "PWD=/somewhere",
            "SHLVL=2",
            "GIT_DIR=/elsewhere/.git",
            "NVM_DIR=/home/u/.nvm",
            "WITH_EQUALS=a=b",
        ] {
            stdout.extend_from_slice(entry.as_bytes());
            stdout.push(0);
        }
        stdout.extend_from_slice(MARKER);
        stdout.extend_from_slice(b"bye\n");
        let current = |name: &OsStr| match name.to_str() {
            Some("PATH") => Some(OsString::from("/usr/bin")),
            Some("HOME") => Some(OsString::from("/home/u")),
            _ => None,
        };
        let kept: Vec<(String, String)> = parse(&stdout, current)
            .into_iter()
            .map(|(name, value)| {
                (
                    name.to_string_lossy().into_owned(),
                    value.to_string_lossy().into_owned(),
                )
            })
            .collect();
        assert_eq!(
            kept,
            [
                ("PATH".to_owned(), "/home/u/.local/bin:/usr/bin".to_owned()),
                ("NVM_DIR".to_owned(), "/home/u/.nvm".to_owned()),
                ("WITH_EQUALS".to_owned(), "a=b".to_owned()),
            ]
        );
    }

    #[test]
    fn output_without_both_markers_gives_nothing() {
        let mut stdout = MARKER.to_vec();
        stdout.extend_from_slice(b"PATH=/x\0");
        let nothing: Vec<(OsString, OsString)> = Vec::new();
        assert_eq!(parse(&stdout, |_| None), nothing);
        assert_eq!(parse(b"PATH=/x\0", |_| None), nothing);
    }
}
