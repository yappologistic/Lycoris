//! The task centre: every job the write queues run, queued, running and recently
//! finished, with progress, cancel and retry.
//!
//! The status bar shows the running tasks; the task popover lists the rest. Write queues
//! report to it as jobs move through their life; the app only reads it and asks it to cancel or
//! retry.
//!
//! Work that runs outside any repository's queue (a clone, whose repository does not exist
//! yet) reports as an *external* task: [`TaskCenter::start_external`] adds it running,
//! [`TaskCenter::external_progress`] and [`TaskCenter::finish_external`] move it along, and
//! [`TaskCenter::cancel`] stops it like any other. Its [`TaskEntry::repo`] is
//! [`TaskScope::App`].
//!
//! # Threading
//!
//! A GPUI entity, updated on the UI thread. Progress arrives from the job's background thread
//! through the queue, which applies it here.

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::Instant;

use gpui::{App, Context, SharedString};
use lycoris_git::{Interrupt, Progress};
use lycoris_store::RepoId;

use crate::JobKind;

/// How many finished tasks the centre remembers.
pub const FINISHED_KEPT: usize = 50;

/// Identifies a task (one run of one job). Never reused within a run of the app.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TaskId(u64);

#[cfg(test)]
impl TaskId {
    /// An id for unit tests that build queue entries without a task centre.
    pub(crate) fn for_tests(id: u64) -> TaskId {
        TaskId(id)
    }
}

/// What a task belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TaskScope {
    /// A job of this repository's write queue.
    Repository(RepoId),
    /// Work outside any repository, such as a clone.
    App,
}

/// `task.repo == repo` asks whether a task is that repository's.
impl PartialEq<RepoId> for TaskScope {
    fn eq(&self, other: &RepoId) -> bool {
        *self == TaskScope::Repository(*other)
    }
}

/// Where a task is in its life.
#[derive(Clone, Debug, PartialEq)]
pub enum TaskState {
    /// Waiting behind other jobs of the same repository.
    Queued,
    /// Running; `progress` is the latest report, if the job reports any.
    Running {
        /// The latest progress line git printed.
        progress: Option<Progress>,
    },
    /// Finished well.
    Succeeded,
    /// Failed; the message is the plain-words error and `output` git's raw output.
    Failed {
        /// What went wrong.
        message: SharedString,
        /// The raw output behind "Show output", when there is any.
        output: Option<SharedString>,
    },
    /// Cancelled before or while it ran.
    Cancelled,
}

impl From<RepoId> for TaskScope {
    fn from(repo: RepoId) -> Self {
        TaskScope::Repository(repo)
    }
}

impl TaskState {
    /// Whether the task has ended.
    pub fn is_finished(&self) -> bool {
        matches!(
            self,
            TaskState::Succeeded | TaskState::Failed { .. } | TaskState::Cancelled
        )
    }
}

/// One task as the task centre shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct TaskEntry {
    /// Its id.
    pub id: TaskId,
    /// The repository it runs in, or [`TaskScope::App`] for work outside one.
    pub repo: TaskScope,
    /// What it does, as a sentence fragment ("Fetching origin").
    pub label: SharedString,
    /// Local write or network operation.
    pub kind: JobKind,
    /// Where it is in its life.
    pub state: TaskState,
    /// The last lines it printed, for a task that shows them while it runs
    /// ([`TaskCenter::external_output`]).
    pub output: Option<SharedString>,
    /// When it was queued.
    pub queued_at: Instant,
    /// When it started running.
    pub started_at: Option<Instant>,
    /// When it ended.
    pub finished_at: Option<Instant>,
}

/// Runs a finished task again: a write-queue job enqueues itself on its repository again
/// (nothing when the repository is gone); an external task starts its work again.
pub type Retry = Box<dyn FnOnce(&mut App)>;

