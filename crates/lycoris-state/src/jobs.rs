//! Jobs: every mutating git operation, as the write queue runs it.
//!
//! A [`Job`] wraps one engine call (`repo.commit(..)`, `repo.fetch(..)`, ...) with what the
//! queue needs around it: whether it is a local write or a network operation, the sentence the
//! task centre shows, and, for operations that can lose work, the oplog capture to record
//! before it runs. [`RepositoryModel::enqueue`](crate::RepositoryModel::enqueue) runs it.
//!
//! The engine's error type comes back typed in [`JobError::Failed`], so the UI can tell a
//! branch that is checked out from a failing git:
//!
//! ```no_run
//! use gpui::{Context, Task};
//! use lycoris_git::{CaptureScope, DeleteOutcome, OpKind, RefError};
//! use lycoris_state::{Job, JobError, JobOutcome, RepositoryModel};
//!
//! fn delete_branch(
//!     model: &mut RepositoryModel,
//!     name: String,
//!     cx: &mut Context<'_, RepositoryModel>,
//! ) -> Task<Result<JobOutcome<DeleteOutcome>, JobError<RefError>>> {
//!     let scope = CaptureScope::new().with_branch(name.clone());
//!     let job = Job::local(format!("Deleting {name}"), move |job| {
//!         job.repository().delete_branch(&name, lycoris_git::Unmerged::Refuse)
//!     })
//!     .destructive(OpKind::BranchDelete, scope);
//!     model.enqueue(job, cx)
//! }
//! ```

use std::sync::Arc;
use std::time::Instant;

use gpui::SharedString;
use lycoris_git::{
    CaptureScope, GitError, Head, Interrupt, OpKind, OplogDecodeError, PlanError, Progress,
    RefError, Repository,
};
use lycoris_store::{OplogId, StoreError};

use crate::{RefreshScope, TaskId};

/// What the refresh after a job reads unless the job says otherwise ([`Job::refreshes`]).
pub(crate) const DEFAULT_REFRESH: RefreshScope = RefreshScope::ALL.without(RefreshScope::CONFIG);

/// Local write or network operation: decides cancellation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum JobKind {
    /// A local write (stage, commit, checkout, rebase, ...): never cancelled halfway.
    Local,
    /// A network operation (fetch, pull, push): cancellable from the task centre.
    Network,
}

/// An engine error a job can fail with: [`GitError`], or an operation's own error type that
/// wraps it ([`RefError`], [`PlanError`]).
pub trait JobFailure: std::error::Error + Send + Sync + 'static {
    /// The git failure underneath, if this is one: it tells a cancelled job from a failed one
    /// and carries git's output for "Show output".
    fn git_error(&self) -> Option<&GitError>;
}

impl JobFailure for GitError {
    fn git_error(&self) -> Option<&GitError> {
        Some(self)
    }
}

impl JobFailure for RefError {
    fn git_error(&self) -> Option<&GitError> {
        match self {
            RefError::Git(error) => Some(error),
            _ => None,
        }
    }
}

impl JobFailure for PlanError {
    fn git_error(&self) -> Option<&GitError> {
        match self {
            PlanError::Git(error) => Some(error),
            _ => None,
        }
    }
}

/// The engine call a job makes. `Fn`, not `FnOnce`, so a failed job can be retried from the
/// task centre.
type Run<T, E> = Arc<dyn Fn(&JobContext<'_>) -> Result<T, E> + Send + Sync>;

/// One mutating git operation for a repository's write queue. `T` is the engine's outcome
/// (`CommitOutcome`, `PushOutcome`, ...), handed back in [`JobOutcome::value`]; `E` is the
/// engine's error type, handed back in [`JobError::Failed`].
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent choices, each set by its own method"
)]
pub struct Job<T = (), E = GitError> {
    /// Local write or network operation.
    pub kind: JobKind,
    /// What the job does, as the task centre shows it ("Committing", "Fetching origin").
    pub label: SharedString,
    pub(crate) capture: Option<Capture>,
    pub(crate) quiet: bool,
    pub(crate) refresh: RefreshScope,
    pub(crate) beside: bool,
    pub(crate) waits_for_fetch: bool,
    pub(crate) cancellable: bool,
    pub(crate) run: Run<T, E>,
}

/// What a destructive job records before it runs.
#[derive(Clone, Debug)]
pub(crate) struct Capture {
    pub(crate) kind: OpKind,
    pub(crate) scope: CaptureScope,
    /// For a stage action ([`Job::staging`]): when the user made it.
    pub(crate) staged_at: Option<Instant>,
}

