//! Pruning the refs Lycoris keeps in a repository.
//!
//! Two hidden namespaces grew without end:
//!
//! - `refs/lycoris/oplog/<id>/…` keeps alive the objects an undo entry names. The oplog rows
//!   are kept, but Undo only reaches the newest [`HISTORY_DEPTH`] of them, so the refs of
//!   older entries pinned objects `git gc` could never collect.
//! - `refs/lycoris/pr/<n>` holds a pull request's head fetched for review. It is fetched again
//!   whenever it is missing, so it is a cache.
//!
//! [`RepositoryModel::prune_kept_refs`] releases the oplog refs of this repository's entries
//! that are both past the newest [`HISTORY_DEPTH`] and older than [`UNDO_KEEP`], and deletes
//! pull request refs whose commit is older than [`PULL_REQUEST_REF_AGE`]. It never touches
//! refs of an id it has no row for in this database (another repository's worktree shares the
//! refs, and a session-only database knows none of them), nor any entry Undo can still reach.

use std::collections::HashSet;

use chrono::{DateTime, Duration, Utc};
use gpui::{AppContext as _, Context, Task};
use lycoris_git::GitError;

use crate::undo::HISTORY_DEPTH;
use crate::{Job, JobError, JobOutcome, RefreshScope, RepositoryModel};

/// How long an entry's refs are kept even past [`HISTORY_DEPTH`].
pub const UNDO_KEEP: Duration = Duration::days(14);

/// How old a pull request head's commit must be before its ref is deleted.
pub const PULL_REQUEST_REF_AGE: Duration = Duration::days(30);

/// What a prune removed.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Pruned {
    /// The oplog entries whose keep-alive refs were released.
    pub oplog: Vec<i64>,
    /// The pull request refs deleted, by full name.
    pub pull_requests: Vec<String>,
}

/// The ids among `ref_ids` whose refs may go: entries of this repository (`entries`, newest
/// first) that are neither among the newest [`HISTORY_DEPTH`] nor recorded after
/// `now - UNDO_KEEP`. Ids without an entry here are kept.
pub fn oplog_refs_to_release(
    ref_ids: &[i64],
    entries: &[(i64, DateTime<Utc>)],
    now: DateTime<Utc>,
) -> Vec<i64> {
    let since = now - UNDO_KEEP;
    let releasable: HashSet<i64> = entries
        .iter()
        .skip(HISTORY_DEPTH)
        .filter(|(_, at)| *at < since)
        .map(|(id, _)| *id)
        .collect();
    ref_ids
        .iter()
        .copied()
        .filter(|id| releasable.contains(id))
        .collect()
}

impl RepositoryModel {
    /// Prunes this repository's kept refs (module docs), quietly, behind its other jobs.
    pub fn prune_kept_refs(
        &mut self,
        now: DateTime<Utc>,
        cx: &mut Context<'_, Self>,
    ) -> Task<Option<Pruned>> {
        let (db, repo) = (std::sync::Arc::clone(&self.services.db), self.id);
        let model = cx.weak_entity();
        cx.spawn(async move |_, cx| {
            let entries = cx
                .background_spawn(async move {
                    db.oplog_times(repo).map(|entries| {
                        entries
                            .into_iter()
                            .map(|(id, at)| (id.get(), at))
                            .collect::<Vec<_>>()
                    })
                })
                .await
                .inspect_err(|error| tracing::warn!(%error, "couldn't read the undo history"))
                .ok()?;
            let job = Job::local("Pruning kept refs", move |job| {
                let repository = job.repository();
                let release = oplog_refs_to_release(&repository.oplog_ref_ids()?, &entries, now);
                for id in &release {
                    repository.release_oplog_ref(*id)?;
                }
                let cutoff = (now - PULL_REQUEST_REF_AGE).timestamp();
                let pull_requests = repository.prune_pull_request_refs(cutoff)?;
                Ok::<_, GitError>(Pruned {
                    oplog: release,
                    pull_requests,
                })
            })
            .quiet()
            .refreshes(RefreshScope::EMPTY);
            let task = model.update(cx, |model, cx| model.enqueue(job, cx)).ok()?;
            let pruned: Result<JobOutcome<Pruned>, JobError<GitError>> = task.await;
            match pruned {
                Ok(outcome) => {
                    tracing::info!(
                        oplog = outcome.value.oplog.len(),
                        pull_requests = outcome.value.pull_requests.len(),
                        "pruned kept refs"
                    );
                    Some(outcome.value)
                }
                Err(error) => {
                    tracing::warn!(%error, "couldn't prune kept refs");
                    None
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_old_entries_past_the_undo_depth_of_this_repository_are_released() {
        let now = DateTime::UNIX_EPOCH + Duration::days(1000);
        let old = now - Duration::days(30);
        // 250 entries of this repository, ids 1..=250, newest first; the newest 200 stay.
        let mut entries: Vec<(i64, DateTime<Utc>)> = (1..=250).rev().map(|id| (id, old)).collect();
        // Entry 10 is past the depth but recent: kept.
        if let Some(entry) = entries.iter_mut().find(|(id, _)| *id == 10) {
            entry.1 = now - Duration::days(1);
        }
        // Refs of ids 5, 10, 49, 50, 51 and 900 (no entry here: another worktree's).
        let released = oplog_refs_to_release(&[5, 10, 49, 50, 51, 900], &entries, now);
        assert_eq!(released, [5, 49, 50]);
    }
}
