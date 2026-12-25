//! [`SyncController`]: fetch, pull and push for the active repository, what is running, when
//! each repository was last fetched, and auto-fetch.
//!
//! One controller exists per app (a GPUI global). The sync button, the status-bar items and
//! the `sync::*` actions all go through it, so a push started from the keyboard shows its
//! progress on the button that would have started it.
//!
//! # Jobs
//!
//! Every operation is a network job ([`git_jobs::network_job`]) on the repository's write
//! queue. The job's task-centre entry is remembered so the button can show git's progress and
//! cancel it. Failures are posted by the queue; this module shows only expected outcomes: a
//! refused push becomes a banner ([`super::rejection`]), a pull that diverged asks how to
//! join the branches (the button's popover), and a pull that stopped or would overwrite local
//! changes goes to the operations feature's report.
//!
//! # Auto-fetch
//!
//! The active repository is fetched quietly every `behaviour.auto_fetch_minutes` (0 turns it
//! off) and when the window gains focus, but never more than once a minute, never while
//! GitHub is unreachable, and never on top of another operation in that repository. The
//! interval counts from the last attempt, whatever started it, so a focus fetch postpones the
//! next periodic one instead of doubling it. A quiet fetch that fails only marks the button
//! with a dot; nothing pops up.
//!
//! Background fetching is held while the desktop's power saver is on
//! (`behaviour.pause_fetch_on_power_saver`, on by default; the status bar then says
//! "Auto-fetch paused (power saver)") and while the app runs without a window. Held means
//! the periodic loop does not exist: no timer wakes the app. Fetching by hand still works.
//!
//! # Not stacking
//!
//! Pressing a sync key twice runs the operation once: an operation of the same kind already
//! running in the repository (any fetch for a fetch, any push for a push) makes the second
//! request a no-op. Different kinds queue behind each other on the write queue, except behind
//! a quiet auto-fetch: a pull or push the user starts stops it first, so it never waits for a
//! fetch it did not ask for (a pull fetches anyway, a push needs nothing from it, and the next
//! auto-fetch catches up). Removing a remote stops it the same way
//! (`SyncController::stop_background_fetch`).
//!
//! # After the network
//!
//! A fetch or a push moves refs only, so its job refreshes the branches and tags, not the
//! working tree ([`Job::refreshes`]): the counts on the button are current when the job
//! reports, and the Changes list and its diffs stay as they were. A pull refreshes
//! everything.
//!
//! # Clock
//!
//! Fetch times are read from the GPUI executor's clock so tests can move time with
//! `advance_clock`. A repository's first fetch time this run comes from the age of its
//! `FETCH_HEAD` file, which any fetch (also from the command line) writes.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use bstr::{BStr, BString, ByteSlice as _};
use gpui::{
    App, AppContext as _, AsyncApp, Context, Entity, Global, SharedString, Subscription, Task,
    WeakEntity,
};
use lycoris_git::{
    CaptureScope, FetchOutcome, FetchRequest, GitError, IntegrationOutcome, Oid, OpKind, Operation,
    Progress, PullMode, PullOutcome, PullRequest, PushOutcome, PushPlan, PushRequest,
    RefUpdateKind, RejectReason, UnintegratedCommit, UpstreamState,
};
use lycoris_state::{
    Connectivity, GitAccess, Job, JobError, JobOutcome, NewNotice, NoticeAction, Placement,
    RefreshScope, RepoSnapshot, RepositoryModel, TaskId, TaskState, Workspace, WorkspaceEvent,
};
use lycoris_store::RepoId;

use super::rejection;
use super::verb::{SyncVerb, current_branch, default_remote, remote_of};
use crate::navigation::in_main_window;
use crate::power_saver::PowerSaver;
use crate::{AppState, git_jobs};

/// The shortest gap between two fetches started by window focus.
pub(crate) const FOCUS_FETCH_GAP: Duration = Duration::from_secs(60);

/// How long an automatic fetch may run before it gives up: well past a large first fetch on
/// a slow link, and well short of the next automatic one.
pub(crate) const AUTO_FETCH_LIMIT: Duration = Duration::from_mins(5);

/// A sync operation, as the button names it while it runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncOp {
    /// `git fetch`; `background` for auto-fetch, which reports nothing.
    Fetch {
        /// Started by auto-fetch.
        background: bool,
    },
    /// `git pull`.
    Pull,
    /// `git push` of the current branch.
    Push,
    /// `git push --set-upstream` of a branch without upstream.
    Publish,
    /// `git push --force-with-lease`.
    ForcePush,
}

impl SyncOp {
    /// The button text while the operation runs.
    pub fn working_label(self) -> &'static str {
        match self {
            SyncOp::Fetch { .. } => "Fetching…",
            SyncOp::Pull => "Pulling…",
            SyncOp::Push => "Pushing…",
            SyncOp::Publish => "Publishing…",
            SyncOp::ForcePush => "Force pushing…",
        }
    }

    /// The task-centre label.
    fn job_label(self, branch: &str, remote: &str) -> String {
        match self {
            SyncOp::Fetch { .. } => "Fetching".to_owned(),
            SyncOp::Pull => format!("Pulling {branch}"),
            SyncOp::Push => format!("Pushing {branch} to {remote}"),
            SyncOp::Publish => format!("Publishing {branch} to {remote}"),
            SyncOp::ForcePush => format!("Force pushing {branch} to {remote}"),
        }
    }
}

/// An operation in flight.
struct Running {
    id: u64,
    repo: RepoId,
    op: SyncOp,
    /// Its task-centre entry, for progress and cancel.
    task: Option<TaskId>,
    _work: Task<()>,
}

/// What a running operation looks like on the button.
#[derive(Clone, Debug, PartialEq)]
pub struct RunningState {
    /// The operation.
    pub op: SyncOp,
    /// git's latest progress report.
    pub progress: Option<Progress>,
    /// Whether the task centre can stop it.
    pub cancellable: bool,
}

/// The repository an operation runs in, with what the job needs, all taken on the UI thread.
struct Target {
    model: Entity<RepositoryModel>,
    repo: RepoId,
    snapshot: Arc<RepoSnapshot>,
    access: GitAccess,
    runtime: Option<PathBuf>,
}

