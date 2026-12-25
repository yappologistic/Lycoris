//! Deep history paging: the walk behind each history page is kept and resumed, and the offer
//! to write a commit-graph when a walk had to read a large history whole.
//!
//! [`Repository::log`] walks from the tips for every page, so page *n* costs *n* pages. The
//! model instead keeps one [`LogWalk`] per (refs generation, scope) and reads the next page
//! where the previous one ended; a page before the walk's position (scrolling back up after
//! the cached pages were evicted) starts a new walk. A walk is shared behind a mutex: two
//! reads of the same scope take turns, and the one whose offset the other already passed
//! starts its own walk.
//!
//! A new walk starts from the refs of the snapshot whose generation keys the page, not from
//! the refs on disk, so a page cached under a generation always shows that generation's
//! refs even when they moved on disk before the watcher refreshed the snapshot.
//!
//! Without a commit-graph a walk reads the whole history before its first page (seconds on a
//! large repository). The model then offers to write one ([`CommitGraphOffer`]): History
//! shows the offer once per session, and writing the graph is the user's explicit choice,
//! since a repository the user opened is never modified on Lycoris's own initiative.
//! Declining it is remembered for the repository in the app database
//! (`DataDb::dismiss_commit_graph_offer`), so it is not made again after a restart.
//!
//! The graph's "All branches" choice of showing the remote-only branches is remembered the
//! same way (`DataDb::remote_only_branches`): read in the background when the repository
//! opens, written in the background when the user changes it.
//!
//! # Search, compare and what contains a commit
//!
//! [`RepositoryModel::search_history`] runs the engine's history search
//! (`Repository::search_commits_with`) on the background executor and hands the caller a
//! [`HistorySearch`]: updates arrive while the search runs, each holding everything found
//! since the one before (the batches that piled up between two turns of the UI thread come as
//! one update, so a view notifies at most once per turn). The search covers the history of
//! the snapshot's refs, as the pages do. Dropping the handle interrupts the search: the
//! latest search wins by replacing the handle of the one before, and a view that goes away
//! takes its search (and any `git log` it runs) with it. A `content:` search, which can take
//! long, is also a task in the task centre with its count so far and Cancel.
//!
//! [`RepositoryModel::compare`], [`RepositoryModel::contains`],
//! [`RepositoryModel::range_files`], [`RepositoryModel::range_line_counts`] and
//! [`RepositoryModel::history_is_shallow`] are single reads in the same style: a task whose
//! drop interrupts the read.

use std::ops::ControlFlow;
use std::sync::Arc;
use std::time::Instant;

use futures::StreamExt as _;
use futures::channel::mpsc;
use gpui::{AppContext as _, Context, SharedString, Task};
use lycoris_git::{
    ChangedFile, CommitQuery, CommitSummary, Comparison, Containment, FileLineCounts, GitError,
    Interrupt, InterruptOnDrop, LogPage, LogQuery, LogRefs, LogScope, LogWalk, Oid, Progress,
    Repository, SearchDates, SearchEnd,
};
use lycoris_store::RemoteOnlyBranches;
use parking_lot::Mutex;

use crate::repository::ReadError;
use crate::{Job, JobError, JobKind, JobOutcome, RepoSnapshot, RepositoryModel, TaskState};

/// A walk kept between pages.
pub(crate) type SharedWalk = Arc<Mutex<LogWalk>>;

/// A page read by [`read_page`], with the walk to keep for the next one.
pub(crate) struct PageRead {
    pub(crate) page: LogPage,
    pub(crate) walk: SharedWalk,
    /// Whether the walk read a large history whole for want of a commit-graph
    /// ([`LogWalk::needs_commit_graph`]).
    pub(crate) needs_commit_graph: bool,
}

