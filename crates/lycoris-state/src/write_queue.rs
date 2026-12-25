//! The per-repository write queue: mutating git operations run one at a time, in the
//! order they were enqueued, on the background executor.
//!
//! # Two lanes
//!
//! A fetch ([`Job::beside_writes`]) runs in a lane of its own, beside the local writes: it
//! moves only remote-tracking refs and fetched tags and adds objects, which staging,
//! committing, checking out and the rest neither read nor write, and git's own lock files keep
//! the two apart where they could meet. So staging or committing never waits for a fetch, even
//! a slow one started when the window regained focus. Jobs of the main lane still run one at a
//! time in order, and a network job there (a pull, a push) or a local job that changes the
//! remotes ([`Job::waits_for_fetch`], removing one) waits for a running fetch, and a fetch
//! waits for it, since both move the same refs. A job that records an oplog entry
//! always runs in the main lane.
//!
//! For each job the queue:
//!
//! 1. marks its task running in the [`TaskCenter`](crate::TaskCenter), or ends it as cancelled
//!    without running it when the user cancelled it while it waited;
//! 2. for a destructive job, records the oplog entry first (capture, `DataDb::record_op`,
//!    `keep_alive`) and refuses to run the job when that fails;
//! 3. runs the engine call with a [`JobContext`] (repository, cancel flag, progress);
//! 4. finishes the oplog entry with the state after the job and drops it when the job changed
//!    nothing; a job that failed halfway keeps its entry, so what it did change can be undone;
//!    the entry of a job that started an operation which stopped is held instead, and
//!    finished after the job that ends the operation (before and after every job, the held
//!    entry is checked: see the `undo` module);
//! 5. refreshes the snapshot once and waits for that refresh, so the outcome's `head` is the
//!    new one. The refresh reads what the job said it can change ([`Job::refreshes`],
//!    everything but the configuration unless it says less) together with whatever the
//!    watcher reported while it ran, so a job and the events it causes produce one refresh;
//!    when the job rewrote the repository's config file, that refresh also opens the
//!    repository again first ([`RefreshScope::CONFIG`]) and reads the remotes and branches;
//! 6. reports the outcome to the caller and the task centre, and failures to the notice centre
//!    with a Retry button.
//!
//! Reads never wait for the queue: refreshes, history pages and diffs run alongside a job.
//! Dropping the task [`RepositoryModel::enqueue`] returns does not cancel the job; only the task
//! centre's Cancel does, and only for network jobs and the local ones that say they can be stopped
//! ([`Job::cancellable`]: a commit).

use std::collections::VecDeque;

use futures::StreamExt as _;
use futures::channel::{mpsc, oneshot};
use gpui::{App, AppContext as _, AsyncApp, Context, SharedString, Task, WeakEntity};
use lycoris_git::{Head, Interrupt, Invalidation, Progress, RepoLayout};
use lycoris_store::OplogId;

use crate::jobs::Capture;
use crate::tasks::Retry;
use crate::undo::{finish_record, settle, start_record};
use crate::{
    Job, JobContext, JobError, JobFailure, JobKind, JobOutcome, NewNotice, NoticeAction,
    RecordError, RefreshScope, RepositoryModel, TaskId, TaskState,
};

/// The jobs of one repository, in two lanes (see the module docs).
#[derive(Default)]
pub(crate) struct WriteQueue {
    main: LaneState,
    beside: LaneState,
}

/// A lane of the queue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lane {
    /// Local writes, pulls and pushes, in order.
    Main,
    /// Fetches, beside the local writes.
    Beside,
}

/// Which refs a job may move, as far as the two lanes care.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Moves {
    /// Only what a fetch never touches: local branches, the index, the working tree.
    LocalRefs,
    /// Remote-tracking refs or the remotes themselves: a fetch, a pull, a push, removing a
    /// remote ([`Job::waits_for_fetch`]). Two such jobs never run together.
    RemoteRefs,
}

/// One lane's jobs: what the running one moves, and those waiting.
#[derive(Default)]
struct LaneState {
    pending: VecDeque<QueuedJob>,
    running: Option<Moves>,
    runner: Option<Task<()>>,
}

impl WriteQueue {
    /// Whether a job is running now, in either lane.
    pub(crate) fn is_running(&self) -> bool {
        self.main.running.is_some() || self.beside.running.is_some()
    }

