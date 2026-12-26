//! `RepositoryModel`: one open repository, its latest snapshot and everything that keeps it
//! current.
//!
//! # Life of a model
//!
//! A model starts [`RepoState::Idle`]: listed, not read. [`RepositoryModel::load`] (the
//! switcher showing its row) or [`RepositoryModel::set_warm`] (the workspace making it active
//! or recently used) opens it on the background executor and reads a full snapshot, in two
//! stages (below). A warm
//! model also registers with the [`FsWatcher`] and refreshes the parts each change
//! invalidates; a parked one keeps its last snapshot and history pages, but no watcher and no
//! diffs or commit file lists (the warm-repo budget). A folder that disappeared is [`RepoState::Missing`], one git refuses to
//! work in is [`RepoState::Untrusted`] with [`RepositoryModel::trust_folder`]; neither
//! retries on its own, so there is no error loop: the next [`RepositoryModel::refresh`] (window
//! focus) probes again.
//!
//! # Opening in two stages
//!
//! Reading the working tree is the slow part of opening (one `lstat` per tracked file:
//! seconds when the files are cold), while `HEAD` and the refs are in after a few
//! milliseconds. So the model is [`RepoState::Open`] as soon as everything but the working
//! tree is read: that first snapshot has [`RepoSnapshot::status_pending`] set and an empty
//! status, and [`RepositoryEvent::SnapshotChanged`] names every part except
//! [`RefreshScope::STATUS`]. The working tree, read at the same time on its own thread, then
//! arrives as the first refresh of `STATUS`. Screens show the branch, history and refs at
//! once; only what lists the changed files waits.
//!
//! # What cannot be read
//!
//! A read keeps the parts it could read. A branch or tag that cannot be read is left out of
//! its list, as git leaves it out, and a part that fails keeps what the snapshot showed for
//! it before (nothing, when it was never read); neither stops the repository from opening.
//! Only a `HEAD` that cannot be read does ([`RepoState::Failed`]). What was left out is said
//! once per repository, not on every refresh (`problems`), and
//! [`RepositoryModel::unread_parts`] names the parts that are stale.
//!
//! # Refreshing
//!
//! One read runs at a time. A new refresh replaces the running one (dropping its task
//! interrupts the read) and takes over its scope, so nothing that was asked for is lost. The
//! parts a read returns are merged into whatever snapshot is current when it ends, and reads end
//! in the order they start, so a snapshot never goes back in time: a refresh racing a commit
//! cannot publish the state from before the commit after the state from after it.
//!
//! Watcher events replace the running read only within [`LONGEST_REPLACED`] of the time it was
//! asked for; later ones wait for its end and are read then. Reading the status of a large
//! repository takes longer than the pause between two flushes of a program that keeps writing
//! files, so without that limit no read would ever end: the screen would keep the state from
//! before the program started, and a commit made meanwhile would wait for its own refresh.
//!
//! Watcher events are debounced (150 ms trailing, 1 s at most; [`WatchEvent`]) and held while a
//! local job of this repository runs (the write queue's main lane): the job's own refresh
//! covers them, so a job and the events it causes produce one refresh. A fetch running alone
//! holds nothing, so edits made during a long fetch show at once.
//!
//! # Configuration
//!
//! An open [`Repository`] keeps the configuration it read when it was opened. A refresh with
//! [`RefreshScope::CONFIG`] (a change to the config file, window focus, a job that rewrote the
//! config file) opens it again in the background and swaps the model's handle, so later reads
//! and jobs see current upstreams and remotes; jobs already running keep the handle they
//! started with.
//!
//! # Threading
//!
//! A GPUI entity: every method runs on the UI thread and returns at once. Opening, reading,
//! history pages, diffs and jobs run on the background executor; results come back through
//! `update`, and a model that is gone by then is not an error.

mod cache;
mod history;
mod problems;
mod signatures;

pub use history::{CommitGraphOffer, HistorySearch, SearchEnded, SearchUpdate};
pub use signatures::KnownSignature;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::StreamExt as _;
use futures::channel::oneshot;
use gpui::{AppContext as _, Context, Entity, EventEmitter, SharedString, Task};
use lycoris_diff::Diff;
use lycoris_git::{
    ChangedFile, DiffRequest, DiffTarget, FileLineCounts, GitError, Interrupt, InterruptOnDrop,
    LogPage, LogQuery, LogScope, Oid, OpenError, Repository, RepositoryOptions,
};
use lycoris_store::{DataDb, RepoId};

use self::cache::ReadCache;
use self::problems::ReadProblems;
use crate::snapshot::Parts;
use crate::undo::{UndoService, load_held};
use crate::watcher::Debounce;
use crate::write_queue::WriteQueue;
use crate::{
    FsWatcher, NewNotice, NoticeCenter, RefreshScope, RepoSnapshot, RepoWatcher, TaskCenter,
    WatchEvent,
};

/// History pages kept per repository.
const LOG_CACHE_PAGES: usize = 16;
/// How long after a read was asked for watcher events may still replace it by a new one.
const LONGEST_REPLACED: Duration = Duration::from_secs(1);
/// History walks kept per repository, one per scope being paged (`history::read_page`).
const LOG_WALKS: usize = 4;
/// Diffs kept per repository; diffs can be large, so fewer.
const DIFF_CACHE_ENTRIES: usize = 8;
/// What the kept diffs may weigh in all (see [`diff_weight`]). One commit touching tens of
/// thousands of files weighs hundreds of megabytes and is never kept: it is read again.
const DIFF_CACHE_BYTES: usize = 64 * 1024 * 1024;
/// Commit file lists and line counts kept per repository, each.
const COMMIT_LISTS: usize = 16;
/// What the kept file lists (and, separately, line counts) may weigh in all.
const COMMIT_LISTS_BYTES: usize = 16 * 1024 * 1024;

/// What every repository model shares: the app database, how repositories are opened, the
/// file watcher, the task centre and the notice centre. Cheap to clone.
#[derive(Clone, Debug)]
pub struct Services {
    /// The app database: the repository list and the oplog.
    pub db: Arc<DataDb>,
    /// The git environment and hidden ref namespaces every repository opens with.
    pub options: RepositoryOptions,
    /// The app's file watcher; `None` when it could not start (repositories then refresh on
    /// focus and after their jobs only).
    pub watcher: Option<FsWatcher>,
    /// Where jobs are listed.
    pub tasks: Entity<TaskCenter>,
    /// Where failures are reported.
    pub notices: Entity<NoticeCenter>,
}

/// Where a repository model is in its life.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RepoState {
    /// Listed but not opened since start-up.
    Idle,
    /// Being opened and read for the first time, at a new location or after "Trust this
    /// folder". (Probing a missing, untrusted or failed repository again keeps that state
    /// until the probe ends, so it does not flicker on every window focus.)
    Opening,
    /// Open; [`RepositoryModel::snapshot`] is available.
    Open,
    /// The folder is gone or no longer a repository (moved, deleted, unmounted): locate it or
    /// remove it from the list.
    Missing,
    /// git refuses to work in it because another user owns it; trusting the folder adds it to
    /// `safe.directory`.
    Untrusted {
        /// The folder to trust, as git names it.
        path: PathBuf,
    },
    /// It could not be opened for another reason (a bare repository, a corrupt one).
    Failed {
        /// Why, in plain words.
        message: SharedString,
    },
}

/// What changed in a repository model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RepositoryEvent {
    /// [`RepositoryModel::state`] changed.
    StateChanged,
    /// A refresh replaced these parts of the snapshot.
    SnapshotChanged(RefreshScope),
    /// The watch limit was reached; live updates now cover the git dir only.
    WatchLimited,
}

