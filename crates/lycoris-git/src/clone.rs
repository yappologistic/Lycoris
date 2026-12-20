//! `Repository::clone` and `Repository::clone_with`: clone into a new or
//! empty folder, optionally on another branch, with submodules and with a commit-graph, with
//! progress and cancel.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use bstr::ByteSlice as _;

use crate::{
    GitCommand, GitEnv, GitError, Interrupt, OpenError, Progress, Repository, RepositoryOptions,
};

/// Why a clone produced no repository.
#[derive(Debug, thiserror::Error)]
pub enum CloneError {
    /// The destination exists and is not an empty directory; nothing was started.
    #[error("{} already exists and is not an empty folder", path.display())]
    DestinationNotEmpty {
        /// The destination.
        path: PathBuf,
    },
    /// The remote has no such repository, or the credentials cannot see it (GitHub answers
    /// "not found" for private repositories the account cannot read).
    #[error("the repository was not found, or this account has no access to it")]
    NotFound {
        /// git's message.
        output: String,
    },
    /// The remote refused the credentials, or none were available.
    #[error("authentication failed")]
    AuthenticationFailed {
        /// git's message.
        output: String,
    },
    /// Cancelled through the interrupt; the partial clone was removed.
    #[error("the clone was cancelled")]
    Cancelled,
    /// The destination could not be checked, created or cleaned up.
    #[error("cannot use {}", path.display())]
    Io {
        /// The path.
        path: PathBuf,
        /// The I/O error.
        #[source]
        source: io::Error,
    },
    /// git failed for another reason (network, disk full, ...).
    #[error(transparent)]
    Git(GitError),
    /// The clone finished but the result could not be opened.
    #[error(transparent)]
    Open(OpenError),
}

/// git's wording for a repository that does not exist or cannot be seen.
const NOT_FOUND: &[&str] = &[
    "Repository not found",
    "does not appear to be a git repository",
    "does not exist",
    "' not found",
];

/// git's and ssh's wording for refused or missing credentials.
const AUTHENTICATION: &[&str] = &[
    "Authentication failed",
    "could not read Username",
    "could not read Password",
    "told us to quit",
    "Invalid username or password",
    "Permission denied (publickey",
];

/// Choices for [`Repository::clone_with`] beyond the URL and the destination. The default is
/// a plain `git clone`: the remote's default branch, submodules left uninitialized, no
/// commit-graph.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CloneOptions {
    /// The branch to check out (`--branch`) instead of the remote's default. A branch the
    /// remote does not have fails the clone with [`CloneError::Git`] carrying git's message.
    pub branch: Option<String>,
    /// Clone and check out the submodules too, recursively (`--recurse-submodules`).
    pub recurse_submodules: bool,
    /// Once the clone is done, write a commit-graph and have later fetches keep it current
    /// ([`Repository::enable_commit_graph`]), so history reads are fast from the start. A
    /// failure to write it does not fail the clone (the repository works without one); a
    /// cancel while it is written cancels the clone like any other.
    pub write_commit_graph: bool,
}

impl Repository {
    /// Clones `url` into `dest` with git's defaults: [`Repository::clone_with`] and
    /// [`CloneOptions::default`].
    pub fn clone(
        url: &str,
        dest: &Path,
        options: RepositoryOptions,
        net: &GitEnv,
        progress: impl FnMut(Progress),
        interrupt: &Interrupt,
    ) -> Result<Repository, CloneError> {
        Repository::clone_with(
            url,
            dest,
            options,
            &CloneOptions::default(),
            net,
            progress,
            interrupt,
        )
    }