    /// Whether the watcher's events wait for a job's own refresh instead of refreshing on
    /// their own: only while a job of the main lane runs. Those jobs write the index, the
    /// working tree, HEAD and local branches, so the events are mostly their own and one
    /// refresh after the job covers both. A fetch alone never holds them: it writes none of
    /// what the Changes list shows, and it may run for minutes beside the user's own edits.
    pub(crate) fn holds_watch_events(&self) -> bool {
        self.main.running.is_some()
    }

    /// Whether a job is running or waiting, in either lane.
    pub(crate) fn is_busy(&self) -> bool {
        self.is_running() || !self.main.pending.is_empty() || !self.beside.pending.is_empty()
    }

    fn lane(&mut self, lane: Lane) -> &mut LaneState {
        match lane {
            Lane::Main => &mut self.main,
            Lane::Beside => &mut self.beside,
        }
    }

    /// Whether the job at the front of `lane` may start now (see [`lane_may_start`]).
    fn may_start(&self, lane: Lane) -> bool {
        let (own, other) = match lane {
            Lane::Main => (&self.main, &self.beside),
            Lane::Beside => (&self.beside, &self.main),
        };
        own.running.is_none()
            && own.pending.front().is_some_and(|next| {
                lane_may_start(
                    lane,
                    next.moves,
                    other.running,
                    other.pending.front().map(|job| job.moves),
                )
            })
    }
}

/// Whether the job at the front of an idle `lane`, which `moves` these refs, may start, given
/// what the other lane runs and has next: a local write always may; a pull, a push or a
/// remote's removal waits for a running fetch; a fetch waits for a running one of those, and
/// for one waiting at the front of the main lane, so a fetch started again and again cannot
/// hold a pull back. (Two git runs moving the same remote-tracking ref at once fail with
/// "cannot lock ref".)
fn lane_may_start(
    lane: Lane,
    moves: Moves,
    other_running: Option<Moves>,
    other_next: Option<Moves>,
) -> bool {
    match lane {
        Lane::Main => moves == Moves::LocalRefs || other_running.is_none(),
        Lane::Beside => {
            other_running != Some(Moves::RemoteRefs) && other_next != Some(Moves::RemoteRefs)
        }
    }
}

/// How the queue treats a job, apart from its engine call.
#[expect(
    clippy::struct_excessive_bools,
    reason = "the independent choices of `Job`"
)]
pub(crate) struct Spec {
    pub(crate) kind: JobKind,
    pub(crate) label: SharedString,
    pub(crate) capture: Option<Capture>,
    pub(crate) quiet: bool,
    /// What the refresh after the job reads, besides the watcher's events
    /// ([`Job::refreshes`]).
    pub(crate) refresh: RefreshScope,
    /// Whether it runs beside the local writes ([`Job::beside_writes`]).
    pub(crate) beside: bool,
    /// Whether a local job still never runs beside a fetch ([`Job::waits_for_fetch`]).
    pub(crate) waits_for_fetch: bool,
    /// Whether the task centre offers Cancel ([`Job::cancellable`]).
    pub(crate) cancellable: bool,
    pub(crate) retry: Option<Retry>,
}