/// Runs and tracks sync operations. See the module docs.
pub struct SyncController {
    workspace: Entity<Workspace>,
    running: Vec<Running>,
    next_id: u64,
    /// When each repository was last fetched successfully, by the executor's clock: the
    /// status bar's "Fetched 4 minutes ago".
    fetched: HashMap<RepoId, Instant>,
    /// When a fetch (or pull) of each repository last ended, failed or not: auto-fetch counts
    /// its gaps from here, so a failing remote is not retried more often than a working one.
    attempted: HashMap<RepoId, Instant>,
    /// The repositories whose last fetch failed, with the reason (a dot on the button).
    failed: HashMap<RepoId, SharedString>,
    /// Per repository, the branch whose pull stopped because it and its upstream diverged,
    /// waiting for a choice. It waits while another repository is on screen.
    diverged: HashMap<RepoId, String>,
    /// Per repository, the remote-tracking ref (`refs/remotes/origin/topic`) whose lease a
    /// force push found stale. Its refusal banner asks for a fetch, so a fetch that moves
    /// this ref answers it and clears the banner.
    stale_leases: HashMap<RepoId, BString>,
    auto_fetch: Option<Task<()>>,
    /// Whether a main window is open. Without one (the app keeps running in the background)
    /// nothing is fetched in the background.
    window_open: bool,
    /// The `FETCH_HEAD` read for the active repository (latest wins).
    seed: Option<Task<()>>,
    /// The read of where a push goes ([`lycoris_git::Repository::push_plan`]) before it starts
    /// or asks, for each repository (its latest wins).
    planning: HashMap<RepoId, Task<()>>,
    _subscriptions: Vec<Subscription>,
}

/// What holds background fetching (see [`SyncController::auto_fetch_pause`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutoFetchPause {
    /// The desktop's power saver is on.
    PowerSaver,
    /// No window is open: the app runs in the background.
    NoWindow,
}

/// Holds the app's controller.
struct GlobalController(Entity<SyncController>);

impl Global for GlobalController {}

impl std::fmt::Debug for SyncController {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SyncController")
            .field("running", &self.running.len())
            .finish_non_exhaustive()
    }
}

impl SyncController {
    /// Creates the app's controller and starts auto-fetch. Called once from `sync::init`.
    pub(crate) fn install(cx: &mut App) {
        let controller = cx.new(SyncController::new);
        cx.set_global(GlobalController(controller));
    }

    /// The app's controller, once installed.
    pub fn global(cx: &App) -> Option<Entity<SyncController>> {
        cx.try_global::<GlobalController>()
            .map(|global| global.0.clone())
    }

    fn new(cx: &mut Context<'_, Self>) -> Self {
        let state = AppState::global(cx);
        let workspace = state.workspace.clone();
        let settings = state.settings.clone();
        let subscriptions = vec![
            cx.subscribe(&workspace, |this, _, event, cx| match event {
                WorkspaceEvent::ActiveChanged => {
                    this.seed_last_fetch(cx);
                    cx.notify();
                }
                WorkspaceEvent::Focused => this.window_focused(cx),
                WorkspaceEvent::RepositoriesChanged => {}
            }),
            cx.observe(&settings, |this, _, cx| this.refresh_auto_fetch(cx)),
        ];
        let mut controller = Self {
            workspace,
            running: Vec::new(),
            next_id: 0,
            fetched: HashMap::new(),
            attempted: HashMap::new(),
            failed: HashMap::new(),
            diverged: HashMap::new(),
            stale_leases: HashMap::new(),
            auto_fetch: None,
            window_open: true,
            seed: None,
            planning: HashMap::new(),
            _subscriptions: subscriptions,
        };
        let minutes = settings.read(cx).settings().behaviour.auto_fetch_minutes;
        controller.schedule_auto_fetch(minutes, cx);
        controller.seed_last_fetch(cx);
        controller
    }

    // ---------------------------------------------------------------------------------
    // What the views read
    // ---------------------------------------------------------------------------------

    /// The active repository's model.
    pub(crate) fn active_model(&self, cx: &App) -> Option<Entity<RepositoryModel>> {
        self.workspace.read(cx).active(cx).cloned()
    }

    /// The operation running in the active repository, newest first, with its progress.
    pub fn running(&self, cx: &App) -> Option<RunningState> {
        let repo = self.active_model(cx)?.read(cx).id;
        let running = self.running.iter().rev().find(|run| run.repo == repo)?;
        let tasks = AppState::global(cx).tasks.read(cx);
        let entry = running.task.and_then(|task| tasks.get(task));
        let progress = match entry.map(|entry| &entry.state) {
            Some(TaskState::Running { progress }) => progress.clone(),
            _ => None,
        };
        Some(RunningState {
            op: running.op,
            progress,
            cancellable: running.task.is_some_and(|task| tasks.can_cancel(task)),
        })
    }

    /// Why the active repository's last fetch failed, while that is the latest news.
    pub fn failure(&self, cx: &App) -> Option<SharedString> {
        let repo = self.active_model(cx)?.read(cx).id;
        self.failed.get(&repo).cloned()
    }

    /// When the active repository was last fetched (executor clock).
    pub fn last_fetch(&self, cx: &App) -> Option<Instant> {
        let repo = self.active_model(cx)?.read(cx).id;
        self.fetched.get(&repo).copied()
    }

    /// Whether the active repository's pull is waiting for "merge or rebase". Only while the
    /// branch it was about is checked out and still diverged: the answer pulls that branch.
    pub fn is_asking_how_to_pull(&self, cx: &App) -> bool {
        let Some(model) = self.active_model(cx) else {
            return false;
        };
        let model = model.read(cx);
        self.diverged.get(&model.id).is_some_and(|asked| {
            model
                .snapshot()
                .and_then(|snapshot| diverged_branch(snapshot))
                .is_some_and(|branch| branch == asked.as_str())
        })
    }

    /// Drops the active repository's "merge or rebase" question.
    fn forget_divergence(&mut self, cx: &App) {
        if let Some(model) = self.active_model(cx) {
            self.diverged.remove(&model.read(cx).id);
        }
    }

    // ---------------------------------------------------------------------------------
    // Operations
    // ---------------------------------------------------------------------------------

    /// Runs the button's verb.
    pub(crate) fn run_primary(&mut self, cx: &mut Context<'_, Self>) {
        let Some(snapshot) = self.target(cx).map(|target| target.snapshot) else {
            return;
        };
        match SyncVerb::of(&snapshot) {
            SyncVerb::PublishRepository => open_publish_repository(cx),
            SyncVerb::PublishBranch => self.publish_branch(cx),
            SyncVerb::Push { .. } => self.push(cx),
            SyncVerb::Pull { .. } => self.pull(PullMode::Configured, cx),
            SyncVerb::Fetch => self.fetch(false, cx),
        }
    }