/// The app's task list. One entity per app, shared by every repository's write queue.
#[derive(Default)]
pub struct TaskCenter {
    next_id: u64,
    /// Unfinished tasks in queue order, then finished ones, newest first.
    tasks: VecDeque<TaskEntry>,
    /// How to stop each running or queued network task.
    cancels: HashMap<TaskId, Interrupt>,
    /// How to run each finished task again.
    retries: HashMap<TaskId, Retry>,
    /// The unfinished tasks that quitting must not cut off ([`TaskCenter::hold_quit`]).
    hold_quit: HashSet<TaskId>,
}

impl std::fmt::Debug for TaskCenter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TaskCenter")
            .field("tasks", &self.tasks)
            .finish_non_exhaustive()
    }
}

impl TaskCenter {
    /// An empty task centre. Create it once with `cx.new(|_| TaskCenter::new())`.
    pub fn new() -> TaskCenter {
        TaskCenter::default()
    }

    /// Every remembered task: unfinished ones in the order they run, then finished ones,
    /// newest first.
    pub fn tasks(&self) -> impl Iterator<Item = &TaskEntry> {
        self.tasks.iter()
    }

    /// The tasks running right now, for the status-bar indicator.
    pub fn running(&self) -> impl Iterator<Item = &TaskEntry> {
        self.tasks
            .iter()
            .filter(|task| matches!(task.state, TaskState::Running { .. }))
    }

    /// One task.
    pub fn get(&self, id: TaskId) -> Option<&TaskEntry> {
        self.tasks.iter().find(|task| task.id == id)
    }

    /// Whether the task can be cancelled now: an unfinished network task, or a local one that
    /// can be stopped without leaving anything half done ([`Job::cancellable`](crate::Job)).
    pub fn can_cancel(&self, id: TaskId) -> bool {
        self.cancels.contains_key(&id)
    }

    /// Asks a task to stop: git receives SIGTERM (a commit SIGINT first), then SIGKILL. Returns
    /// whether the task was cancellable. The task ends as [`TaskState::Cancelled`] when its
    /// job returns.
    pub fn cancel(&mut self, id: TaskId) -> bool {
        match self.cancels.get(&id) {
            Some(interrupt) => {
                interrupt.interrupt();
                true
            }
            None => false,
        }
    }

    /// Whether the task can run again: it failed or was cancelled and was not retried yet.
    /// Retrying a task whose repository was closed or removed since does nothing.
    pub fn can_retry(&self, id: TaskId) -> bool {
        self.retries.contains_key(&id)
    }

    /// Runs a failed or cancelled task again, as a new task queued on its repository. Returns
    /// whether it could; each finished task can be retried once.
    pub fn retry(&mut self, id: TaskId, cx: &mut Context<'_, Self>) -> bool {
        let Some(retry) = self.retries.remove(&id) else {
            return false;
        };
        // The retry enqueues on the repository model, which reports back to this entity, so it
        // runs after this update ends.
        cx.defer(move |cx| retry(cx));
        true
    }

    /// Marks an unfinished task as one that quitting must not cut off: stopped half way it
    /// would leave something half done. Every job of a repository's write queue is one, except
    /// those that run beside it (a fetch); work outside the queues says so itself.
    pub fn hold_quit(&mut self, id: TaskId) {
        if self.get(id).is_some_and(|task| !task.state.is_finished()) {
            self.hold_quit.insert(id);
        }
    }

    /// The unfinished tasks marked with [`TaskCenter::hold_quit`], in queue order.
    pub fn holding_quit(&self) -> impl Iterator<Item = &TaskEntry> {
        self.tasks
            .iter()
            .take_while(|task| !task.state.is_finished())
            .filter(|task| self.hold_quit.contains(&task.id))
    }

    /// Adds a running task for work outside any repository's write queue and returns its id.
    /// `cancel` is how [`TaskCenter::cancel`] stops it; without one it cannot be cancelled.
    pub fn start_external(
        &mut self,
        label: SharedString,
        kind: JobKind,
        cancel: Option<Interrupt>,
        cx: &mut Context<'_, Self>,
    ) -> TaskId {
        let now = Instant::now();
        let id = self.queued(TaskScope::App, label, kind, cancel, now, cx);
        self.started(id, now, cx);
        id
    }