/// The engine call of a queued job, its types erased: it hands its result to the job's
/// [`Complete`].
type ErasedRun = Box<dyn FnOnce(&JobContext<'_>) + Send>;

/// Hands the job's result to whoever awaits it, and says how the task ended.
type Complete = Box<dyn FnOnce(Result<Completed, Refused>, &SharedString) -> Ending>;

/// Why the queue did not run a job.
enum Refused {
    NotOpen,
    /// The job was cancelled before it started.
    Cancelled,
    Record(RecordError),
}

/// What the queue adds to a job that ran.
struct Completed {
    head: Option<Head>,
    oplog: Option<OplogId>,
    task: TaskId,
}

/// How a task ended, for the task centre and the notice centre.
struct Ending {
    state: TaskState,
    notice: Option<NewNotice>,
}

/// A job waiting in the queue.
struct QueuedJob {
    task: TaskId,
    moves: Moves,
    label: SharedString,
    capture: Option<Capture>,
    quiet: bool,
    refresh: RefreshScope,
    retry: Option<Retry>,
    interrupt: Interrupt,
    run: ErasedRun,
    complete: Complete,
}

impl RepositoryModel {
    /// Queues a mutating git operation behind this repository's other jobs and returns a task
    /// that resolves with its outcome once it ran and the snapshot was refreshed.
    ///
    /// A repository that is not open refuses with [`JobError::NotOpen`]. Dropping the returned
    /// task does not cancel the job.
    pub fn enqueue<T: Send + 'static, E: JobFailure>(
        &mut self,
        job: Job<T, E>,
        cx: &mut Context<'_, Self>,
    ) -> Task<Result<JobOutcome<T>, JobError<E>>> {
        let retry: Retry = {
            let model = cx.weak_entity();
            let again = job.duplicate();
            Box::new(move |cx: &mut App| {
                model
                    .update(cx, |model, cx| model.enqueue(again, cx).detach())
                    .ok();
            })
        };
        let spec = Spec {
            kind: job.kind,
            label: job.label,
            capture: job.capture,
            quiet: job.quiet,
            refresh: job.refresh,
            beside: job.beside,
            waits_for_fetch: job.waits_for_fetch,
            cancellable: job.cancellable,
            retry: Some(retry),
        };
        let run = job.run;
        self.push(
            spec,
            move |context| run(context).map_err(JobError::from),
            cx,
        )
    }

    /// Whether a job is running or waiting.
    pub fn is_busy(&self) -> bool {
        self.queue.is_busy()
    }

    /// Adds a job to the task centre and the queue, and starts the queue if it is idle. `run`
    /// reports its own [`JobError`]s, so the undo jobs can report store failures.
    pub(crate) fn push<T: Send + 'static, E: JobFailure>(
        &mut self,
        spec: Spec,
        run: impl FnOnce(&JobContext<'_>) -> Result<T, JobError<E>> + Send + 'static,
        cx: &mut Context<'_, Self>,
    ) -> Task<Result<JobOutcome<T>, JobError<E>>> {
        if self.repository.is_none() {
            return Task::ready(Err(JobError::NotOpen));
        }
        let (result_sender, mut result_receiver) = oneshot::channel();
        let run: ErasedRun = Box::new(move |context| {
            result_sender.send(run(context)).ok();
        });
        let (sender, receiver) = oneshot::channel();
        let complete: Complete = Box::new(move |queued, label| {
            let outcome = match queued {
                Err(Refused::NotOpen) => Err(JobError::NotOpen),
                Err(Refused::Cancelled) => Err(JobError::Cancelled),
                Err(Refused::Record(error)) => Err(JobError::Record(error)),
                Ok(completed) => match result_receiver.try_recv() {
                    Ok(Some(Ok(value))) => Ok(JobOutcome {
                        value,
                        head: completed.head,
                        oplog: completed.oplog,
                        task: completed.task,
                    }),
                    Ok(Some(Err(error))) => Err(error),
                    Ok(None) | Err(oneshot::Canceled) => Err(JobError::Closed),
                },
            };
            let ending = ending(&outcome, label);
            sender.send(outcome).ok();
            ending
        });

        let interrupt = Interrupt::new();
        let cancel = spec.cancellable.then(|| interrupt.clone());
        let now = cx.background_executor().now();
        let repo = self.id;
        let label = spec.label;
        let task = self.services.tasks.update(cx, |tasks, cx| {
            let id = tasks.queued(repo, label.clone(), spec.kind, cancel, now, cx);
            if !spec.beside {
                tasks.mark_writing(id);
            }
            id
        });
        // A destructive job records and settles oplog entries, which only the main lane does.
        let lane = if spec.beside && spec.capture.is_none() {
            Lane::Beside
        } else {
            Lane::Main
        };
        let moves = if spec.kind == JobKind::Network || spec.waits_for_fetch {
            Moves::RemoteRefs
        } else {
            Moves::LocalRefs
        };
        self.queue.lane(lane).pending.push_back(QueuedJob {
            task,
            moves,
            label,
            capture: spec.capture,
            quiet: spec.quiet,
            refresh: spec.refresh,
            retry: spec.retry,
            interrupt,
            run,
            complete,
        });
        self.start_lanes(cx);
        cx.background_spawn(async move { receiver.await.unwrap_or(Err(JobError::Closed)) })
    }

    /// Starts the runner of each lane whose next job may start and that has none.
    fn start_lanes(&mut self, cx: &mut Context<'_, Self>) {
        for lane in [Lane::Main, Lane::Beside] {
            if self.queue.lane(lane).runner.is_some() || !self.queue.may_start(lane) {
                continue;
            }
            self.queue.lane(lane).runner = Some(cx.spawn(async move |this, cx| {
                while let Some(job) = next_job(&this, lane, cx) {
                    run_job(&this, lane, job, cx).await;
                }
            }));
        }
    }
}