/// Why a history page or diff could not be read.
#[derive(Debug, thiserror::Error)]
pub enum ReadError {
    /// The repository is not open.
    #[error("the repository isn't open")]
    NotOpen,
    /// git or gix failed.
    #[error(transparent)]
    Git(#[from] GitError),
}

/// One repository: its state, latest snapshot, write queue, watcher and undo.
pub struct RepositoryModel {
    /// The repository's row in the app database.
    pub id: RepoId,
    path: PathBuf,
    name: SharedString,
    pub(crate) services: Services,
    state: RepoState,
    pub(crate) repository: Option<Arc<Repository>>,
    snapshot: Option<Arc<RepoSnapshot>>,
    warm: bool,
    /// Whether the model was warm and is no longer: a read that ends then is handed to who
    /// asked and not kept ([`release_reads`](Self::release_reads)).
    parked: bool,
    open: Option<Task<()>>,
    refresh: Option<Task<()>>,
    /// The scope of the read in flight, taken over by a read that replaces it.
    refreshing: RefreshScope,
    /// When the read in flight was first asked for: the start of the first of the reads that
    /// replaced each other since the last one that ended.
    refreshing_since: Option<Instant>,
    /// What changed while a read that is not replaced any more ran; read when it ends.
    refresh_next: RefreshScope,
    /// The number of the latest read started and of the latest read finished.
    refresh_started: u64,
    refresh_finished: u64,
    /// Callers waiting for a read numbered at least this to finish.
    refresh_waiters: Vec<(u64, oneshot::Sender<()>)>,
    debounce: Debounce,
    flush: Option<Task<()>>,
    /// When `flush` fires; a later event only moves the window's deadline later, which the
    /// timer checks when it fires, so it is not replaced per event.
    flush_due: Option<Instant>,
    watcher: Option<RepoWatcher>,
    watch_events: Option<Task<()>>,
    watch_limited: bool,
    pub(crate) queue: WriteQueue,
    pub(crate) undo: UndoService,
    logs: ReadCache<(u64, LogQuery), LogPage>,
    /// The walk behind the latest page of each scope, resumed by the next page.
    walks: ReadCache<(u64, LogScope), parking_lot::Mutex<lycoris_git::LogWalk>>,
    diffs: ReadCache<((u64, u64), DiffRequest), Diff>,
    commit_files: ReadCache<Oid, Vec<ChangedFile>>,
    commit_line_counts: ReadCache<Oid, Vec<FileLineCounts>>,
    /// The same two reads for a range of commits, keyed by its two ends (a pull request's
    /// files, a comparison's, a run of commits shown as one): kept like a commit's.
    range_files: ReadCache<(Oid, Oid), Vec<ChangedFile>>,
    range_line_counts: ReadCache<(Oid, Oid), Vec<FileLineCounts>>,
    /// Whether History offers to write a commit-graph (see `history`).
    commit_graph_offer: CommitGraphOffer,
    /// Reading whether the user declined the offer before, ahead of making it.
    commit_graph_check: Option<Task<()>>,
    /// Commit signature statuses read so far (see `signatures`).
    signatures: signatures::SignatureCache,
    /// Whether History shows the remote-only branches; `None` until read (see `history`).
    remote_only_branches: Option<lycoris_store::RemoteOnlyBranches>,
    /// Reading that choice from the app database.
    remote_only_check: Option<Task<()>>,
    /// Writing that choice to the app database (see `history`).
    remote_only_writes: history::RemoteOnlyWrites,
    /// What the latest reads could not read, and the notices about it (see `problems`).
    problems: ReadProblems,
}

impl EventEmitter<RepositoryEvent> for RepositoryModel {}

impl std::fmt::Debug for RepositoryModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RepositoryModel")
            .field("id", &self.id)
            .field("path", &self.path)
            .field("state", &self.state)
            .field("warm", &self.warm)
            .finish_non_exhaustive()
    }
}

/// How a background read ended.
enum ReadOutcome {
    /// The parts read (those that failed are listed in them), and the repository opened
    /// again when its configuration was re-read.
    Read(Parts, Option<Arc<Repository>>),
    /// A part could not be read because the folder is gone.
    Missing,
}

impl RepositoryModel {
    /// A model for the repository at `path` (its working directory), not opened yet.
    pub fn new(id: RepoId, path: PathBuf, services: Services) -> RepositoryModel {
        RepositoryModel {
            id,
            name: display_name(&path),
            path,
            services,
            state: RepoState::Idle,
            repository: None,
            snapshot: None,
            warm: false,
            parked: false,
            open: None,
            refresh: None,
            refreshing: RefreshScope::EMPTY,
            refreshing_since: None,
            refresh_next: RefreshScope::EMPTY,
            refresh_started: 0,
            refresh_finished: 0,
            refresh_waiters: Vec::new(),
            debounce: Debounce::default(),
            flush: None,
            flush_due: None,
            watcher: None,
            watch_events: None,
            watch_limited: false,
            queue: WriteQueue::default(),
            undo: UndoService::default(),
            logs: ReadCache::new(LOG_CACHE_PAGES),
            walks: ReadCache::new(LOG_WALKS),
            diffs: diff_cache(),
            commit_files: commit_files_cache(),
            commit_line_counts: line_counts_cache(),
            range_files: commit_files_cache(),
            range_line_counts: line_counts_cache(),
            commit_graph_offer: CommitGraphOffer::None,
            commit_graph_check: None,
            signatures: signatures::SignatureCache::default(),
            remote_only_branches: None,
            remote_only_check: None,
            remote_only_writes: history::RemoteOnlyWrites::default(),
            problems: ReadProblems::default(),
        }
    }

    /// The working directory as listed.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The folder name, for lists and titles.
    pub fn name(&self) -> &SharedString {
        &self.name
    }

    /// Where the model is in its life.
    pub fn state(&self) -> &RepoState {
        &self.state
    }

    /// The latest snapshot, once the repository has been read. A missing or failed repository
    /// keeps its last snapshot, so cached data stays visible.
    pub fn snapshot(&self) -> Option<&Arc<RepoSnapshot>> {
        self.snapshot.as_ref()
    }

    /// The open repository, for engine calls outside the write queue (reads only).
    pub fn repository(&self) -> Option<&Arc<Repository>> {
        self.repository.as_ref()
    }

    /// Whether the model is warm: watched and kept fresh.
    pub fn is_warm(&self) -> bool {
        self.warm
    }

    /// Opens and reads the repository if it is not open: idle, missing (probing whether the
    /// folder came back), untrusted (probing whether it was trusted elsewhere) or failed.
    pub fn load(&mut self, cx: &mut Context<'_, Self>) {
        if matches!(
            self.state,
            RepoState::Idle
                | RepoState::Missing
                | RepoState::Untrusted { .. }
                | RepoState::Failed { .. }
        ) {
            self.open(cx);
        }
    }

    /// Makes the model warm (watched, refreshed now) or parks it (no watcher and no kept diffs;
    /// the snapshot stays as cached data).
    pub fn set_warm(&mut self, warm: bool, cx: &mut Context<'_, Self>) {
        if self.warm == warm {
            return;
        }
        self.warm = warm;
        self.parked = !warm;
        if warm {
            match self.state {
                RepoState::Open => {
                    self.start_watching(cx);
                    self.refresh(RefreshScope::ALL, cx);
                }
                _ => self.load(cx),
            }
        } else {
            self.stop_watching();
            self.release_reads();
        }
    }

    /// Drops the diffs, commit file lists and history walks kept for quick reuse: up to
    /// [`DIFF_CACHE_BYTES`] and more per repository, which adds up over the repositories
    /// visited in a session. A parked model keeps its snapshot and the history pages, so
    /// coming back still draws at once; the rest is read again when it is looked at. Reads
    /// still running are not kept either (`parked`).
    fn release_reads(&mut self) {
        self.walks = ReadCache::new(LOG_WALKS);
        self.diffs = diff_cache();
        self.commit_files = commit_files_cache();
        self.commit_line_counts = line_counts_cache();
        self.range_files = commit_files_cache();
        self.range_line_counts = line_counts_cache();
    }