    /// Fetches every remote of the active repository. A `background` fetch is quiet and is
    /// skipped while another operation runs there.
    pub fn fetch(&mut self, background: bool, cx: &mut Context<'_, Self>) {
        if let Some(target) = self.target(cx) {
            self.fetch_target(&target, background, cx);
        }
    }

    /// Fetches every remote of `model`, which need not be the active repository: a fetch that
    /// follows other work ("Sync fork") stays in its repository when the user switched away.
    pub(crate) fn fetch_repository(
        &mut self,
        model: &Entity<RepositoryModel>,
        cx: &mut Context<'_, Self>,
    ) {
        if let Some(target) = target_of(model.clone(), cx) {
            self.fetch_target(&target, false, cx);
        }
    }

    /// Fetches every remote of `target` (see [`Self::fetch`]).
    fn fetch_target(&mut self, target: &Target, background: bool, cx: &mut Context<'_, Self>) {
        let busy = if background {
            self.is_running(target.repo, |_| true)
        } else {
            self.is_running(target.repo, |op| matches!(op, SyncOp::Fetch { .. }))
        };
        if target.snapshot.remotes.is_empty() || busy {
            return;
        }
        let op = SyncOp::Fetch { background };
        let label = op.job_label("", "");
        // Nobody waits for an automatic fetch: it never asks for a password or passphrase
        // (it fails quietly, and the button's failure says why), and it gives up after
        // `AUTO_FETCH_LIMIT` rather than hold its lane on a remote that stopped answering.
        let access = if background {
            target.access.clone().without_prompts()
        } else {
            target.access.clone()
        };
        let mut job = git_jobs::network_job(
            label.clone(),
            access,
            target.runtime.clone(),
            move |job, net| {
                let request = FetchRequest::all();
                let progress = |progress| job.report(progress);
                if background {
                    job.repository().fetch_within(
                        &request,
                        AUTO_FETCH_LIMIT,
                        net,
                        progress,
                        job.interrupt(),
                    )
                } else {
                    job.repository()
                        .fetch(&request, net, progress, job.interrupt())
                }
            },
        )
        .refreshes(RefreshScope::REFS)
        // Staging and committing never wait for a fetch, a slow one included.
        .beside_writes();
        if background {
            job = job.quiet();
        }
        self.start(
            target,
            op,
            &label,
            job,
            |this, repo, result, cx| {
                let now = cx.background_executor().now();
                match result {
                    Ok(outcome) => {
                        this.failed.remove(&repo);
                        this.fetched.insert(repo, now);
                        this.clear_answered_rejection(repo, &outcome.value, cx);
                        rejection::remote_back(repo, cx);
                    }
                    Err(JobError::Cancelled) => return,
                    Err(error) => {
                        this.failed.insert(repo, fetch_failure(error));
                        if let JobError::Failed(error) = error {
                            rejection::remote_gone(repo, error, cx);
                        }
                    }
                }
                this.attempted.insert(repo, now);
            },
            cx,
        );
    }

    /// Pulls the current branch of the active repository with `mode`.
    pub(crate) fn pull(&mut self, mode: PullMode, cx: &mut Context<'_, Self>) {
        if let Some(model) = self.active_model(cx) {
            self.pull_repository(&model, mode, cx);
        }
    }

    /// Pulls the current branch of `model` with `mode`. `model` need not be the active
    /// repository: a pull that follows other work ("Stash and retry", checking out a pull
    /// request) stays in its repository when the user switched away meanwhile.
    pub(crate) fn pull_repository(
        &mut self,
        model: &Entity<RepositoryModel>,
        mode: PullMode,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(target) = target_of(model.clone(), cx) else {
            return;
        };
        let Some((branch, _)) = tracked_branch(&target.snapshot) else {
            return;
        };
        let upstream = current_branch(&target.snapshot.branches, branch.as_bytes().as_bstr())
            .and_then(|branch| branch.upstream.as_ref())
            .map_or_else(String::new, |upstream| {
                upstream.name.to_str_lossy().into_owned()
            });
        if self.is_running(target.repo, |op| op == SyncOp::Pull) {
            return;
        }
        self.stop_background_fetch(target.repo, cx);
        self.diverged.remove(&target.repo);
        let op = SyncOp::Pull;
        let label = op.job_label(&branch, "");
        let request = PullRequest { mode };
        // A pull that merges or rebases can be undone: it is recorded like a merge.
        let job = git_jobs::network_job(
            label.clone(),
            target.access.clone(),
            target.runtime.clone(),
            move |job, net| {
                job.repository().pull(
                    &request,
                    net,
                    |progress| job.report(progress),
                    job.interrupt(),
                )
            },
        )
        .destructive(OpKind::Merge, CaptureScope::new());
        let model = target.model.clone();
        self.start(
            &target,
            op,
            &label,
            job,
            move |this, repo, result, cx| {
                let Ok(outcome) = result else {
                    return;
                };
                let now = cx.background_executor().now();
                this.fetched.insert(repo, now);
                this.attempted.insert(repo, now);
                this.failed.remove(&repo);
                // The remote's commits are in (or stopped on conflicts): a refused push's
                // "Pull, then push again" has been followed.
                if !matches!(
                    outcome.value,
                    PullOutcome::Diverged
                        | PullOutcome::CommitFailed { .. }
                        | PullOutcome::WouldOverwrite { .. }
                ) {
                    let notices = AppState::global(cx).notices.clone();
                    notices.update(cx, |notices, cx| {
                        rejection::clear_answered_by_pull(notices, repo, cx);
                    });
                }
                // A merge or rebase reshaped the branch: say so, with Undo. A
                // fast-forward shows in place, in the counts.
                let (integration, label) = match &outcome.value {
                    PullOutcome::Diverged => {
                        this.diverged.insert(repo, branch);
                        return;
                    }
                    PullOutcome::Conflicts => {
                        // The queue refreshed the snapshot before reporting.
                        let snapshot = model.read(cx).snapshot().cloned();
                        let Some(snapshot) = snapshot else {
                            return;
                        };
                        (pull_stop(&snapshot), "Pulled".to_owned())
                    }
                    PullOutcome::CommitFailed { operation, output } => (
                        IntegrationOutcome::CommitFailed {
                            operation: operation.clone(),
                            output: output.clone(),
                        },
                        "Pulled".to_owned(),
                    ),
                    PullOutcome::WouldOverwrite { paths } => (
                        IntegrationOutcome::WouldOverwrite {
                            paths: paths.clone(),
                        },
                        "Pulled".to_owned(),
                    ),
                    PullOutcome::Merged { commits } | PullOutcome::Rebased { commits } => {
                        let Some(head) = outcome.head.as_ref().and_then(lycoris_git::Head::oid)
                        else {
                            return;
                        };
                        (
                            IntegrationOutcome::Done { head },
                            pulled(*commits, &upstream),
                        )
                    }
                    PullOutcome::UpToDate | PullOutcome::FastForwarded { .. } => return,
                };
                let outcome = JobOutcome {
                    value: integration,
                    head: outcome.head.clone(),
                    oplog: outcome.oplog,
                    task: outcome.task,
                };
                let model = model.clone();
                // "Stash and retry" pulls again the same way once the changes are stashed.
                let pulled = model.clone();
                let rerun: crate::operations::Rerun = std::rc::Rc::new(move |_, cx| {
                    if let Some(controller) = SyncController::global(cx) {
                        controller.update(cx, |controller, cx| {
                            controller.pull_repository(&pulled, mode, cx);
                        });
                    }
                });
                in_main_window(cx, move |window, cx| {
                    crate::operations::report_integration(
                        &model,
                        label,
                        &outcome,
                        Some(rerun),
                        window,
                        cx,
                    );
                });
            },
            cx,
        );
    }