/// Takes the next job of `lane` and marks it running, or ends the lane's runner when there is
/// none or it must wait for the other lane (whose next job ending starts this one again).
fn next_job(
    this: &WeakEntity<RepositoryModel>,
    lane: Lane,
    cx: &mut AsyncApp,
) -> Option<QueuedJob> {
    this.update(cx, |model, _| {
        let next = if model.queue.may_start(lane) {
            model.queue.lane(lane).pending.pop_front()
        } else {
            None
        };
        let state = model.queue.lane(lane);
        match &next {
            Some(job) => state.running = Some(job.moves),
            None => state.runner = None,
        }
        next
    })
    .ok()
    .flatten()
}

/// Runs one job of `lane` through the steps in the module docs.
async fn run_job(
    this: &WeakEntity<RepositoryModel>,
    lane: Lane,
    job: QueuedJob,
    cx: &mut AsyncApp,
) {
    let QueuedJob {
        task,
        moves: _,
        label,
        capture,
        quiet,
        refresh,
        retry,
        interrupt,
        run,
        complete,
    } = job;
    let finish = Finish {
        task,
        label: label.clone(),
        quiet,
        retry,
        complete,
    };
    // Only cancellable jobs hand their interrupt to the task centre, so only they get here.
    if interrupt.is_interrupted() {
        end_running(this, lane, cx);
        finish.conclude(this, Err(Refused::Cancelled), cx);
        return;
    }
    let Ok(start) = this.update(cx, |model, cx| {
        let now = cx.background_executor().now();
        model
            .services
            .tasks
            .update(cx, |tasks, cx| tasks.started(task, now, cx));
        model.repository.clone().map(|repository| {
            (
                repository,
                model.services.clone(),
                model.id,
                model.undo.clone(),
            )
        })
    }) else {
        return;
    };
    let Some((repository, services, repo, undo)) = start else {
        end_running(this, lane, cx);
        finish.conclude(this, Err(Refused::NotOpen), cx);
        return;
    };

    // An operation that ended since the last job (in a terminal) completes its held entry
    // first, so this job, an undo included, sees it. Only the main lane touches the oplog.
    if lane == Lane::Main && undo.needs_settle() {
        let (repository, db, undo) = (repository.clone(), services.db.clone(), undo.clone());
        let settled = cx
            .background_spawn(async move { settle(&repository, &db, repo, &undo) })
            .await;
        if let Err(error) = settled {
            tracing::warn!(%error, "couldn't finish the held oplog entry");
        }
    }

    // Record before running; a destructive job never runs unrecorded.
    let recorded = match capture {
        Some(capture) => {
            let (repository, db) = (repository.clone(), services.db.clone());
            let started = cx
                .background_spawn(async move { start_record(&repository, &db, repo, &capture) })
                .await;
            match started {
                Ok(recorded) => Some(recorded),
                Err(error) => {
                    end_running(this, lane, cx);
                    finish.conclude(this, Err(Refused::Record(error)), cx);
                    return;
                }
            }
        }
        None => None,
    };

    let (progress_sender, mut progress) = mpsc::unbounded::<Progress>();
    let tasks = services.tasks.clone();
    let progress_forwarder = cx.spawn(async move |cx| {
        while let Some(report) = progress.next().await {
            tasks.update(cx, |tasks, cx| tasks.progress(task, report, cx));
        }
    });
    let config_changed = {
        let repository = repository.clone();
        cx.background_spawn(async move {
            let report = move |progress: Progress| {
                progress_sender.unbounded_send(progress).ok();
            };
            let before = ConfigStamp::read(repository.layout());
            run(&JobContext {
                repo,
                repository: &repository,
                interrupt: &interrupt,
                progress: &report,
            });
            ConfigStamp::read(repository.layout()) != before
        })
        .await
    };
    progress_forwarder.await;

    let mut oplog = match recorded {
        Some(recorded) => {
            let (repository, db, undo) = (repository.clone(), services.db.clone(), undo.clone());
            let finished = cx
                .background_spawn(
                    async move { finish_record(&repository, &db, repo, &undo, recorded) },
                )
                .await;
            match finished {
                Ok(oplog) => oplog,
                Err(error) => {
                    tracing::warn!(%error, "couldn't finish the oplog entry");
                    this.update(cx, |model, cx| {
                        model.post(
                            NewNotice::warning(format!("{label}: undo isn't available"))
                                .caused_by(&error),
                            cx,
                        );
                    })
                    .ok();
                    None
                }
            }
        }
        None => None,
    };
    // The job that ended a stopped operation reports the operation's entry for Undo.
    if lane == Lane::Main && undo.needs_settle() {
        let (repository, db) = (repository.clone(), services.db.clone());
        let settled = cx
            .background_spawn(async move { settle(&repository, &db, repo, &undo) })
            .await;
        match settled {
            Ok(finished) => oplog = oplog.or(finished),
            Err(error) => {
                tracing::warn!(%error, "couldn't finish the held oplog entry");
                this.update(cx, |model, cx| {
                    model.post(
                        NewNotice::warning(format!("{label}: undo isn't available"))
                            .caused_by(&error),
                        cx,
                    );
                })
                .ok();
            }
        }
    }

    // One refresh covers the job and the watcher events it caused; a job that rewrote the
    // config file (set upstream, add a remote, push with `--set-upstream`, rename or delete a
    // branch with settings) also gets the repository opened again.
    let rewrote_config = if config_changed {
        RefreshScope::from(Invalidation::Config)
    } else {
        RefreshScope::EMPTY
    };
    let waiter = this
        .update(cx, |model, cx| {
            model.queue.lane(lane).running = None;
            // A job of the other lane that waited for this one may start now.
            model.start_lanes(cx);
            let scope = refresh | rewrote_config | model.take_watch_events();
            let number = model.start_read(scope, cx);
            model.refreshed_since(number)
        })
        .ok();
    if let Some(waiter) = waiter {
        waiter.await.ok();
    }
    let head = this
        .update(cx, |model, _| {
            model.snapshot().map(|snapshot| snapshot.head.clone())
        })
        .ok()
        .flatten();
    finish.conclude(this, Ok(Completed { head, oplog, task }), cx);
}

