//! Committing what is staged.
//!
//! `git commit` does the work, so hooks, signing (`commit.gpgSign`, `gpg.format`), trailers
//! and identity behave exactly as on the command line; the repository's [`GitEnv`] carries
//! the login-shell environment hooks need. The message goes through stdin (`-F -`) with
//! `--cleanup=whitespace`, which keeps lines starting with `#` (`#123 fixed`) that the
//! default cleanup would delete. Lycoris never disables signing and never skips hooks unless
//! the request says so.
//!
//! [`GitEnv`]: crate::GitEnv

use std::io::Write as _;
use std::path::PathBuf;
use std::time::SystemTime;

use bstr::ByteSlice as _;

use crate::{GitError, Interrupt, Oid, Operation, Repository};

/// The hooks `git commit` runs that can reject a commit, in the order it runs them.
const REJECTING_HOOKS: [&str; 3] = ["pre-commit", "prepare-commit-msg", "commit-msg"];

/// What git prints when it has no name or no email to commit with: its advice to run
/// `git config` ("Please tell me who you are"), or its refusal of a name or email set to
/// nothing.
const NO_IDENTITY: [&str; 2] = ["Please tell me who you are", "empty ident name"];

/// What git prints when an amend would leave the last commit without changes (the staged
/// changes undo all of its own). git exits with 1 then, as it does for a rejecting hook.
const AMEND_WOULD_BE_EMPTY: &str = "You asked to amend the most recent commit";

/// What such an amend is refused with: the two ways on, in place of git's advice to run
/// commands in a terminal.
const EMPTY_AMEND_REFUSED: &str = "Amending now would leave the last commit empty: what is staged undoes all of its changes. \
     Turn on Allow empty commit to amend anyway, or undo the last commit instead.";

/// What a commit without a name or an email is refused with: where to set them, in place of
/// git's advice to run commands in a terminal.
const IDENTITY_NEEDED: &str = "git needs your name and email to make a commit, and one of them is not set. Set \
     both in Settings, under Git, then commit again.";

/// A commit to make with [`Repository::create_commit`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent switches, one per `git commit` option"
)]
pub struct CommitRequest {
    /// The full message: summary, blank line, description. Passed through unchanged apart
    /// from git's `whitespace` cleanup (trailing spaces and surplus blank lines).
    pub message: String,
    /// Replace the current commit instead of adding one. The author is kept.
    pub amend: bool,
    /// People added as `Co-authored-by` trailers.
    pub co_authors: Vec<CoAuthor>,
    /// Add a `Signed-off-by` trailer for the committer.
    pub signoff: bool,
    /// Skip the `pre-commit` and `commit-msg` hooks (only when the user asked).
    pub no_verify: bool,
    /// Commit even when nothing is staged.
    pub allow_empty: bool,
}

/// A co-author of a commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoAuthor {
    /// Their name.
    pub name: String,
    /// Their email address.
    pub email: String,
}

/// What [`Repository::create_commit`] did. Only the first variant made a commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommitOutcome {
    /// The commit exists and `HEAD` points at it.
    Committed {
        /// The new commit.
        oid: Oid,
        /// What hooks printed (git sends hook output to stderr), possibly empty.
        hook_output: String,
    },
    /// A hook exited non-zero and git made no commit. The draft message is the caller's to
    /// keep.
    HookRejected {
        /// The hook that failed, when it can be told: the only rejecting hook installed. git
        /// does not say which hook failed, so with several installed this is `None`.
        hook: Option<String>,
        /// What the hook printed.
        output: String,
    },
    /// Signing was configured and failed (no pinentry, wrong passphrase, missing key); no
    /// commit was made. `output` is git's stderr, shown verbatim.
    SigningFailed {
        /// git's stderr.
        output: String,
    },
    /// Nothing is staged (and `allow_empty` was not set).
    NothingToCommit,
}

impl Repository {
    /// Commits the index (or amends `HEAD`) as `request` says. Works on an unborn branch (the
    /// first commit) and on a detached `HEAD`.
    ///
    /// Without a name or an email to commit with (`user.name`, `user.email`), git makes no
    /// commit; that is [`GitError::Refused`] with a sentence saying where to set them.
    /// So is an amend that would leave the commit empty (the staged changes undo all of its
    /// own) without [`CommitRequest::allow_empty`], and an amend of the commit a shallow
    /// clone's history is cut at.
    ///
    /// Not destructive; the write queue records [`OpKind::Commit`] or [`OpKind::Amend`]
    /// first so the commit can be undone.
    ///
    /// [`OpKind::Commit`]: crate::OpKind::Commit
    /// [`OpKind::Amend`]: crate::OpKind::Amend
    #[tracing::instrument(skip_all, fields(amend = request.amend))]
    pub fn create_commit(&self, request: &CommitRequest) -> Result<CommitOutcome, GitError> {
        self.create_commit_reporting(request, &Interrupt::new(), |_| {})
    }