    /// Reads the parts in `scope` again (an [`Invalidation`](lycoris_git::Invalidation) works
    /// too). A repository that is not open is opened instead (a missing or untrusted one is
    /// probed once); one being opened is left alone.
    pub fn refresh(&mut self, scope: impl Into<RefreshScope>, cx: &mut Context<'_, Self>) {
        match self.state {
            RepoState::Open => {
                self.start_read(scope.into(), cx);
            }
            RepoState::Idle
            | RepoState::Missing
            | RepoState::Untrusted { .. }
            | RepoState::Failed { .. } => self.load(cx),
            RepoState::Opening => {}
        }
    }

    /// Hides `hidden_refs` instead of the namespaces this model opened with (the list
    /// in Settings → Git changed). An open repository swaps its handle at once
    /// ([`Repository::with_hidden_refs`]: no I/O) and reads its refs again, so branch lists,
    /// decorations and history follow; one being opened or probed starts over; an idle one
    /// opens with the new list later. The same list changes nothing and reads nothing.
    pub fn set_hidden_refs(
        &mut self,
        hidden_refs: lycoris_git::HiddenRefs,
        cx: &mut Context<'_, Self>,
    ) {
        if self.services.options.hidden_refs == hidden_refs {
            return;
        }
        self.services.options.hidden_refs = hidden_refs.clone();
        if let Some(repository) = &self.repository {
            self.repository = Some(Arc::new(repository.with_hidden_refs(hidden_refs)));
        }
        match self.state {
            RepoState::Open => {
                self.start_read(
                    RefreshScope::HEAD | RefreshScope::BRANCHES | RefreshScope::TAGS,
                    cx,
                );
            }
            // An open or a probe in flight would end with the old list.
            RepoState::Opening
            | RepoState::Missing
            | RepoState::Untrusted { .. }
            | RepoState::Failed { .. } => self.open(cx),
            RepoState::Idle => {}
        }
    }

    /// Takes one event from the file watcher. The [`FsWatcher`] calls this for warm models;
    /// tests call it directly to inject events.
    pub fn on_watch_event(&mut self, event: WatchEvent, cx: &mut Context<'_, Self>) {
        if event == WatchEvent::WatchLimitReached {
            self.watch_limited(cx);
        }
        let now = cx.background_executor().now();
        if !self.debounce.record(event, now) || self.queue.holds_watch_events() {
            // Nothing to refresh, or held until the running local job's own refresh.
            return;
        }
        self.arm_flush(now, cx);
    }

