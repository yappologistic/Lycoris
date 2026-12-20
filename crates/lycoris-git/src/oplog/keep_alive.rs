//! Refs under `refs/lycoris/oplog/<id>/` that keep an entry's objects alive past `git gc`.
//!
//! Most objects a record names are unreachable once the operation ran: a deleted branch's
//! commits, a dropped stash, a deleted annotated tag's object, discarded file content. Each
//! commit and tag object gets its own ref, `refs/lycoris/oplog/<id>/<n>`; blobs are collected
//! into one parentless commit at `refs/lycoris/oplog/<id>/files`, because refs that point at
//! trees or blobs break `git log --all`. The namespace is hidden from Lycoris's branch lists
//! and history (`HiddenRefs`), never pushed, and removed with the entry.

use std::collections::HashSet;

use bstr::{BString, ByteSlice as _};

use super::paths::MODE_GITLINK;
use super::{OpRecord, Snapshot, WorktreeState};
use crate::{GitError, Interrupt, Oid, Repository};

/// The namespace of every keep-alive ref.
const PREFIX: &str = "refs/lycoris/oplog/";

/// The namespace of the pull request heads fetched for review (`Repository::fetch_pull_request`).
const PULL_REQUEST_PREFIX: &str = "refs/lycoris/pr/";

/// Identity of the commit that holds an entry's blobs; it never leaves the repository.
const KEEPER_NAME: &str = "Lycoris";
const KEEPER_EMAIL: &str = "oplog@lycoris.invalid";

impl Repository {
    /// Writes the refs that keep every object `record` names alive, for the oplog entry `id`
    /// (the data database's row id). Replaces any refs an earlier call wrote for `id`, so it
    /// may be called again after [`finish_capture`](Repository::finish_capture).
    pub fn keep_alive(&self, id: i64, record: &OpRecord) -> Result<(), GitError> {
        let repo = self.gix();
        let mut seen = HashSet::new();
        let mut commits_and_tags = Vec::new();
        let mut blobs = Vec::new();
        for oid in named_objects(record) {
            if !seen.insert(oid) {
                continue;
            }
            // Ids of "after" content are computed, not stored, so some may not exist.
            let Ok(header) = repo.find_header(gix::ObjectId::from(oid)) else {
                continue;
            };
            match header.kind() {
                gix::object::Kind::Commit | gix::object::Kind::Tag => commits_and_tags.push(oid),
                gix::object::Kind::Blob => blobs.push(oid),
                gix::object::Kind::Tree => {}
            }
        }

        let dir = format!("{PREFIX}{id}/");
        let mut wanted: Vec<(String, Oid)> = commits_and_tags
            .into_iter()
            .enumerate()
            .map(|(n, oid)| (format!("{dir}{n}"), oid))
            .collect();
        if !blobs.is_empty() {
            wanted.push((format!("{dir}files"), self.blob_keeper(id, &blobs)?));
        }

        let mut commands: Vec<BString> = self
            .refs_under(&dir)?
            .into_iter()
            .filter(|existing| !wanted.iter().any(|(name, _)| name == existing))
            .map(|existing| format!("delete {existing}").into())
            .collect();
        commands.extend(
            wanted
                .iter()
                .map(|(name, oid)| format!("update {name} {oid}").into()),
        );
        self.update_refs(&commands)
    }

    /// Deletes the keep-alive refs of the oplog entry `id` (when the entry is deleted).
    pub fn release_oplog_ref(&self, id: i64) -> Result<(), GitError> {
        self.delete_refs_under(&format!("{PREFIX}{id}/"))
    }

    /// The oplog entry ids that have keep-alive refs in this repository, ascending. Linked
    /// worktrees share refs, so ids of their entries are listed too.
    pub fn oplog_ref_ids(&self) -> Result<Vec<i64>, GitError> {
        let mut ids: Vec<i64> = self
            .refs_under(PREFIX)?
            .iter()
            .filter_map(|name| name.strip_prefix(PREFIX)?.split('/').next()?.parse().ok())
            .collect();
        ids.sort_unstable();
        ids.dedup();
        Ok(ids)
    }

    /// Deletes the refs `refs/lycoris/pr/<n>` (pull request heads fetched for review, which
    /// are fetched again when missing) whose commit is older than `cutoff` (Unix seconds), and
    /// returns their names.
    pub fn prune_pull_request_refs(&self, cutoff: i64) -> Result<Vec<String>, GitError> {
        let output = self
            .git()
            .args([
                "for-each-ref",
                "--format=%(committerdate:unix) %(refname)",
                "--end-of-options",
                PULL_REQUEST_PREFIX,
            ])
            .background_read()
            .run(&Interrupt::new())?
            .ensure_success()?;
        let old: Vec<String> = output
            .stdout
            .lines()
            .filter_map(|line| {
                let (time, name) = line.to_str().ok()?.split_once(' ')?;
                (time.parse::<i64>().ok()? < cutoff).then(|| name.to_owned())
            })
            .collect();
        let commands: Vec<BString> = old
            .iter()
            .map(|name| format!("delete {name}").into())
            .collect();
        self.update_refs(&commands)?;
        Ok(old)
    }

