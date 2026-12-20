//! Commit signature statuses for the History rows on screen and the commit detail.
//!
//! Verifying a signature runs the user's verifier (gpg, ssh-keygen, gpgsm) once per signed
//! commit, so statuses are never part of a history page: the page is shown first, and the
//! view then asks for the statuses of the rows it shows ([`RepositoryModel::read_signatures`]).
//! The read runs on the background executor and its results are kept by commit, so scrolling
//! back or reopening a commit costs nothing. Two views asking for the same commit at once
//! share one verifier run.
//!
//! # When verdicts go stale
//!
//! A verdict depends on the keyring, the trust database and git's `gpg.*` configuration, none
//! of which a commit id captures. Whenever the configuration is read again
//! ([`RefreshScope::CONFIG`]: window focus, a change to the config file) every kept verdict on
//! a signed commit becomes *stale*: [`RepositoryModel::signature_status`] still answers with it
//! (marked [`KnownSignature::stale`]), so badges never blink out, and the model re-reads the
//! [`REVALIDATED_STATUSES`] most recently asked-for stale verdicts in the background,
//! replacing them as they arrive (one notification). A later refresh supersedes an earlier
//! re-read. Older stale verdicts are re-read when a view next asks for them. "Unsigned" never
//! goes stale: it is a fact of the commit object.
//!
//! So a key imported in a terminal shows up shortly after the window regains focus, without
//! the view doing anything.

use std::collections::HashMap;
use std::sync::Arc;

use futures::FutureExt as _;
use futures::future::{BoxFuture, Shared, WeakShared};
use gpui::{AppContext as _, Context, Task};
use lycoris_git::{GitError, Interrupt, Oid, SignatureStatus};

use crate::{RefreshScope, RepositoryModel};

/// How many statuses a model keeps: a few dozen History pages, far more than anyone scrolls
/// in a session, at well under a megabyte. Past it the least recently asked-for statuses go.
const KEPT_STATUSES: usize = 8192;

/// How many statuses below [`KEPT_STATUSES`] eviction goes, so it (a sort) runs once per this
/// many new statuses rather than on every read.
const EVICTION_BATCH: usize = KEPT_STATUSES / 8;

/// How many stale verdicts the model re-reads by itself after the configuration changed: the
/// most recently asked-for, which covers the rows on screen and the open commit (a History
/// page is about 100 rows). At most about 0.4 s of verifier time, warm.
const REVALIDATED_STATUSES: usize = 300;

/// A kept signature status, as [`RepositoryModel::signature_status`] answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KnownSignature<'a> {
    /// The status.
    pub status: &'a SignatureStatus,
    /// Whether the verdict was read before the configuration last changed. A re-read is on
    /// its way (or starts when a view next asks for the commit) and replaces it; until then
    /// show it as it is. Never set for [`SignatureStatus::Unsigned`].
    pub stale: bool,
}

/// One kept status.
#[derive(Debug)]
struct Entry {
    status: SignatureStatus,
    /// The [`SignatureCache::generation`] it was read in.
    generation: u64,
    /// The [`SignatureCache::clock`] when it was last asked for, for eviction and re-reads.
    last_used: u64,
}

/// What one background read produced: the commits it was asked for, and their statuses
/// (`None` when it failed or was cancelled; commits missing from the repository are absent).
#[derive(Debug)]
struct ReadResult {
    requested: Vec<Oid>,
    statuses: Option<HashMap<Oid, SignatureStatus>>,
}

type ReadFuture = BoxFuture<'static, Arc<ReadResult>>;

/// The statuses read so far, by commit.
#[derive(Default)]
pub(crate) struct SignatureCache {
    entries: HashMap<Oid, Entry>,
    /// Bumped whenever the configuration is read again: statuses of signed commits read in
    /// an earlier generation are stale, and a read that started before is not kept.
    generation: u64,
    /// Counts requests, so each status remembers when it was last asked for.
    clock: u64,
    /// The reads in flight in the current generation, by commit, so a second request for a
    /// commit joins its read. Weak: a read lives only while some request holds it, and is
    /// dropped (its verifier killed) when the last one goes.
    in_flight: HashMap<Oid, WeakShared<ReadFuture>>,
    /// The re-read of stale verdicts started by the latest configuration refresh.
    revalidation: Option<Task<()>>,
}

impl SignatureCache {
    /// Marks every verdict stale after a refresh of `scope` that re-read the configuration,
    /// and forgets reads still running under the old one. Returns whether it did.
    pub(crate) fn note_refresh(&mut self, scope: RefreshScope) -> bool {
        if !scope.contains(RefreshScope::CONFIG) {
            return false;
        }
        self.generation += 1;
        self.in_flight.clear();
        self.revalidation = None;
        true
    }