    /// Makes sure a timer fires by the pending window's deadline. A timer already due by then
    /// is kept: when it fires early (the window grew), it arms again for the rest.
    pub(crate) fn arm_flush(&mut self, now: Instant, cx: &mut Context<'_, Self>) {
        let Some(deadline) = self.debounce.deadline() else {
            return;
        };
        if self.flush.is_some() && self.flush_due.is_some_and(|due| due <= deadline) {
            return;
        }
        self.flush_due = Some(deadline);
        let delay = deadline.saturating_duration_since(now);
        self.flush = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            this.update(cx, |model, cx| {
                model.flush_due = None;
                let now = cx.background_executor().now();
                match model.debounce.deadline() {
                    Some(deadline) if deadline > now => model.arm_flush(now, cx),
                    Some(_) => model.flush_watch_events(now, cx),
                    None => {}
                }
            })
            .ok();
        }));
    }

    /// Reads what the pending watcher events changed: now, replacing the read in flight, or
    /// after that one once it was asked for [`LONGEST_REPLACED`] ago (module docs).
    fn flush_watch_events(&mut self, now: Instant, cx: &mut Context<'_, Self>) {
        let Some(scope) = self.debounce.take() else {
            return;
        };
        let overdue = self
            .refreshing_since
            .is_some_and(|since| now.saturating_duration_since(since) >= LONGEST_REPLACED);
        if overdue {
            self.refresh_next = self.refresh_next | scope;
        } else {
            self.refresh(scope, cx);
        }
    }

    /// Asks git to trust the folder (`git config --global --add safe.directory <path>`, run
    /// only on this explicit request), then opens the repository.
    pub fn trust_folder(&mut self, cx: &mut Context<'_, Self>) -> Task<Result<(), GitError>> {
        let RepoState::Untrusted { path } = &self.state else {
            return Task::ready(Ok(()));
        };
        let path = path.clone();
        let env = self.services.options.env.clone();
        cx.spawn(async move |this, cx| {
            cx.background_spawn(async move { lycoris_git::trust_directory(&path, &env) })
                .await?;
            this.update(cx, |model, cx| {
                model.set_state(RepoState::Opening, cx);
                model.open(cx);
            })
            .ok();
            Ok(())
        })
    }

    /// A page of history, from the cache when the refs have not moved since it was read.
    /// Otherwise the walk of the previous page of the same scope continues, so paging deep
    /// into history costs one page per page (see `history`). A new walk starts from the
    /// snapshot's refs, the ones the page is cached under.
    ///
    /// Dropping the task interrupts the read.
    pub fn log(
        &mut self,
        query: LogQuery,
        cx: &mut Context<'_, Self>,
    ) -> Task<Result<Arc<LogPage>, ReadError>> {
        let (Some(repository), Some(snapshot)) = (self.repository.clone(), self.snapshot.as_ref())
        else {
            return Task::ready(Err(ReadError::NotOpen));
        };
        let key = (snapshot.refs_generation, query);
        if let Some(page) = self.logs.get(&key) {
            return Task::ready(Ok(page));
        }
        let walk_key = (snapshot.refs_generation, key.1.scope.clone());
        let cached_walk = self.walks.get(&walk_key);
        let snapshot = Arc::clone(snapshot);
        let interrupt = Interrupt::new();
        let guard = interrupt.on_drop();
        cx.spawn(async move |this, cx| {
            let _interrupt_on_drop = guard;
            let query = key.1.clone();
            let read = cx
                .background_spawn(async move {
                    history::read_page(&repository, &snapshot, cached_walk, &query, &interrupt)
                })
                .await?;
            let page = Arc::new(read.page);
            this.update(cx, |model, cx| {
                model.logs.insert(key, Arc::clone(&page));
                if !model.parked {
                    model.walks.insert(walk_key, read.walk);
                }
                model.note_walk(read.needs_commit_graph, cx);
            })
            .ok();
            Ok(page)
        })
    }

    /// A diff, from the cache when nothing it depends on changed since it was read: commit,
    /// stash and range diffs never change; index and working-tree diffs are read again after
    /// each status refresh, and the staged diff (`HEAD` against the index) also after `HEAD`
    /// moved (a refs refresh).
    ///
    /// Dropping the task interrupts the read.
    pub fn diff(
        &mut self,
        request: DiffRequest,
        cx: &mut Context<'_, Self>,
    ) -> Task<Result<Arc<Diff>, ReadError>> {
        let (Some(repository), Some(snapshot)) = (self.repository.clone(), self.snapshot.as_ref())
        else {
            return Task::ready(Err(ReadError::NotOpen));
        };
        let generation = match request.target {
            DiffTarget::Commit(_) | DiffTarget::StashUntracked(_) | DiffTarget::Range { .. } => {
                (0, 0)
            }
            DiffTarget::Staged => (snapshot.status_generation, snapshot.refs_generation),
            DiffTarget::Unstaged | DiffTarget::Untracked { .. } | DiffTarget::Conflict { .. } => {
                (snapshot.status_generation, 0)
            }
        };
        let key = (generation, request);
        if let Some(diff) = self.diffs.get(&key) {
            return Task::ready(Ok(diff));
        }
        let interrupt = Interrupt::new();
        let guard = interrupt.on_drop();
        cx.spawn(async move |this, cx| {
            let _interrupt_on_drop = guard;
            let request = key.1.clone();
            let diff = cx
                .background_spawn(async move { repository.diff(&request, &interrupt) })
                .await
                .map(Arc::new)?;
            this.update(cx, |model, _| {
                if !model.parked {
                    model.diffs.insert(key, Arc::clone(&diff));
                }
            })
            .ok();
            Ok(diff)
        })
    }

    /// The files commit `oid` changed, without its patch: what the History
    /// detail lists before it shows a file, whose patch is then [`diff`](Self::diff) with
    /// [`DiffRequest::paths`]. A commit never changes, so the list is kept (by count and
    /// weight) and a second ask answers at once. See [`Repository::commit_files`].
    ///
    /// Dropping the task interrupts the read.
    pub fn commit_files(
        &mut self,
        oid: Oid,
        cx: &mut Context<'_, Self>,
    ) -> Task<Result<Arc<Vec<ChangedFile>>, ReadError>> {
        let Some(repository) = self.repository.clone() else {
            return Task::ready(Err(ReadError::NotOpen));
        };
        if let Some(files) = self.commit_files.get(&oid) {
            return Task::ready(Ok(files));
        }
        let interrupt = Interrupt::new();
        let guard = interrupt.on_drop();
        cx.spawn(async move |this, cx| {
            let _interrupt_on_drop = guard;
            let files = cx
                .background_spawn(async move { repository.commit_files(oid, &interrupt) })
                .await
                .map(Arc::new)?;
            this.update(cx, |model, _| {
                if !model.parked {
                    model.commit_files.insert(oid, Arc::clone(&files));
                }
            })
            .ok();
            Ok(files)
        })
    }

    /// The lines each file of commit `oid` gained and lost, for the History detail to ask
    /// once its list is shown: it reads every changed blob, so it is slower than
    /// [`commit_files`](Self::commit_files) and never in its way. Kept like the list. See
    /// [`Repository::commit_line_counts`].
    ///
    /// Dropping the task interrupts the read.
    pub fn commit_line_counts(
        &mut self,
        oid: Oid,
        cx: &mut Context<'_, Self>,
    ) -> Task<Result<Arc<Vec<FileLineCounts>>, ReadError>> {
        let Some(repository) = self.repository.clone() else {
            return Task::ready(Err(ReadError::NotOpen));
        };
        if let Some(counts) = self.commit_line_counts.get(&oid) {
            return Task::ready(Ok(counts));
        }
        let interrupt = Interrupt::new();
        let guard = interrupt.on_drop();
        cx.spawn(async move |this, cx| {
            let _interrupt_on_drop = guard;
            let counts = cx
                .background_spawn(async move { repository.commit_line_counts(oid, &interrupt) })
                .await
                .map(Arc::new)?;
            this.update(cx, |model, _| {
                if !model.parked {
                    model.commit_line_counts.insert(oid, Arc::clone(&counts));
                }
            })
            .ok();
            Ok(counts)
        })
    }

    /// Points the model at a new folder ("Locate…") and opens it there.
    pub(crate) fn relocate(&mut self, path: PathBuf, cx: &mut Context<'_, Self>) {
        self.name = display_name(&path);
        self.path = path;
        self.stop_watching();
        self.repository = None;
        self.set_state(RepoState::Opening, cx);
        self.open(cx);
    }

    /// Starts a read of `scope` (everything when there is no snapshot yet), replacing the one
    /// in flight and taking over its scope. Returns the read's number for
    /// [`RepositoryModel::refreshed_since`].
    pub(crate) fn start_read(&mut self, scope: RefreshScope, cx: &mut Context<'_, Self>) -> u64 {
        let Some(repository) = self.repository.clone() else {
            return self.refresh_started;
        };
        let mut scope = scope | self.refreshing | std::mem::take(&mut self.refresh_next);
        if self.snapshot.is_none() {
            scope = RefreshScope::ALL;
        }
        if scope.is_empty() {
            return self.refresh_started;
        }
        self.refresh_started += 1;
        let number = self.refresh_started;
        self.refreshing = scope;
        let taken_at = cx.background_executor().now();
        self.refreshing_since.get_or_insert(taken_at);
        let interrupt = Interrupt::new();
        let guard = interrupt.on_drop();
        let shown = self.snapshot.clone();
        self.refresh = Some(cx.spawn(async move |this, cx| {
            let _interrupt_on_drop = guard;
            let started_with = Arc::clone(&repository);
            let outcome = cx
                .background_spawn(async move {
                    reread(&repository, scope, shown.as_deref(), &interrupt)
                })
                .await;
            this.update(cx, |model, cx| {
                model.finish_read(number, scope, taken_at, &started_with, outcome, cx);
            })
            .ok();
        }));
        number
    }

    /// Resolves once a read numbered `number` or later has finished (or the repository stopped
    /// being open).
    pub(crate) fn refreshed_since(&mut self, number: u64) -> oneshot::Receiver<()> {
        let (sender, receiver) = oneshot::channel();
        if self.refresh_finished >= number || self.state != RepoState::Open {
            sender.send(()).ok();
        } else {
            self.refresh_waiters.push((number, sender));
        }
        receiver
    }

    /// Ends the pending watcher window and returns what it asked to refresh (nothing when it
    /// is empty): the refresh about to run covers it, so its timer is dropped.
    pub(crate) fn take_watch_events(&mut self) -> RefreshScope {
        self.flush = None;
        self.flush_due = None;
        self.debounce.take().unwrap_or(RefreshScope::EMPTY)
    }

    /// Opens the repository and reads everything, replacing any open in flight. An idle model
    /// shows [`RepoState::Opening`]; any other keeps its state until the open ends.
    fn open(&mut self, cx: &mut Context<'_, Self>) {
        if self.state == RepoState::Idle {
            self.set_state(RepoState::Opening, cx);
        }
        self.no_read_running();
        let path = self.path.clone();
        let options = self.services.options.clone();
        let (db, repo, undo) = (Arc::clone(&self.services.db), self.id, self.undo.clone());
        let interrupt = Interrupt::new();
        let guard = interrupt.on_drop();
        self.open = Some(cx.spawn(async move |this, cx| {
            let taken_at = cx.background_executor().now();
            // The first stage comes through the channel while the background task goes on
            // reading the working tree; the task's own result is that second stage.
            let (first_stage, arrived) = oneshot::channel();
            let working_tree = cx.background_spawn(async move {
                open(&path, options, &interrupt, |opened| {
                    // Before the model reports open, so the UI knows whether Continue
                    // should record an entry of its own (`holds_operation_entry`).
                    if let Opened::Open(repository, _) = &opened
                        && let Err(error) = load_held(repository, &db, repo, &undo)
                    {
                        tracing::warn!(%error, "couldn't look up the held oplog entry");
                    }
                    first_stage.send(opened).ok();
                })
            });
            let Ok(opened) = arrived.await else {
                return;
            };
            this.update(cx, |model, cx| {
                model.opened(opened, working_tree, guard, taken_at, cx);
            })
            .ok();
        }));
    }

    /// Takes the first stage of an open: everything except the working tree, which
    /// `working_tree` is still reading (`interrupt_on_drop` stops it).
    fn opened(
        &mut self,
        opened: Opened,
        working_tree: Task<Option<ReadOutcome>>,
        interrupt_on_drop: InterruptOnDrop,
        taken_at: Instant,
        cx: &mut Context<'_, Self>,
    ) {
        match opened {
            Opened::Open(repository, mut parts) => {
                let unread = parts.take_unread();
                if let Some(snapshot) = RepoSnapshot::first(parts, taken_at) {
                    self.repository = Some(Arc::clone(&repository));
                    // A reopen keeps numbering after the snapshot it replaces, so history
                    // pages, walks and diffs cached under the old numbers are never served.
                    let snapshot = snapshot.continuing(self.snapshot.as_deref());
                    self.snapshot = Some(Arc::new(snapshot));
                    self.note_unread(FIRST_STAGE, unread, cx);
                    self.set_state(RepoState::Open, cx);
                    self.load_remote_only_branches(cx);
                    if self.warm {
                        self.start_watching(cx);
                    }
                    cx.emit(RepositoryEvent::SnapshotChanged(FIRST_STAGE));
                    self.await_working_tree(
                        repository,
                        working_tree,
                        interrupt_on_drop,
                        taken_at,
                        cx,
                    );
                } else {
                    debug_assert!(false, "an open without HEAD is reported as failed");
                    self.fail(SharedString::from("the repository could not be read"), cx);
                }
            }
            Opened::Missing => self.go_missing(cx),
            Opened::Untrusted(path) => self.set_state(RepoState::Untrusted { path }, cx),
            Opened::Failed(error) => {
                let message = SharedString::from(error.to_string());
                // Probing again on every window focus must not repeat the same toast.
                let already_known = matches!(&self.state, RepoState::Failed { message: known } if *known == message);
                if !already_known {
                    self.post(
                        NewNotice::error(format!("Couldn't open {}", self.name)).caused_by(&*error),
                        cx,
                    );
                }
                self.fail(message, cx);
            }
        }
    }

    /// Registers the working tree read of an open as the read in flight, so a refresh that
    /// arrives meanwhile replaces it and takes over its scope like any other, and merges its
    /// status when it ends. It runs as a task of its own: the first snapshot is published,
    /// and can be drawn, before the status is looked at.
    fn await_working_tree(
        &mut self,
        repository: Arc<Repository>,
        working_tree: Task<Option<ReadOutcome>>,
        interrupt_on_drop: InterruptOnDrop,
        taken_at: Instant,
        cx: &mut Context<'_, Self>,
    ) {
        self.refresh_started += 1;
        let number = self.refresh_started;
        self.refreshing = RefreshScope::STATUS;
        self.refreshing_since = Some(taken_at);
        self.refresh = Some(cx.spawn(async move |this, cx| {
            let _interrupt_on_drop = interrupt_on_drop;
            let Some(outcome) = working_tree.await else {
                return;
            };
            this.update(cx, |model, cx| {
                model.finish_read(
                    number,
                    RefreshScope::STATUS,
                    taken_at,
                    &repository,
                    outcome,
                    cx,
                );
            })
            .ok();
        }));
    }

    fn finish_read(
        &mut self,
        number: u64,
        scope: RefreshScope,
        taken_at: Instant,
        started_with: &Arc<Repository>,
        outcome: ReadOutcome,
        cx: &mut Context<'_, Self>,
    ) {
        self.refreshing = RefreshScope::EMPTY;
        self.refreshing_since = None;
        self.refresh_finished = number;
        match outcome {
            ReadOutcome::Read(mut parts, reopened) => {
                let unread = parts.take_unread();
                let configuration_read = self.signatures.note_refresh(scope);
                // Later reads and jobs use the fresh configuration; those running keep theirs.
                // Only the handle this read reopened is replaced: a model opened again or
                // relocated meanwhile holds a newer one.
                if let Some(reopened) = reopened
                    && self
                        .repository
                        .as_ref()
                        .is_some_and(|current| Arc::ptr_eq(current, started_with))
                {
                    self.repository = Some(reopened);
                }
                if configuration_read {
                    self.revalidate_signatures(cx);
                }
                let snapshot = match &self.snapshot {
                    Some(current) => Some(current.merged(parts, taken_at)),
                    None => RepoSnapshot::first(parts, taken_at),
                };
                if let Some(snapshot) = snapshot {
                    self.snapshot = Some(Arc::new(snapshot));
                    cx.emit(RepositoryEvent::SnapshotChanged(scope));
                    cx.notify();
                }
                self.note_unread(scope, unread, cx);
            }
            ReadOutcome::Missing => self.go_missing(cx),
        }
        let (done, waiting) = std::mem::take(&mut self.refresh_waiters)
            .into_iter()
            .partition(|(wanted, _)| *wanted <= number);
        self.refresh_waiters = waiting;
        for (_, sender) in done {
            sender.send(()).ok();
        }
        let next = std::mem::take(&mut self.refresh_next);
        if !next.is_empty() {
            self.refresh(next, cx);
        }
    }

    fn go_missing(&mut self, cx: &mut Context<'_, Self>) {
        self.stop_watching();
        self.repository = None;
        self.no_read_running();
        self.set_state(RepoState::Missing, cx);
    }

    /// Stops the read in flight, if any, and forgets what it was reading.
    fn no_read_running(&mut self) {
        self.refresh = None;
        self.refreshing = RefreshScope::EMPTY;
        self.refreshing_since = None;
        self.refresh_next = RefreshScope::EMPTY;
    }

    fn fail(&mut self, message: SharedString, cx: &mut Context<'_, Self>) {
        self.stop_watching();
        self.repository = None;
        self.set_state(RepoState::Failed { message }, cx);
    }

    fn set_state(&mut self, state: RepoState, cx: &mut Context<'_, Self>) {
        if self.state != state {
            self.state = state;
            if self.state != RepoState::Open {
                // Nobody waits for a read of a repository that is not open.
                for (_, sender) in self.refresh_waiters.drain(..) {
                    sender.send(()).ok();
                }
            }
            cx.emit(RepositoryEvent::StateChanged);
            cx.notify();
        }
    }

    fn start_watching(&mut self, cx: &mut Context<'_, Self>) {
        let (Some(watcher), Some(repository)) = (&self.services.watcher, &self.repository) else {
            return;
        };
        if self.watcher.is_some() {
            return;
        }
        let (handle, mut events) =
            watcher.watch(repository.layout().clone(), repository.env().clone());
        self.watcher = Some(handle);
        self.watch_events = Some(cx.spawn(async move |this, cx| {
            while let Some(first) = events.next().await {
                // Capped, so a stream that never runs dry still lets the UI thread go.
                let mut batch = vec![first];
                while batch.len() < WATCH_EVENTS_PER_TURN
                    && let Ok(event) = events.try_recv()
                {
                    batch.push(event);
                }
                let full = batch.len() == WATCH_EVENTS_PER_TURN;
                let delivered = this.update(cx, |model, cx| {
                    for event in batch {
                        model.on_watch_event(event, cx);
                    }
                });
                if delivered.is_err() {
                    break;
                }
                if full {
                    YieldNow(false).await;
                }
            }
        }));
    }

    fn stop_watching(&mut self) {
        self.watcher = None;
        self.watch_events = None;
        // Nothing reads the window once the watcher is gone.
        self.take_watch_events();
    }

    fn watch_limited(&mut self, cx: &mut Context<'_, Self>) {
        if self.watch_limited {
            return;
        }
        self.watch_limited = true;
        self.post(
            NewNotice::warning(format!("Live updates are limited in {}", self.name)).detail(
                "The system's limit on watched folders was reached, so changes to files show \
                 when the window gains focus. Raise the limit with: \
                 sudo sysctl fs.inotify.max_user_watches=524288",
            ),
            cx,
        );
        cx.emit(RepositoryEvent::WatchLimited);
    }

    /// Posts a notice about this repository.
    pub(crate) fn post(&self, notice: NewNotice, cx: &mut Context<'_, Self>) {
        let notice = notice.scope(self.id);
        self.services
            .notices
            .update(cx, |notices, cx| notices.post(notice, cx));
    }
}