    /// Answers the "how should the branch be updated" question of a diverged pull: pulls
    /// again with `mode`, after recording it in the repository's `pull.rebase` when
    /// `remember` is set.
    pub fn resolve_divergence(
        &mut self,
        mode: PullMode,
        remember: bool,
        cx: &mut Context<'_, Self>,
    ) {
        self.forget_divergence(cx);
        if remember && let Some(model) = self.active_model(cx) {
            let value = if mode == PullMode::Rebase {
                "true"
            } else {
                "false"
            };
            let job = Job::local("Remembering how to pull", move |job| {
                job.repository().config_set(
                    "pull.rebase",
                    Some(value),
                    lycoris_git::ConfigScope::Local,
                )
            });
            // Queued before the pull, so the pull sees the setting.
            model
                .update(cx, |model, cx| model.enqueue(job, cx))
                .detach();
        }
        self.pull(mode, cx);
        cx.notify();
    }

    /// Dismisses the diverged-pull question without pulling.
    pub(crate) fn dismiss_divergence(&mut self, cx: &mut Context<'_, Self>) {
        self.forget_divergence(cx);
        cx.notify();
    }

    /// Pushes the current branch of the active repository to its upstream, or publishes it
    /// when it has none, or offers to publish the repository when it has no remote.
    pub(crate) fn push(&mut self, cx: &mut Context<'_, Self>) {
        let Some(target) = self.target(cx) else {
            return;
        };
        if target.snapshot.remotes.is_empty() {
            open_publish_repository(cx);
            return;
        }
        self.push_target(&target, cx);
    }

    /// Pushes the current branch of `model`, which need not be the active repository: Commit
    /// and Push pushes the repository that committed even when the user switched away while
    /// the commit ran. Without an upstream the branch is published. Without a remote nothing
    /// is pushed: publishing a repository is a dialog about the active one, so it opens when
    /// `model` is still active, and otherwise a banner waits in `model`'s repository saying the
    /// commit was not pushed, with the same "Publish repository" as its button.
    pub(crate) fn push_repository(
        &mut self,
        model: &Entity<RepositoryModel>,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(target) = target_of(model.clone(), cx) else {
            return;
        };
        if target.snapshot.remotes.is_empty() {
            if self.active_model(cx).as_ref() == Some(model) {
                open_publish_repository(cx);
            } else {
                let (name, repo) = (model.read(cx).name().clone(), model.read(cx).id);
                crate::notices::post(
                    NewNotice::info(format!(
                        "Committed in {name}, not pushed: it has no remote yet"
                    ))
                    .placement(Placement::Banner)
                    .primary(NoticeAction::Custom(
                        SyncVerb::PublishRepository.label().into(),
                    ))
                    .scope(repo),
                    cx,
                );
            }
            return;
        }
        self.push_target(&target, cx);
    }

    /// Pushes `target`'s current branch where `git push` would push it, or publishes it
    /// without an upstream.
    ///
    /// Where it goes is read first, off the UI thread ([`lycoris_git::Repository::push_plan`]:
    /// `branch.<name>.pushRemote`, `remote.pushDefault`, `push.default`). A push that would
    /// put a branch onto the remote's default branch, or a branch GitHub protects, under
    /// another name asks first ([`super::push_guard`]); nothing is pushed until it is
    /// answered.
    fn push_target(&mut self, target: &Target, cx: &mut Context<'_, Self>) {
        let Some((branch, Some(_))) = tracked_branch(&target.snapshot) else {
            self.publish_target(target, cx);
            return;
        };
        let Some(repository) = target.model.read(cx).repository().cloned() else {
            return;
        };
        // The user's push never waits behind a quiet auto-fetch, not even for the read.
        self.stop_background_fetch(target.repo, cx);
        let model = target.model.clone();
        let read = cx.background_spawn(async move { repository.push_plan(&branch) });
        let task = cx.spawn(async move |this, cx| {
            let plan = read.await;
            this.update(cx, |this, cx| this.planned(&model, plan, cx))
                .ok();
        });
        self.planning.insert(target.repo, task);
    }

    /// Goes on with a push once its plan is read: asks, pushes, or publishes.
    fn planned(
        &mut self,
        model: &Entity<RepositoryModel>,
        plan: Result<Option<PushPlan>, GitError>,
        cx: &mut Context<'_, Self>,
    ) {
        self.planning.remove(&model.read(cx).id);
        let Some(target) = target_of(model.clone(), cx) else {
            return;
        };
        match plan {
            Err(error) => {
                crate::notices::post(
                    NewNotice::error("Couldn't read where to push")
                        .detail(error.to_string())
                        .placement(Placement::Banner)
                        .scope(target.repo),
                    cx,
                );
            }
            Ok(None) => self.publish_target(&target, cx),
            Ok(Some(plan)) => {
                let protected = super::branch_rules::protects(model, &plan.route, cx);
                if super::push_guard::asks(&plan, protected) {
                    super::push_guard::open(model, plan, cx);
                } else {
                    let branch = plan.route.branch.clone();
                    let request = plan.route.request();
                    self.run_push(&target, SyncOp::Push, &branch, request, None, cx);
                }
            }
        }
    }