    /// Forgets the reads nobody holds any more: a request dropped before its read ended
    /// leaves a dead handle behind, which would otherwise stay for the life of the model.
    /// A read some request still holds is kept, so a later request for its commits joins it.
    fn drop_abandoned_reads(&mut self) {
        self.in_flight.retain(|_, read| read.upgrade().is_some());
    }

    fn is_current(&self, entry: &Entry) -> bool {
        entry.generation == self.generation || entry.status == SignatureStatus::Unsigned
    }

    fn known(&self, commit: Oid) -> Option<KnownSignature<'_>> {
        let entry = self.entries.get(&commit)?;
        Some(KnownSignature {
            status: &entry.status,
            stale: !self.is_current(entry),
        })
    }

    /// Records that `commit` was just asked for.
    fn touch(&mut self, commit: Oid) {
        self.clock += 1;
        if let Some(entry) = self.entries.get_mut(&commit) {
            entry.last_used = self.clock;
        }
    }

    /// The stale verdicts to re-read after a configuration change: the `limit` most recently
    /// asked-for, oldest first (so asking for them again keeps their order).
    fn stale_recent(&self, limit: usize) -> Vec<Oid> {
        let mut stale: Vec<(u64, Oid)> = self
            .entries
            .iter()
            .filter(|(_, entry)| !self.is_current(entry))
            .map(|(oid, entry)| (entry.last_used, *oid))
            .collect();
        stale.sort_unstable_by(|a, b| b.cmp(a));
        stale.truncate(limit);
        stale.reverse();
        stale.into_iter().map(|(_, oid)| oid).collect()
    }

    /// Keeps what a read started in `generation` produced, unless the configuration changed
    /// since. Says whether an answer changed: a status that was not known, differs, or was
    /// stale. A read that failed, was cancelled, was overtaken by a configuration change or
    /// confirmed what was shown changes nothing, so observers are not notified for it.
    fn keep(&mut self, generation: u64, read: &ReadResult) -> bool {
        if generation != self.generation {
            return false;
        }
        for oid in &read.requested {
            self.in_flight.remove(oid);
        }
        let Some(statuses) = &read.statuses else {
            return false;
        };
        let mut changed = false;
        debug_assert!(
            statuses.len() <= KEPT_STATUSES,
            "a read asks for a page of rows, never more than the cache keeps"
        );
        for (oid, status) in statuses {
            let old = self.entries.get(oid);
            changed |= old.is_none_or(|old| old.status != *status || !self.is_current(old));
            let last_used = old.map_or(self.clock, |old| old.last_used);
            self.entries.insert(
                *oid,
                Entry {
                    status: status.clone(),
                    generation,
                    last_used,
                },
            );
        }
        self.evict();
        changed
    }

    /// Drops the least recently asked-for statuses once there are more than
    /// [`KEPT_STATUSES`], down to [`EVICTION_BATCH`] below it.
    fn evict(&mut self) {
        if self.entries.len() <= KEPT_STATUSES {
            return;
        }
        let excess = self.entries.len() - KEPT_STATUSES + EVICTION_BATCH;
        let mut by_age: Vec<(u64, Oid)> = self
            .entries
            .iter()
            .map(|(oid, entry)| (entry.last_used, *oid))
            .collect();
        by_age.sort_unstable();
        for (_, oid) in by_age.into_iter().take(excess) {
            self.entries.remove(&oid);
        }
    }
}