/// The parts the first stage of an open publishes: every part but the working tree.
const FIRST_STAGE: RefreshScope = RefreshScope::ALL.without(RefreshScope::STATUS);

/// How the first stage of opening ended.
enum Opened {
    /// The repository, with every part read except the working tree.
    Open(Arc<Repository>, Parts),
    Missing,
    Untrusted(PathBuf),
    Failed(Box<dyn std::error::Error + Send + Sync>),
}

/// Opens the repository at `path` and reads everything, in two stages: `first_stage` is
/// called once, as soon as the repository is open and every part except the working tree is
/// read (or with why it could not be opened); the working tree read is returned (`None` when
/// the repository did not open). Blocks until the working tree is read.
fn open(
    path: &Path,
    options: RepositoryOptions,
    interrupt: &Interrupt,
    first_stage: impl FnOnce(Opened),
) -> Option<ReadOutcome> {
    let repository = match Repository::discover_with(path, options) {
        Ok(repository) => Arc::new(repository),
        Err(error) => {
            first_stage(match error {
                OpenError::NotARepository { .. } => Opened::Missing,
                OpenError::Io { source, .. } if source.kind() == std::io::ErrorKind::NotFound => {
                    Opened::Missing
                }
                OpenError::DubiousOwnership { path } => Opened::Untrusted(path),
                error => Opened::Failed(Box::new(error)),
            });
            return None;
        }
    };
    // A folder that lost its `.git` inside another repository must not open that one.
    let listed = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    if repository.work_dir() != listed {
        first_stage(Opened::Missing);
        return None;
    }
    let mut opened = false;
    let working_tree =
        Parts::read_staged(&*repository, RefreshScope::ALL, interrupt, |mut parts| {
            first_stage(if parts.has_failures() && !is_present(&repository) {
                Opened::Missing
            } else if let Some(error) = parts.take_head_failure() {
                Opened::Failed(Box::new(error))
            } else {
                opened = true;
                Opened::Open(Arc::clone(&repository), parts)
            });
        });
    opened.then(|| outcome(&repository, working_tree))
}

