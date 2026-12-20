//! Whether a force push would drop commits the local branch never had: git's
//! `--force-if-includes` check, done here because git skips it whenever the lease names its
//! expected commit (git-push(1): "--force-if-includes is a no-op if the value of
//! `--force-with-lease` is specified").
//!
//! A commit on the remote branch counts as integrated when it is reachable from the local
//! branch's tip or from any commit the local branch pointed at before (its reflog): the user
//! had it on their branch, so rewriting it away (amend, rebase, reset) was their decision. A
//! commit someone else pushed that only arrived by a fetch is reachable from neither, and a
//! force push would silently delete it from the remote.

use std::collections::HashSet;

use bstr::{BString, ByteSlice as _};

use crate::{GitError, Interrupt, Oid, Repository};

/// A commit on the remote branch the local branch has never contained.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnintegratedCommit {
    /// Its id.
    pub oid: Oid,
    /// The first line of its message.
    pub summary: BString,
    /// Its author's name.
    pub author: BString,
}

impl Repository {
    /// The commits reachable from `remote_tip` that local `branch` (short name) has never
    /// contained, newest first: `git log <remote_tip> ^<tip> ^<each reflog entry>`. Empty means
    /// a force push over `remote_tip` loses nothing the user has not seen on their branch.
    ///
    /// The candidates are the branch's tip plus every commit its reflog (`logs/refs/heads/
    /// <branch>`) records, since the branch was created or its reflog last expired. A branch
    /// without a reflog (`core.logAllRefUpdates` off) is judged by its tip alone, which only
    /// refuses more. Blocks: one background `git log`.
    pub fn unintegrated(
        &self,
        branch: &str,
        remote_tip: Oid,
    ) -> Result<Vec<UnintegratedCommit>, GitError> {
        let candidates = self.branch_history(branch)?;
        // One revision per line; `^` excludes. `--stdin` keeps a long reflog off the command
        // line, and lines (unlike the `--not` pseudo-option) work on every supported git.
        let revisions: String = std::iter::once(format!("{remote_tip}\n"))
            .chain(candidates.iter().map(|oid| format!("^{oid}\n")))
            .collect();
        let output = self
            .git()
            .args([
                "log",
                "--format=%H%x00%an%x00%s",
                "--stdin",
                "--end-of-options",
            ])
            .stdin(revisions)
            .background_read()
            .run(&Interrupt::new())?
            .ensure_success()?;
        output
            .stdout
            .lines()
            .filter(|line| !line.is_empty())
            .map(|line| {
                parse_line(line).ok_or_else(|| GitError::Parse {
                    command: output.command.clone(),
                    detail: format!(
                        "{:?} is not `<id> NUL <author> NUL <subject>`",
                        line.as_bstr()
                    ),
                })
            })
            .collect()
    }

    /// The local `branch`'s tip and every commit its reflog records, without duplicates.
    fn branch_history(&self, branch: &str) -> Result<Vec<Oid>, GitError> {
        let full = format!("refs/heads/{branch}");
        let repo = self.gix();
        let mut reference = repo
            .find_reference(full.as_str())
            .map_err(|error| GitError::gix("cannot read the branch", error))?;
        let tip = reference
            .peel_to_id()
            .map_err(|error| GitError::gix("cannot read the branch", error))?
            .detach();
        let mut seen = HashSet::from([tip]);
        let mut history = vec![Oid::from(tip)];
        let mut platform = reference.log_iter();
        let lines = platform.all().map_err(|source| GitError::ReadFile {
            path: self.layout().git_dir.join("logs").join(&full),
            source,
        })?;
        for line in lines.into_iter().flatten() {
            let line =
                line.map_err(|error| GitError::gix("cannot parse a branch reflog", error))?;
            let oid = line.new_oid();
            // A null id marks a deletion; it names no commit.
            if !oid.is_null() && seen.insert(oid) {
                history.push(Oid::from(oid));
            }
        }
        Ok(history)
    }
}

/// `<oid>\0<author>\0<subject>` → the commit; `None` when the line has another shape.
fn parse_line(line: &[u8]) -> Option<UnintegratedCommit> {
    let mut fields = line.splitn(3, |byte| *byte == 0);
    let oid = fields.next()?.to_str().ok()?.parse().ok()?;
    let author = fields.next()?;
    let summary = fields.next()?;
    Some(UnintegratedCommit {
        oid,
        summary: summary.into(),
        author: author.into(),
    })
}