impl<T, E> Job<T, E> {
    /// A local write.
    pub fn local(
        label: impl Into<SharedString>,
        run: impl Fn(&JobContext<'_>) -> Result<T, E> + Send + Sync + 'static,
    ) -> Job<T, E> {
        Job::new(JobKind::Local, label.into(), Arc::new(run))
    }

    /// A network operation; it should pass [`JobContext::interrupt`] to the engine so the task
    /// centre can cancel it.
    pub fn network(
        label: impl Into<SharedString>,
        run: impl Fn(&JobContext<'_>) -> Result<T, E> + Send + Sync + 'static,
    ) -> Job<T, E> {
        Job::new(JobKind::Network, label.into(), Arc::new(run))
    }

    fn new(kind: JobKind, label: SharedString, run: Run<T, E>) -> Job<T, E> {
        Job {
            kind,
            label,
            capture: None,
            quiet: false,
            refresh: DEFAULT_REFRESH,
            beside: false,
            waits_for_fetch: false,
            cancellable: kind == JobKind::Network,
            run,
        }
    }

    /// Marks the job as able to lose work: the queue records an oplog entry of `kind` covering
    /// `scope` before it runs and refuses to run it when recording fails. The
    /// outcome then carries the entry for Undo.
    #[must_use]
    pub fn destructive(mut self, kind: OpKind, scope: CaptureScope) -> Job<T, E> {
        self.capture = Some(Capture {
            kind,
            scope,
            staged_at: None,
        });
        self
    }

    /// Marks the job as a stage action the user made at `at` (the executor's clock, so that
    /// tests can move it): staging or unstaging files, hunks or lines. The queue records it
    /// as an [`OpKind::Stage`] entry, so `Ctrl+Z` takes it back, without holding
    /// it up: the index is read into memory before the job and compared after it, nothing is
    /// stored before it runs, and when recording fails the job still runs, without an entry.
    /// Stage actions on the same paths made within
    /// [`STAGE_FOLD_WINDOW`](crate::STAGE_FOLD_WINDOW) of each other become one entry.
    #[must_use]
    pub fn staging(mut self, at: Instant) -> Job<T, E> {
        self.capture = Some(Capture {
            kind: OpKind::Stage,
            scope: CaptureScope::new(),
            staged_at: Some(at),
        });
        self
    }

    /// Keeps failures out of the notice centre; the caller handles them (background auto-fetch
    /// fails silently).
    #[must_use]
    pub fn quiet(mut self) -> Job<T, E> {
        self.quiet = true;
        self
    }

    /// Names the parts of the snapshot this job can change; the refresh after it reads only
    /// those, plus what the file watcher reported while it ran and, when the job rewrote the
    /// config file, the configuration, the remotes and the branches. Without it a job
    /// refreshes everything but the configuration.
    ///
    /// A fetch or a push moves refs and nothing else ([`RefreshScope::REFS`]), so the working
    /// tree is not read again after one and the status, with every diff keyed on it, stays
    /// as it was.
    #[must_use]
    pub fn refreshes(mut self, scope: RefreshScope) -> Job<T, E> {
        self.refresh = scope;
        self
    }

    /// Runs the job beside the repository's local writes rather than in line with them: for a
    /// job that only fetches (it moves remote-tracking refs and the tags it brings and adds
    /// objects, none of which a local write reads or writes). Staging and committing then
    /// never wait for it. It still waits for a pull or push of the repository, and they for
    /// it, since they move the same refs. Ignored for a destructive job.
    #[must_use]
    pub fn beside_writes(mut self) -> Job<T, E> {
        self.beside = true;
        self
    }

    /// Never runs beside a fetch: for a local job that changes the remotes or their
    /// remote-tracking refs (removing a remote, which deletes `refs/remotes/<name>/*`). It
    /// waits for a running fetch, and a fetch waits for it, as for a pull or push; otherwise
    /// the fetch could write tracking refs of a remote that is gone by the time it ends.
    #[must_use]
    pub fn waits_for_fetch(mut self) -> Job<T, E> {
        self.waits_for_fetch = true;
        self
    }

    /// Lets the user cancel this local job from the task centre, as every network job can be.
    ///
    /// Only for a job that can be stopped anywhere without leaving the repository between two
    /// states. Its engine call takes [`JobContext::interrupt`] and, when that is set, either
    /// puts everything back and fails as cancelled, or finds that it was already done and
    /// reports so. A commit is one; a merge, a rebase, a checkout or a reset, which rewrite
    /// files as they go, are not.
    #[must_use]
    pub fn cancellable(mut self) -> Job<T, E> {
        self.cancellable = true;
        self
    }

    /// The same job again, for a retry.
    pub(crate) fn duplicate(&self) -> Job<T, E> {
        Job {
            kind: self.kind,
            label: self.label.clone(),
            capture: self.capture.clone(),
            quiet: self.quiet,
            refresh: self.refresh,
            beside: self.beside,
            waits_for_fetch: self.waits_for_fetch,
            cancellable: self.cancellable,
            run: Arc::clone(&self.run),
        }
    }
}

impl<T, E> std::fmt::Debug for Job<T, E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Job")
            .field("kind", &self.kind)
            .field("label", &self.label)
            .field("capture", &self.capture)
            .field("quiet", &self.quiet)
            .field("refresh", &self.refresh)
            .field("beside", &self.beside)
            .field("waits_for_fetch", &self.waits_for_fetch)
            .field("cancellable", &self.cancellable)
            .finish_non_exhaustive()
    }
}