/// Reads the page `query` asks for, resuming `cached` when it has not passed the page's
/// offset, else from a new walk that starts from the refs of `snapshot`.
///
/// Blocks; runs on the background executor. `interrupt` stops it with
/// [`GitError::Cancelled`], leaving the walk positioned where it stopped.
pub(crate) fn read_page(
    repository: &Repository,
    snapshot: &RepoSnapshot,
    cached: Option<SharedWalk>,
    query: &LogQuery,
    interrupt: &Interrupt,
) -> Result<PageRead, GitError> {
    if let Some(walk) = cached {
        let mut resumed = walk.lock();
        if resumed.position() <= query.offset {
            let page = page_from(&mut resumed, query, interrupt)?;
            let needs_commit_graph = resumed.needs_commit_graph();
            drop(resumed);
            return Ok(PageRead {
                page,
                walk,
                needs_commit_graph,
            });
        }
    }
    let refs = LogRefs::new(&snapshot.head, &snapshot.branches, &snapshot.tags);
    let mut fresh = repository.log_walk_with(&query.scope, refs)?;
    let page = page_from(&mut fresh, query, interrupt)?;
    Ok(PageRead {
        page,
        needs_commit_graph: fresh.needs_commit_graph(),
        walk: Arc::new(Mutex::new(fresh)),
    })
}

fn page_from(
    walk: &mut LogWalk,
    query: &LogQuery,
    interrupt: &Interrupt,
) -> Result<LogPage, GitError> {
    walk.skip_to(query.offset, interrupt)?;
    walk.next_page(query.limit, interrupt)
}

/// Where the offer to write a commit-graph stands for one repository this session.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CommitGraphOffer {
    /// Nothing to offer: no history walk has needed a graph.
    #[default]
    None,
    /// A history walk read more than [`lycoris_git::LARGE_HISTORY_COMMITS`] commits for want
    /// of a commit-graph; History offers to write one.
    Offered,
    /// The graph is being written (a job in the task centre, with git's progress).
    Writing,
    /// The offer was dismissed (now or in an earlier session) or the graph written; it is not
    /// made again this session.
    Settled,
}

impl RepositoryModel {
    /// Where the offer to write a commit-graph stands.
    pub fn commit_graph_offer(&self) -> CommitGraphOffer {
        self.commit_graph_offer
    }

    /// Makes the offer after a page read by a walk that needed a graph, unless the user
    /// declined it for this repository before (read from the app database in the background
    /// first); an offer already made, being acted on or settled stays as it is.
    pub(crate) fn note_walk(&mut self, needs_commit_graph: bool, cx: &mut Context<'_, Self>) {
        if !needs_commit_graph
            || self.commit_graph_offer != CommitGraphOffer::None
            || self.commit_graph_check.is_some()
        {
            return;
        }
        let (db, id) = (self.services.db.clone(), self.id);
        let declined = cx.background_spawn(async move { db.commit_graph_offer_dismissed(id) });
        self.commit_graph_check = Some(cx.spawn(async move |this, cx| {
            let declined = declined.await.unwrap_or_else(|error| {
                tracing::warn!(%error, "could not read whether the commit-graph offer was declined");
                false
            });
            this.update(cx, |model, cx| {
                model.commit_graph_check = None;
                if model.commit_graph_offer == CommitGraphOffer::None {
                    model.commit_graph_offer = if declined {
                        CommitGraphOffer::Settled
                    } else {
                        CommitGraphOffer::Offered
                    };
                    cx.notify();
                }
            })
            .ok();
        }));
    }

    /// Declines the offer, for this repository from now on (remembered in the app database).
    pub fn dismiss_commit_graph_offer(&mut self, cx: &mut Context<'_, Self>) {
        if self.commit_graph_offer == CommitGraphOffer::Offered {
            self.commit_graph_offer = CommitGraphOffer::Settled;
            cx.notify();
            let (db, id) = (self.services.db.clone(), self.id);
            cx.background_spawn(async move {
                if let Err(error) = db.dismiss_commit_graph_offer(id) {
                    tracing::warn!(%error, "could not remember that the commit-graph offer was declined");
                }
            })
            .detach();
        }
    }