    /// The guard's "Push to <destination>": pushes as `plan` says, after recording the choice
    /// for the branch (queued first, so a later push sees it) and never asking for it again
    /// while the destination stays the same.
    pub(crate) fn push_confirmed(
        &mut self,
        model: &Entity<RepositoryModel>,
        plan: &PushPlan,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(target) = target_of(model.clone(), cx) else {
            return;
        };
        let (branch, destination) = (plan.route.branch.clone(), plan.route.destination.clone());
        let remember = Job::local("Remembering where to push", move |job| {
            job.repository()
                .remember_push_destination(&branch, Some(&destination))
        })
        .refreshes(RefreshScope::CONFIG);
        model
            .update(cx, |model, cx| model.enqueue(remember, cx))
            .detach();
        let branch = plan.route.branch.clone();
        self.run_push(
            &target,
            SyncOp::Push,
            &branch,
            plan.route.request(),
            None,
            cx,
        );
    }

    /// Pushes the local branch `branch` to `destination` on `remote`, wherever a plain push of
    /// it would go: to the pull request it belongs to. Its push settings are neither read nor
    /// changed.
    pub(crate) fn push_branch_to(
        &mut self,
        model: &Entity<RepositoryModel>,
        branch: &str,
        remote: &str,
        destination: &str,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(target) = target_of(model.clone(), cx) else {
            return;
        };
        let request = PushRequest {
            remote: remote.to_owned(),
            branch: Some(branch.to_owned()),
            destination: Some(destination.to_owned()),
            ..PushRequest::default()
        };
        self.run_push(&target, SyncOp::Push, branch, request, None, cx);
    }

    /// The guard's "Push as new branch": publishes the branch under its own name on the same
    /// remote and makes that its upstream.
    pub(crate) fn push_as_new_branch(
        &mut self,
        model: &Entity<RepositoryModel>,
        plan: &PushPlan,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(target) = target_of(model.clone(), cx) else {
            return;
        };
        let branch = plan.route.branch.clone();
        let request = plan.route.as_new_branch();
        self.run_push(&target, SyncOp::Publish, &branch, request, None, cx);
    }

    /// Pushes the current branch and records the pushed branch as its upstream: to the remote
    /// `git push` would choose for it (`branch.<name>.pushRemote`, `remote.pushDefault`, the
    /// remote its gone upstream was on), else `origin`, else the first remote.
    pub(crate) fn publish_branch(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(target) = self.target(cx) {
            self.publish_target(&target, cx);
        }
    }

    /// Publishes `target`'s current branch (see [`Self::publish_branch`]).
    fn publish_target(&mut self, target: &Target, cx: &mut Context<'_, Self>) {
        let Some(branch) = target.snapshot.head.branch_name().map(ToString::to_string) else {
            return;
        };
        if target.snapshot.head.oid().is_none() {
            // An unborn branch has nothing to push yet.
            return;
        }
        let remotes = &target.snapshot.remotes;
        // Where the configuration sends a push of this branch, as a plain push follows it: a
        // fork's `remote.pushDefault` holds for a branch's first push too. Read from the
        // configuration the repository holds since it was opened: no disk access.
        let routed = target
            .model
            .read(cx)
            .repository()
            .and_then(|repository| repository.push_route(&branch))
            .and_then(|route| {
                remotes
                    .iter()
                    .find(|remote| remote.name == route.remote.as_bytes())
            });
        let previous = current_branch(&target.snapshot.branches, branch.as_bytes().as_bstr())
            .and_then(|branch| branch.upstream.as_ref())
            .and_then(|upstream| remote_of(upstream.name.as_bstr(), remotes));
        let Some(remote) = routed.or(previous).or_else(|| default_remote(remotes)) else {
            return;
        };
        let request = PushRequest {
            remote: remote.name.to_string(),
            branch: Some(branch.clone()),
            set_upstream: true,
            ..PushRequest::default()
        };
        self.run_push(target, SyncOp::Publish, &branch, request, None, cx);
    }

    /// Force-pushes `branch` of `model` to the branch `destination` on `remote`, but only while
    /// that branch is still at `lease` (what the confirmation dialog showed). Only the dialog
    /// calls it, with the repository and the branches it named: the confirmation was about them,
    /// so neither opening another repository, a checkout nor a change of the push configuration
    /// in between redirects the push.
    ///
    /// `replacing` are the never-integrated commits the user confirmed replacing by name;
    /// empty, the engine refuses to replace any. After a push that replaced some, a toast
    /// lists their ids: Undo cannot restore a remote, the ids can.
    pub(crate) fn force_push(
        &mut self,
        model: &Entity<RepositoryModel>,
        branch: &str,
        remote: &str,
        destination: &str,
        lease: Oid,
        replacing: &[UnintegratedCommit],
        cx: &mut Context<'_, Self>,
    ) {
        let Some(target) = target_of(model.clone(), cx) else {
            return;
        };
        let request = PushRequest {
            remote: remote.to_owned(),
            branch: Some(branch.to_owned()),
            destination: Some(destination.to_owned()),
            force_with_lease: Some(lease),
            replace_unintegrated: !replacing.is_empty(),
            ..PushRequest::default()
        };
        let replaced = (!replacing.is_empty()).then(|| {
            NewNotice::warning(format!(
                "Replaced {} on {remote}/{destination}",
                super::force_push::commits(replacing.len())
            ))
            .detail(super::force_push::replaced_detail(replacing))
            .action(NoticeAction::CopyDetails)
        });
        self.run_push(&target, SyncOp::ForcePush, branch, request, replaced, cx);
    }

