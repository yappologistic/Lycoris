//! Fixing a push GitHub refused for what its commits hold: a private email address
//! (GH007) or a secret (GH013 push protection). Which of the unpushed commits are
//! the refused ones, and re-authoring the newest one.
//!
//! GitHub's refusal of a private address names no commit, so the commits are found here: the
//! ones the push would have sent (on the branch, on no remote-tracking branch of the remote)
//! whose author or committer email is the refused address. A push-protection refusal names
//! its commits by abbreviated id; they are looked up among the same unpushed commits.
//! Nothing here changes the configured address; the caller sets `user.email` first, after
//! asking.

use bstr::ByteSlice as _;

use crate::{CommitOutcome, GitError, Interrupt, Oid, Repository};

/// An unpushed commit a remote refused ([`Repository::commits_with_email`],
/// [`Repository::unpushed_commits_named`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EmailCommit {
    /// The commit.
    pub oid: Oid,
    /// Its first parent; `None` for a root commit.
    pub parent: Option<Oid>,
    /// The first line of its message.
    pub summary: String,
}

/// One commit a push would send, with the addresses it carries.
struct Unpushed {
    commit: EmailCommit,
    author: String,
    committer: String,
}

impl Repository {
    /// The commits on local branch `branch` that no remote-tracking branch of `remote` has
    /// and whose author or committer email is `email` (compared without case, as mail
    /// addresses are), newest first: `git log --format=… --not --remotes=<remote> --not
    /// refs/heads/<branch>`.
    ///
    /// A background read; `interrupt` stops it.
    pub fn commits_with_email(
        &self,
        branch: &str,
        remote: &str,
        email: &str,
        interrupt: &Interrupt,
    ) -> Result<Vec<EmailCommit>, GitError> {
        Ok(self
            .unpushed(branch, remote, interrupt)?
            .into_iter()
            .filter(|unpushed| {
                unpushed.author.eq_ignore_ascii_case(email)
                    || unpushed.committer.eq_ignore_ascii_case(email)
            })
            .map(|unpushed| unpushed.commit)
            .collect())
    }

    /// The commits on local branch `branch` that no remote-tracking branch of `remote` has
    /// and that one of `names` names, newest first. A name is a commit id or the start of
    /// one, as a remote's refusal prints it (`8728dbe67`); names shorter than four
    /// characters match nothing.
    ///
    /// A background read; `interrupt` stops it.
    pub fn unpushed_commits_named(
        &self,
        branch: &str,
        remote: &str,
        names: &[String],
        interrupt: &Interrupt,
    ) -> Result<Vec<EmailCommit>, GitError> {
        let names: Vec<String> = names
            .iter()
            .filter(|name| name.len() >= 4)
            .map(|name| name.to_ascii_lowercase())
            .collect();
        Ok(self
            .unpushed(branch, remote, interrupt)?
            .into_iter()
            .filter(|unpushed| {
                let id = unpushed.commit.oid.to_string();
                names.iter().any(|name| id.starts_with(name.as_str()))
            })
            .map(|unpushed| unpushed.commit)
            .collect())
    }

    /// Every commit a push of `branch` to `remote` would send, newest first, with the
    /// addresses it carries.
    fn unpushed(
        &self,
        branch: &str,
        remote: &str,
        interrupt: &Interrupt,
    ) -> Result<Vec<Unpushed>, GitError> {
        let output = self
            .git()
            .args(["log", "--format=%H%x00%P%x00%ae%x00%ce%x00%s", "--not"])
            .arg(format!("--remotes={remote}"))
            .args(["--not", "--end-of-options"])
            .arg(format!("refs/heads/{branch}"))
            .background_read()
            .run(interrupt)?
            .ensure_success()?;
        Ok(output
            .stdout
            .lines()
            .filter_map(|line| {
                let mut fields = line.split_str(b"\0");
                let oid = fields.next()?.to_str().ok()?.parse().ok()?;
                let parent = fields
                    .next()?
                    .to_str()
                    .ok()?
                    .split(' ')
                    .next()
                    .and_then(|parent| parent.parse().ok());
                let author = fields.next()?.to_str_lossy().into_owned();
                let committer = fields.next()?.to_str_lossy().into_owned();
                let summary = fields.next().unwrap_or_default().to_str_lossy();
                Some(Unpushed {
                    commit: EmailCommit {
                        oid,
                        parent,
                        summary: summary.into_owned(),
                    },
                    author,
                    committer,
                })
            })
            .collect())
    }

    /// Replaces the `HEAD` commit with one authored and committed as the configured identity
    /// (`user.name`, `user.email`) now, keeping its message and tree:
    /// `git commit --amend --only --no-edit --reset-author`. `--only` without paths leaves
    /// staged changes out of the amended commit, so they stay staged. Hooks run and signing
    /// applies as for any commit; a hook or signer that refuses is an outcome. Refused
    /// ([`GitError::Refused`]) for the commit a shallow clone's history is cut at.
    ///
    /// Not destructive; the write queue records it as [`OpKind::Amend`](crate::OpKind) so it
    /// can be undone.
    pub fn reauthor_head(&self) -> Result<CommitOutcome, GitError> {
        if let Some(head) = self.head()?.oid() {
            self.refuse_at_cut(head)?;
        }
        let output = self
            .git()
            .args([
                "commit",
                "--quiet",
                "--amend",
                "--only",
                "--no-edit",
                "--reset-author",
            ])
            .run(&Interrupt::new())?;
        let stderr = String::from_utf8_lossy(&output.stderr)
            .trim_end()
            .to_owned();
        if output.success() {
            let oid = self.head()?.oid().ok_or_else(|| GitError::NotFound {
                what: "the amended commit".to_owned(),
            })?;
            return Ok(CommitOutcome::Committed {
                oid,
                hook_output: stderr,
            });
        }
        // The same reading as `create_commit`: a signer's failure names itself, and git
        // prints nothing of its own when a hook rejects the commit (exit 1; other failures
        // are `fatal:` with 128).
        let raw = output.stderr.as_bstr();
        if raw.contains_str("failed to sign") || raw.contains_str("failed to write commit object") {
            return Ok(CommitOutcome::SigningFailed { output: stderr });
        }
        if output.code() == Some(1) {
            let mut combined = String::from_utf8_lossy(&output.stdout).into_owned();
            combined.push_str(&stderr);
            return Ok(CommitOutcome::HookRejected {
                hook: None,
                output: combined.trim_end().to_owned(),
            });
        }
        Err(output.into_failure())
    }
}