    /// Whether History's "All branches" shows the remote-only branches, as the user last chose
    /// for this repository; `None` until it has been read from the app database after the
    /// repository opened (observers are notified when it arrives).
    pub fn remote_only_branches(&self) -> Option<RemoteOnlyBranches> {
        self.remote_only_branches
    }

    /// Remembers the user's choice of showing the remote-only branches for this repository
    /// (in the app database, in the background), and notifies observers. However quickly the
    /// user toggles, the last choice is the one stored, even when the repository is closed
    /// right after.
    pub fn set_remote_only_branches(
        &mut self,
        choice: RemoteOnlyBranches,
        cx: &mut Context<'_, Self>,
    ) {
        if self.remote_only_branches == Some(choice) {
            return;
        }
        self.remote_only_branches = Some(choice);
        cx.notify();
        *self.remote_only_writes.wanted.lock() = choice;
        let (db, id) = (self.services.db.clone(), self.id);
        let writes = self.remote_only_writes.clone();
        // Detached: the choice must reach the database even if the model goes first.
        cx.background_spawn(async move {
            let _one_at_a_time = writes.writing.lock();
            let latest = *writes.wanted.lock();
            if let Err(error) = db.set_remote_only_branches(id, latest) {
                tracing::warn!(%error, "could not remember the remote-only branches choice");
            }
        })
        .detach();
    }

    /// Reads the stored choice of showing the remote-only branches, once per model, after the
    /// repository first opened.
    pub(crate) fn load_remote_only_branches(&mut self, cx: &mut Context<'_, Self>) {
        if self.remote_only_branches.is_some() || self.remote_only_check.is_some() {
            return;
        }
        let (db, id) = (self.services.db.clone(), self.id);
        let stored = cx.background_spawn(async move { db.remote_only_branches(id) });
        self.remote_only_check = Some(cx.spawn(async move |this, cx| {
            let stored = stored.await.unwrap_or_else(|error| {
                tracing::warn!(%error, "could not read the remote-only branches choice");
                RemoteOnlyBranches::Automatic
            });
            this.update(cx, |model, cx| {
                model.remote_only_check = None;
                // A choice made before the stored one arrived wins over it.
                if model.remote_only_branches.is_none() {
                    model.remote_only_branches = Some(stored);
                    cx.notify();
                }
            })
            .ok();
        }));
    }

    /// Accepts the offer: writes a commit-graph of every commit reachable from a ref
    /// ([`Repository::write_commit_graph`]) as a local job with git's progress in the task
    /// centre. Nothing to undo: no oplog entry, and no ref, file or setting of the user's
    /// changes. Walks started afterwards run over the graph. A failure is reported like any
    /// job's and makes the offer again, so it can be retried.
    pub fn write_commit_graph(
        &mut self,
        cx: &mut Context<'_, Self>,
    ) -> Task<Result<JobOutcome, JobError>> {
        self.commit_graph_offer = CommitGraphOffer::Writing;
        cx.notify();
        let job = Job::local("Writing a commit-graph", |job| {
            job.repository()
                .write_commit_graph(|progress| job.report(progress), job.interrupt())
        });
        let written = self.enqueue(job, cx);
        cx.spawn(async move |this, cx| {
            let outcome = written.await;
            this.update(cx, |model, cx| {
                model.commit_graph_offer = if outcome.is_ok() {
                    CommitGraphOffer::Settled
                } else {
                    CommitGraphOffer::Offered
                };
                cx.notify();
            })
            .ok();
            outcome
        })
    }
}

/// A history search in flight ([`RepositoryModel::search_history`]). Dropping it stops the
/// search.
#[derive(Debug)]
pub struct HistorySearch {
    updates: mpsc::UnboundedReceiver<SearchUpdate>,
    _stop: InterruptOnDrop,
}

