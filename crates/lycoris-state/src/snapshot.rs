//! `RepoSnapshot`: an immutable picture of one repository, and `RefreshScope`, the parts of it a
//! refresh re-reads.
//!
//! A refresh reads only the parts its scope names and shares the rest with the previous
//! snapshot: every part sits behind an `Arc`, so a stash-only refresh of a repository with a
//! 100k-entry status copies one pointer, not the status.
//!
//! # Reading
//!
//! The parts are independent, so [`Parts::read`] reads them at the same time: the working
//! tree (one `lstat` per tracked file) and the branches (ahead/behind counts) each on a
//! thread of their own beside the cheap ones, and a read takes as long as its slowest part,
//! not their sum. A read of one part starts no thread.
//!
//! A part that cannot be read does not cost the others: it is returned in
//! [`Parts::take_unread`] with its error, and the snapshot keeps what it showed for that part
//! before. Refs that had to be left out of the branch and tag lists come back the same way
//! ([`Unread::refs`]).
//!
//! # The first snapshot
//!
//! [`Parts::read_staged`] hands over everything except the working tree as soon as it is in,
//! and returns the working tree after. The first snapshot of a repository is built from that
//! early stage with [`RepoSnapshot::status_pending`] set, so the branch, history and refs
//! show while a cold working tree is still being read; the status then arrives as an
//! ordinary refresh of [`RefreshScope::STATUS`].

use std::fmt;
use std::ops::BitOr;
use std::sync::Arc;
use std::time::Instant;

use lycoris_git::{
    Branch, BranchKind, GitError, Head, HistoryBasis, Interrupt, Invalidation, Listed, Operation,
    Remote, Repository, Stash, Status, Tag, UnreadableRef, Upstream,
};

/// Everything the repository screens show about one repository at one moment.
///
/// Immutable: a refresh builds a new snapshot and the model replaces its `Arc` wholesale, so a
/// view holding the old one keeps a consistent picture. The current branch's upstream state is
/// read from its [`Branch`] (`upstream.state`), not stored twice.
#[derive(Clone, Debug)]
pub struct RepoSnapshot {
    /// Where `HEAD` points.
    pub head: Head,
    /// The working tree and index, as `git status --porcelain=v2` reports them. Empty while
    /// [`status_pending`](Self::status_pending) is set.
    pub status: Arc<Status>,
    /// Whether the working tree has not been read yet. The first snapshot of a repository
    /// is published as soon as `HEAD` and the refs are in, while the working tree (the slow
    /// part) is still being read: `status` is then empty and means "not known yet", never
    /// "clean". Whatever shows or acts on the changed files (the Changes list, staging what
    /// is new) waits for it; everything else can ignore it. Cleared by the first status read
    /// that succeeds, and never set again.
    pub status_pending: bool,
    /// Local and remote-tracking branches, hidden namespaces left out.
    pub branches: Arc<Vec<Branch>>,
    /// Tags, peeled to the commits they name.
    pub tags: Arc<Vec<Tag>>,
    /// Configured remotes.
    pub remotes: Arc<Vec<Remote>>,
    /// The merge, rebase, cherry-pick, revert, bisect or `am` in progress.
    pub operation: Arc<Operation>,
    /// The stash list, newest first.
    pub stashes: Arc<Vec<Stash>>,
    /// When the newest part was read.
    pub taken_at: Instant,
    /// Increases whenever a refresh replaces the status; caches of index and working-tree
    /// diffs key on it. Never decreases for one model, across reopens too
    /// (`continuing`), so a cache key is never live again with old content.
    pub status_generation: u64,
    /// Increases whenever a refresh finds `HEAD`, the branches, the tags or the history's
    /// basis changed; caches of history pages key on it. A refresh that reads them back as
    /// they were (a fetch that brought nothing) leaves it, and those parts, alone. Never
    /// decreases for one model, like `status_generation`.
    pub refs_generation: u64,
    /// The rest of what the history depends on (a shallow clone's boundary, grafts,
    /// replacement refs), read with `HEAD`: a fetch that deepens a shallow clone changes it
    /// and moves no ref, and must still reload the history.
    pub(crate) history_basis: Arc<HistoryBasis>,
}

impl RepoSnapshot {
    /// The upstream of the branch `HEAD` is on, with how far ahead and behind it the branch
    /// is (the switcher's ↑↓ counts). `None` when `HEAD` is detached or unborn, or the
    /// branch has no upstream. The counts compare local refs only (the remote-tracking branch
    /// as of the last fetch): reading them never fetches, and they were computed off the UI
    /// thread with the rest of the snapshot.
    pub fn current_upstream(&self) -> Option<&Upstream> {
        let Head::Branch { name, .. } = &self.head else {
            return None;
        };
        self.branches
            .iter()
            .find(|branch| branch.kind == BranchKind::Local && &branch.name == name)
            .and_then(|branch| branch.upstream.as_ref())
    }