    /// [`Repository::create_commit`], passing each line the hooks (and git) print on stderr
    /// to `on_line` as it arrives, without its line ending, so a long pre-commit hook shows
    /// what it is doing. The outcome still carries the whole output.
    ///
    /// `interrupt` stops the commit, a hook that hangs included: git and everything the hooks
    /// started get what Ctrl+C sends (SIGTERM and SIGKILL follow for those that do not listen),
    /// and the call returns once they are gone. [`GitError::Cancelled`] then means that there is
    /// no commit: `HEAD` and the index are as they were before the call, whatever a hook had
    /// staged (only an index made during the call, where there was none, stays). Files a hook had
    /// already rewritten stay rewritten, as after Ctrl+C in a terminal.
    /// When git had already made the commit (a `post-commit` hook was running, say), it stays
    /// and the outcome is [`CommitOutcome::Committed`], without the hook output.
    pub fn create_commit_reporting(
        &self,
        request: &CommitRequest,
        interrupt: &Interrupt,
        mut on_line: impl FnMut(&str),
    ) -> Result<CommitOutcome, GitError> {
        let head_before = self.head()?.oid();
        if request.amend
            && let Some(head) = head_before
        {
            self.refuse_at_cut(head)?;
        }
        let index_before = IndexFile::read(self)?;
        let mut pending: Vec<u8> = Vec::new();
        let mut command = self
            .git()
            .args(["commit", "--quiet", "--cleanup=whitespace", "-F", "-"]);
        if request.amend {
            command = command.arg("--amend");
        }
        if request.signoff {
            command = command.arg("--signoff");
        }
        if request.no_verify {
            command = command.arg("--no-verify");
        }
        if request.allow_empty {
            command = command.arg("--allow-empty");
        }
        for co_author in &request.co_authors {
            command = command.arg(format!(
                "--trailer=Co-authored-by: {} <{}>",
                co_author.name, co_author.email
            ));
        }
        let mut lines = |bytes: &[u8]| {
            pending.extend_from_slice(bytes);
            while let Some(end) = pending.find_byteset(b"\r\n") {
                let line = String::from_utf8_lossy(pending.get(..end).unwrap_or_default())
                    .trim_end()
                    .to_owned();
                pending.drain(..=end);
                if !line.is_empty() {
                    on_line(&line);
                }
            }
        };
        let output = command
            .stdin(request.message.as_bytes())
            .on_stderr(&mut lines)
            .ctrl_c_first()
            .run(interrupt);
        let output = match output {
            Err(cancelled @ GitError::Cancelled { .. }) => {
                if let Some(oid) = self.commit_made_since(request, head_before)? {
                    return Ok(CommitOutcome::Committed {
                        oid,
                        hook_output: String::new(),
                    });
                }
                if self.head()?.oid() == head_before {
                    index_before.put_back()?;
                }
                return Err(cancelled);
            }
            output => output?,
        };
        let last = String::from_utf8_lossy(&pending).trim_end().to_owned();
        if !last.is_empty() {
            on_line(&last);
        }
        let stderr = String::from_utf8_lossy(&output.stderr)
            .trim_end()
            .to_owned();
        if output.success() {
            let oid = self.head()?.oid().ok_or_else(|| GitError::NotFound {
                what: "the new commit".to_owned(),
            })?;
            return Ok(CommitOutcome::Committed {
                oid,
                hook_output: stderr,
            });
        }
        let stdout = output.stdout.as_bstr();
        if [
            "nothing to commit",
            "nothing added to commit",
            "no changes added to commit",
        ]
        .iter()
        .any(|needle| stdout.contains_str(needle))
        {
            return Ok(CommitOutcome::NothingToCommit);
        }
        // GnuPG failures say "gpg failed to sign the data"; an SSH or X.509 signer's own error
        // is printed as is, followed only by "failed to write commit object", which with
        // signing configured means the signature could not be made.
        let raw = output.stderr.as_bstr();
        if raw.contains_str("failed to sign")
            || (raw.contains_str("failed to write commit object")
                && self.config_flag("commit.gpgSign")?)
        {
            return Ok(CommitOutcome::SigningFailed { output: stderr });
        }
        // Checked before the hooks: this refusal exits with 1 too, after the hooks passed.
        if raw.contains_str(AMEND_WOULD_BE_EMPTY) {
            return Err(GitError::Refused {
                reason: EMPTY_AMEND_REFUSED.to_owned(),
            });
        }
        // git prints nothing of its own when a hook rejects the commit: it exits with 1 and
        // the hook's output is all there is. Other failures are `fatal:` (exit 128).
        if output.code() == Some(1) {
            let installed = self.installed_hooks(request.no_verify)?;
            if !installed.is_empty() {
                let mut combined = String::from_utf8_lossy(&output.stdout).into_owned();
                combined.push_str(&stderr);
                return Ok(CommitOutcome::HookRejected {
                    hook: match installed.as_slice() {
                        [only] => Some((*only).to_owned()),
                        _ => None,
                    },
                    output: combined.trim_end().to_owned(),
                });
            }
        }
        if NO_IDENTITY.iter().any(|needle| raw.contains_str(needle)) {
            return Err(GitError::Refused {
                reason: IDENTITY_NEEDED.to_owned(),
            });
        }
        Err(output.into_failure())
    }