impl RepositoryModel {
    /// The kept signature status of `commit`, if it has been read
    /// ([`RepositoryModel::read_signatures`]). `None` means "not read yet", never "unsigned".
    /// A [stale](KnownSignature::stale) status predates the latest configuration change and
    /// is being re-read.
    pub fn signature_status(&self, commit: Oid) -> Option<KnownSignature<'_>> {
        self.signatures.known(commit)
    }

    /// Reads the signature status of each commit in `commits` that is not known (or is
    /// stale) and keeps them, notifying observers when they arrive; read them back with
    /// [`RepositoryModel::signature_status`]. A commit another request is already reading
    /// joins that read instead of running the verifier again. The task resolves once every
    /// asked-for status is kept; commits missing from the repository are left out, and a read
    /// that fails is logged and leaves its commits unknown (the next request retries them).
    ///
    /// Ask for the rows on screen when their page is shown, and for a commit when its detail
    /// opens. Dropping the task interrupts the read (the verifier processes are killed) unless
    /// another request shares it; keep the latest in a field. There is no need to ask again
    /// after a refresh: the model re-reads stale verdicts by itself (module docs).
    pub fn read_signatures(&mut self, commits: Vec<Oid>, cx: &mut Context<'_, Self>) -> Task<()> {
        self.signatures.drop_abandoned_reads();
        let generation = self.signatures.generation;
        let mut reads: Vec<Shared<ReadFuture>> = Vec::new();
        let mut unknown = Vec::new();
        for oid in commits {
            self.signatures.touch(oid);
            let current = self
                .signatures
                .entries
                .get(&oid)
                .is_some_and(|entry| self.signatures.is_current(entry));
            if current || unknown.contains(&oid) {
                continue;
            }
            match self
                .signatures
                .in_flight
                .get(&oid)
                .and_then(WeakShared::upgrade)
            {
                Some(running) => {
                    if !reads.iter().any(|read| read.ptr_eq(&running)) {
                        reads.push(running);
                    }
                }
                None => unknown.push(oid),
            }
        }
        if !unknown.is_empty()
            && let Some(repository) = self.repository.clone()
        {
            let read = background_read(repository, unknown.clone(), cx);
            if let Some(weak) = read.downgrade() {
                for oid in unknown {
                    self.signatures.in_flight.insert(oid, weak.clone());
                }
            }
            reads.push(read);
        }
        if reads.is_empty() {
            return Task::ready(());
        }
        cx.spawn(async move |this, cx| {
            for read in reads {
                let result = read.await;
                this.update(cx, |model, cx| {
                    if model.signatures.keep(generation, &result) {
                        cx.notify();
                    }
                })
                .ok();
            }
        })
    }

    /// Starts the re-read of stale verdicts after a refresh that re-read the configuration
    /// (module docs), replacing any earlier one. Call it once the reopened repository (the
    /// fresh configuration) is in place.
    pub(crate) fn revalidate_signatures(&mut self, cx: &mut Context<'_, Self>) {
        let stale = self.signatures.stale_recent(REVALIDATED_STATUSES);
        if stale.is_empty() {
            return;
        }
        let task = self.read_signatures(stale, cx);
        self.signatures.revalidation = Some(task);
    }
}

/// Starts verifying `commits` on the background executor, as a read requests can share.
fn background_read(
    repository: Arc<lycoris_git::Repository>,
    commits: Vec<Oid>,
    cx: &mut Context<'_, RepositoryModel>,
) -> Shared<ReadFuture> {
    let interrupt = Interrupt::new();
    let guard = interrupt.on_drop();
    let requested = commits.clone();
    let background =
        cx.background_spawn(async move { repository.signature_statuses(&commits, &interrupt) });
    async move {
        // Dropped with the read when no request holds it any more: kills the verifier.
        let _interrupt_on_drop = guard;
        let statuses = match background.await {
            Ok(statuses) => Some(statuses),
            Err(GitError::Cancelled { .. }) => None,
            Err(error) => {
                tracing::warn!(%error, "couldn't read commit signatures");
                None
            }
        };
        Arc::new(ReadResult {
            requested,
            statuses,
        })
    }
    .boxed()
    .shared()
}

#[cfg(test)]
mod tests {
    use lycoris_git::{CommitSignature, SignatureFormat, SignatureVerdict};

    use super::*;

    fn oid(index: usize) -> Oid {
        format!("{index:040x}").parse().unwrap()
    }

    fn good() -> SignatureStatus {
        SignatureStatus::Signed(CommitSignature {
            format: SignatureFormat::Ssh,
            verdict: SignatureVerdict::Good,
            signer: None,
            key: None,
            fingerprint: None,
            repository_verifier_skipped: false,
        })
    }

    fn read(statuses: impl IntoIterator<Item = (Oid, SignatureStatus)>) -> ReadResult {
        let statuses: HashMap<Oid, SignatureStatus> = statuses.into_iter().collect();
        ReadResult {
            requested: statuses.keys().copied().collect(),
            statuses: Some(statuses),
        }
    }

    #[test]
    fn a_read_started_before_the_configuration_changed_is_not_kept() {
        let mut cache = SignatureCache::default();
        let started_at = cache.generation;
        assert!(cache.note_refresh(RefreshScope::CONFIG));
        cache.keep(started_at, &read([(oid(1), good())]));
        assert!(cache.entries.is_empty());

        cache.keep(cache.generation, &read([(oid(1), good())]));
        assert_eq!(cache.entries.len(), 1);
        // Refreshes that do not re-read the configuration change nothing.
        assert!(!cache.note_refresh(RefreshScope::STATUS | RefreshScope::BRANCHES));
        assert_eq!(cache.known(oid(1)).map(|known| known.stale), Some(false));
    }