/// Marks `lane` idle after a job that did not run, starts what waited for it, and arms the
/// watcher flush if nothing on the main lane holds watcher events any longer.
fn end_running(this: &WeakEntity<RepositoryModel>, lane: Lane, cx: &mut AsyncApp) {
    this.update(cx, |model, cx| {
        model.queue.lane(lane).running = None;
        model.start_lanes(cx);
        if !model.queue.holds_watch_events() {
            let now = cx.background_executor().now();
            model.arm_flush(now, cx);
        }
    })
    .ok();
}

/// What reporting a finished job needs.
struct Finish {
    task: TaskId,
    label: SharedString,
    quiet: bool,
    retry: Option<Retry>,
    complete: Complete,
}

impl Finish {
    /// Reports the job to its caller, the task centre and, for failures, the notice centre.
    fn conclude(
        self,
        this: &WeakEntity<RepositoryModel>,
        queued: Result<Completed, Refused>,
        cx: &mut AsyncApp,
    ) {
        let Finish {
            task,
            label,
            quiet,
            retry,
            complete,
        } = self;
        let Ending { state, notice } = complete(queued, &label);
        this.update(cx, |model, cx| {
            if let Some(mut notice) = notice.filter(|_| !quiet) {
                if retry.is_some() {
                    notice = notice.action(NoticeAction::Retry(task));
                    let layout = model.repository().map(|repository| repository.layout());
                    if failed_output(&state)
                        .and_then(stale_index_lock)
                        .is_some_and(|lock| {
                            layout.is_some_and(|layout| is_index_lock_of(&lock, layout))
                        })
                    {
                        notice = notice.primary(NoticeAction::Custom(REMOVE_LOCK_AND_RETRY.into()));
                    }
                }
                model.post(notice, cx);
            }
            let now = cx.background_executor().now();
            model
                .services
                .tasks
                .update(cx, |tasks, cx| tasks.finished(task, state, retry, now, cx));
        })
        .ok();
    }
}