    /// Runs `request` as `op`, then shows its outcome: a refusal banner, or `on_success`
    /// (scoped to the repository) once the push went through.
    fn run_push(
        &mut self,
        target: &Target,
        op: SyncOp,
        branch: &str,
        request: PushRequest,
        on_success: Option<NewNotice>,
        cx: &mut Context<'_, Self>,
    ) {
        let pushing =
            |running: SyncOp| matches!(running, SyncOp::Push | SyncOp::Publish | SyncOp::ForcePush);
        if self.is_running(target.repo, pushing) {
            return;
        }
        self.stop_background_fetch(target.repo, cx);
        let label = op.job_label(branch, &request.remote);
        let remote = request.remote.clone();
        // The remote-tracking branch a stale lease was about: the destination's when the
        // request names one (a force push does), else the upstream's.
        let upstream = current_branch(&target.snapshot.branches, branch.as_bytes().as_bstr())
            .and_then(|branch| branch.upstream.as_ref())
            .map(|upstream| upstream.full_name.clone());
        let tracking = match &request.destination {
            Some(destination) => Some(BString::from(format!(
                "refs/remotes/{remote}/{destination}"
            ))),
            None => upstream.clone(),
        };
        let apart = (op == SyncOp::Push)
            .then(|| super::force_push::Plan::for_model(&target.model, cx))
            .flatten()
            .and_then(|plan| pushed_apart(&plan, upstream.as_ref(), branch, &request));
        let job = push_job(label.clone(), request, cx);
        let account = account_for_remote(&target.snapshot, &remote, cx);
        let pushed = crate::desktop_notifications::pushed_branch(&target.snapshot, &remote, branch);
        let (model, pushed_branch) = (target.model.clone(), branch.to_owned());
        self.start(
            target,
            op,
            &label,
            job,
            move |this, repo, result, cx| {
                let outcome = match result {
                    Ok(outcome) => outcome,
                    Err(error) => {
                        // A push the account has no permission for may offer a fork.
                        crate::forks::push_failed(&model, &remote, &pushed_branch, error, cx);
                        return;
                    }
                };
                let stale_lease = op == SyncOp::ForcePush
                    && matches!(
                        outcome.value,
                        PushOutcome::Rejected {
                            reason: RejectReason::NonFastForward,
                            ..
                        }
                    );
                match tracking.filter(|_| stale_lease) {
                    Some(tracking) => this.stale_leases.insert(repo, tracking),
                    None => this.stale_leases.remove(&repo),
                };
                let notices = AppState::global(cx).notices.clone();
                notices.update(cx, |notices, cx| match &outcome.value {
                    PushOutcome::Pushed { .. } => {
                        if let Some(pushed) = pushed.clone() {
                            crate::desktop_notifications::record_push(pushed, cx);
                        }
                        rejection::clear(notices, repo, cx);
                        if let Some(notice) = on_success {
                            notices.post(notice.scope(repo), cx);
                        }
                    }
                    PushOutcome::Rejected { reason, .. } => {
                        let context = rejection::Context {
                            remote: remote.clone(),
                            account: account.clone(),
                            forced: op == SyncOp::ForcePush,
                        };
                        match &apart {
                            // No pull answers this one (a force push that was refused
                            // keeps its own words).
                            Some(destination)
                                if !context.forced
                                    && matches!(reason, RejectReason::NonFastForward) =>
                            {
                                rejection::post_apart(notices, repo, destination, &remote, cx);
                            }
                            _ => rejection::post(notices, repo, reason, &context, cx),
                        }
                    }
                });
            },
            cx,
        );
    }

    /// Clears `repo`'s "changed since your last fetch" banner when `fetched` moved the
    /// remote-tracking ref it was about: the user can now see what they would replace.
    fn clear_answered_rejection(
        &mut self,
        repo: RepoId,
        fetched: &FetchOutcome,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(tracking) = self.stale_leases.get(&repo) else {
            return;
        };
        let moved = fetched.updates.iter().any(|update| {
            update.local_ref == *tracking
                && !matches!(
                    update.kind,
                    RefUpdateKind::Rejected | RefUpdateKind::UpToDate
                )
        });
        if moved {
            self.stale_leases.remove(&repo);
            let notices = AppState::global(cx).notices.clone();
            notices.update(cx, |notices, cx| rejection::clear(notices, repo, cx));
        }
    }

    /// Stops the operations running in the active repository that git can stop.
    pub fn cancel(&mut self, cx: &mut Context<'_, Self>) {
        let Some(repo) = self.active_model(cx).map(|model| model.read(cx).id) else {
            return;
        };
        let ids: Vec<TaskId> = self
            .running
            .iter()
            .filter(|run| run.repo == repo)
            .filter_map(|run| run.task)
            .collect();
        let tasks = AppState::global(cx).tasks.clone();
        tasks.update(cx, |tasks, _| {
            for id in ids {
                tasks.cancel(id);
            }
        });
    }

    /// Cancels the quiet auto-fetch running or waiting in `repo`, if there is one, so the
    /// operation the user is starting there (a pull, a push, removing a remote) does not
    /// queue behind it. git stops at once and leaves every ref either moved or as it was.
    pub(crate) fn stop_background_fetch(&mut self, repo: RepoId, cx: &mut Context<'_, Self>) {
        let background = SyncOp::Fetch { background: true };
        let ids: Vec<TaskId> = self
            .running
            .iter()
            .filter(|run| run.repo == repo && run.op == background)
            .filter_map(|run| run.task)
            .collect();
        if ids.is_empty() {
            return;
        }
        let tasks = AppState::global(cx).tasks.clone();
        tasks.update(cx, |tasks, _| {
            for id in ids {
                tasks.cancel(id);
            }
        });
    }

    /// Whether an operation `matching` runs (or waits) in `repo`.
    fn is_running(&self, repo: RepoId, matching: impl Fn(SyncOp) -> bool) -> bool {
        self.running
            .iter()
            .any(|run| run.repo == repo && matching(run.op))
    }