    /// Only a read that changed an answer is worth a notification.
    #[test]
    fn keeping_says_whether_an_answer_changed() {
        let mut cache = SignatureCache::default();
        assert!(cache.keep(0, &read([(oid(1), good())])), "new");
        assert!(
            !cache.keep(0, &read([(oid(1), good())])),
            "the same verdict"
        );
        let failed = ReadResult {
            requested: vec![oid(2)],
            statuses: None,
        };
        assert!(!cache.keep(0, &failed), "a failed or cancelled read");
        let started_at = cache.generation;
        cache.note_refresh(RefreshScope::CONFIG);
        assert!(
            !cache.keep(started_at, &read([(oid(3), good())])),
            "overtaken by a configuration change"
        );
        assert!(
            cache.keep(cache.generation, &read([(oid(1), good())])),
            "a stale verdict confirmed is no longer marked stale"
        );
        assert!(
            cache.keep(
                cache.generation,
                &read([(oid(1), SignatureStatus::Unsigned)])
            ),
            "a different verdict"
        );
    }

    #[test]
    fn a_configuration_change_marks_signed_verdicts_stale_but_never_unsigned() {
        let mut cache = SignatureCache::default();
        cache.keep(
            0,
            &read([(oid(1), good()), (oid(2), SignatureStatus::Unsigned)]),
        );
        cache.note_refresh(RefreshScope::CONFIG);
        let signed = cache.known(oid(1)).unwrap();
        assert_eq!(signed.status, &good(), "the old verdict is still answered");
        assert!(signed.stale);
        assert!(!cache.known(oid(2)).unwrap().stale);
        assert_eq!(cache.stale_recent(REVALIDATED_STATUSES), vec![oid(1)]);
    }

    #[test]
    fn only_the_most_recently_asked_for_stale_verdicts_are_re_read() {
        let mut cache = SignatureCache::default();
        cache.keep(0, &read((0..5).map(|index| (oid(index), good()))));
        for index in [3, 0, 4] {
            cache.touch(oid(index));
        }
        cache.note_refresh(RefreshScope::CONFIG);
        assert_eq!(cache.stale_recent(2), vec![oid(0), oid(4)]);
    }

    #[test]
    fn a_full_cache_drops_the_least_recently_asked_for_statuses() {
        let mut cache = SignatureCache::default();
        for index in 0..KEPT_STATUSES {
            cache.touch(oid(index));
            cache.keep(0, &read([(oid(index), SignatureStatus::Unsigned)]));
        }
        assert_eq!(cache.entries.len(), KEPT_STATUSES);
        // The oldest status is asked for again (it is on screen), then a new one arrives.
        cache.touch(oid(0));
        cache.touch(oid(KEPT_STATUSES));
        cache.keep(0, &read([(oid(KEPT_STATUSES), good())]));

        assert_eq!(cache.entries.len(), KEPT_STATUSES - EVICTION_BATCH);
        assert!(cache.known(oid(0)).is_some(), "asked for again, so kept");
        assert!(cache.known(oid(KEPT_STATUSES)).is_some(), "just read");
        assert!(cache.known(oid(1)).is_none(), "the oldest left");
        assert!(cache.known(oid(EVICTION_BATCH + 1)).is_none());
        assert!(cache.known(oid(EVICTION_BATCH + 2)).is_some());
    }

    #[test]
    fn dropped_in_flight_reads_are_pruned_without_leaking() {
        let read_of = |index: usize| -> Shared<ReadFuture> {
            async move {
                Arc::new(ReadResult {
                    requested: vec![oid(index)],
                    statuses: None,
                })
            }
            .boxed()
            .shared()
        };
        let mut cache = SignatureCache::default();
        for index in 0..50 {
            let abandoned = read_of(index);
            cache
                .in_flight
                .insert(oid(index), abandoned.downgrade().unwrap());
        }
        // One read a request still holds: a later request for its commit must join it.
        let held = read_of(50);
        cache.in_flight.insert(oid(50), held.downgrade().unwrap());
        assert_eq!(cache.in_flight.len(), 51);

        cache.drop_abandoned_reads();

        assert_eq!(
            cache.in_flight.keys().copied().collect::<Vec<_>>(),
            [oid(50)],
            "only the read still held stays"
        );
        assert!(cache.in_flight[&oid(50)].upgrade().is_some());
        drop(held);
    }
}