    /// The first snapshot of a repository, from whatever `parts` holds; `None` without
    /// `HEAD`, which nothing can stand in for. A part that is not there (the working tree in
    /// the early stage of a staged read, or a part that could not be read) starts empty, and
    /// a missing status leaves [`status_pending`](Self::status_pending) set.
    pub(crate) fn first(parts: Parts, taken_at: Instant) -> Option<RepoSnapshot> {
        Some(RepoSnapshot {
            head: parts.head?,
            status_pending: parts.status.is_none(),
            status: parts.status.unwrap_or_default(),
            branches: parts.branches.unwrap_or_default(),
            tags: parts.tags.unwrap_or_default(),
            remotes: parts.remotes.unwrap_or_default(),
            operation: parts.operation.unwrap_or_else(|| Arc::new(Operation::None)),
            stashes: parts.stashes.unwrap_or_default(),
            taken_at,
            status_generation: 0,
            refs_generation: 0,
            history_basis: parts.history_basis.unwrap_or_default(),
        })
    }

    /// `self`, a snapshot of a repository opened again (after it went missing, failed, or was
    /// located elsewhere), numbered after `earlier`, the model's snapshot from before: both
    /// generations continue from `earlier`'s plus one, so caches keyed on the old numbers
    /// never answer for the reopened repository. Without `earlier`, unchanged.
    pub(crate) fn continuing(mut self, earlier: Option<&RepoSnapshot>) -> RepoSnapshot {
        if let Some(earlier) = earlier {
            self.status_generation = earlier.status_generation + 1;
            self.refs_generation = earlier.refs_generation + 1;
        }
        self
    }

    /// A new snapshot with the parts that were read replaced and the others shared with
    /// `self`.
    ///
    /// `HEAD`, the branches and the tags that read back equal to `self`'s are kept (the same
    /// `Arc`), and only a change among them advances `refs_generation`, so the history and
    /// everything else keyed on it stays valid across a fetch that brought nothing. A status
    /// that was read always replaces the old one and advances `status_generation`: an equal
    /// list can stand for different file contents (a modified file saved again), and diffs
    /// are keyed on it.
    pub(crate) fn merged(&self, parts: Parts, taken_at: Instant) -> RepoSnapshot {
        let mut next = self.clone();
        next.taken_at = taken_at;
        let mut refs_changed = false;
        if let Some(head) = parts.head
            && head != next.head
        {
            next.head = head;
            refs_changed = true;
        }
        if let Some(status) = parts.status {
            next.status = status;
            next.status_pending = false;
            next.status_generation += 1;
        }
        if let Some(branches) = parts.branches
            && branches != next.branches
        {
            next.branches = branches;
            refs_changed = true;
        }
        if let Some(tags) = parts.tags
            && tags != next.tags
        {
            next.tags = tags;
            refs_changed = true;
        }
        if let Some(basis) = parts.history_basis
            && basis != next.history_basis
        {
            next.history_basis = basis;
            refs_changed = true;
        }
        if refs_changed {
            next.refs_generation += 1;
        }
        if let Some(remotes) = parts.remotes {
            next.remotes = remotes;
        }
        if let Some(operation) = parts.operation {
            next.operation = operation;
        }
        if let Some(stashes) = parts.stashes {
            next.stashes = stashes;
        }
        next
    }
}

/// The parts of a snapshot one refresh read; the others are `None`.
///
/// A refresh hands its parts to the model, which merges them into whatever snapshot is current
/// when the read ends, so a scoped read never brings back parts older than the ones shown.
#[derive(Debug, Default)]
pub(crate) struct Parts {
    head: Option<Head>,
    history_basis: Option<Arc<HistoryBasis>>,
    status: Option<Arc<Status>>,
    branches: Option<Arc<Vec<Branch>>>,
    tags: Option<Arc<Vec<Tag>>>,
    remotes: Option<Arc<Vec<Remote>>>,
    operation: Option<Arc<Operation>>,
    stashes: Option<Arc<Vec<Stash>>>,
    unread: Unread,
}

/// What a read asked for and could not read.
#[derive(Debug, Default)]
pub(crate) struct Unread {
    /// The parts whose read failed, one entry per part, with why.
    pub(crate) parts: Vec<(RefreshScope, GitError)>,
    /// The branches and tags left out of the lists this read returned, per list read:
    /// `(RefreshScope::BRANCHES, [])` says the branch list was read and is whole.
    pub(crate) refs: Vec<(RefreshScope, Vec<UnreadableRef>)>,
}

/// Where the parts of a snapshot are read from: a [`Repository`], or in this module's tests a
/// source whose reads can be counted and held open. Every method blocks.
pub(crate) trait PartSource: Sync {
    /// [`Repository::head`].
    fn head(&self) -> Result<Head, GitError>;
    /// [`Repository::status`].
    fn status(&self, interrupt: &Interrupt) -> Result<Status, GitError>;
    /// [`Repository::list_branches`].
    fn branches(&self) -> Result<Listed<Branch>, GitError>;
    /// [`Repository::list_tags`].
    fn tags(&self) -> Result<Listed<Tag>, GitError>;
    /// [`Repository::remotes`].
    fn remotes(&self) -> Result<Vec<Remote>, GitError>;
    /// [`Repository::operation`].
    fn operation(&self) -> Result<Operation, GitError>;
    /// [`Repository::stashes`].
    fn stashes(&self) -> Result<Vec<Stash>, GitError>;
    /// [`Repository::history_basis`].
    fn history_basis(&self) -> Result<HistoryBasis, GitError>;
}

impl PartSource for Repository {
    fn head(&self) -> Result<Head, GitError> {
        Repository::head(self)
    }

    fn status(&self, interrupt: &Interrupt) -> Result<Status, GitError> {
        Repository::status(self, interrupt)
    }