    /// Clones `url` into `dest`: `git clone --progress [--branch=<b>] [--recurse-submodules]
    /// -- <url> <dest>`, then opens the result with `options` and, when asked, writes its
    /// commit-graph (progress continues through `progress`). `net` is the environment for
    /// the clone itself, submodules included (see
    /// [`credential::Listener::git_env`](crate::credential::Listener::git_env)); the opened
    /// repository keeps `options.env`.
    ///
    /// A leading `~/` in `url` (a local path) or in `dest` stands for the home folder, as
    /// in a shell; git itself would take it literally.
    ///
    /// `dest` must not exist or be an empty directory ([`CloneError::DestinationNotEmpty`]
    /// otherwise, checked before anything runs). Missing parent folders are created; a file
    /// where one of them would be is a [`CloneError::Io`] naming that file. When the
    /// clone fails or is cancelled, what it left behind is removed: the whole folder if the
    /// clone created it, only its contents if the folder was there (empty) before, and the
    /// parent folders it created, as long as they are still empty. A folder that existed
    /// before the clone is never removed.
    pub fn clone_with(
        url: &str,
        dest: &Path,
        options: RepositoryOptions,
        clone: &CloneOptions,
        net: &GitEnv,
        mut progress: impl FnMut(Progress),
        interrupt: &Interrupt,
    ) -> Result<Repository, CloneError> {
        let url = expand_home(url, net);
        let dest = match dest.to_str() {
            Some(text) => PathBuf::from(expand_home(text, net).as_ref()),
            None => dest.to_owned(),
        };
        let dest = &std::path::absolute(&dest).map_err(|source| CloneError::Io {
            path: dest.clone(),
            source,
        })?;
        let created = match fs::read_dir(dest) {
            Ok(mut entries) => {
                if entries.next().is_some() {
                    return Err(CloneError::DestinationNotEmpty {
                        path: dest.to_owned(),
                    });
                }
                false
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => true,
            Err(error) if error.kind() == io::ErrorKind::NotADirectory => {
                // Either the destination is a file, or a folder above it is: only the first
                // "already exists".
                return Err(match file_above(dest) {
                    Some(file) => CloneError::Io {
                        path: file.to_owned(),
                        source: error,
                    },
                    None => CloneError::DestinationNotEmpty {
                        path: dest.to_owned(),
                    },
                });
            }
            Err(source) => {
                return Err(CloneError::Io {
                    path: dest.to_owned(),
                    source,
                });
            }
        };
        // git runs in the parent folder, which must exist (the destination itself may not).
        let parent = dest.parent().unwrap_or(dest);
        let created_parents = missing_ancestors(parent);
        if let Err(source) = fs::create_dir_all(parent) {
            remove_created_parents(&created_parents);
            return Err(CloneError::Io {
                path: parent.to_owned(),
                source,
            });
        }

        // The URL and its submodules' URLs may come from anywhere: never the transports that
        // run commands, whatever the user's configuration allows.
        let mut command = crate::submodule::REFUSED_TRANSPORTS
            .into_iter()
            .fold(GitCommand::new(parent), |command, (key, value)| {
                command.config(key, value)
            })
            .env(net)
            .args(["clone", "--progress"]);
        if let Some(branch) = &clone.branch {
            // One token, so a name starting with `-` cannot read as another option.
            command = command.arg(format!("--branch={branch}"));
        }
        if clone.recurse_submodules {
            command = command.arg("--recurse-submodules");
        }
        let result = command
            .arg("--")
            .arg(url.as_ref())
            .arg(dest)
            .on_progress(&mut progress)
            .run(interrupt);
        let failure = match result {
            Ok(output) if output.success() => None,
            Ok(output) => Some(classify(output)),
            Err(GitError::Cancelled { .. }) => Some(CloneError::Cancelled),
            Err(error) => Some(CloneError::Git(error)),
        };
        let clean_up = || {
            remove_partial(dest, created);
            remove_created_parents(&created_parents);
        };
        if let Some(failure) = failure {
            clean_up();
            return Err(failure);
        }
        let repository = Repository::discover_with(dest, options).map_err(CloneError::Open)?;
        if clone.write_commit_graph {
            match repository.enable_commit_graph(&mut progress, interrupt) {
                Ok(()) => {}
                Err(GitError::Cancelled { .. }) => {
                    drop(repository);
                    clean_up();
                    return Err(CloneError::Cancelled);
                }
                Err(error) => {
                    tracing::warn!(dest = %dest.display(), %error, "cannot write the new clone's commit-graph");
                }
            }
        }
        Ok(repository)
    }
}

fn classify(output: crate::Output) -> CloneError {
    let stderr = output.stderr.to_str_lossy();
    let message = || stderr.trim().to_owned();
    if AUTHENTICATION.iter().any(|needle| stderr.contains(needle)) {
        CloneError::AuthenticationFailed { output: message() }
    } else if NOT_FOUND.iter().any(|needle| stderr.contains(needle)) {
        CloneError::NotFound { output: message() }
    } else {
        CloneError::Git(output.into_failure())
    }
}

/// Removes what a failed clone left in `dest`. git cleans up after itself on most failures and
/// on SIGTERM, but not after SIGKILL. The folder was verified empty or absent before the clone,
/// so everything in it came from the clone.
fn remove_partial(dest: &Path, created: bool) {
    let result = if created {
        match fs::remove_dir_all(dest) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            other => other,
        }
    } else {
        fs::read_dir(dest).and_then(|entries| {
            entries.into_iter().try_for_each(|entry| {
                let path = entry?.path();
                if path.is_dir() && !path.is_symlink() {
                    fs::remove_dir_all(path)
                } else {
                    fs::remove_file(path)
                }
            })
        })
    };
    if let Err(error) = result {
        tracing::warn!(dest = %dest.display(), %error, "cannot remove a partial clone");
    }
}