    /// Enqueues `job` and tracks it as `op` until it ends, then calls `done` with its result.
    fn start<T: Send + 'static>(
        &mut self,
        target: &Target,
        op: SyncOp,
        label: &str,
        job: Job<T, GitError>,
        done: impl FnOnce(
            &mut Self,
            RepoId,
            &Result<JobOutcome<T>, JobError<GitError>>,
            &mut Context<'_, Self>,
        ) + 'static,
        cx: &mut Context<'_, Self>,
    ) {
        let repo = target.repo;
        let task = target.model.update(cx, |model, cx| model.enqueue(job, cx));
        let entry = queued_task(repo, label, cx);
        self.next_id += 1;
        let id = self.next_id;
        let work = cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let result = task.await;
            this.update(cx, |this, cx| {
                this.running.retain(|run| run.id != id);
                done(this, repo, &result, cx);
                cx.notify();
            })
            .ok();
        });
        self.running.push(Running {
            id,
            repo,
            op,
            task: entry,
            _work: work,
        });
        cx.notify();
    }

    /// The active repository, when it is open and has been read.
    fn target(&self, cx: &App) -> Option<Target> {
        target_of(self.active_model(cx)?, cx)
    }

    // ---------------------------------------------------------------------------------
    // Auto-fetch
    // ---------------------------------------------------------------------------------

    /// The window gained focus: fetch the active repository unless it was fetched within
    /// the last minute, or auto-fetch is off.
    fn window_focused(&mut self, cx: &mut Context<'_, Self>) {
        if self.auto_fetch.is_some() && self.may_fetch_in_background(FOCUS_FETCH_GAP, cx) {
            self.fetch(true, cx);
        }
    }

    /// Restarts the periodic fetch with an interval of `minutes` (none for 0). The loop
    /// sleeps until the active repository is due (an interval after its last attempt), so a
    /// fetch started some other way pushes the next one back rather than being doubled.
    fn schedule_auto_fetch(&mut self, minutes: u32, cx: &mut Context<'_, Self>) {
        // Held (power saver, no window): the loop is dropped, so no timer wakes the app
        // while it is held. Releasing it starts a new loop.
        if minutes == 0 || self.auto_fetch_pause(cx).is_some() {
            self.auto_fetch = None;
            return;
        }
        let interval = Duration::from_secs(u64::from(minutes) * 60);
        self.auto_fetch = Some(
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let mut wait = interval;
                loop {
                    cx.background_executor().timer(wait).await;
                    let next = this.update(cx, |this, cx| {
                        if this.may_fetch_in_background(interval, cx) {
                            this.fetch(true, cx);
                            return interval;
                        }
                        // Not due yet (or offline): look again when it would be.
                        let since = this.last_attempt(cx).map(|last| {
                            cx.background_executor()
                                .now()
                                .saturating_duration_since(last)
                        });
                        let left = since.map_or(interval, |since| interval.saturating_sub(since));
                        left.max(FOCUS_FETCH_GAP)
                    });
                    match next {
                        Ok(next) => wait = next,
                        Err(_) => break,
                    }
                }
            }),
        );
    }

    /// Why background fetching is held although `behaviour.auto_fetch_minutes` turns it on,
    /// if it is: the desktop's power saver (with `behaviour.pause_fetch_on_power_saver`),
    /// or no window being open. `None` also while auto-fetch is off. Fetching by hand works
    /// either way.
    pub fn auto_fetch_pause(&self, cx: &App) -> Option<AutoFetchPause> {
        let behaviour = &AppState::global(cx).settings.read(cx).settings().behaviour;
        if behaviour.auto_fetch_minutes == 0 {
            None
        } else if !self.window_open {
            Some(AutoFetchPause::NoWindow)
        } else if behaviour.pause_fetch_on_power_saver && PowerSaver::is_on(cx) {
            Some(AutoFetchPause::PowerSaver)
        } else {
            None
        }
    }

    /// Whether the periodic fetch is scheduled: false while auto-fetch is off or held, when
    /// no timer of it exists.
    pub fn auto_fetch_scheduled(&self) -> bool {
        self.auto_fetch.is_some()
    }

    /// Looks again at what holds background fetching (the power saver changed) and stops
    /// or restarts the periodic fetch to match.
    pub fn refresh_auto_fetch(&mut self, cx: &mut Context<'_, Self>) {
        let minutes = AppState::global(cx)
            .settings
            .read(cx)
            .settings()
            .behaviour
            .auto_fetch_minutes;
        let was = self.auto_fetch.is_some();
        self.schedule_auto_fetch(minutes, cx);
        if was != self.auto_fetch.is_some() {
            // The status bar says so while the power saver holds it.
            cx.notify();
        }
    }

    /// A main window opened (`true`) or the last one closed while the app keeps running.
    pub fn set_window_open(&mut self, open: bool, cx: &mut Context<'_, Self>) {
        if self.window_open != open {
            self.window_open = open;
            self.refresh_auto_fetch(cx);
        }
    }

    /// When the active repository's last fetch ended, failed or not.
    fn last_attempt(&self, cx: &App) -> Option<Instant> {
        let repo = self.active_model(cx)?.read(cx).id;
        self.attempted
            .get(&repo)
            .or_else(|| self.fetched.get(&repo))
            .copied()
    }

    /// Whether a quiet fetch of the active repository may run: none ended within `gap`, and
    /// GitHub is reachable.
    fn may_fetch_in_background(&self, gap: Duration, cx: &App) -> bool {
        let online = matches!(
            AppState::global(cx).session.read(cx).connectivity(),
            Connectivity::Online
        );
        online && is_due(cx.background_executor().now(), self.last_attempt(cx), gap)
    }

    /// Reads when the active repository was last fetched from its `FETCH_HEAD`, unless this
    /// run already knows.
    fn seed_last_fetch(&mut self, cx: &mut Context<'_, Self>) {
        let Some(model) = self.active_model(cx) else {
            return;
        };
        let model = model.read(cx);
        let repo = model.id;
        if self.fetched.contains_key(&repo) {
            return;
        }
        let Some(repository) = model.repository().cloned() else {
            return;
        };
        let file = repository.layout().git_dir.join("FETCH_HEAD");
        let read = cx.background_spawn(async move {
            let modified = std::fs::metadata(&file)
                .and_then(|meta| meta.modified())
                .ok()?;
            SystemTime::now().duration_since(modified).ok()
        });
        self.seed = Some(
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let Some(age) = read.await else {
                    return;
                };
                this.update(cx, |this, cx| {
                    if let Some(when) = cx.background_executor().now().checked_sub(age) {
                        this.fetched.entry(repo).or_insert(when);
                        cx.notify();
                    }
                })
                .ok();
            }),
        );
    }
}

/// What a pull that stopped mid-operation means, from the snapshot after it. A pull plans
/// no `edit` stops, so a stop without conflicted files is a commit that failed: a
/// `pre-merge-commit` or `commit-msg` hook rejected the merge commit, or signing failed.
/// It is reported as such, never as "stopped to edit"; git's output was not kept by the
/// pull, so the details say where to look.
fn pull_stop(snapshot: &RepoSnapshot) -> IntegrationOutcome {
    let operation = (*snapshot.operation).clone();
    let conflicts: Vec<BString> = snapshot
        .status
        .entries
        .iter()
        .filter(|entry| entry.conflict.is_some())
        .map(|entry| entry.path.clone())
        .collect();
    if conflicts.is_empty() && operation != Operation::None {
        IntegrationOutcome::CommitFailed {
            operation,
            output: PULL_COMMIT_FAILED.to_owned(),
        }
    } else {
        IntegrationOutcome::Stopped {
            operation,
            conflicts,
        }
    }
}

/// The details of a pull whose commit failed without git's output.
const PULL_COMMIT_FAILED: &str = "git stopped the pull without conflicts: a hook (pre-merge-commit \
     or commit-msg) rejected the commit, or signing failed. Run the commit again in a terminal \
     to see why, then continue or abort.";

/// Why a fetch failed, to follow "The last fetch failed: " on the button and in the status
/// bar. A server that could not be reached (no network, usually) is named in plain words;
/// any other failure is told in git's own.
fn fetch_failure(error: &JobError<GitError>) -> SharedString {
    let unreachable = match error {
        JobError::Failed(error) => lycoris_git::unreachable_host(error),
        _ => None,
    };
    match unreachable {
        Some(host) => format!("couldn't reach {host}. Check the network connection.").into(),
        None => error.to_string().into(),
    }
}