    fn branches(&self) -> Result<Listed<Branch>, GitError> {
        self.list_branches()
    }

    fn tags(&self) -> Result<Listed<Tag>, GitError> {
        self.list_tags()
    }

    fn remotes(&self) -> Result<Vec<Remote>, GitError> {
        Repository::remotes(self)
    }

    fn operation(&self) -> Result<Operation, GitError> {
        Repository::operation(self)
    }

    fn stashes(&self) -> Result<Vec<Stash>, GitError> {
        Repository::stashes(self)
    }

    fn history_basis(&self) -> Result<HistoryBasis, GitError> {
        Repository::history_basis(self)
    }
}

impl Parts {
    /// Reads the parts in `scope`, at the same time (see the module docs). A part that fails
    /// is left `None` and listed in [`Parts::take_unread`]; the others are returned. Blocks;
    /// call it from a background task.
    pub(crate) fn read(
        source: &impl PartSource,
        scope: RefreshScope,
        interrupt: &Interrupt,
    ) -> Parts {
        let mut parts = Parts::default();
        let late = Parts::read_staged(source, scope, interrupt, |early| parts = early);
        parts.status = late.status;
        parts.unread.parts.extend(late.unread.parts);
        parts
    }

    /// Reads the parts in `scope` like [`Parts::read`], in two stages: `early` is called with
    /// every part except the working tree as soon as those are in, while the working tree is
    /// still being read on its own thread; the returned parts hold the status alone (or its
    /// failure). Without [`RefreshScope::STATUS`] in `scope` the second stage is empty.
    /// Blocks until the working tree is read.
    pub(crate) fn read_staged(
        source: &impl PartSource,
        scope: RefreshScope,
        interrupt: &Interrupt,
        early: impl FnOnce(Parts),
    ) -> Parts {
        let wanted = |part| scope.contains(part);
        let others = scope.without(RefreshScope::STATUS | RefreshScope::CONFIG);
        std::thread::scope(|threads| {
            // Each slow part gets a thread only when this one has something else to read; a
            // thread that cannot start leaves its part to this one.
            let status = (wanted(RefreshScope::STATUS) && !others.is_empty())
                .then(|| {
                    std::thread::Builder::new()
                        .name("lycoris-status".to_owned())
                        .spawn_scoped(threads, || source.status(interrupt))
                        .ok()
                })
                .flatten();
            let branches = (wanted(RefreshScope::BRANCHES)
                && !others.without(RefreshScope::BRANCHES).is_empty())
            .then(|| {
                std::thread::Builder::new()
                    .name("lycoris-branches".to_owned())
                    .spawn_scoped(threads, || source.branches())
                    .ok()
            })
            .flatten();

            let mut parts = Parts::default();
            if wanted(RefreshScope::HEAD) {
                parts.head = parts.unread.keep(RefreshScope::HEAD, source.head());
                // Read with `HEAD`, which every refresh that can change the history reads. One
                // that cannot be read keeps the basis shown before: it is not `HEAD` failing.
                parts.history_basis = source
                    .history_basis()
                    .map_err(|error| tracing::debug!(%error, "cannot read the history's basis"))
                    .ok()
                    .map(Arc::new);
            }
            if wanted(RefreshScope::REMOTES) {
                parts.remotes = parts
                    .unread
                    .keep(RefreshScope::REMOTES, source.remotes())
                    .map(Arc::new);
            }
            if wanted(RefreshScope::OPERATION) {
                parts.operation = parts
                    .unread
                    .keep(RefreshScope::OPERATION, source.operation())
                    .map(Arc::new);
            }
            if wanted(RefreshScope::STASHES) {
                parts.stashes = parts
                    .unread
                    .keep(RefreshScope::STASHES, source.stashes())
                    .map(Arc::new);
            }
            if wanted(RefreshScope::TAGS) {
                parts.tags = parts
                    .unread
                    .keep_listed(RefreshScope::TAGS, source.tags())
                    .map(Arc::new);
            }
            if wanted(RefreshScope::BRANCHES) {
                let read = match branches {
                    Some(thread) => joined(thread),
                    None => source.branches(),
                };
                parts.branches = parts
                    .unread
                    .keep_listed(RefreshScope::BRANCHES, read)
                    .map(Arc::new);
            }
            early(parts);

            let mut late = Parts::default();
            if wanted(RefreshScope::STATUS) {
                let read = match status {
                    Some(thread) => joined(thread),
                    None => source.status(interrupt),
                };
                late.status = late.unread.keep(RefreshScope::STATUS, read).map(Arc::new);
            }
            late
        })
    }

    /// Puts `shown`'s own list in place of every branch list, tag list and history basis that
    /// was read equal to it. [`RepoSnapshot::merged`] then compares two pointers on the UI
    /// thread instead of every ref, and drops no list there. Call it where the parts were read.
    pub(crate) fn share_unchanged(&mut self, shown: &RepoSnapshot) {
        fn share<T: Eq>(read: &mut Option<Arc<T>>, shown: &Arc<T>) {
            if let Some(read) = read
                && read == shown
            {
                *read = Arc::clone(shown);
            }
        }
        share(&mut self.branches, &shown.branches);
        share(&mut self.tags, &shown.tags);
        share(&mut self.history_basis, &shown.history_basis);
    }