/// What a running job can use. Lives on the background thread that runs the job.
pub struct JobContext<'a> {
    pub(crate) repo: lycoris_store::RepoId,
    pub(crate) repository: &'a Repository,
    pub(crate) interrupt: &'a Interrupt,
    pub(crate) progress: &'a (dyn Fn(Progress) + Sync),
}

impl JobContext<'_> {
    /// The id of the repository in the app's list (network jobs narrow their git
    /// credentials to the account bound to it).
    pub fn repo_id(&self) -> lycoris_store::RepoId {
        self.repo
    }

    /// The repository to operate on.
    pub fn repository(&self) -> &Repository {
        self.repository
    }

    /// Set when the user cancels the job from the task centre (a network job, or one marked
    /// [`Job::cancellable`]); pass it to the engine.
    pub fn interrupt(&self) -> &Interrupt {
        self.interrupt
    }

    /// Reports progress to the task centre (and the button that started the job).
    pub fn report(&self, progress: Progress) {
        (self.progress)(progress);
    }
}

impl std::fmt::Debug for JobContext<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JobContext")
            .field("work_dir", &self.repository.work_dir())
            .finish_non_exhaustive()
    }
}

/// A job that ran to the end. Expected states (conflicts, a rejected push, a failing hook) are
/// in `value`, as the engine's outcome enum.
#[derive(Clone, Debug, PartialEq)]
pub struct JobOutcome<T = ()> {
    /// What the engine returned.
    pub value: T,
    /// `HEAD` after the job, from the refresh that followed it.
    pub head: Option<Head>,
    /// The oplog entry recorded for a destructive job, for Undo.
    pub oplog: Option<OplogId>,
    /// The job's task in the task centre.
    pub task: TaskId,
}

/// Why a job did not produce an outcome. `E` is the engine call's error type.
#[derive(Debug, thiserror::Error)]
pub enum JobError<E = GitError> {
    /// The engine call failed.
    #[error(transparent)]
    Failed(E),
    /// The oplog entry could not be recorded, so the destructive job did not run.
    #[error("couldn't record the operation for undo, so it did not run")]
    Record(#[source] RecordError),
    /// The user cancelled the job.
    #[error("cancelled")]
    Cancelled,
    /// The repository is missing, untrusted or failed to open.
    #[error("the repository isn't open")]
    NotOpen,
    /// The repository was closed before the job finished.
    #[error("the repository was closed")]
    Closed,
}

impl<E: JobFailure> JobError<E> {
    /// git's raw output behind "Show output", when git failed.
    pub fn output(&self) -> Option<&str> {
        match self {
            JobError::Failed(error) => match error.git_error() {
                Some(GitError::Failed { stderr, .. }) => Some(stderr),
                _ => None,
            },
            _ => None,
        }
    }

    /// The sentence for the user when the engine refused the job ([`GitError::Refused`]):
    /// what was refused and why.
    pub fn refusal(&self) -> Option<&str> {
        match self {
            JobError::Failed(error) => match error.git_error() {
                Some(GitError::Refused { reason }) => Some(reason),
                _ => None,
            },
            _ => None,
        }
    }
}

/// An engine failure; a cancelled git becomes [`JobError::Cancelled`].
impl<E: JobFailure> From<E> for JobError<E> {
    fn from(error: E) -> JobError<E> {
        match error.git_error() {
            Some(GitError::Cancelled { .. }) => JobError::Cancelled,
            _ => JobError::Failed(error),
        }
    }
}

/// Why an oplog entry could not be recorded or finished.
#[derive(Debug, thiserror::Error)]
pub enum RecordError {
    /// Capturing refs or snapshotting content failed.
    #[error("couldn't capture the repository state")]
    Git(#[source] GitError),
    /// Writing the entry to the app database failed.
    #[error("couldn't write the undo history")]
    Store(#[source] StoreError),
    /// A stored entry could not be read back (written by a newer version).
    #[error("couldn't read the undo history")]
    Decode(#[source] OplogDecodeError),
    /// The entry was deleted while its operation ran (its repository was removed).
    #[error("the undo entry was removed while the operation ran")]
    Vanished,
    /// A restore stopped part-way and a step already taken could not be put back (the
    /// repository changed from outside between two steps); the reason is git's.
    #[error("couldn't put back a step of the restore: {0}")]
    PutBack(String),
}