/// The primary button of a failed job's notice when git stopped because `index.lock` already
/// exists in the repository's git directory. The app asks first, refuses while a
/// git process still runs in the repository, then removes the lock and runs the job again.
pub const REMOVE_LOCK_AND_RETRY: &str = "Remove lock and retry";

/// The raw output of a failed task, if it has any.
pub fn failed_output(state: &TaskState) -> Option<&str> {
    match state {
        TaskState::Failed {
            output: Some(output),
            ..
        } => Some(output.as_ref()),
        _ => None,
    }
}

/// The `index.lock` git could not create because it already exists, read from git's output
/// (`Unable to create '<absolute path>': File exists.`, the path made absolute by git).
pub fn stale_index_lock(output: &str) -> Option<std::path::PathBuf> {
    const OPENING: &str = "Unable to create '";
    let rest = &output[output.find(OPENING)? + OPENING.len()..];
    let path = std::path::PathBuf::from(&rest[..rest.find("': File exists")?]);
    (path.is_absolute() && path.file_name()? == "index.lock").then_some(path)
}

/// Whether `lock` is the index lock of the repository at `layout` (its own git directory: a
/// linked worktree's index lives in its private one), so nothing else is ever removed.
pub fn is_index_lock_of(lock: &std::path::Path, layout: &RepoLayout) -> bool {
    if lock == layout.git_dir.join("index.lock") {
        return true;
    }
    let canonical = |path: &std::path::Path| std::fs::canonicalize(path).ok();
    let in_git_dir = lock
        .parent()
        .and_then(canonical)
        .is_some_and(|parent| Some(parent) == canonical(&layout.git_dir));
    in_git_dir && lock.file_name().is_some_and(|name| name == "index.lock")
}

/// The task state and notice for a job's outcome.
fn ending<T, E: JobFailure>(
    outcome: &Result<JobOutcome<T>, JobError<E>>,
    label: &SharedString,
) -> Ending {
    match outcome {
        Ok(_) => Ending {
            state: TaskState::Succeeded,
            notice: None,
        },
        Err(JobError::Cancelled) => Ending {
            state: TaskState::Cancelled,
            notice: None,
        },
        // A refusal is a whole sentence for the user. A toast draws only the title, and
        // "Reverting commit failed" would leave out why.
        Err(error) if let Some(reason) = error.refusal() => Ending {
            state: TaskState::Failed {
                message: reason.to_owned().into(),
                output: None,
            },
            notice: Some(NewNotice::warning(reason.to_owned())),
        },
        Err(error) => {
            let title = match error {
                JobError::Record(_) => format!("{label} didn't run"),
                _ => format!("{label} failed"),
            };
            Ending {
                state: TaskState::Failed {
                    message: error.to_string().into(),
                    output: error.output().map(|output| output.to_owned().into()),
                },
                notice: Some(NewNotice::error(title).caused_by(error)),
            }
        }
    }
}

/// What identifies the repository's config files on disk. git rewrites a config file through
/// a lock file and a rename, so every write gives it a new inode (and usually a new size and
/// time): comparing stamps from before and after a job tells whether the job changed the
/// configuration, whatever engine call it made.
#[derive(Debug, PartialEq, Eq)]
struct ConfigStamp([Option<(u64, u64, i64, i64)>; 2]);

impl ConfigStamp {
    /// Stats the shared config file and the worktree's own one. Blocks.
    fn read(layout: &RepoLayout) -> ConfigStamp {
        use std::os::unix::fs::MetadataExt as _;
        let stamp = |path: std::path::PathBuf| {
            std::fs::metadata(path)
                .ok()
                .map(|meta| (meta.ino(), meta.len(), meta.mtime(), meta.mtime_nsec()))
        };
        ConfigStamp([
            stamp(layout.common_dir.join("config")),
            stamp(layout.git_dir.join("config.worktree")),
        ])
    }
}

#[cfg(test)]
mod tests {
    use lycoris_git::Interrupt;

    use super::Moves::{LocalRefs, RemoteRefs};
    use super::{Lane, Moves, QueuedJob, WriteQueue, lane_may_start};
    use crate::{RefreshScope, TaskId};