    /// What this read asked for and could not read, taken out of the parts (a second call
    /// returns nothing).
    pub(crate) fn take_unread(&mut self) -> Unread {
        std::mem::take(&mut self.unread)
    }

    /// Why `HEAD` could not be read, when it was asked for and failed: the one part a first
    /// snapshot cannot do without.
    pub(crate) fn take_head_failure(&mut self) -> Option<GitError> {
        let index = self
            .unread
            .parts
            .iter()
            .position(|(part, _)| *part == RefreshScope::HEAD)?;
        Some(self.unread.parts.swap_remove(index).1)
    }

    /// Whether the branches, the tags and the history basis were read and are the very ones
    /// `shown` holds.
    #[cfg(test)]
    pub(crate) fn shares_refs_with(&self, shown: &RepoSnapshot) -> bool {
        fn same<T>(read: Option<&Arc<T>>, shown: &Arc<T>) -> bool {
            read.is_some_and(|read| Arc::ptr_eq(read, shown))
        }
        same(self.branches.as_ref(), &shown.branches)
            && same(self.tags.as_ref(), &shown.tags)
            && same(self.history_basis.as_ref(), &shown.history_basis)
    }

    /// Whether any part asked for could not be read.
    pub(crate) fn has_failures(&self) -> bool {
        !self.unread.parts.is_empty()
    }
}

impl Unread {
    /// The value of `part` when its read succeeded; a failure is recorded and gives `None`.
    fn keep<T>(&mut self, part: RefreshScope, read: Result<T, GitError>) -> Option<T> {
        match read {
            Ok(value) => Some(value),
            Err(error) => {
                self.parts.push((part, error));
                None
            }
        }
    }

    /// [`Unread::keep`] for a list of refs, recording the refs it left out as well.
    fn keep_listed<T>(
        &mut self,
        part: RefreshScope,
        read: Result<Listed<T>, GitError>,
    ) -> Option<Vec<T>> {
        let listed = self.keep(part, read)?;
        self.refs.push((part, listed.unreadable));
        Some(listed.items)
    }
}