impl HistorySearch {
    /// The next update: everything found since the one before. `None` after the update that
    /// carries [`SearchUpdate::ended`].
    pub async fn next(&mut self) -> Option<SearchUpdate> {
        self.updates.next().await
    }
}

/// What a history search found since its last update.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchUpdate {
    /// The new matches, in History's order, after those of the earlier updates.
    pub matches: Vec<CommitSummary>,
    /// How many commits the search has judged so far (for a `path:` or `content:` search,
    /// how many git has reported).
    pub scanned: usize,
    /// How many commits the scope's history has, once the walk has counted them; never for a
    /// `path:` or `content:` search.
    pub total: Option<usize>,
    /// Set by the last update: how the search ended.
    pub ended: Option<SearchEnded>,
}

/// How a history search ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SearchEnded {
    /// The whole history was searched.
    Done,
    /// It was cancelled from the task centre.
    Cancelled,
    /// A `path:` or `content:` search met objects this clone does not have (a partial
    /// clone); nothing is downloaded to search.
    MissingObjects,
    /// It failed; the message is the plain-words error.
    Failed(SharedString),
}

/// What the background search sends the UI thread.
enum Found {
    Batch {
        matches: Vec<CommitSummary>,
        scanned: usize,
        total: Option<usize>,
    },
    End(Result<SearchEnd, GitError>),
}

impl SearchUpdate {
    fn add(&mut self, found: Found) {
        match found {
            Found::Batch {
                mut matches,
                scanned,
                total,
            } => {
                self.matches.append(&mut matches);
                self.scanned = scanned;
                self.total = total.or(self.total);
            }
            Found::End(end) => {
                self.ended = Some(match end {
                    Ok(SearchEnd::Done { scanned }) => {
                        self.scanned = scanned;
                        SearchEnded::Done
                    }
                    Ok(SearchEnd::MissingObjects) => SearchEnded::MissingObjects,
                    // The sink only breaks when the handle is gone; nobody reads this.
                    Ok(SearchEnd::Stopped) | Err(GitError::Cancelled { .. }) => {
                        SearchEnded::Cancelled
                    }
                    Err(error) => SearchEnded::Failed(error.to_string().into()),
                });
            }
        }
    }
}