/// `text` with a leading `~/` replaced by the home folder, as a shell would expand a typed
/// local path (`~/src/project`); anything else, `~user/` included, unchanged. The home is
/// `HOME` as `env` gives it to git, else the process's; without one, or when it is not
/// UTF-8, the text is unchanged and git reports the path it cannot find.
///
/// Only for local paths: a URL (`https://…/~me/x`, `host:~/x`) never starts with `~/`.
pub(crate) fn expand_home<'a>(text: &'a str, env: &GitEnv) -> std::borrow::Cow<'a, str> {
    let Some(rest) = text.strip_prefix("~/") else {
        return text.into();
    };
    let home = match env.var("HOME") {
        Some(home) => home.map(std::ffi::OsStr::to_owned),
        None => std::env::home_dir().map(PathBuf::into_os_string),
    };
    match home.as_deref().and_then(std::ffi::OsStr::to_str) {
        Some(home) if !home.is_empty() => format!("{}/{rest}", home.trim_end_matches('/')).into(),
        _ => text.into(),
    }
}

/// The file that stands where a folder above `dest` would have to be, if there is one:
/// nothing can be created below it. `None` when every folder above `dest` that exists is a
/// folder (so it is `dest` itself that is in the way).
fn file_above(dest: &Path) -> Option<&Path> {
    dest.ancestors()
        .skip(1)
        .find(|ancestor| fs::metadata(ancestor).is_ok_and(|metadata| !metadata.is_dir()))
}

/// The ancestors of `dir` (itself included) that do not exist yet, deepest first: the folders
/// `create_dir_all(dir)` is about to create.
fn missing_ancestors(dir: &Path) -> Vec<PathBuf> {
    dir.ancestors()
        .take_while(|ancestor| !ancestor.as_os_str().is_empty() && !ancestor.exists())
        .map(Path::to_path_buf)
        .collect()
}

/// Removes the parent folders a failed clone created, deepest first. `remove_dir` only
/// removes an empty folder, so anything put there meanwhile (by another program) stays, and
/// so do the folders above it.
fn remove_created_parents(created: &[PathBuf]) {
    for dir in created {
        match fs::remove_dir(dir) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                tracing::warn!(dir = %dir.display(), %error, "cannot remove a folder the clone created");
                return;
            }
        }
    }
}
