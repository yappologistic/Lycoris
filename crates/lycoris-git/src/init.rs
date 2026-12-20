//! Creating a new repository.

use std::io::Write as _;
use std::path::{Component, Path, PathBuf};

use crate::{
    CommitOutcome, CommitRequest, GitEnv, GitError, Interrupt, OpenError, Repository,
    RepositoryOptions,
};

/// What [`Repository::init`] creates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InitRequest {
    /// The initial branch (`git init -b`), usually the default-branch setting.
    pub default_branch: String,
    /// Files to write before the first commit (README, `.gitignore`, LICENSE).
    pub files: Vec<InitFile>,
    /// The first commit's message; `None` leaves the branch unborn. With no files the commit
    /// is empty.
    pub first_commit: Option<String>,
}

/// A file [`Repository::init`] writes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InitFile {
    /// The path relative to the new working directory; it must stay inside it.
    pub path: PathBuf,
    /// The bytes to write.
    pub contents: Vec<u8>,
}

/// Why [`Repository::init`] failed.
#[derive(Debug, thiserror::Error)]
pub enum InitError {
    /// The directory already holds a repository; nothing was changed.
    #[error("{} already contains a git repository", path.display())]
    AlreadyARepository {
        /// The directory.
        path: PathBuf,
    },
    /// git does not accept the branch name; nothing was changed.
    #[error("{name:?} is not a valid branch name")]
    InvalidBranchName {
        /// The name as given.
        name: String,
    },
    /// A file path is absolute, leaves the working directory or points into `.git`; nothing
    /// was changed.
    #[error("{} is not a path inside the new repository", path.display())]
    InvalidFilePath {
        /// The path as given.
        path: PathBuf,
    },
    /// The directory or a file could not be created.
    #[error("cannot write {}", path.display())]
    Io {
        /// The directory or file.
        path: PathBuf,
        /// The I/O error.
        #[source]
        source: std::io::Error,
    },
    /// The repository exists but the first commit was not made (a hook rejected it, or
    /// signing failed); the files are written and staged.
    #[error("the first commit was not made")]
    FirstCommit {
        /// What the commit attempt reported.
        outcome: CommitOutcome,
    },
    /// A file to write already exists in the folder; nothing was created or overwritten.
    #[error("{} already exists", path.display())]
    FileExists {
        /// The existing file, relative to the new repository.
        path: PathBuf,
    },
    /// The new repository could not be opened.
    #[error(transparent)]
    Open(#[from] OpenError),
    /// git failed.
    #[error(transparent)]
    Git(#[from] GitError),
}

impl Repository {
    /// Creates a repository in `path` (creating the directory if needed) on
    /// `request.default_branch`, writes `request.files`, optionally makes the first commit,
    /// and opens it with `env`. Refuses a directory that already holds a repository, and a
    /// file that already exists ([`InitError::FileExists`], checked before anything is
    /// created); a new repository inside another one's working tree is allowed, as with
    /// `git init`.
    #[tracing::instrument(skip_all, fields(path = %path.display()))]
    pub fn init(path: &Path, request: &InitRequest, env: &GitEnv) -> Result<Repository, InitError> {
        let bare = path.join("HEAD").is_file() && path.join("objects").is_dir();
        if bare || path.join(".git").symlink_metadata().is_ok() {
            return Err(InitError::AlreadyARepository {
                path: path.to_owned(),
            });
        }
        for file in &request.files {
            let inside = file.path.components().all(|component| match component {
                Component::Normal(name) => !name.eq_ignore_ascii_case(".git"),
                _ => false,
            });
            if !inside || file.path.as_os_str().is_empty() {
                return Err(InitError::InvalidFilePath {
                    path: file.path.clone(),
                });
            }
            // An existing folder may already hold a README or a LICENSE; never replace it.
            if path.join(&file.path).symlink_metadata().is_ok() {
                return Err(InitError::FileExists {
                    path: file.path.clone(),
                });
            }
        }
        let branch = &request.default_branch;
        let valid_branch = !branch.starts_with('-')
            && branch != "HEAD"
            && crate::GitCommand::new(Path::new("/"))
                .env(env)
                .args(["check-ref-format", &format!("refs/heads/{branch}")])
                .run(&Interrupt::new())?
                .success();
        if !valid_branch {
            return Err(InitError::InvalidBranchName {
                name: branch.clone(),
            });
        }

        std::fs::create_dir_all(path).map_err(|source| InitError::Io {
            path: path.to_owned(),
            source,
        })?;
        crate::GitCommand::new(path)
            .env(env)
            .args(["init", "--quiet", &format!("--initial-branch={branch}")])
            .run(&Interrupt::new())?
            .ensure_success()?;
        for file in &request.files {
            let target = path.join(&file.path);
            let io_error = |source| InitError::Io {
                path: target.clone(),
                source,
            };
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).map_err(io_error)?;
            }
            // `create_new`: a file that appeared since the check above is not overwritten.
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&target)
                .and_then(|mut created| created.write_all(&file.contents))
                .map_err(io_error)?;
        }

        let repository = Repository::discover_with(
            path,
            RepositoryOptions {
                env: env.clone(),
                ..RepositoryOptions::default()
            },
        )?;
        if let Some(message) = &request.first_commit {
            if !request.files.is_empty() {
                let paths: Vec<bstr::BString> = request
                    .files
                    .iter()
                    .map(|file| bstr::BString::from(file.path.as_os_str().as_encoded_bytes()))
                    .collect();
                repository.stage(&paths)?;
            }
            let outcome = repository.create_commit(&CommitRequest {
                message: message.clone(),
                allow_empty: request.files.is_empty(),
                ..CommitRequest::default()
            })?;
            if !matches!(outcome, CommitOutcome::Committed { .. }) {
                return Err(InitError::FirstCommit { outcome });
            }
        }
        Ok(repository)
    }
}