impl RepositoryModel {
    /// Starts searching the history of `scope` for `query`, with `before:` and `after:` read
    /// by `dates` (module docs). The search runs over the snapshot's refs.
    ///
    /// Drop the handle to stop the search; start another to replace it.
    pub fn search_history(
        &self,
        query: CommitQuery,
        scope: LogScope,
        dates: SearchDates,
        cx: &mut Context<'_, Self>,
    ) -> Result<HistorySearch, ReadError> {
        let (Some(repository), Some(snapshot)) = (self.repository.clone(), self.snapshot.as_ref())
        else {
            return Err(ReadError::NotOpen);
        };
        let refs = LogRefs::new(&snapshot.head, &snapshot.branches, &snapshot.tags);
        let interrupt = Interrupt::new();
        // A search through file contents can take minutes: it shows in the task centre.
        let listed = query.content().map(|text| {
            let label = SharedString::from(format!("Searching file contents for “{text}”"));
            let tasks = self.services.tasks.clone();
            let id = tasks.update(cx, |tasks, cx| {
                let now = Instant::now();
                let cancel = Some(interrupt.clone());
                let id = tasks.queued(self.id, label, JobKind::Network, cancel, now, cx);
                tasks.started(id, now, cx);
                id
            });
            (tasks, id)
        });
        let (found, mut finds) = mpsc::unbounded::<Found>();
        let (sender, updates) = mpsc::unbounded::<SearchUpdate>();
        let work = cx.background_spawn({
            let interrupt = interrupt.clone();
            async move {
                let end = repository.search_commits_with(
                    &query,
                    &scope,
                    refs,
                    dates,
                    |batch| {
                        let sent = found.unbounded_send(Found::Batch {
                            matches: batch.matches.to_vec(),
                            scanned: batch.scanned,
                            total: batch.total,
                        });
                        match sent {
                            Ok(()) => ControlFlow::Continue(()),
                            Err(_) => ControlFlow::Break(()),
                        }
                    },
                    &interrupt,
                );
                // Nobody listening is fine: the search was replaced.
                let _ = found.unbounded_send(Found::End(end));
            }
        });
        // Runs until the search ends, which dropping the handle brings about, so the task
        // centre's entry always ends too.
        cx.spawn(async move |_, cx| {
            let _work = work;
            while let Some(first) = finds.next().await {
                let mut update = SearchUpdate::default();
                update.add(first);
                while let Ok(more) = finds.try_recv() {
                    update.add(more);
                }
                if let Some((tasks, id)) = &listed {
                    tasks.update(cx, |tasks, cx| match &update.ended {
                        None => {
                            let progress = Progress {
                                phase: "Commits found".to_owned(),
                                done: u64::try_from(update.scanned).unwrap_or(u64::MAX),
                                total: None,
                                bytes: None,
                                finished: false,
                            };
                            tasks.progress(*id, progress, cx);
                        }
                        Some(ended) => {
                            let state = match ended {
                                SearchEnded::Done | SearchEnded::MissingObjects => {
                                    TaskState::Succeeded
                                }
                                SearchEnded::Cancelled => TaskState::Cancelled,
                                SearchEnded::Failed(message) => TaskState::Failed {
                                    message: message.clone(),
                                    output: None,
                                },
                            };
                            tasks.finished(*id, state, None, Instant::now(), cx);
                        }
                    });
                }
                // A handle that is gone has set the interrupt; the end still comes through
                // here for the task centre.
                let _ = sender.unbounded_send(update);
            }
        })
        .detach();
        Ok(HistorySearch {
            updates,
            _stop: interrupt.on_drop(),
        })
    }

    /// What `base` and `other` each have that the other lacks, and where they forked
    /// ([`Repository::compare`]), with the snapshot's ref labels on the rows.
    ///
    /// Dropping the task interrupts the read.
    pub fn compare(
        &self,
        base: Oid,
        other: Oid,
        cx: &mut Context<'_, Self>,
    ) -> Task<Result<Arc<Comparison>, ReadError>> {
        let (Some(repository), Some(snapshot)) = (self.repository.clone(), self.snapshot.as_ref())
        else {
            return Task::ready(Err(ReadError::NotOpen));
        };
        let refs = LogRefs::new(&snapshot.head, &snapshot.branches, &snapshot.tags);
        let interrupt = Interrupt::new();
        let guard = interrupt.on_drop();
        let read =
            cx.background_spawn(async move { repository.compare(base, other, refs, &interrupt) });
        cx.foreground_executor().spawn(async move {
            let _interrupt_on_drop = guard;
            Ok(Arc::new(read.await?))
        })
    }

    /// The branches and tags that contain commit `oid` ([`Repository::contains`]).
    ///
    /// Dropping the task interrupts the read.
    pub fn contains(
        &self,
        oid: Oid,
        cx: &mut Context<'_, Self>,
    ) -> Task<Result<Arc<Containment>, ReadError>> {
        let Some(repository) = self.repository.clone() else {
            return Task::ready(Err(ReadError::NotOpen));
        };
        let interrupt = Interrupt::new();
        let guard = interrupt.on_drop();
        let read = cx.background_spawn(async move { repository.contains(oid, &interrupt) });
        cx.foreground_executor().spawn(async move {
            let _interrupt_on_drop = guard;
            Ok(Arc::new(read.await?))
        })
    }