    /// Records the latest progress of a running external task.
    pub fn external_progress(
        &mut self,
        id: TaskId,
        progress: Progress,
        cx: &mut Context<'_, Self>,
    ) {
        self.progress(id, progress, cx);
    }

    /// Replaces what a running external task shows of its output. It stays with the task after
    /// it ends.
    pub fn external_output(
        &mut self,
        id: TaskId,
        output: SharedString,
        cx: &mut Context<'_, Self>,
    ) {
        if let Some(task) = self.task_mut(id)
            && !task.state.is_finished()
            && task.output.as_ref() != Some(&output)
        {
            task.output = Some(output);
            cx.notify();
        }
    }

    /// Ends an external task with a final `state`. A failed or cancelled one keeps `retry`.
    pub fn finish_external(
        &mut self,
        id: TaskId,
        state: TaskState,
        retry: Option<Retry>,
        cx: &mut Context<'_, Self>,
    ) {
        self.finished(id, state, retry, Instant::now(), cx);
    }

    /// Adds a queued task and returns its id.
    pub(crate) fn queued(
        &mut self,
        repo: impl Into<TaskScope>,
        label: SharedString,
        kind: JobKind,
        cancel: Option<Interrupt>,
        now: Instant,
        cx: &mut Context<'_, Self>,
    ) -> TaskId {
        let repo = repo.into();
        self.next_id += 1;
        let id = TaskId(self.next_id);
        let unfinished = self
            .tasks
            .iter()
            .take_while(|task| !task.state.is_finished())
            .count();
        self.tasks.insert(
            unfinished,
            TaskEntry {
                id,
                repo,
                label,
                kind,
                state: TaskState::Queued,
                output: None,
                queued_at: now,
                started_at: None,
                finished_at: None,
            },
        );
        if let Some(interrupt) = cancel {
            self.cancels.insert(id, interrupt);
        }
        cx.notify();
        id
    }

    /// Marks a task as running.
    pub(crate) fn started(&mut self, id: TaskId, now: Instant, cx: &mut Context<'_, Self>) {
        if let Some(task) = self.task_mut(id) {
            task.state = TaskState::Running { progress: None };
            task.started_at = Some(now);
            cx.notify();
        }
    }

    /// Records the latest progress of a running task.
    pub(crate) fn progress(&mut self, id: TaskId, progress: Progress, cx: &mut Context<'_, Self>) {
        if let Some(task) = self.task_mut(id)
            && let TaskState::Running { progress: latest } = &mut task.state
        {
            *latest = Some(progress);
            cx.notify();
        }
    }

    /// Ends a task, moving it to the front of the finished ones. A failed or cancelled task
    /// keeps `retry` so it can run again.
    pub(crate) fn finished(
        &mut self,
        id: TaskId,
        state: TaskState,
        retry: Option<Retry>,
        now: Instant,
        cx: &mut Context<'_, Self>,
    ) {
        debug_assert!(state.is_finished(), "a task finishes with a final state");
        self.cancels.remove(&id);
        self.hold_quit.remove(&id);
        let Some(index) = self.tasks.iter().position(|task| task.id == id) else {
            return;
        };
        let Some(mut task) = self.tasks.remove(index) else {
            return;
        };
        let can_retry = matches!(state, TaskState::Failed { .. } | TaskState::Cancelled);
        task.state = state;
        task.finished_at = Some(now);
        let unfinished = self
            .tasks
            .iter()
            .take_while(|task| !task.state.is_finished())
            .count();
        self.tasks.insert(unfinished, task);
        if let Some(retry) = retry.filter(|_| can_retry) {
            self.retries.insert(id, retry);
        }
        while self.tasks.len() - unfinished > FINISHED_KEPT {
            if let Some(dropped) = self.tasks.pop_back() {
                self.retries.remove(&dropped.id);
            }
        }
        cx.notify();
    }

    fn task_mut(&mut self, id: TaskId) -> Option<&mut TaskEntry> {
        self.tasks.iter_mut().find(|task| task.id == id)
    }
}