/// `model` as a sync target, when it is open and has been read.
fn target_of(model: Entity<RepositoryModel>, cx: &App) -> Option<Target> {
    let snapshot = model.read(cx).snapshot().cloned()?;
    model.read(cx).repository()?;
    let (access, runtime) = network_access(cx);
    Some(Target {
        repo: model.read(cx).id,
        model,
        snapshot,
        access,
        runtime,
    })
}

/// Opens the "Publish repository" dialog: the next step for a repository without a remote.
pub(super) fn open_publish_repository(cx: &mut App) {
    in_main_window(cx, |window, cx| {
        window.dispatch_action(Box::new(crate::repositories::PublishRepository), cx);
    });
}

/// The toast after a pull that merged or rebased: "Pulled 3 commits from origin/main".
fn pulled(commits: usize, upstream: &str) -> String {
    let count = if commits == 1 {
        "1 commit".to_owned()
    } else {
        format!("{commits} commits")
    };
    if upstream.is_empty() {
        format!("Pulled {count}")
    } else {
        format!("Pulled {count} from {upstream}")
    }
}

/// Whether something last done at `last` is due again at `now` after `gap`.
pub(crate) fn is_due(now: Instant, last: Option<Instant>, gap: Duration) -> bool {
    last.is_none_or(|last| now.saturating_duration_since(last) >= gap)
}

/// The current branch and the remote its upstream is on, when it tracks one that still
/// exists. `(branch, None)` means it has no usable upstream.
fn tracked_branch(snapshot: &RepoSnapshot) -> Option<(String, Option<String>)> {
    let name = snapshot.head.branch_name()?;
    snapshot.head.oid()?;
    let branch = current_branch(&snapshot.branches, name)?;
    let remote = branch
        .upstream
        .as_ref()
        .filter(|upstream| matches!(upstream.state, UpstreamState::Tracking(_)))
        .and_then(|upstream| remote_of(upstream.name.as_bstr(), &snapshot.remotes))
        .map(|remote| remote.name.to_string());
    Some((name.to_string(), remote))
}

/// The current branch, when it and its upstream both have commits the other lacks.
fn diverged_branch(snapshot: &RepoSnapshot) -> Option<&BStr> {
    let name = snapshot.head.branch_name()?;
    let upstream = current_branch(&snapshot.branches, name)?
        .upstream
        .as_ref()?;
    match upstream.state {
        UpstreamState::Tracking(counts) if counts.ahead > 0 && counts.behind > 0 => Some(name),
        UpstreamState::Tracking(_) | UpstreamState::Gone => None,
    }
}

/// A network job that pushes `request` with the session's credentials.
pub(crate) fn push_job(
    label: String,
    request: PushRequest,
    cx: &App,
) -> Job<PushOutcome, GitError> {
    let (access, runtime) = network_access(cx);
    git_jobs::network_job(label, access, runtime, move |job, net| {
        job.repository().push(
            &request,
            net,
            |progress| job.report(progress),
            job.interrupt(),
        )
    })
    // Moves remote-tracking refs (and with `--set-upstream` the config, which the queue
    // notices on its own).
    .refreshes(RefreshScope::REFS)
}

/// The session's credentials for git and the runtime directory for the credential socket,
/// taken on the UI thread for a network job ([`git_jobs::network_job`]).
pub(crate) fn network_access(cx: &App) -> (GitAccess, Option<PathBuf>) {
    let state = AppState::global(cx);
    (
        state.session.read(cx).git_access(),
        state.runtime_dir().map(std::path::Path::to_path_buf),
    )
}

/// The task-centre entry `enqueue` just added for `label` in `repo`: the newest unfinished
/// one with that label (task ids only grow).
fn queued_task(repo: RepoId, label: &str, cx: &App) -> Option<TaskId> {
    AppState::global(cx)
        .tasks
        .read(cx)
        .tasks()
        .filter(|entry| {
            entry.repo == repo && entry.label.as_ref() == label && !entry.state.is_finished()
        })
        .map(|entry| entry.id)
        .max()
}

/// The account for the repository `remote` names ([`Session::account_for_repo`]: the one
/// bound to it, else its host's default): the address it pushes to, else (a push address
/// rewritten to somewhere no account covers) the one it fetches from.
///
/// [`Session::account_for_repo`]: lycoris_state::Session::account_for_repo
/// The branch on the remote that a plain push of `branch` (`request`) updates, when a pull
/// of `branch` brings in another one: a fork's branch that follows the original repository.
/// A refused push is then answered by the force-push review (`plan`, which must be about
/// that very push), not by a pull. `None` when the push goes to `upstream` (the full name of
/// the remote-tracking branch a pull brings in), or when the review would be about
/// something else.
fn pushed_apart(
    plan: &super::force_push::Plan,
    upstream: Option<&BString>,
    branch: &str,
    request: &PushRequest,
) -> Option<String> {
    let same_push = plan.branch == branch
        && plan.remote == request.remote
        && request.destination.as_deref() == Some(plan.destination.as_str());
    let pushed = format!("refs/remotes/{}/{}", plan.remote, plan.destination);
    let pulled_elsewhere =
        upstream.is_some_and(|upstream| upstream.as_slice() != pushed.as_bytes());
    (same_push && pulled_elsewhere).then(|| plan.destination.clone())
}

pub(crate) fn account_for_remote(
    snapshot: &RepoSnapshot,
    remote: &str,
    cx: &App,
) -> Option<lycoris_store::AccountKey> {
    let remote = snapshot
        .remotes
        .iter()
        .find(|candidate| candidate.name == remote)?;
    let session = AppState::global(cx).session.read(cx);
    [&remote.push_url, &remote.fetch_url]
        .into_iter()
        .filter(|url| !url.is_empty())
        .filter_map(|url| lycoris_git::parse_remote_url(url.as_bstr()))
        .find_map(|url| session.account_for_repo(&url))
        .map(|account| account.key.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fetch_is_due_once_the_gap_has_passed() {
        let start = Instant::now();
        let gap = Duration::from_secs(60);
        assert!(is_due(start, None, gap), "never fetched");
        assert!(!is_due(start + Duration::from_secs(59), Some(start), gap));
        assert!(is_due(start + gap, Some(start), gap));
        assert!(
            !is_due(start, Some(start + gap), gap),
            "a time in the future is not due"
        );
    }
}