    /// The files that differ between commits `from` and `to`, read as one change
    /// ([`Repository::range_files`]): a pull request's or a comparison's "Files", or a run of
    /// commits shown as one. Two commits never change, so the list is kept like a commit's
    /// ([`commit_files`](Self::commit_files)) and a second ask answers at once.
    ///
    /// Dropping the task interrupts the read.
    pub fn range_files(
        &mut self,
        from: Oid,
        to: Oid,
        cx: &mut Context<'_, Self>,
    ) -> Task<Result<Arc<Vec<ChangedFile>>, ReadError>> {
        let Some(repository) = self.repository.clone() else {
            return Task::ready(Err(ReadError::NotOpen));
        };
        if let Some(files) = self.range_files.get(&(from, to)) {
            return Task::ready(Ok(files));
        }
        let interrupt = Interrupt::new();
        let guard = interrupt.on_drop();
        cx.spawn(async move |this, cx| {
            let _interrupt_on_drop = guard;
            let files = cx
                .background_spawn(async move { repository.range_files(from, to, &interrupt) })
                .await
                .map(Arc::new)?;
            this.update(cx, |model, _| {
                if !model.parked {
                    model.range_files.insert((from, to), Arc::clone(&files));
                }
            })
            .ok();
            Ok(files)
        })
    }

    /// The lines each file gained and lost between commits `from` and `to`
    /// ([`Repository::range_line_counts`]). Kept like [`range_files`](Self::range_files).
    ///
    /// Dropping the task interrupts the read.
    pub fn range_line_counts(
        &mut self,
        from: Oid,
        to: Oid,
        cx: &mut Context<'_, Self>,
    ) -> Task<Result<Arc<Vec<FileLineCounts>>, ReadError>> {
        let Some(repository) = self.repository.clone() else {
            return Task::ready(Err(ReadError::NotOpen));
        };
        if let Some(counts) = self.range_line_counts.get(&(from, to)) {
            return Task::ready(Ok(counts));
        }
        let interrupt = Interrupt::new();
        let guard = interrupt.on_drop();
        cx.spawn(async move |this, cx| {
            let _interrupt_on_drop = guard;
            let counts = cx
                .background_spawn(async move { repository.range_line_counts(from, to, &interrupt) })
                .await
                .map(Arc::new)?;
            this.update(cx, |model, _| {
                if !model.parked {
                    model
                        .range_line_counts
                        .insert((from, to), Arc::clone(&counts));
                }
            })
            .ok();
            Ok(counts)
        })
    }

    /// The commit a run of history that starts at `oldest` is diffed against: its first
    /// parent, or the empty tree for a first commit ([`Repository::diff_base`]).
    pub fn diff_base(
        &self,
        oldest: Oid,
        cx: &mut Context<'_, Self>,
    ) -> Task<Result<Oid, ReadError>> {
        let Some(repository) = self.repository.clone() else {
            return Task::ready(Err(ReadError::NotOpen));
        };
        cx.background_spawn(async move { Ok(repository.diff_base(oldest)?) })
    }

    /// Whether the clone is shallow: its history ends where the clone was cut, not at the
    /// project's first commit. `false` while the repository is not open.
    pub fn history_is_shallow(&self, cx: &mut Context<'_, Self>) -> Task<bool> {
        let Some(repository) = self.repository.clone() else {
            return Task::ready(false);
        };
        cx.background_spawn(async move { repository.is_shallow() })
    }
}

/// Orders the background writes of the remote-only branches choice so the last toggle wins.
///
/// Each toggle detaches a write, and the background executor may run them in any order.
/// So a write does not store the choice it was started for: it takes `writing` (one write at
/// a time) and stores whatever `wanted` holds by then, the latest choice. Whichever write runs
/// last therefore stores the last toggle. The UI thread only ever locks `wanted`, briefly;
/// never `writing`, which is held across the database write.
#[derive(Clone, Debug, Default)]
pub(crate) struct RemoteOnlyWrites {
    /// The latest choice, set on the UI thread before its write is spawned.
    wanted: Arc<Mutex<RemoteOnlyBranches>>,
    /// Held by the write in progress.
    writing: Arc<Mutex<()>>,
}
