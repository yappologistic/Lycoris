//! The crate's error types.
//!
//! `GitError` covers every real failure of a read or a subprocess. `OpenError` is separate
//! because callers branch on it: "not a repository" and "dubious ownership" are states the UI
//! explains, not generic failures. Expected outcomes of a successful run
//! (a non-zero exit of `git merge`, conflicts) are values, never errors.

use std::path::PathBuf;

use crate::process::GitVersion;

/// A failure while reading a repository or running a subprocess.
#[derive(Debug, thiserror::Error)]
pub enum GitError {
    /// No `git` executable was found on `PATH`.
    #[error("git is not installed or not on PATH")]
    GitNotFound,
    /// The installed git is older than [`MIN_GIT`](crate::MIN_GIT).
    #[error("git {found} is too old, {required} or newer is required")]
    GitTooOld {
        /// The version found.
        found: GitVersion,
        /// The minimum supported version.
        required: GitVersion,
    },
    /// A subprocess could not be started.
    #[error("cannot run {command}")]
    Spawn {
        /// The redacted command line.
        command: String,
        /// Why spawning failed.
        #[source]
        source: std::io::Error,
    },
    /// Reading from or writing to a subprocess failed.
    #[error("cannot talk to {command}")]
    Io {
        /// The redacted command line.
        command: String,
        /// The pipe error.
        #[source]
        source: std::io::Error,
    },
    /// The operation was cancelled through its [`Interrupt`](crate::Interrupt).
    #[error("{what} was cancelled")]
    Cancelled {
        /// What was cancelled (a redacted command line or the name of a read).
        what: String,
    },
    /// A subprocess was still running at its deadline and was stopped
    /// ([`GitCommand::deadline`](crate::GitCommand::deadline)).
    #[error("{command} didn't finish within {} s", after.as_secs_f32())]
    TimedOut {
        /// The redacted command line.
        command: String,
        /// The deadline it missed.
        after: std::time::Duration,
    },
    /// A subprocess exited unsuccessfully where success was required.
    #[error("{command} failed ({status}): {stderr}")]
    Failed {
        /// The redacted command line.
        command: String,
        /// The exit code, or `None` if a signal ended the process.
        status: ExitCode,
        /// The redacted last lines of stderr.
        stderr: String,
    },
    /// A subprocess printed output this crate cannot interpret.
    #[error("unexpected output from {command}: {detail}")]
    Parse {
        /// The redacted command line.
        command: String,
        /// What was wrong.
        detail: String,
    },
    /// A gix read failed.
    #[error("{context}")]
    Gix {
        /// What was being read.
        context: String,
        /// The gix error chain.
        #[source]
        source: gix::Error,
    },
    /// A revision or object the caller named does not exist or has the wrong kind.
    #[error("{what} not found")]
    NotFound {
        /// The object or revision.
        what: String,
    },
    /// A file inside the git directory could not be read.
    #[error("cannot read {}", path.display())]
    ReadFile {
        /// The file.
        path: PathBuf,
        /// The I/O error.
        #[source]
        source: std::io::Error,
    },
    /// A file in the working tree could not be written, created or removed (restoring
    /// discarded content, deleting untracked files, appending to `.gitignore`).
    #[error("cannot write {}", path.display())]
    WriteFile {
        /// The file.
        path: PathBuf,
        /// The I/O error.
        #[source]
        source: std::io::Error,
    },
    /// A write was refused before it touched anything: it would destroy what nothing can bring
    /// back (files no snapshot can hold), or the repository is in a state it cannot run in (a
    /// stash or a new branch before the first commit, a branch name that needs another
    /// branch's name as its folder). `reason` is a full sentence for the user.
    #[error("{reason}")]
    Refused {
        /// What was refused and why, in plain words.
        reason: String,
    },
}

impl GitError {
    /// Wraps a gix error with what was being read.
    pub(crate) fn gix(context: impl Into<String>, source: impl Into<gix::Error>) -> GitError {
        GitError::Gix {
            context: context.into(),
            source: source.into(),
        }
    }
}

/// How a subprocess ended, for error messages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitCode {
    /// It exited with this code.
    Code(i32),
    /// A signal ended it.
    Signal,
}

impl std::fmt::Display for ExitCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ExitCode::Code(code) => write!(f, "exit code {code}"),
            ExitCode::Signal => f.write_str("killed by a signal"),
        }
    }
}

/// Why a path could not be opened as a repository.
#[derive(Debug, thiserror::Error)]
pub enum OpenError {
    /// Neither the path nor any parent is inside a git repository.
    #[error("{} is not in a git repository", path.display())]
    NotARepository {
        /// The path that was searched from.
        path: PathBuf,
    },
    /// The repository is owned by another user and not listed in `safe.directory`; git
    /// refuses to work in it until the user trusts it.
    #[error("{} is owned by another user", path.display())]
    DubiousOwnership {
        /// The repository's working directory (or git directory when bare).
        path: PathBuf,
    },
    /// The repository is bare; Lycoris works on repositories with a working directory.
    #[error("{} is a bare repository", path.display())]
    Bare {
        /// The git directory.
        path: PathBuf,
    },
    /// The repository names its objects with SHA-256 (`git init --object-format=sha256`);
    /// Lycoris reads SHA-1 repositories only.
    #[error("{} uses SHA-256 object names, which Lycoris cannot read", path.display())]
    Sha256 {
        /// The path that was searched from.
        path: PathBuf,
    },
    /// The path does not exist or cannot be read.
    #[error("cannot access {}", path.display())]
    Io {
        /// The path.
        path: PathBuf,
        /// The I/O error.
        #[source]
        source: std::io::Error,
    },
    /// git could not be run, or refused the repository for a reason other than ownership.
    #[error("git cannot work in {}", path.display())]
    Git {
        /// The working directory.
        path: PathBuf,
        /// The failure.
        #[source]
        source: GitError,
    },
    /// gix could not open the repository it found (corrupt config, unreadable git dir, ...).
    #[error("cannot open the repository at {}", path.display())]
    Gix {
        /// The path that was searched from.
        path: PathBuf,
        /// The gix error chain.
        #[source]
        source: gix::Error,
    },
}
