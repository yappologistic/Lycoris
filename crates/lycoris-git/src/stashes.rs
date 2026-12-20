//! The stash list, read from the `refs/stash` reflog and the stash commits (lock-free, no
//! subprocess).

use bstr::BString;

use crate::{GitError, Oid, Repository};

/// One stash entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stash {
    /// Its position: 0 is the newest (`stash@{0}`).
    pub index: usize,
    /// The stash commit (its first parent is the base commit, the second the index state, an
    /// optional third the untracked files).
    pub oid: Oid,
    /// The message git recorded ("WIP on main: 1a2b3c4 subject" or "On main: my message").
    pub message: BString,
    /// When it was made, in seconds since the Unix epoch.
    pub time: i64,
    /// Whether it saved untracked files (`git stash -u`): a third parent, which
    /// [`DiffTarget::StashUntracked`](crate::DiffTarget::StashUntracked) shows.
    pub has_untracked: bool,
}

impl Repository {
    /// Lists stashes, newest first, as `git stash list`, reading each stash commit's parents
    /// to know whether it saved untracked files.
    pub fn stashes(&self) -> Result<Vec<Stash>, GitError> {
        let repo = self.gix();
        let Some(reference) = repo
            .try_find_reference("refs/stash")
            .map_err(|error| GitError::gix("cannot read refs/stash", error))?
        else {
            return Ok(Vec::new());
        };
        let mut platform = reference.log_iter();
        let Some(lines) = platform.rev().map_err(|source| GitError::ReadFile {
            path: self.layout().common_dir.join("logs/refs/stash"),
            source,
        })?
        else {
            return Ok(Vec::new());
        };
        let mut stashes = Vec::new();
        for (index, line) in lines.enumerate() {
            let line =
                line.map_err(|error| GitError::gix("cannot parse the stash reflog", error))?;
            let oid: Oid = line.new_oid.into();
            stashes.push(Stash {
                index,
                oid,
                message: line.message,
                time: line.signature.time.seconds,
                has_untracked: crate::history::find_commit(&repo, oid)?
                    .parent_ids()
                    .nth(2)
                    .is_some(),
            });
        }
        Ok(stashes)
    }
}