/// The result of a part read on its own thread. A read that panicked panics here, on the
/// thread that asked for it, as it would have without the thread.
fn joined<T>(thread: std::thread::ScopedJoinHandle<'_, T>) -> T {
    thread
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

/// A set of snapshot parts to read again.
///
/// Built from the watcher's [`Invalidation`]s (`RefreshScope::from`) and combined with `|`.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct RefreshScope(u8);

impl RefreshScope {
    /// Nothing.
    pub const EMPTY: RefreshScope = RefreshScope(0);
    /// [`RepoSnapshot::head`].
    pub const HEAD: RefreshScope = RefreshScope(1);
    /// [`RepoSnapshot::status`].
    pub const STATUS: RefreshScope = RefreshScope(1 << 1);
    /// [`RepoSnapshot::branches`] (with upstreams and ahead/behind).
    pub const BRANCHES: RefreshScope = RefreshScope(1 << 2);
    /// [`RepoSnapshot::tags`].
    pub const TAGS: RefreshScope = RefreshScope(1 << 3);
    /// [`RepoSnapshot::remotes`].
    pub const REMOTES: RefreshScope = RefreshScope(1 << 4);
    /// [`RepoSnapshot::operation`].
    pub const OPERATION: RefreshScope = RefreshScope(1 << 5);
    /// [`RepoSnapshot::stashes`].
    pub const STASHES: RefreshScope = RefreshScope(1 << 6);
    /// The repository's configuration. Not a part of the snapshot: an open [`Repository`]
    /// keeps the configuration it read when it was opened (upstreams, remotes, `core.*`), so
    /// this scope opens the repository again ([`Repository::reopen`]) and the model swaps its
    /// handle before the parts are read. Views that read through
    /// [`RepositoryModel::repository`](crate::RepositoryModel::repository) see the new handle
    /// once a `SnapshotChanged` with this scope arrives.
    pub const CONFIG: RefreshScope = RefreshScope(1 << 7);
    /// Every part, with the configuration read afresh.
    pub const ALL: RefreshScope = RefreshScope(u8::MAX);
    /// The refs: `HEAD`, the branches (with their ahead and behind counts) and the tags.
    /// What a fetch or a push can change ([`Job::refreshes`](crate::Job::refreshes)).
    pub const REFS: RefreshScope =
        RefreshScope(RefreshScope::HEAD.0 | RefreshScope::BRANCHES.0 | RefreshScope::TAGS.0);

    /// Whether no part is named.
    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Whether every part of `other` is named.
    pub fn contains(self, other: RefreshScope) -> bool {
        self.0 & other.0 == other.0
    }

    /// Whether any part of `other` is named.
    pub fn intersects(self, other: RefreshScope) -> bool {
        self.0 & other.0 != 0
    }

    /// This scope without the parts of `other`.
    #[must_use]
    pub const fn without(self, other: RefreshScope) -> RefreshScope {
        RefreshScope(self.0 & !other.0)
    }
}

impl BitOr for RefreshScope {
    type Output = RefreshScope;

    fn bitor(self, other: RefreshScope) -> RefreshScope {
        RefreshScope(self.0 | other.0)
    }
}

impl From<Invalidation> for RefreshScope {
    /// The parts a changed file can make stale.
    fn from(invalidation: Invalidation) -> RefreshScope {
        match invalidation {
            Invalidation::Status | Invalidation::Ignore => RefreshScope::STATUS,
            // A switch changes which branch is current and usually the tree.
            Invalidation::Head => {
                RefreshScope::HEAD | RefreshScope::STATUS | RefreshScope::BRANCHES
            }
            // The current branch's ref moving moves `HEAD`'s commit too.
            Invalidation::Refs => RefreshScope::REFS,
            Invalidation::Stash => RefreshScope::STASHES,
            // Each step of an operation moves `HEAD` and rewrites the index (conflicts).
            Invalidation::Operation => {
                RefreshScope::OPERATION | RefreshScope::HEAD | RefreshScope::STATUS
            }
            // Remotes and upstream settings live in the config, which the open repository
            // cached: open it again, then read them.
            Invalidation::Config => {
                RefreshScope::CONFIG | RefreshScope::REMOTES | RefreshScope::BRANCHES
            }
            Invalidation::None => RefreshScope::EMPTY,
        }
    }
}

impl fmt::Debug for RefreshScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        const NAMES: [(RefreshScope, &str); 8] = [
            (RefreshScope::HEAD, "head"),
            (RefreshScope::STATUS, "status"),
            (RefreshScope::BRANCHES, "branches"),
            (RefreshScope::TAGS, "tags"),
            (RefreshScope::REMOTES, "remotes"),
            (RefreshScope::OPERATION, "operation"),
            (RefreshScope::STASHES, "stashes"),
            (RefreshScope::CONFIG, "config"),
        ];
        let mut set = f.debug_set();
        for (part, name) in NAMES {
            if self.contains(part) {
                set.entry(&format_args!("{name}"));
            }
        }
        set.finish()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::thread::ThreadId;
    use std::time::Duration;

    use lycoris_git::Oid;
    use parking_lot::Mutex;

    use super::*;

    /// How long a held read waits before it gives up; only reached when the reads are not
    /// concurrent, and then the test fails instead of hanging.
    const PATIENCE: Duration = Duration::from_secs(10);

    /// A source that records which part was read on which thread, can fail parts, and can
    /// hold reads open to prove what runs at the same time as what.
    #[derive(Default)]
    struct Probe {
        reads: Mutex<Vec<(&'static str, ThreadId)>>,
        /// The parts whose read fails.
        failing: RefreshScope,
        /// The refs the branch list leaves out.
        unreadable: Vec<UnreadableRef>,
        /// Sent to when the working tree read starts, and when the branch read starts.
        started: Option<Mutex<mpsc::Sender<&'static str>>>,
        /// `head` waits here for both of those starts.
        both_started: Option<Mutex<mpsc::Receiver<&'static str>>>,
        /// The working tree read waits here to be released.
        release_status: Option<Mutex<mpsc::Receiver<()>>>,
        /// What a held read saw when it stopped waiting, when it waited in vain.
        timed_out: Mutex<Vec<&'static str>>,
    }

    impl Probe {
        fn note(&self, part: &'static str) {
            self.reads.lock().push((part, std::thread::current().id()));
            if let (Some(started), "status" | "branches") = (&self.started, part) {
                started.lock().send(part).ok();
            }
        }

        fn result<T>(&self, part: RefreshScope, value: T) -> Result<T, GitError> {
            if self.failing.contains(part) {
                Err(GitError::Cancelled {
                    what: format!("{part:?}"),
                })
            } else {
                Ok(value)
            }
        }

        /// The names of the parts read, sorted.
        fn parts_read(&self) -> Vec<&'static str> {
            let mut parts: Vec<&str> = self.reads.lock().iter().map(|(part, _)| *part).collect();
            parts.sort_unstable();
            parts
        }

        fn thread_of(&self, part: &str) -> ThreadId {
            let reads = self.reads.lock();
            let (_, thread) = reads.iter().find(|(read, _)| *read == part).unwrap();
            *thread
        }
    }

    impl PartSource for Probe {
        fn head(&self) -> Result<Head, GitError> {
            self.note("head");
            if let Some(both_started) = &self.both_started {
                let both_started = both_started.lock();
                for _ in 0..2 {
                    if both_started.recv_timeout(PATIENCE).is_err() {
                        self.timed_out.lock().push("head");
                    }
                }
            }
            self.result(
                RefreshScope::HEAD,
                Head::Unborn {
                    name: "main".into(),
                },
            )
        }

        fn status(&self, _: &Interrupt) -> Result<Status, GitError> {
            self.note("status");
            if let Some(release) = &self.release_status
                && release.lock().recv_timeout(PATIENCE).is_err()
            {
                self.timed_out.lock().push("status");
            }
            self.result(RefreshScope::STATUS, Status::default())
        }

        fn branches(&self) -> Result<Listed<Branch>, GitError> {
            self.note("branches");
            self.result(
                RefreshScope::BRANCHES,
                Listed {
                    items: Vec::new(),
                    unreadable: self.unreadable.clone(),
                },
            )
        }

        fn tags(&self) -> Result<Listed<Tag>, GitError> {
            self.note("tags");
            self.result(
                RefreshScope::TAGS,
                Listed {
                    items: Vec::new(),
                    unreadable: Vec::new(),
                },
            )
        }

        fn remotes(&self) -> Result<Vec<Remote>, GitError> {
            self.note("remotes");
            self.result(RefreshScope::REMOTES, Vec::new())
        }

        fn operation(&self) -> Result<Operation, GitError> {
            self.note("operation");
            self.result(RefreshScope::OPERATION, Operation::None)
        }

        fn stashes(&self) -> Result<Vec<Stash>, GitError> {
            self.note("stashes");
            self.result(RefreshScope::STASHES, Vec::new())
        }

        fn history_basis(&self) -> Result<HistoryBasis, GitError> {
            Ok(HistoryBasis::default())
        }
    }

    const EVERY_PART: [&str; 7] = [
        "branches",
        "head",
        "operation",
        "remotes",
        "stashes",
        "status",
        "tags",
    ];

    /// Guard. The working tree and the branches are read at the same time as the
    /// rest (`head` only returns once both have started on their threads), and everything
    /// except the working tree is handed over while the working tree is still being read
    /// (its read is only released from inside `early`). Reading the parts one after another,
    /// or handing over only when all are in, makes a held read give up and fails this.
    #[test]
    fn the_first_stage_is_handed_over_while_the_working_tree_is_still_being_read() {
        let (started, both_started) = mpsc::channel();
        let (release, release_status) = mpsc::channel();
        let probe = Probe {
            started: Some(Mutex::new(started)),
            both_started: Some(Mutex::new(both_started)),
            release_status: Some(Mutex::new(release_status)),
            ..Probe::default()
        };
        let mut handed_over = Vec::new();

        let late = Parts::read_staged(&probe, RefreshScope::ALL, &Interrupt::new(), |early| {
            handed_over = probe.parts_read();
            assert!(early.head.is_some());
            assert!(early.branches.is_some() && early.tags.is_some());
            assert!(early.remotes.is_some() && early.operation.is_some());
            assert!(early.stashes.is_some());
            assert!(early.status.is_none(), "the working tree is not in yet");
            release.send(()).unwrap();
        });

        assert_eq!(
            *probe.timed_out.lock(),
            Vec::<&str>::new(),
            "a read waited in vain"
        );
        assert_eq!(handed_over, EVERY_PART, "every read had started by then");
        assert!(late.status.is_some());
        assert!(late.head.is_none() && late.branches.is_none());
    }

    /// The read count is bounded: a read of everything reads each part exactly once, the two
    /// slow parts on threads of their own and the rest on the calling thread; a scoped read
    /// reads only its parts, and a read of one part starts no thread.
    #[test]
    fn each_part_is_read_once_and_a_single_part_starts_no_thread() {
        let here = std::thread::current().id();
        let probe = Probe::default();
        let mut parts = Parts::read(&probe, RefreshScope::ALL, &Interrupt::new());
        assert_eq!(probe.parts_read(), EVERY_PART);
        assert!(parts.take_unread().parts.is_empty());
        assert!(
            RepoSnapshot::first(parts, Instant::now()).is_some_and(|first| !first.status_pending)
        );
        assert_ne!(probe.thread_of("status"), here);
        assert_ne!(probe.thread_of("branches"), here);
        assert_ne!(probe.thread_of("status"), probe.thread_of("branches"));
        for part in ["head", "tags", "remotes", "operation", "stashes"] {
            assert_eq!(probe.thread_of(part), here, "{part}");
        }

        for (scope, part) in [
            (RefreshScope::STATUS, "status"),
            (RefreshScope::BRANCHES, "branches"),
            (RefreshScope::STASHES, "stashes"),
            (RefreshScope::STATUS | RefreshScope::CONFIG, "status"),
        ] {
            let probe = Probe::default();
            Parts::read(&probe, scope, &Interrupt::new());
            assert_eq!(probe.parts_read(), [part], "{scope:?}");
            assert_eq!(probe.thread_of(part), here, "{scope:?}");
        }

        // A file edit during a switch: the working tree on its thread, the branches here.
        let probe = Probe::default();
        let scope = RefreshScope::STATUS | RefreshScope::BRANCHES;
        Parts::read(&probe, scope, &Interrupt::new());
        assert_eq!(probe.parts_read(), ["branches", "status"]);
        assert_ne!(probe.thread_of("status"), here);
        assert_eq!(probe.thread_of("branches"), here);
    }

    /// A part that cannot be read does not cost the others. They are returned,
    /// the failures are listed, and a first snapshot starts the failed parts empty.
    #[test]
    fn a_part_that_fails_does_not_cost_the_others() {
        let probe = Probe {
            failing: RefreshScope::BRANCHES | RefreshScope::STATUS | RefreshScope::STASHES,
            ..Probe::default()
        };
        let mut parts = Parts::read(&probe, RefreshScope::ALL, &Interrupt::new());
        assert_eq!(
            probe.parts_read(),
            EVERY_PART,
            "the reads after a failure still ran"
        );
        assert!(parts.has_failures());
        assert!(parts.take_head_failure().is_none());
        let unread = parts.take_unread();
        let mut failed: Vec<String> = unread
            .parts
            .iter()
            .map(|(part, _)| format!("{part:?}"))
            .collect();
        failed.sort();
        assert_eq!(failed, ["{branches}", "{stashes}", "{status}"]);
        assert_eq!(
            unread.refs,
            [(RefreshScope::TAGS, Vec::new())],
            "only the list that was read reports on its refs"
        );
        assert!(parts.head.is_some() && parts.tags.is_some());
        assert!(parts.remotes.is_some() && parts.operation.is_some());

        let first = RepoSnapshot::first(parts, Instant::now()).unwrap();
        assert!(
            first.status_pending,
            "an unread working tree is not a clean one"
        );
        assert!(first.branches.is_empty() && first.stashes.is_empty());

        // A later refresh that fails again changes nothing; one that succeeds fills it in.
        let failing = Parts::read(&probe, RefreshScope::STATUS, &Interrupt::new());
        let still = first.merged(failing, Instant::now());
        assert!(still.status_pending);
        assert_eq!(still.status_generation, 0);
        let read = Parts::read(&Probe::default(), RefreshScope::STATUS, &Interrupt::new());
        let filled = still.merged(read, Instant::now());
        assert!(!filled.status_pending);
        assert_eq!(filled.status_generation, 1);
        assert_eq!(filled.refs_generation, 0, "the refs were not read again");
    }

    proptest::proptest! {
        /// Sharing the lists that did not change is invisible: the snapshots of any run of
        /// refreshes hold the same refs and advance `refs_generation` at the same reads, also
        /// when the lists were compared with a snapshot older than the one merged into.
        #[test]
        fn shared_lists_merge_as_the_lists_that_were_read(
            reads in proptest::collection::vec(
                (proptest::option::of(0..3u8), proptest::option::of(0..3u8), 0..3usize),
                1..12,
            ),
        ) {
            let oid: Oid = "0123456789012345678901234567890123456789".parse().unwrap();
            let branches = |count: u8| -> Arc<Vec<Branch>> {
                let branch = |index: u8| Branch {
                    name: format!("b{index}").into(),
                    full_name: format!("refs/heads/b{index}").into(),
                    kind: BranchKind::Local,
                    oid,
                    is_head: false,
                    upstream: None,
                    last_commit_time: 0,
                };
                Arc::new((0..count).map(branch).collect())
            };
            let tags = |count: u8| -> Arc<Vec<Tag>> {
                let tag = |index: u8| Tag {
                    name: format!("t{index}").into(),
                    target: oid,
                    annotation: None,
                };
                Arc::new((0..count).map(tag).collect())
            };
            let read = |(branch, tag): (Option<u8>, Option<u8>)| Parts {
                branches: branch.map(branches),
                tags: tag.map(tags),
                ..Parts::default()
            };
            let now = Instant::now();
            let whole = Parts::read(&Probe::default(), RefreshScope::ALL, &Interrupt::new());
            let first = RepoSnapshot::first(whole, now).unwrap();
            let mut plain = first.clone();
            let mut shared = vec![first];
            for (branch, tag, behind) in reads {
                plain = plain.merged(read((branch, tag)), now);
                let mut parts = read((branch, tag));
                parts.share_unchanged(&shared[shared.len().saturating_sub(behind + 1)]);
                let next = shared.last().unwrap().merged(parts, now);
                proptest::prop_assert_eq!(&next.branches, &plain.branches);
                proptest::prop_assert_eq!(&next.tags, &plain.tags);
                proptest::prop_assert_eq!(next.refs_generation, plain.refs_generation);
                shared.push(next);
            }
        }
    }

    /// Without `HEAD` there is no first snapshot, and the failure can be taken out to say why.
    #[test]
    fn a_first_snapshot_needs_head() {
        let probe = Probe {
            failing: RefreshScope::HEAD,
            ..Probe::default()
        };
        let mut parts = Parts::read(&probe, RefreshScope::ALL, &Interrupt::new());
        assert!(matches!(
            parts.take_head_failure(),
            Some(GitError::Cancelled { .. })
        ));
        assert!(!parts.has_failures());
        assert!(RepoSnapshot::first(parts, Instant::now()).is_none());
    }

    /// The refs a list left out travel with the read, under the list they belong to.
    #[test]
    fn refs_left_out_of_a_list_are_reported_with_the_read() {
        let broken = UnreadableRef {
            name: "refs/heads/x".into(),
            reason: "empty".to_owned(),
        };
        let probe = Probe {
            unreadable: vec![broken.clone()],
            ..Probe::default()
        };
        let mut parts = Parts::read(
            &probe,
            RefreshScope::BRANCHES | RefreshScope::TAGS,
            &Interrupt::new(),
        );
        let unread = parts.take_unread();
        assert!(unread.parts.is_empty());
        assert_eq!(
            unread.refs,
            [
                (RefreshScope::TAGS, Vec::new()),
                (RefreshScope::BRANCHES, vec![broken]),
            ]
        );
    }

    /// Measures the first paint's reads on the repository named by `LYCORIS_BENCH_REPO` (read-only:
    /// give it a frozen copy): the parts read one after another, which is
    /// how long the screen stayed empty before, against the first stage and the whole staged
    /// read. Prints the best of [`ROUNDS`] with the load average, since single timings on a
    /// busy machine are noise. It asserts only what holds on any machine: the read is whole,
    /// and the first stage is in no later than the working tree.
    #[test]
    #[ignore = "needs LYCORIS_BENCH_REPO; prints timings"]
    #[expect(
        clippy::disallowed_methods,
        reason = "the repository to measure is the caller's choice"
    )]
    fn bench_staged_read() {
        const ROUNDS: usize = 9;
        let Some(path) = std::env::var_os("LYCORIS_BENCH_REPO") else {
            println!("SKIPPED: LYCORIS_BENCH_REPO is not set");
            return;
        };
        let repository = Repository::discover(std::path::Path::new(&path)).unwrap();
        let interrupt = Interrupt::new();
        let timed = |read: &dyn Fn()| {
            let start = Instant::now();
            read();
            start.elapsed()
        };
        let mut sequential = Vec::new();
        let mut per_part = [Duration::MAX; 7];
        let mut first_stage = Vec::new();
        let mut whole = Vec::new();
        for _ in 0..ROUNDS {
            let parts: [Duration; 7] = [
                timed(&|| drop(repository.head().unwrap())),
                timed(&|| drop(repository.status(&interrupt).unwrap())),
                timed(&|| drop(repository.list_branches().unwrap())),
                timed(&|| drop(repository.list_tags().unwrap())),
                timed(&|| drop(repository.remotes().unwrap())),
                timed(&|| drop(repository.operation().unwrap())),
                timed(&|| drop(repository.stashes().unwrap())),
            ];
            sequential.push(parts.iter().sum::<Duration>());
            for (best, part) in per_part.iter_mut().zip(parts) {
                *best = (*best).min(part);
            }

            let start = Instant::now();
            let mut early_at = None;
            let mut early = None;
            let mut late =
                Parts::read_staged(&repository, RefreshScope::ALL, &interrupt, |parts| {
                    early_at = Some(start.elapsed());
                    early = Some(parts);
                });
            let whole_at = start.elapsed();
            let (early_at, mut early) = (early_at.unwrap(), early.unwrap());
            assert!(early.take_unread().parts.is_empty() && late.take_unread().parts.is_empty());
            assert!(early.head.is_some() && early.branches.is_some() && late.status.is_some());
            assert!(early_at <= whole_at);
            first_stage.push(early_at);
            whole.push(whole_at);
        }
        let best = |times: &[Duration]| times.iter().min().copied().unwrap();
        let load = std::fs::read_to_string("/proc/loadavg").unwrap_or_default();
        println!(
            "first paint reads, best of {ROUNDS} (load {}): one after another {:.1?} [head {:.1?}, status \
             {:.1?}, branches {:.1?}, tags {:.1?}, remotes {:.1?}, operation {:.1?}, stashes \
             {:.1?}]; first stage {:.1?}; whole staged read {:.1?}",
            load.trim(),
            best(&sequential),
            per_part[0],
            per_part[1],
            per_part[2],
            per_part[3],
            per_part[4],
            per_part[5],
            per_part[6],
            best(&first_stage),
            best(&whole),
        );
    }

    /// The early stage of a staged read makes a snapshot whose status is pending; the status
    /// that follows clears it and is the first status generation.
    #[test]
    fn the_first_snapshot_is_pending_until_the_status_arrives() {
        let probe = Probe::default();
        let mut early = None;
        let late = Parts::read_staged(&probe, RefreshScope::ALL, &Interrupt::new(), |parts| {
            early = Some(parts);
        });
        let first = RepoSnapshot::first(early.unwrap(), Instant::now()).unwrap();
        assert!(first.status_pending);
        assert_eq!(first.status.entries.len(), 0);
        let whole = first.merged(late, Instant::now());
        assert!(!whole.status_pending);
        assert_eq!(whole.status_generation, 1);
        assert_eq!(whole.refs_generation, 0);
    }

    #[test]
    fn scopes_combine_and_compare() {
        let scope = RefreshScope::STATUS | RefreshScope::STASHES;
        assert!(scope.contains(RefreshScope::STATUS));
        assert!(!scope.contains(RefreshScope::STATUS | RefreshScope::HEAD));
        assert!(scope.intersects(RefreshScope::STATUS | RefreshScope::HEAD));
        assert!(!scope.intersects(RefreshScope::HEAD));
        assert!(RefreshScope::EMPTY.is_empty());
        assert!(RefreshScope::ALL.contains(scope));
        assert_eq!(format!("{scope:?}"), "{status, stashes}");
        assert_eq!(
            RefreshScope::ALL.without(RefreshScope::CONFIG | RefreshScope::STATUS),
            RefreshScope::HEAD
                | RefreshScope::BRANCHES
                | RefreshScope::TAGS
                | RefreshScope::REMOTES
                | RefreshScope::OPERATION
                | RefreshScope::STASHES
        );
    }

    #[test]
    fn only_a_config_change_reopens_the_repository() {
        for invalidation in [
            Invalidation::Status,
            Invalidation::Head,
            Invalidation::Refs,
            Invalidation::Stash,
            Invalidation::Operation,
            Invalidation::Ignore,
            Invalidation::None,
        ] {
            assert!(
                !RefreshScope::from(invalidation).contains(RefreshScope::CONFIG),
                "{invalidation:?}"
            );
        }
        assert!(
            RefreshScope::from(Invalidation::Config)
                .contains(RefreshScope::CONFIG | RefreshScope::REMOTES | RefreshScope::BRANCHES)
        );
    }

    #[test]
    fn every_part_belongs_to_all() {
        let union = [
            RefreshScope::HEAD,
            RefreshScope::STATUS,
            RefreshScope::BRANCHES,
            RefreshScope::TAGS,
            RefreshScope::REMOTES,
            RefreshScope::OPERATION,
            RefreshScope::STASHES,
            RefreshScope::CONFIG,
        ]
        .into_iter()
        .fold(RefreshScope::EMPTY, BitOr::bitor);
        assert_eq!(union, RefreshScope::ALL);
    }
}