    #[test]
    fn a_local_write_never_waits_for_a_fetch() {
        assert!(lane_may_start(
            Lane::Main,
            LocalRefs,
            Some(RemoteRefs),
            None
        ));
        assert!(lane_may_start(
            Lane::Main,
            LocalRefs,
            Some(RemoteRefs),
            Some(RemoteRefs)
        ));
    }

    #[test]
    fn a_pull_or_push_and_a_fetch_never_run_together() {
        assert!(!lane_may_start(
            Lane::Main,
            RemoteRefs,
            Some(RemoteRefs),
            None
        ));
        assert!(!lane_may_start(
            Lane::Beside,
            RemoteRefs,
            Some(RemoteRefs),
            None
        ));
        assert!(lane_may_start(
            Lane::Main,
            RemoteRefs,
            None,
            Some(RemoteRefs)
        ));
        assert!(lane_may_start(
            Lane::Beside,
            RemoteRefs,
            Some(LocalRefs),
            Some(LocalRefs)
        ));
    }

    #[test]
    fn a_waiting_pull_or_push_goes_before_the_next_fetch() {
        assert!(!lane_may_start(
            Lane::Beside,
            RemoteRefs,
            None,
            Some(RemoteRefs)
        ));
        assert!(!lane_may_start(
            Lane::Beside,
            RemoteRefs,
            Some(LocalRefs),
            Some(RemoteRefs)
        ));
    }

    fn queued(id: u64, moves: Moves) -> QueuedJob {
        QueuedJob {
            task: TaskId::for_tests(id),
            moves,
            label: "job".into(),
            capture: None,
            quiet: false,
            refresh: RefreshScope::ALL,
            retry: None,
            interrupt: Interrupt::new(),
            run: Box::new(|_| {}),
            complete: Box::new(|_, _| panic!("these tests never run a job")),
        }
    }

    /// A queue whose beside lane runs `fetch` (or nothing) and whose main lane runs `main`
    /// (or nothing) and has `next` at its front.
    fn queue(fetch: bool, main: Option<Moves>, next: Option<Moves>) -> WriteQueue {
        let mut queue = WriteQueue::default();
        queue.beside.running = fetch.then_some(RemoteRefs);
        queue.main.running = main;
        queue
            .main
            .pending
            .extend(next.map(|moves| queued(1, moves)));
        queue
    }

    /// The queue tells the rule what the other lane is running, so a pull, a
    /// push or a remote's removal never starts while a fetch runs ("cannot lock ref").
    #[test]
    fn while_a_fetch_runs_only_local_writes_start_in_the_main_lane() {
        assert!(!queue(true, None, Some(RemoteRefs)).may_start(Lane::Main));
        assert!(queue(true, None, Some(LocalRefs)).may_start(Lane::Main));
        assert!(queue(false, None, Some(RemoteRefs)).may_start(Lane::Main));
    }

    /// Watcher events wait for a job's refresh only while a job of the main lane
    /// (the one that writes the index and the working tree) runs. A fetch running alone,
    /// however long, lets the user's edits refresh the Changes list at once.
    #[test]
    fn only_a_local_job_holds_the_watchers_events() {
        assert!(
            !queue(true, None, None).holds_watch_events(),
            "a fetch alone"
        );
        assert!(
            !queue(true, None, Some(LocalRefs)).holds_watch_events(),
            "a fetch, with a local write waiting"
        );
        assert!(
            !queue(false, None, None).holds_watch_events(),
            "nothing runs"
        );
        assert!(
            queue(false, Some(LocalRefs), None).holds_watch_events(),
            "a commit"
        );
        assert!(
            queue(false, Some(RemoteRefs), None).holds_watch_events(),
            "a pull"
        );
        assert!(
            queue(true, Some(LocalRefs), None).holds_watch_events(),
            "a commit beside a fetch"
        );
    }