/// Reads `scope` of an open repository. A scope with [`RefreshScope::CONFIG`] opens the
/// repository again first: an open [`Repository`] keeps the configuration it read when opened
/// (upstreams, remotes). The lists that are as in `shown` come back as the ones it holds
/// ([`Parts::share_unchanged`]). Blocks.
fn reread(
    repository: &Arc<Repository>,
    scope: RefreshScope,
    shown: Option<&RepoSnapshot>,
    interrupt: &Interrupt,
) -> ReadOutcome {
    let mut outcome = if scope.contains(RefreshScope::CONFIG) {
        read_reopened(repository, scope, interrupt)
    } else {
        read(repository, scope, interrupt)
    };
    if let (ReadOutcome::Read(parts, _), Some(shown)) = (&mut outcome, shown) {
        parts.share_unchanged(shown);
    }
    outcome
}

/// Opens the repository again and reads `scope` through the new handle. Blocks.
fn read_reopened(
    repository: &Repository,
    scope: RefreshScope,
    interrupt: &Interrupt,
) -> ReadOutcome {
    match repository.reopen() {
        Ok(reopened) => match read(&reopened, scope, interrupt) {
            ReadOutcome::Read(parts, _) => ReadOutcome::Read(parts, Some(Arc::new(reopened))),
            ReadOutcome::Missing => ReadOutcome::Missing,
        },
        // Unreadable configuration (a half-written file, or a folder gone): the read through
        // the current handle runs git, which reports it, or finds the folder missing.
        Err(error) => {
            tracing::debug!(%error, "couldn't open the repository again");
            read(repository, scope, interrupt)
        }
    }
}

/// Reads `scope`, keeping the parts that could be read. Blocks.
fn read(repository: &Repository, scope: RefreshScope, interrupt: &Interrupt) -> ReadOutcome {
    outcome(repository, Parts::read(repository, scope, interrupt))
}

/// What a read of `parts` amounts to: a failure after the working directory or the git
/// directory disappeared means the repository is missing.
fn outcome(repository: &Repository, parts: Parts) -> ReadOutcome {
    if parts.has_failures() && !is_present(repository) {
        ReadOutcome::Missing
    } else {
        ReadOutcome::Read(parts, None)
    }
}

/// Whether the repository's folders are still where they were opened.
fn is_present(repository: &Repository) -> bool {
    repository.work_dir().is_dir() && repository.layout().git_dir.exists()
}

fn display_name(path: &Path) -> SharedString {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
        .into()
}

/// The diff cache of a repository model: [`DIFF_CACHE_ENTRIES`] diffs within
/// [`DIFF_CACHE_BYTES`] by [`diff_weight`].
fn diff_cache() -> ReadCache<((u64, u64), DiffRequest), Diff> {
    ReadCache::weighed(DIFF_CACHE_ENTRIES, DIFF_CACHE_BYTES, diff_weight)
}

/// The file lists of a repository model's commits (keyed by `Oid`) or ranges (by their two
/// ends), within [`COMMIT_LISTS_BYTES`].
fn commit_files_cache<K: PartialEq>() -> ReadCache<K, Vec<ChangedFile>> {
    ReadCache::weighed(COMMIT_LISTS, COMMIT_LISTS_BYTES, files_weight)
}

/// The line counts of a repository model's commits or ranges, within [`COMMIT_LISTS_BYTES`].
fn line_counts_cache<K: PartialEq>() -> ReadCache<K, Vec<FileLineCounts>> {
    ReadCache::weighed(COMMIT_LISTS, COMMIT_LISTS_BYTES, line_counts_weight)
}

/// What the allocator adds to each heap allocation, roughly (glibc's malloc: a 16-byte
/// header and 16-byte alignment).
const ALLOCATION_OVERHEAD: usize = 16;

/// The heap bytes behind a buffer of `capacity` bytes (none for an empty one).
fn allocation(capacity: usize) -> usize {
    if capacity == 0 {
        0
    } else {
        capacity + ALLOCATION_OVERHEAD
    }
}

/// An estimate of the heap bytes `diff` holds: its file, hunk and line records and their text,
/// by allocated capacity (a vector grown by pushing holds up to twice its records) plus the
/// allocator's overhead per allocation. Used to bound the diff cache by size; it stays an
/// estimate (allocator fragmentation is not counted), within about 10% of the real heap for
/// diffs dominated by lines.
fn diff_weight(diff: &Diff) -> usize {
    let files = allocation(diff.files.capacity() * size_of::<lycoris_diff::FileDiff>());
    files
        + diff
            .files
            .iter()
            .map(|file| {
                let paths = [&file.old_path, &file.new_path]
                    .into_iter()
                    .flatten()
                    .map(|path| allocation(path.capacity()))
                    .sum::<usize>();
                let content = match &file.content {
                    lycoris_diff::Content::Text(hunks) => {
                        allocation(hunks.capacity() * size_of::<lycoris_diff::Hunk>())
                            + hunks
                                .iter()
                                .map(|hunk| {
                                    allocation(hunk.section.capacity())
                                        + allocation(
                                            hunk.lines.capacity() * size_of::<lycoris_diff::Line>(),
                                        )
                                        + hunk
                                            .lines
                                            .iter()
                                            .map(|line| allocation(line.text.capacity()))
                                            .sum::<usize>()
                                })
                                .sum::<usize>()
                    }
                    lycoris_diff::Content::Binary { .. }
                    | lycoris_diff::Content::Omitted { .. } => 0,
                    lycoris_diff::Content::Unparsed(text) => allocation(text.capacity()),
                };
                paths + content
            })
            .sum::<usize>()
}

/// An estimate of the heap bytes a commit's file list holds.
#[expect(
    clippy::ptr_arg,
    reason = "a `ReadCache` weigher takes `&V`, and V is the Vec"
)]
fn files_weight(files: &Vec<ChangedFile>) -> usize {
    files
        .iter()
        .map(|file| {
            size_of::<ChangedFile>()
                + [&file.old_path, &file.new_path]
                    .into_iter()
                    .flatten()
                    .map(|path| path.len())
                    .sum::<usize>()
        })
        .sum()
}

/// An estimate of the heap bytes a commit's line counts hold.
#[expect(
    clippy::ptr_arg,
    reason = "a `ReadCache` weigher takes `&V`, and V is the Vec"
)]
fn line_counts_weight(counts: &Vec<FileLineCounts>) -> usize {
    counts
        .iter()
        .map(|file| size_of::<FileLineCounts>() + file.path.len())
        .sum()
}