    /// Deletes every keep-alive ref ("Clear undo history").
    pub fn clear_oplog_refs(&self) -> Result<(), GitError> {
        self.delete_refs_under(PREFIX)
    }

    /// A parentless commit whose tree holds `blobs`, named by position.
    fn blob_keeper(&self, id: i64, blobs: &[Oid]) -> Result<Oid, GitError> {
        let mut entries = Vec::new();
        for (n, oid) in blobs.iter().enumerate() {
            entries.extend_from_slice(format!("100644 blob {oid}\t{n}\0").as_bytes());
        }
        let tree = self
            .git()
            .args(["mktree", "-z"])
            .stdin(entries)
            .run(&Interrupt::new())?
            .ensure_success()?;
        let tree = String::from_utf8_lossy(&tree.stdout).trim().to_owned();
        // A fixed identity: committing must not depend on (or be signed with) the user's.
        let env = self
            .env()
            .clone()
            .with_var("GIT_AUTHOR_NAME", KEEPER_NAME)
            .with_var("GIT_AUTHOR_EMAIL", KEEPER_EMAIL)
            .with_var("GIT_COMMITTER_NAME", KEEPER_NAME)
            .with_var("GIT_COMMITTER_EMAIL", KEEPER_EMAIL);
        let commit = self
            .git()
            .env(&env)
            .args(["commit-tree", "--no-gpg-sign", "-m"])
            .arg(format!("lycoris oplog {id}"))
            .args(["--end-of-options", &tree])
            .run(&Interrupt::new())?
            .ensure_success()?;
        let hex = String::from_utf8_lossy(&commit.stdout).trim().to_owned();
        hex.parse().map_err(|_| GitError::Parse {
            command: commit.command,
            detail: format!("{hex:?} is not an object id"),
        })
    }

    fn delete_refs_under(&self, prefix: &str) -> Result<(), GitError> {
        let commands: Vec<BString> = self
            .refs_under(prefix)?
            .into_iter()
            .map(|name| format!("delete {name}").into())
            .collect();
        self.update_refs(&commands)
    }

    /// Full names of the refs under `prefix`.
    fn refs_under(&self, prefix: &str) -> Result<Vec<String>, GitError> {
        let output = self
            .git()
            .args([
                "for-each-ref",
                "--format=%(refname)",
                "--end-of-options",
                prefix,
            ])
            .background_read()
            .run(&Interrupt::new())?
            .ensure_success()?;
        Ok(output
            .stdout
            .lines()
            .filter(|line| !line.is_empty())
            .map(|line| String::from_utf8_lossy(line).into_owned())
            .collect())
    }

    /// Runs `git update-ref --stdin` with `commands` (such as `delete <ref>`), atomically.
    pub(crate) fn update_refs(&self, commands: &[BString]) -> Result<(), GitError> {
        if commands.is_empty() {
            return Ok(());
        }
        let mut transaction = Vec::new();
        for command in commands {
            transaction.extend_from_slice(command);
            transaction.push(b'\n');
        }
        self.git()
            .args(["update-ref", "--stdin"])
            .stdin(transaction)
            .run(&Interrupt::new())?
            .ensure_success()?;
        Ok(())
    }
}

/// Every object id `record` names that undo may need: commits `HEAD` and refs pointed at,
/// stash commits, staged blobs and stored file content.
fn named_objects(record: &OpRecord) -> Vec<Oid> {
    let mut oids = Vec::new();
    oids.extend(record.head_before.oid());
    oids.extend(record.head_after.as_ref().and_then(crate::Head::oid));
    for moved in &record.refs {
        oids.extend(moved.before);
        oids.extend(moved.after);
    }
    for snapshot in &record.snapshots {
        match snapshot {
            Snapshot::Path(path) => {
                let states = std::iter::once(&path.before).chain(path.after.as_ref());
                for state in states {
                    oids.extend(
                        state
                            .index
                            .iter()
                            .filter(|entry| entry.mode != MODE_GITLINK)
                            .map(|entry| entry.oid),
                    );
                    if let WorktreeState::File { oid, .. } = state.worktree {
                        oids.push(oid);
                    }
                }
            }
            Snapshot::Stashes { before, after } => {
                let entries = before.iter().chain(after.iter().flatten());
                oids.extend(entries.map(|entry| entry.oid));
            }
            Snapshot::BranchConfig { .. } => {}
        }
    }
    oids
}
