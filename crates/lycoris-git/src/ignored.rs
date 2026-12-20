//! The directories git ignores as a whole, for the file watcher: watching them would
//! spend inotify watches on build output (`target/`, `node_modules/`) that never shows in the
//! status.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};

use crate::{GitCommand, GitEnv, GitError, Interrupt};

/// The directories below `dir` that git ignores entirely, by the rules of the repository `dir`
/// belongs to (`.gitignore` files, `info/exclude`, `core.excludesFile`), as absolute paths:
/// `git ls-files --others --ignored --exclude-standard --directory`. A directory that holds
/// tracked files is never listed, even when a rule matches it.
///
/// A background read (no optional locks); `interrupt` stops it. Blocks.
pub fn ignored_dirs(
    dir: &Path,
    env: &GitEnv,
    interrupt: &Interrupt,
) -> Result<HashSet<PathBuf>, GitError> {
    let output = GitCommand::new(dir)
        .env(env)
        .without_fsmonitor()
        .args([
            "ls-files",
            "-z",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
        ])
        .background_read()
        .run(interrupt)?
        .ensure_success()?;
    // Directories end in `/`; ignored files outside ignored directories are listed too and
    // left out here.
    Ok(output
        .stdout
        .split(|&byte| byte == 0)
        .filter_map(|entry| entry.strip_suffix(b"/"))
        .map(|relative| dir.join(OsStr::from_bytes(relative)))
        .collect())
}