/// The most watcher events one turn of the UI thread takes before yielding (they arrive
/// batched, a few dozen per burst, so this only matters if the stream never runs dry).
const WATCH_EVENTS_PER_TURN: usize = 64;

/// Yields to the executor once: wakes itself and returns `Pending` the first time.
struct YieldNow(bool);

impl Future for YieldNow {
    type Output = ();

    fn poll(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<()> {
        if self.0 {
            return std::task::Poll::Ready(());
        }
        self.0 = true;
        cx.waker().wake_by_ref();
        std::task::Poll::Pending
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use lycoris_git::{GitEnv, LogScope, Status};
    use lycoris_testkit::TestRepo;

    use super::*;

    /// How long a step may take before the test fails; only reached when something blocks.
    const PATIENCE: Duration = Duration::from_secs(30);

    /// What a refresh, a history page and a working-tree diff read.
    struct Reads {
        status: Arc<Status>,
        commits: usize,
        diff_files: usize,
    }

    /// The reads a model makes, as it makes them: on a thread of their own, through the
    /// shared `Arc<Repository>`.
    fn read_everything(repository: &Repository) -> Reads {
        let ReadOutcome::Read(parts, _) = read(repository, RefreshScope::ALL, &Interrupt::new())
        else {
            panic!("the snapshot read failed");
        };
        let snapshot = RepoSnapshot::first(parts, Instant::now()).unwrap();
        assert!(!snapshot.status_pending, "a whole read includes the status");
        let query = LogQuery {
            scope: LogScope::Head,
            offset: 0,
            limit: 10,
        };
        let page = repository.log(&query, &Interrupt::new()).unwrap();
        let diff = repository
            .diff(&DiffRequest::new(DiffTarget::Unstaged), &Interrupt::new())
            .unwrap();
        Reads {
            status: snapshot.status,
            commits: page.commits.len(),
            diff_files: diff.files.len(),
        }
    }

    /// A refresh that finds the refs as they are shown hands the shown lists back, so taking
    /// it on the UI thread costs the same for ten refs and for a hundred thousand. A list that
    /// did change comes back as read.
    #[test]
    fn a_refresh_hands_back_the_lists_that_did_not_change() {
        let repo = TestRepo::script("write a.txt one\ncommit first");
        repo.git(&["branch", "side"]);
        repo.git(&["tag", "v1"]);
        let options = RepositoryOptions {
            env: GitEnv::hermetic(repo.home()),
            ..RepositoryOptions::default()
        };
        let repository = Arc::new(Repository::discover_with(repo.path(), options).unwrap());
        let refresh = |shown: Option<&RepoSnapshot>, scope| {
            let outcome = reread(&repository, scope, shown, &Interrupt::new());
            let ReadOutcome::Read(parts, _) = outcome else {
                panic!("the read failed");
            };
            match shown {
                Some(shown) => shown.merged(parts, Instant::now()),
                None => RepoSnapshot::first(parts, Instant::now()).unwrap(),
            }
        };
        let first = refresh(None, RefreshScope::ALL);
        for scope in [
            RefreshScope::ALL,
            RefreshScope::ALL.without(RefreshScope::CONFIG),
        ] {
            let ReadOutcome::Read(parts, _) =
                reread(&repository, scope, Some(&first), &Interrupt::new())
            else {
                panic!("the read failed");
            };
            assert!(parts.shares_refs_with(&first), "{scope:?}");
        }

        repo.git(&["branch", "later"]);
        let second = refresh(Some(&first), RefreshScope::ALL);
        assert_eq!(second.branches.len(), first.branches.len() + 1);
        assert_eq!(second.refs_generation, first.refs_generation + 1);
        assert!(Arc::ptr_eq(&second.tags, &first.tags));
    }

    /// Reads never wait for writes, checked with real threads: GPUI's test executor
    /// runs everything on one thread, so the model tests can only check this structurally.
    /// While a job's engine call holds the repository and `.git/index.lock` (as `git commit`
    /// does) on one thread, a snapshot read, a history page and a diff on another thread finish
    /// and see the working tree. A read that took the index lock, or a lock shared between jobs
    /// and reads, fails this test instead of hanging the UI.
    #[test]
    fn reads_finish_while_a_job_holds_the_repository_on_another_thread() {
        let repo = TestRepo::script("write a.txt one\ncommit first\nwrite a.txt two");
        let options = RepositoryOptions {
            env: GitEnv::hermetic(repo.home()),
            ..RepositoryOptions::default()
        };
        let repository = Arc::new(Repository::discover_with(repo.path(), options).unwrap());
        let lock = repository.layout().git_dir.join("index.lock");

        let (holding, held) = mpsc::channel();
        let (release, released) = mpsc::channel::<()>();
        let job = {
            let repository = Arc::clone(&repository);
            std::thread::spawn(move || {
                std::fs::write(&lock, "").unwrap();
                repository.head().unwrap();
                holding.send(()).unwrap();
                released.recv_timeout(PATIENCE).ok();
                std::fs::remove_file(&lock).unwrap();
            })
        };
        held.recv_timeout(PATIENCE).unwrap();

        let (done, reads) = mpsc::channel();
        let reader = {
            let repository = Arc::clone(&repository);
            std::thread::spawn(move || done.send(read_everything(&repository)).unwrap())
        };
        let reads = reads
            .recv_timeout(PATIENCE)
            .expect("the reads waited for the job");
        release.send(()).unwrap();
        job.join().unwrap();
        reader.join().unwrap();

        let changed: Vec<String> = reads
            .status
            .entries
            .iter()
            .map(|entry| entry.path.to_string())
            .collect();
        assert_eq!(changed, ["a.txt"]);
        assert_eq!(reads.commits, 1);
        assert_eq!(reads.diff_files, 1);
    }

    /// The diff cache's weight follows what a diff holds: the text of its lines and one record
    /// per line, so a commit touching thousands of lines weighs at least their text.
    #[test]
    fn a_diff_weighs_at_least_its_lines_and_their_records() {
        let mut patch = String::from(
            "diff --git a/big.txt b/big.txt\n--- a/big.txt\n+++ b/big.txt\n@@ -0,0 +1,1000 @@\n",
        );
        let line = "x".repeat(100);
        for _ in 0..1000 {
            patch.push('+');
            patch.push_str(&line);
            patch.push('\n');
        }
        let diff = lycoris_diff::parse(patch.as_bytes());
        let weight = diff_weight(&diff);
        let lines = 1000 * (100 + size_of::<lycoris_diff::Line>());
        assert!(weight >= lines, "{weight} < {lines}");
        assert!(
            weight < lines * 2,
            "{weight} counts far more than the diff holds"
        );
        assert_eq!(diff_weight(&Diff::default()), 0);
    }

    /// A diff of one file whose raw text is `bytes` long.
    fn unparsed(bytes: usize) -> Diff {
        Diff {
            files: vec![lycoris_diff::FileDiff {
                old_path: None,
                new_path: Some("big.txt".into()),
                status: lycoris_diff::FileStatus::Added,
                old_mode: None,
                new_mode: None,
                similarity: None,
                content: lycoris_diff::Content::Unparsed(vec![b'x'; bytes].into()),
            }],
        }
    }

    /// The model's diff cache is the weighed one. A diff heavier
    /// than the whole budget is not kept, and diffs that together pass it push the oldest out,
    /// though far fewer than the entry limit are kept.
    #[test]
    fn the_diff_cache_keeps_diffs_within_its_byte_budget() {
        let mut cache = diff_cache();
        let key = |n: u64| ((n, 0), DiffRequest::new(DiffTarget::Unstaged));
        cache.insert(key(0), Arc::new(unparsed(DIFF_CACHE_BYTES + 1)));
        assert!(cache.get(&key(0)).is_none(), "heavier than the budget");

        let third = DIFF_CACHE_BYTES / 3;
        for n in 1..=3 {
            cache.insert(key(n), Arc::new(unparsed(third)));
        }
        assert!(
            cache.get(&key(1)).is_none(),
            "three thirds and overhead pass the budget"
        );
        assert!(cache.get(&key(2)).is_some());
        assert!(cache.get(&key(3)).is_some());
        assert!(cache.weight() <= DIFF_CACHE_BYTES);
    }

    /// The commit file lists and line counts are bounded by bytes too.
    #[test]
    fn commit_lists_are_kept_within_their_byte_budget() {
        let mut files = commit_files_cache();
        let oid: Oid = "1111111111111111111111111111111111111111".parse().unwrap();
        let huge = vec![
            ChangedFile {
                old_path: None,
                new_path: Some(vec![b'p'; COMMIT_LISTS_BYTES].into()),
                status: lycoris_diff::FileStatus::Added,
                similarity: None,
            };
            1
        ];
        files.insert(oid, Arc::new(huge));
        assert!(files.get(&oid).is_none());
        let mut counts = line_counts_cache();
        let many = vec![
            FileLineCounts {
                path: "p".into(),
                counts: lycoris_git::LineCounts::Binary,
            };
            COMMIT_LISTS_BYTES / size_of::<FileLineCounts>() + 1
        ];
        counts.insert(oid, Arc::new(many));
        assert!(counts.get(&oid).is_none());
    }

    /// A model of `repo` over a temporary app database, open, with no file watcher.
    fn opened_model(
        repo: &TestRepo,
        root: &Path,
        cx: &mut gpui::TestAppContext,
    ) -> Entity<RepositoryModel> {
        let db = Arc::new(DataDb::open(&lycoris_store::Paths::under(root)).unwrap());
        let id = db.add_repo(repo.path(), chrono::Utc::now()).unwrap();
        let services = Services {
            db,
            options: RepositoryOptions {
                env: GitEnv::hermetic(repo.home()),
                ..RepositoryOptions::default()
            },
            watcher: None,
            tasks: cx.new(|_| TaskCenter::new()),
            notices: cx.new(|_| NoticeCenter::new()),
        };
        let path = repo.path().to_owned();
        let model = cx.new(|_| RepositoryModel::new(id, path, services));
        model.update(cx, RepositoryModel::load);
        cx.run_until_parked();
        model
    }

    /// A program that keeps writing files while a status takes long: every flush of the
    /// watcher's events used to replace the running read, so none ended until the program
    /// stopped. The flushes below are 250 ms apart and nothing runs in between, so the first
    /// read is still running at each of them.
    #[gpui::test]
    fn a_long_read_ends_although_files_keep_changing(cx: &mut gpui::TestAppContext) {
        let repo = TestRepo::script("write a.txt one\ncommit first");
        let root = tempfile::tempdir().unwrap();
        let model = opened_model(&repo, root.path(), cx);
        let started = model.read_with(cx, |model, _| model.refresh_started);

        repo.write("a.txt", "two\n");
        for flush in 0..40 {
            model.update(cx, |model, cx| {
                let now = cx.background_executor().now() + Duration::from_millis(250) * flush;
                let change = (repo.path().join("a.txt"), lycoris_git::Invalidation::Status);
                model
                    .debounce
                    .record(WatchEvent::Changed(vec![change]), now);
                model.flush_watch_events(now, cx);
            });
        }

        let replaced = model.read_with(cx, |model, _| model.refresh_started - started);
        assert_eq!(
            replaced, 4,
            "after a second the running read is left to end"
        );

        cx.run_until_parked();
        model.read_with(cx, |model, _| {
            assert_eq!(
                model.refresh_started - started,
                5,
                "then one more, for the rest"
            );
            assert_eq!(model.refresh_finished, model.refresh_started);
            assert_eq!(model.snapshot().unwrap().status.entries.len(), 1);
        });
    }

    /// Parking lets go of what a repository read: over a session of many repositories the
    /// diffs of each would add up. The history page stays, for the first frame on return.
    #[gpui::test]
    async fn a_parked_repository_keeps_no_diffs(cx: &mut gpui::TestAppContext) {
        let repo = TestRepo::script("write a.txt one\ncommit first\nwrite a.txt two");
        let root = tempfile::tempdir().unwrap();
        let model = opened_model(&repo, root.path(), cx);
        model.update(cx, |model, cx| model.set_warm(true, cx));
        cx.run_until_parked();
        let head = repo.rev_parse("HEAD").parse().unwrap();
        let query = LogQuery {
            scope: LogScope::Head,
            offset: 0,
            limit: 10,
        };
        let request = DiffRequest::new(DiffTarget::Unstaged);
        let diff = model.update(cx, |model, cx| model.diff(request, cx));
        let diff = Arc::downgrade(&diff.await.unwrap());
        let files = model.update(cx, |model, cx| model.commit_files(head, cx));
        let files = Arc::downgrade(&files.await.unwrap());
        let page = model.update(cx, |model, cx| model.log(query.clone(), cx));
        let page = page.await.unwrap();
        assert!(diff.upgrade().is_some() && files.upgrade().is_some());

        model.update(cx, |model, cx| model.set_warm(false, cx));

        assert!(diff.upgrade().is_none(), "the diff is freed");
        assert!(files.upgrade().is_none(), "the file list is freed");
        let again = model.update(cx, |model, cx| model.log(query, cx));
        assert!(Arc::ptr_eq(&page, &again.await.unwrap()));
    }

    /// The same for reads still running when the repository is parked: whoever asked gets the
    /// answer, and nothing keeps it.
    #[gpui::test]
    async fn a_read_that_ends_after_parking_is_not_kept(cx: &mut gpui::TestAppContext) {
        let repo = TestRepo::script(
            "write a.txt one\ncommit first\nwrite a.txt two\ncommit second\nwrite a.txt three",
        );
        let root = tempfile::tempdir().unwrap();
        let model = opened_model(&repo, root.path(), cx);
        model.update(cx, |model, cx| model.set_warm(true, cx));
        cx.run_until_parked();
        let head = repo.rev_parse("HEAD").parse().unwrap();
        let first = repo.rev_parse("HEAD~1").parse().unwrap();
        let query = LogQuery {
            scope: LogScope::Head,
            offset: 0,
            limit: 1,
        };
        let request = DiffRequest::new(DiffTarget::Unstaged);
        let (page, diff, files, counts, range_files, range_counts) =
            model.update(cx, |model, cx| {
                (
                    model.log(query, cx),
                    model.diff(request, cx),
                    model.commit_files(head, cx),
                    model.commit_line_counts(head, cx),
                    model.range_files(first, head, cx),
                    model.range_line_counts(first, head, cx),
                )
            });

        model.update(cx, |model, cx| model.set_warm(false, cx));

        assert_eq!(page.await.unwrap().commits.len(), 1);
        let diff = Arc::downgrade(&diff.await.unwrap());
        assert!(diff.upgrade().is_none(), "the diff is freed");
        let files = Arc::downgrade(&files.await.unwrap());
        assert!(files.upgrade().is_none(), "the file list is freed");
        let counts = Arc::downgrade(&counts.await.unwrap());
        assert!(counts.upgrade().is_none(), "the line counts are freed");
        let files = Arc::downgrade(&range_files.await.unwrap());
        assert!(files.upgrade().is_none(), "the range's file list is freed");
        let counts = Arc::downgrade(&range_counts.await.unwrap());
        assert!(counts.upgrade().is_none(), "the range's counts are freed");
        model.update(cx, |model, _| {
            let walk = (model.snapshot().unwrap().refs_generation, LogScope::Head);
            assert!(model.walks.get(&walk).is_none(), "the walk is freed");
        });
    }
}