    /// A fetch waits while the main lane runs a pull, a push or a remote's
    /// removal, and starts beside a local write.
    #[test]
    fn a_fetch_starts_only_when_the_main_lane_moves_no_remote_refs() {
        let with_fetch = |mut queue: WriteQueue| {
            queue.beside.running = None;
            queue.beside.pending.push_back(queued(2, RemoteRefs));
            queue.may_start(Lane::Beside)
        };
        assert!(!with_fetch(queue(false, Some(RemoteRefs), None)));
        assert!(!with_fetch(queue(false, None, Some(RemoteRefs))));
        assert!(with_fetch(queue(false, Some(LocalRefs), Some(LocalRefs))));
        assert!(with_fetch(queue(false, None, None)));
    }

    /// Across arbitrary sequences of main-lane (local & remote-ref)
    /// and beside-lane (fetch) job arrivals and completions:
    /// - at most one main-lane job runs at once, and at most one fetch runs at once;
    /// - a remote-ref main job never runs concurrently with a fetch;
    /// - `holds_watch_events()` is true iff a main-lane job is running;
    /// - jobs in each lane complete in strict FIFO enqueue order.
    #[test]
    fn write_queue_state_machine_invariants_hold_for_arbitrary_interleavings() {
        use proptest::prelude::*;

        #[derive(Clone, Copy, Debug)]
        enum Op {
            EnqueueMain(Moves),
            EnqueueFetch,
            TryStartMain,
            TryStartFetch,
            FinishMain,
            FinishFetch,
        }

        let op_strategy = prop_oneof![
            Just(Op::EnqueueMain(LocalRefs)),
            Just(Op::EnqueueMain(RemoteRefs)),
            Just(Op::EnqueueFetch),
            Just(Op::TryStartMain),
            Just(Op::TryStartFetch),
            Just(Op::FinishMain),
            Just(Op::FinishFetch),
        ];

        let mut runner =
            proptest::test_runner::TestRunner::new(proptest::test_runner::Config::with_cases(64));
        runner
            .run(&prop::collection::vec(op_strategy, 1..=60), |ops| {
                let mut q = WriteQueue::default();
                let mut next_id = 1u64;
                let mut expected_main_order = Vec::new();
                let mut started_main_order = Vec::new();
                let mut expected_fetch_order = Vec::new();
                let mut started_fetch_order = Vec::new();

                for op in ops {
                    match op {
                        Op::EnqueueMain(moves) => {
                            let id = next_id;
                            next_id += 1;
                            expected_main_order.push(TaskId::for_tests(id));
                            q.main.pending.push_back(queued(id, moves));
                        }
                        Op::EnqueueFetch => {
                            let id = next_id;
                            next_id += 1;
                            expected_fetch_order.push(TaskId::for_tests(id));
                            q.beside.pending.push_back(queued(id, RemoteRefs));
                        }
                        Op::TryStartMain => {
                            if q.may_start(Lane::Main) {
                                prop_assert!(q.main.running.is_none());
                                let job = q.main.pending.pop_front().unwrap();
                                started_main_order.push(job.task);
                                q.main.running = Some(job.moves);
                            }
                        }
                        Op::TryStartFetch => {
                            if q.may_start(Lane::Beside) {
                                prop_assert!(q.beside.running.is_none());
                                let job = q.beside.pending.pop_front().unwrap();
                                started_fetch_order.push(job.task);
                                q.beside.running = Some(job.moves);
                            }
                        }
                        Op::FinishMain => {
                            q.main.running = None;
                        }
                        Op::FinishFetch => {
                            q.beside.running = None;
                        }
                    }

                    // Mutual exclusion: main remote-ref job never runs concurrently with fetch.
                    prop_assert!(
                        !(q.main.running == Some(RemoteRefs) && q.beside.running.is_some()),
                        "remote-ref main job and fetch must never overlap"
                    );
                    // Watch-hold invariant: held iff main lane is running.
                    prop_assert_eq!(q.holds_watch_events(), q.main.running.is_some());
                    // Main lane never admits a second concurrent job.
                    if q.main.running.is_some() {
                        prop_assert!(!q.may_start(Lane::Main));
                    }
                    if q.beside.running.is_some() {
                        prop_assert!(!q.may_start(Lane::Beside));
                    }
                }

                // FIFO order within each lane.
                prop_assert_eq!(
                    &started_main_order[..],
                    &expected_main_order[..started_main_order.len()]
                );
                prop_assert_eq!(
                    &started_fetch_order[..],
                    &expected_fetch_order[..started_fetch_order.len()]
                );
                Ok(())
            })
            .unwrap();
    }
}