    /// The commit a cancelled `git commit` for `request` had made before it stopped: `HEAD` moved
    /// from `before` to a commit with the parents and the summary it would have. `None` when
    /// `HEAD` did not move, or something else moved it. Finishes what git does right after
    /// moving the branch: a merge this commit concluded is no longer in progress.
    fn commit_made_since(
        &self,
        request: &CommitRequest,
        before: Option<Oid>,
    ) -> Result<Option<Oid>, GitError> {
        let Some(oid) = self.head()?.oid().filter(|oid| Some(*oid) != before) else {
            return Ok(None);
        };
        let commit = self.commit(oid)?;
        let follows = match before {
            Some(before) if request.amend => commit.parents == self.commit(before)?.parents,
            before => commit.parents.first().copied() == before,
        };
        let summary = request
            .message
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or_default();
        if !follows || summary.is_empty() || !commit.message.contains_str(summary) {
            return Ok(None);
        }
        if commit.parents.len() > 1 && matches!(self.operation()?, Operation::Merge { .. }) {
            self.quit_merge()?;
        }
        Ok(Some(oid))
    }

    /// The rejecting hooks that are installed and executable and that this commit runs
    /// (`--no-verify` skips all but `prepare-commit-msg`), in run order. The hooks directory
    /// honours `core.hooksPath`.
    fn installed_hooks(&self, no_verify: bool) -> Result<Vec<&'static str>, GitError> {
        let output = self
            .git()
            .args(["rev-parse", "--git-path", "hooks"])
            .background_read()
            .run(&Interrupt::new())?
            .ensure_success()?;
        let relative = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim_end());
        let dir = self.work_dir().join(relative);
        Ok(REJECTING_HOOKS
            .into_iter()
            .filter(|hook| !no_verify || *hook == "prepare-commit-msg")
            .filter(|hook| is_executable(&dir.join(hook)))
            .collect())
    }
}

/// The index file as it was before a commit, to put back when the commit is cancelled: git and
/// the hooks write to it before there is a commit.
struct IndexFile {
    path: PathBuf,
    /// Its bytes, times and permissions; `None` when there was no index yet.
    contents: Option<(Vec<u8>, SystemTime, std::fs::Permissions)>,
}

impl IndexFile {
    fn read(repo: &Repository) -> Result<IndexFile, GitError> {
        let path = repo.layout().git_dir.join("index");
        let read = || {
            let metadata = std::fs::metadata(&path)?;
            Ok((
                std::fs::read(&path)?,
                metadata.modified()?,
                metadata.permissions(),
            ))
        };
        let contents = match read() {
            Ok(contents) => Some(contents),
            Err(error) if std::io::Error::kind(&error) == std::io::ErrorKind::NotFound => None,
            Err(source) => {
                return Err(GitError::Io {
                    command: format!("read {}", path.display()),
                    source,
                });
            }
        };
        Ok(IndexFile { path, contents })
    }

    /// Writes the bytes back the way git writes an index, through `index.lock`, so that a git
    /// running elsewhere never sees half of it. While another git holds the lock the index is
    /// that one's to write, and stays. So does an index made since where there was none: it may
    /// hold what the user staged elsewhere meanwhile, not only what a hook did.
    fn put_back(self) -> Result<(), GitError> {
        let Some((bytes, modified, permissions)) = self.contents else {
            return Ok(());
        };
        if std::fs::read(&self.path).is_ok_and(|now| now == bytes) {
            return Ok(());
        }
        let lock = self.path.with_extension("lock");
        let mut file = match std::fs::File::create_new(&lock) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                tracing::warn!(
                    "index.lock is held; the index stays as the cancelled commit left it"
                );
                return Ok(());
            }
            Err(source) => return Err(GitError::WriteFile { path: lock, source }),
        };
        // The old modification time comes back too: git trusts the times of an entry only when
        // they are older than the index file.
        let written = file
            .write_all(&bytes)
            .and_then(|()| file.set_permissions(permissions))
            .and_then(|()| file.set_modified(modified))
            .and_then(|()| std::fs::rename(&lock, &self.path));
        written.map_err(|source| {
            let _ = std::fs::remove_file(&lock);
            GitError::WriteFile {
                path: self.path,
                source,
            }
        })
    }
}

fn is_executable(path: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(path)
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}
