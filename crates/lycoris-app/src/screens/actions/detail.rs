//! The run detail (the right side of the Actions screen): the header with the run's status and
//! controls, its annotations, its jobs (240 wide) with the artifacts under them, and the
//! selected job's steps and log in the log viewer.
//!
//! # Live progress
//!
//! The run and its jobs poll every 5 s while anything runs ([`RunDetailScope`]), so steps
//! tick through their states as they happen. GitHub serves no log for a running job, but it
//! serves each finished step's log: those load as their steps finish (once each), and the
//! viewer follows the end. "Live log" shows the streaming log on GitHub. When
//! the job completes, its whole log loads once (from the disk cache when it was read before)
//! and replaces the step logs, keeping the viewer's folds and scroll.
//!
//! A finished job's whole log copies as text ("Copy log") or saves, as GitHub served it, where
//! a save dialog says ("Save log…"), from the log's toolbar.
//!
//! # Controls
//!
//! "Re-run failed jobs" (primary when something failed), "Re-run all jobs" and a job's
//! "Re-run job" ask whether to enable debug logging first ([`RerunDialog`]); "Cancel run"
//! (while it runs) and "Approve and run" (a first-time contributor's fork run) act at once.
//! Each sends exactly one request through the write queue, shows its effect at once, and
//! refreshes the run and the list when GitHub confirms; a failure shows inline. They're
//! offered only to accounts that may write to the repository ([`super::access`]).
//!
//! A cancel asks the jobs to stop and lets them clean up, which a stuck job can ignore. When
//! the run still runs [`FORCE_CANCEL_AFTER`] a cancel was sent, "Force cancel…" appears
//! beside "Cancel run"; it asks first, saying what it skips.
//!
//! # More in the header
//!
//! - A run of a repository other than the active one names its repository over the title.
//!   Its annotations cannot open files (there is no working tree for them): a click says so.
//! - A run on its second attempt or later has an attempt picker ([`super::attempts`]).
//! - "Workflow file" opens the run's workflow at the run's commit on GitHub, and "Summary on
//!   GitHub" the run's summary page (no API serves step summaries).
//! - A waiting run shows what it waits on and, to a required reviewer, the review controls
//!   ([`super::deployments`]).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    AnyElement, App, AppContext as _, ClickEvent, Context, Entity, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div,
    prelude::FluentBuilder as _,
};
use lycoris_assets::IconName;
use lycoris_git::RemoteRepo;
use lycoris_github::{AnnotationLevel, ApiError, Job, RunState, RunWrite, Step, WorkflowRun};
use lycoris_state::{
    JobAnnotation, JobLogRequest, LogError, NewNotice, RunDetail, RunDetailScope, ScopeEvent,
    ScopeSync, SessionEvent, load_job_log, load_run_attempt, load_step_log, recent_job_log,
    submit_run_write,
};
use lycoris_store::AccountKey;
use lycoris_theme::{ActiveTheme as _, Typography, metrics};
use lycoris_ui::menu_actions::{Confirm, SelectFirst, SelectLast, SelectNext, SelectPrevious};
use lycoris_ui::{
    Banner, Button, ButtonSize, EmptyState, HoverFill as _, Icon, IconButton, IconButtonSize,
    LogBody, LogContent, LogSection, LogView, Placeholder, ScrollbarOverlay, Spinner, StateChip,
    StyledExt as _, Surface, Tone, log_view::SectionClock,
};

use super::access::{RepoAccess, repo_access};
use super::artifacts::{ArtifactsPanel, SaveAnswer, downloads_folder, file_name};
use super::attempts::{Attempts, attempt_picker};
use super::commands::RunWorkflow;
use super::deployments::DeploymentsPanel;
use super::list::{distinct_title, run_age, run_meta};
use super::rerun::{RerunDialog, RerunTarget};
use crate::checks::annotations::{self, ANNOTATION_ROWS_SHOWN};
use crate::checks::status::{Status, duration_text, now};
use crate::github_status;
use crate::notices;
use crate::operations::dialog::ConfirmDialog;
use crate::panes::{self, Pane};
use crate::shell::Shell;
use crate::{AppState, active_github_repository};

/// How long after a cancel was sent a run may keep running before "Force cancel…" is offered.
pub const FORCE_CANCEL_AFTER: Duration = Duration::from_secs(30);

/// What "Force cancel…" asks before it acts.
pub(crate) const FORCE_CANCEL_SENTENCE: &str =
    "Stops the run without waiting for its jobs to clean up.";

/// The words of a run's state in its header chip.
fn state_label(state: RunState) -> &'static str {
    match state {
        RunState::Queued => "Queued",
        RunState::Waiting => "Waiting",
        RunState::InProgress => "In progress",
        RunState::Success => "Success",
        RunState::Failure => "Failure",
        RunState::Cancelled => "Cancelled",
        RunState::Skipped => "Skipped",
        RunState::Neutral => "Neutral",
        RunState::ActionRequired => "Approval required",
    }
}

/// A size in bytes as people read it: "543 KB", "46.0 MB".
#[expect(
    clippy::cast_precision_loss,
    reason = "a size shown to one decimal place"
)]
pub(crate) fn size_text(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.;
    let mut unit = 0;
    while value >= 1024. && unit + 1 < UNITS.len() {
        value /= 1024.;
        unit += 1;
    }
    let unit = UNITS.get(unit).copied().unwrap_or("TB");
    if value < 10. {
        format!("{value:.1} {unit}")
    } else {
        format!("{value:.0} {unit}")
    }
}

/// What an expanded step without log text says.
fn empty_step_text(step: &Step, job_running: bool) -> &'static str {
    match step.state {
        RunState::Skipped => "This step was skipped.",
        RunState::Queued | RunState::Waiting => "This step hasn't started.",
        RunState::InProgress => "Running. The log appears when the step finishes.",
        _ if job_running => "Loading the step's log…",
        _ => "No output.",
    }
}

/// The log viewer's section for `step`.
fn step_section(step: &Step, job_running: bool) -> LogSection {
    let status = Status::of_run(step.state);
    LogSection {
        number: step.number,
        title: step.name.clone().into(),
        icon: status.icon,
        tone: status.tone,
        spinning: status.spinning,
        trailing: duration_text(step.duration(now())).into(),
        empty_text: empty_step_text(step, job_running).into(),
        // Failed steps open to show why, the running step to show it is running.
        expanded: step.state.is_failure() || step.state == RunState::InProgress,
        clock: SectionClock {
            started: step.started_at.map(|at| at.timestamp()),
            completed: step.completed_at.map(|at| at.timestamp()),
            skipped: step.state == RunState::Skipped,
        },
    }
}

/// A finished job's whole log, by (job, attempt).
type HeldLog = ((u64, u32), Arc<[u8]>);

/// The log viewer's key for one attempt of one job.
fn log_key(job: &Job) -> u64 {
    job.id
        .wrapping_mul(1_000)
        .wrapping_add(u64::from(job.attempt))
}

/// One run's detail. See the module docs.
pub struct RunDetailView {
    focus: FocusHandle,
    /// The jobs list's focus: ↑/↓ choose a job, Enter moves into its log.
    jobs_focus: FocusHandle,
    repo: RemoteRepo,
    run_id: u64,
    sync: Entity<ScopeSync<RunDetailScope>>,
    /// The scopes a confirmed write refreshes besides the run (the runs list).
    also_refresh: Vec<String>,
    selected_job: Option<u64>,
    /// Whether the Actions screen shows this run now.
    shown: bool,
    log: Entity<LogView>,
    last_content: Option<LogContent>,
    /// The shown job's whole log once it finished, by (job, attempt). Only the shown job's
    /// bytes are held here: other jobs' logs stay in the engine's bounded memory
    /// ([`recent_job_log`]) or on disk, so opening many jobs does not grow this view.
    job_log: Option<HeldLog>,
    /// Logs of the finished steps of the shown job while it runs, by (job, attempt, step).
    step_logs: HashMap<(u64, u32, u32), Arc<[u8]>>,
    /// Loads in flight, by the same keys (a step's key uses its number, a job's uses 0).
    loads: HashMap<(u64, u32, u32), Task<()>>,
    /// Logs that could not be read, by (job, attempt).
    log_errors: HashMap<(u64, u32), String>,
    /// The account the logs shown and asked for are read with.
    reader: Option<AccountKey>,
    write_error: Option<String>,
    write_task: Option<Task<()>>,
    /// Counts down from a sent cancel to offering "Force cancel…".
    cancel_wait: Option<Task<()>>,
    /// Whether a cancel was sent [`FORCE_CANCEL_AFTER`] ago and the run still runs.
    force_offered: bool,
    /// Which attempt shows: the latest, or an earlier one read on demand.
    attempts: Attempts,
    /// The artifacts under the jobs, with their downloads.
    artifacts: Entity<ArtifactsPanel>,
    /// What a waiting run waits on, and the review controls.
    deployments: Entity<DeploymentsPanel>,
    /// Whether the account may write to the repository (run controls).
    access: Entity<RepoAccess>,
    /// The annotations block shows only its summary.
    annotations_folded: bool,
    /// Annotations whose whole message is open, by position.
    open_annotations: HashSet<usize>,
    /// The jobs list's scroll, to bring the shown job into view.
    jobs_scroll: ScrollHandle,
    /// The job last brought into view, and whether the detail was complete then: the complete
    /// value adds the annotations block above the jobs list, which moves the job, so it is
    /// brought into view again once the rest of the run arrives.
    revealed_job: Option<(Option<u64>, bool)>,
    _changes: Subscription,
    _account_changes: Subscription,
    _access_changes: Subscription,
    _panel_changes: [Subscription; 2],
}

impl std::fmt::Debug for RunDetailView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunDetailView")
            .field("run_id", &self.run_id)
            .field("selected_job", &self.selected_job)
            .finish_non_exhaustive()
    }
}

impl RunDetailView {
    /// The detail of run `run_id`, with `job_id` selected when given.
    pub(crate) fn new(
        repo: RemoteRepo,
        run_id: u64,
        job_id: Option<u64>,
        also_refresh: Vec<String>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let context = AppState::global(cx).github.clone();
        let session = context.session.clone();
        let scope = RunDetailScope {
            repo: repo.clone(),
            run_id,
        };
        let sync = cx.new(|cx| {
            let mut sync = ScopeSync::new(scope, context, cx);
            sync.set_shown(true, cx);
            sync
        });
        let changes = cx.subscribe(&sync, |this, _, event: &ScopeEvent, cx| match event {
            ScopeEvent::Changed => {
                this.run_changed(cx);
                this.update_log(cx);
                cx.notify();
            }
            ScopeEvent::WriteFailed { error, .. } => {
                this.write_error = Some(error.to_string());
                cx.notify();
            }
        });
        let account_changes =
            cx.subscribe(&session, |this, _, event: &SessionEvent, cx| match event {
                SessionEvent::AccountRemoved(key) if key.host == this.repo.host => {
                    this.follow_account(true, cx);
                }
                SessionEvent::AccountsChanged | SessionEvent::BindingsChanged(_) => {
                    this.follow_account(false, cx);
                }
                _ => {}
            });
        let reader = reader_of(&repo, cx);
        let log = cx.new(|cx| LogView::new(window, cx));
        let access = repo_access(cx);
        let access_changes = cx.observe(&access, |_, _, cx| cx.notify());
        let artifacts = cx.new(|cx| ArtifactsPanel::new(repo.clone(), sync.clone(), cx));
        let deployments = cx.new(|cx| {
            DeploymentsPanel::new(repo.clone(), sync.clone(), also_refresh.clone(), window, cx)
        });
        let panel_changes = [
            cx.observe(&artifacts, |_, _, cx| cx.notify()),
            cx.observe(&deployments, |_, _, cx| cx.notify()),
        ];
        let mut view = Self {
            focus: cx.focus_handle(),
            jobs_focus: cx.focus_handle(),
            repo,
            run_id,
            sync,
            also_refresh,
            selected_job: job_id,
            shown: true,
            log,
            last_content: None,
            job_log: None,
            step_logs: HashMap::new(),
            loads: HashMap::new(),
            log_errors: HashMap::new(),
            reader,
            write_error: None,
            write_task: None,
            cancel_wait: None,
            force_offered: false,
            attempts: Attempts::default(),
            artifacts,
            deployments,
            access,
            annotations_folded: false,
            open_annotations: HashSet::new(),
            jobs_scroll: ScrollHandle::new(),
            revealed_job: None,
            _changes: changes,
            _account_changes: account_changes,
            _access_changes: access_changes,
            _panel_changes: panel_changes,
        };
        view.update_log(cx);
        view.may_write(cx);
        view
    }

    /// Whether run controls are offered: the account may write to the repository, or GitHub
    /// didn't say. Starts reading the answer when it isn't known.
    fn may_write(&self, cx: &mut Context<'_, Self>) -> bool {
        let repo = self.repo.clone();
        self.access
            .update(cx, |access, cx| access.access(&repo, cx))
            .offers_writes()
    }

    /// The run shown.
    pub fn run_id(&self) -> u64 {
        self.run_id
    }

    /// The repository the run belongs to.
    pub fn repo(&self) -> &RemoteRepo {
        &self.repo
    }

    /// The loaded detail, if any: the run and its jobs as soon as they arrive, before its
    /// artifacts and annotations (so the shown job's log starts loading at once). While an
    /// earlier attempt is shown, that attempt and its jobs.
    pub fn detail<'a>(&'a self, cx: &'a App) -> Option<&'a RunDetail> {
        match self.attempts.detail() {
            Some(earlier) => Some(earlier),
            None => self.sync.read(cx).latest(),
        }
    }

    /// The latest attempt, whichever is shown: what the run controls act on, so what they
    /// judge the run by.
    pub(crate) fn latest<'a>(&self, cx: &'a App) -> Option<&'a RunDetail> {
        self.sync.read(cx).latest()
    }

    /// The earlier attempt shown instead of the latest, if one is.
    pub fn earlier_attempt(&self) -> Option<u32> {
        self.attempts.detail().and(self.attempts.earlier())
    }

    /// Whether "Force cancel…" is offered.
    pub fn offers_force_cancel(&self) -> bool {
        self.force_offered
    }

    /// Whether the run belongs to a repository other than the active one.
    fn is_elsewhere(&self, cx: &App) -> bool {
        active_github_repository(cx).as_ref() != Some(&self.repo)
    }

    /// The run changed on GitHub: a run that ended needs no force cancel.
    fn run_changed(&mut self, cx: &mut Context<'_, Self>) {
        let running = self
            .sync
            .read(cx)
            .latest()
            .is_some_and(RunDetail::is_running);
        if !running {
            self.cancel_wait = None;
            self.force_offered = false;
        }
    }

    /// Another account reads this repository now, or none does. What the one before could not
    /// read may be readable now, and its requests are dropped. Once an account of the host
    /// signed out, the logs go at once, with the earlier attempt that was chosen: logs are kept
    /// per host, so it may have read them whoever reads now. While Actions is hidden nothing is
    /// asked: showing it does ([`RunDetailView::set_shown`]).
    fn follow_account(&mut self, signed_out: bool, cx: &mut Context<'_, Self>) {
        let reader = reader_of(&self.repo, cx);
        if reader == self.reader && !signed_out {
            return;
        }
        self.reader = reader;
        self.loads.clear();
        self.log_errors.clear();
        if signed_out {
            self.job_log = None;
            self.step_logs.clear();
            self.attempts.show_latest();
            if let Some(shown) = self.last_content.take() {
                self.log.update(cx, |log, cx| {
                    log.show(
                        LogContent {
                            body: LogBody::None,
                            ..shown
                        },
                        cx,
                    );
                });
            }
        }
        if self.shown {
            self.update_log(cx);
        }
        cx.notify();
    }

    /// Shows attempt `number`: the latest from the run's own scope, an earlier one read now.
    pub fn show_attempt(&mut self, number: u32, cx: &mut Context<'_, Self>) {
        let latest = self.sync.read(cx).latest().map(|detail| detail.run.attempt);
        if Some(number) == latest || number == 0 {
            self.attempts.show_latest();
        } else if self.attempts.earlier() != Some(number) {
            let github = AppState::global(cx).github.clone();
            let read = load_run_attempt(&github, &self.repo, self.run_id, number, cx);
            let load = cx.spawn(async move |this, cx| {
                let result = read.await;
                this.update(cx, |this, cx| {
                    if let Err(error) = &result
                        && this.attempts.earlier() == Some(number)
                    {
                        this.write_error = Some(format!("Couldn't load attempt {number}: {error}"));
                    }
                    this.attempts.loaded(number, result);
                    this.selected_job = None;
                    this.update_log(cx);
                    cx.notify();
                })
                .ok();
            });
            self.attempts.show_earlier(number, load);
        }
        self.selected_job = None;
        self.update_log(cx);
        cx.notify();
    }

    /// How many bytes of log text this view holds: the shown job's log or its steps' logs.
    pub fn held_log_bytes(&self) -> usize {
        let whole = self.job_log.as_ref().map_or(0, |(_, text)| text.len());
        whole
            + self
                .step_logs
                .values()
                .map(|text| text.len())
                .sum::<usize>()
    }

    /// The log viewer.
    pub fn log(&self) -> &Entity<LogView> {
        &self.log
    }

    /// Starts or stops polling.
    pub(crate) fn set_shown(&mut self, shown: bool, cx: &mut Context<'_, Self>) {
        self.sync.update(cx, |sync, cx| sync.set_shown(shown, cx));
        let was_shown = std::mem::replace(&mut self.shown, shown);
        if shown && !was_shown {
            // An account that signed out meanwhile took its logs along.
            self.update_log(cx);
        }
    }

    /// Asks GitHub now.
    pub(crate) fn refresh(&mut self, cx: &mut Context<'_, Self>) {
        self.sync.update(cx, ScopeSync::refresh);
        // A log that failed is read again too.
        self.log_errors.clear();
        self.update_log(cx);
        cx.notify();
    }

    /// The run's panes for F6 once it is loaded: the jobs, then the log.
    pub(crate) fn panes(&self, cx: &App) -> Vec<Pane> {
        if self.detail(cx).is_none() {
            return Vec::new();
        }
        vec![
            Pane::new("Jobs", self.jobs_focus.clone()),
            Pane::new("Log", self.log.focus_handle(cx)),
        ]
    }

    /// Focuses the jobs list (Enter on a run), or the detail while it loads.
    pub(crate) fn focus_jobs(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.detail(cx).is_some() {
            self.jobs_focus.focus(window, cx);
        } else {
            self.focus.focus(window, cx);
        }
    }

    /// Moves the job choice `step` rows down (up when negative), within the list.
    fn step_job(&mut self, step: isize, cx: &mut Context<'_, Self>) {
        let Some(detail) = self.detail(cx) else {
            return;
        };
        let ids: Vec<u64> = detail.jobs.iter().map(|job| job.id).collect();
        let current = self
            .job(cx)
            .and_then(|job| ids.iter().position(|id| *id == job.id))
            .unwrap_or(0);
        let last = ids.len().saturating_sub(1);
        let index = current.saturating_add_signed(step).min(last);
        if let Some(&id) = ids.get(index) {
            self.select_job(id, cx);
        }
    }

    /// Shows job `job_id`'s steps and log.
    pub fn select_job(&mut self, job_id: u64, cx: &mut Context<'_, Self>) {
        self.selected_job = Some(job_id);
        self.update_log(cx);
        cx.notify();
    }

    /// The job shown: the chosen one, else the first failed, else the first running, else
    /// the first.
    pub fn job<'a>(&'a self, cx: &'a App) -> Option<&'a Job> {
        let jobs = &self.detail(cx)?.jobs;
        self.selected_job
            .and_then(|id| jobs.iter().find(|job| job.id == id))
            .or_else(|| jobs.iter().find(|job| job.state.is_failure()))
            .or_else(|| jobs.iter().find(|job| !job.state.is_terminal()))
            .or_else(|| jobs.first())
    }

    /// Hands the viewer the shown job's steps and whatever log text is in hand, and starts
    /// loading what is missing.
    fn update_log(&mut self, cx: &mut Context<'_, Self>) {
        let Some(job) = self.job(cx).cloned() else {
            return;
        };
        let running = !job.state.is_terminal();
        let attempt = job.attempt;
        let key = (job.id, attempt);
        self.forget_other_jobs(key);
        if job.state.is_terminal() && job.started_at.is_some() {
            if self.job_log.is_none() {
                let request = self.log_request(&job);
                match recent_job_log(&request, cx) {
                    Some(text) => self.job_log = Some((key, text)),
                    None => self.load_job_log(&job, cx),
                }
            }
        } else if running {
            for step in job.steps.iter().filter(|step| step.state.is_terminal()) {
                if step.state != RunState::Skipped {
                    self.load_step_log(&job, step.number, cx);
                }
            }
        }
        let body = match &self.job_log {
            Some((_, text)) => LogBody::Whole(text.clone()),
            None if job.steps.is_empty() => LogBody::None,
            None => LogBody::PerSection(
                job.steps
                    .iter()
                    .map(|step| self.step_logs.get(&(job.id, attempt, step.number)).cloned())
                    .collect(),
            ),
        };
        let content = LogContent {
            key: log_key(&job),
            sections: job
                .steps
                .iter()
                .map(|step| step_section(step, running))
                .collect(),
            body,
            link_base: job.html_url.clone().map(SharedString::from),
        };
        if self.last_content.as_ref() == Some(&content) {
            return;
        }
        self.last_content = Some(content.clone());
        self.log.update(cx, |log, cx| {
            log.set_follow(running);
            log.show(content, cx);
        });
    }

    /// Drops the log text held for any job but `shown` (job, attempt).
    fn forget_other_jobs(&mut self, shown: (u64, u32)) {
        if self.job_log.as_ref().is_some_and(|(key, _)| *key != shown) {
            self.job_log = None;
        }
        self.step_logs
            .retain(|(job, attempt, _), _| (*job, *attempt) == shown);
    }

    fn log_request(&self, job: &Job) -> JobLogRequest {
        JobLogRequest {
            repo: self.repo.clone(),
            job_id: job.id,
            attempt: job.attempt,
        }
    }

    /// The (job, attempt) shown, if any.
    fn shown_key(&self, cx: &App) -> Option<(u64, u32)> {
        self.job(cx).map(|job| (job.id, job.attempt))
    }

    fn load_job_log(&mut self, job: &Job, cx: &mut Context<'_, Self>) {
        let key = (job.id, job.attempt);
        let load_key = (job.id, job.attempt, 0);
        if self.log_errors.contains_key(&key) || self.loads.contains_key(&load_key) {
            return;
        }
        let github = AppState::global(cx).github.clone();
        let task = load_job_log(&github, self.log_request(job), cx);
        self.loads.insert(
            load_key,
            cx.spawn(async move |this, cx| {
                let result = task.await;
                this.update(cx, |this, cx| {
                    this.loads.remove(&load_key);
                    match result {
                        // Another job is shown by now: the engine keeps this one in memory.
                        Ok(text) if this.shown_key(cx) == Some(key) => {
                            this.job_log = Some((key, text));
                        }
                        // Asked again right below, as the account there is now.
                        Ok(_) | Err(LogError::Cleared) => {}
                        Err(error) => {
                            this.log_errors.insert(key, log_error_text(&error));
                        }
                    }
                    this.update_log(cx);
                    cx.notify();
                })
                .ok();
            }),
        );
    }

    fn load_step_log(&mut self, job: &Job, step: u32, cx: &mut Context<'_, Self>) {
        let key = (job.id, job.attempt, step);
        if self.step_logs.contains_key(&key) || self.loads.contains_key(&key) {
            return;
        }
        let github = AppState::global(cx).github.clone();
        let task = load_step_log(&github, &self.repo, job.id, step, cx);
        self.loads.insert(
            key,
            cx.spawn(async move |this, cx| {
                let result = task.await;
                this.update(cx, |this, cx| {
                    match result {
                        Ok(text) => {
                            if this.shown_key(cx) == Some((key.0, key.1)) {
                                this.step_logs.insert(key, text);
                            }
                            this.loads.remove(&key);
                        }
                        Err(LogError::Cleared) => {
                            this.loads.remove(&key);
                        }
                        Err(error) => {
                            // Not served (yet): the job's whole log replaces it at the end.
                            // The load stays recorded so this attempt is not repeated.
                            tracing::debug!(%error, step, "a finished step's log is not available");
                        }
                    }
                    this.update_log(cx);
                })
                .ok();
            }),
        );
    }

    /// Sends `write` (asked by the re-run dialog, or at once for cancel and approve).
    pub(crate) fn submit(&mut self, write: RunWrite, cx: &mut Context<'_, Self>) {
        let session = AppState::global(cx).session.clone();
        let Some(account) = session
            .read(cx)
            .account_for_repo(&self.repo)
            .map(|account| account.key.clone())
        else {
            self.write_error = Some(format!("Sign in to {} to do this.", self.repo.host));
            cx.notify();
            return;
        };
        self.write_error = None;
        let also = self.also_refresh.clone();
        let task = self.sync.update(cx, |sync, cx| {
            submit_run_write(sync, account, write, &also, cx)
        });
        let cancels = matches!(write, RunWrite::Cancel { .. });
        self.write_task = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| {
                this.write_task = None;
                if let Err(error) = result {
                    this.write_error = Some(error.to_string());
                    if cancels {
                        // Nothing was asked to stop: there is nothing to force.
                        this.cancel_wait = None;
                        this.force_offered = false;
                    }
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// Opens the re-run dialog for `target`.
    pub(crate) fn ask_rerun(target: RerunTarget, window: &mut Window, cx: &mut Context<'_, Self>) {
        let detail = cx.entity().downgrade();
        Shell::open_dialog(window, cx, move |window, cx| {
            RerunDialog::new(target, detail, window, cx)
        });
    }

    /// Re-runs the failed jobs (after the dialog), when something failed and nothing runs.
    pub(crate) fn rerun_failed(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.may_write(cx)
            && self
                .latest(cx)
                .is_some_and(|detail| detail.has_failures() && !detail.is_running())
        {
            Self::ask_rerun(RerunTarget::Failed(self.run_id), window, cx);
        }
    }

    /// Re-runs every job (after the dialog), when nothing runs.
    pub(crate) fn rerun_all(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.may_write(cx) && self.latest(cx).is_some_and(|detail| !detail.is_running()) {
            Self::ask_rerun(RerunTarget::All(self.run_id), window, cx);
        }
    }

    /// Cancels the run while it runs, and starts counting towards "Force cancel…".
    pub(crate) fn cancel(&mut self, cx: &mut Context<'_, Self>) {
        if self.latest(cx).is_some_and(RunDetail::is_running) {
            self.send_cancel(cx);
        }
    }

    /// Cancels the run from the runs list's menu, which saw it running: as [`Self::cancel`],
    /// also before this detail has read the run itself.
    pub(crate) fn cancel_from_list(&mut self, cx: &mut Context<'_, Self>) {
        if self.latest(cx).is_none_or(RunDetail::is_running) {
            self.send_cancel(cx);
        }
    }

    fn send_cancel(&mut self, cx: &mut Context<'_, Self>) {
        if self.may_write(cx) {
            self.submit(
                RunWrite::Cancel {
                    run_id: self.run_id,
                },
                cx,
            );
            self.cancel_wait = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(FORCE_CANCEL_AFTER).await;
                this.update(cx, |this, cx| {
                    this.cancel_wait = None;
                    this.force_offered = true;
                    cx.notify();
                })
                .ok();
            }));
        }
    }

    /// Asks before force-cancelling the run (offered once a cancel did not end it).
    pub(crate) fn ask_force_cancel(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if !self.force_offered || !self.may_write(cx) {
            return;
        }
        let detail = cx.entity().downgrade();
        ConfirmDialog::open(
            "Force cancel this run?",
            FORCE_CANCEL_SENTENCE,
            "Force cancel",
            move |_, cx| {
                detail
                    .update(cx, |detail, cx| {
                        let run_id = detail.run_id;
                        detail.submit(RunWrite::ForceCancel { run_id }, cx);
                    })
                    .ok();
            },
            window,
            cx,
        );
    }

    /// Approves a fork's run waiting for approval.
    pub(crate) fn approve(&mut self, cx: &mut Context<'_, Self>) {
        if self.may_write(cx)
            && self
                .latest(cx)
                .is_some_and(|detail| detail.run.state == RunState::ActionRequired)
        {
            self.submit(
                RunWrite::Approve {
                    run_id: self.run_id,
                },
                cx,
            );
        }
    }

    /// Opens the run on GitHub.
    pub(crate) fn open_on_github(&self, cx: &mut App) {
        if let Some(detail) = self.detail(cx) {
            let url = detail.run.html_url.clone();
            github_status::open_web(&url, cx);
        }
    }

    /// The shown job's whole log, once the job finished and its log loaded: what "Copy log"
    /// and "Save log…" take.
    fn whole_log(&self, cx: &App) -> Option<Arc<[u8]>> {
        let shown = self.shown_key(cx)?;
        self.job_log
            .as_ref()
            .filter(|(key, _)| *key == shown)
            .map(|(_, log)| log.clone())
    }

    /// Copies the shown job's whole log as text.
    fn copy_log(&self, cx: &mut App) {
        if let Some(log) = self.whole_log(cx) {
            let text = String::from_utf8_lossy(&log).into_owned();
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
        }
    }

    /// Asks where to save the shown job's whole log (the job's name, `.log`), then writes it
    /// there as GitHub served it; a toast says where it went or why it did not.
    fn save_log(&self, cx: &mut Context<'_, Self>) {
        let (Some(log), Some(suggested)) = (
            self.whole_log(cx),
            self.job(cx).map(|job| file_name(&job.name, "log")),
        ) else {
            return;
        };
        let answer = cx.prompt_for_new_path(&downloads_folder(), Some(&suggested));
        cx.spawn(async move |_, cx| {
            let target = match SaveAnswer::of(answer.await) {
                SaveAnswer::Chosen(target) => target,
                SaveAnswer::Dismissed => return,
                SaveAnswer::NoDialog => {
                    let notice = NewNotice::error("Couldn't open the save dialog");
                    cx.update(|cx| notices::post(notice, cx));
                    return;
                }
            };
            let written = cx
                .background_spawn({
                    let target = target.clone();
                    async move { std::fs::write(&target, &log) }
                })
                .await;
            let name = target
                .file_name()
                .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
            let notice = match written {
                Ok(()) => NewNotice::success(format!("Saved {name}")),
                Err(error) => {
                    NewNotice::error(format!("Couldn't save {name}")).detail(error.to_string())
                }
            };
            cx.update(|cx| notices::post(notice, cx));
        })
        .detach();
    }

    /// Copies the run's page on GitHub.
    pub(crate) fn copy_link(&self, cx: &mut App) {
        if let Some(detail) = self.detail(cx) {
            let url = detail.run.html_url.clone();
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(url));
        }
    }

    /// Opens the run's workflow file, as it was at the run's commit, on GitHub.
    pub(crate) fn open_workflow_file(&self, cx: &mut App) {
        if let Some(url) = self
            .detail(cx)
            .and_then(|detail| detail.run.workflow_file_url())
        {
            github_status::open_web(&url, cx);
        }
    }

    /// Opens an annotation's file at its line in the editor ([`annotations::open`]: a run of
    /// another repository has no working tree here, and says so).
    fn open_annotation(&self, path: &str, line: u32, cx: &mut App) {
        annotations::open(&self.repo, path, line, cx);
    }

    fn render_header(
        &self,
        run: &WorkflowRun,
        detail: &RunDetail,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        // Run controls act on the latest attempt.
        let earlier = self.earlier_attempt().is_some();
        let writes = self.may_write(cx) && !earlier;
        let elsewhere = self.is_elsewhere(cx);
        let latest = self
            .sync
            .read(cx)
            .latest()
            .map_or(run.attempt, |latest| latest.run.attempt);
        let shown_attempt = self.attempts.earlier().unwrap_or(latest);
        let theme = cx.theme();
        let colors = theme.colors;
        let status = Status::of_run(run.state);
        let running = detail.is_running();
        let failed = detail.has_failures();
        let busy = self.write_task.is_some();
        let mut actions = div()
            .debug_selector(|| "actions-detail-actions".into())
            .flex()
            .flex_none()
            .items_center()
            .gap_2();
        if writes && run.state == RunState::ActionRequired {
            actions = actions.child(
                Button::new("actions-approve", "Approve and run")
                    .primary()
                    .size(ButtonSize::Sm)
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, _, cx| this.approve(cx))),
            );
        }
        if writes && !running && failed {
            actions = actions.child(
                Button::new("actions-rerun-failed", "Re-run failed jobs")
                    .primary()
                    .size(ButtonSize::Sm)
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, window, cx| this.rerun_failed(window, cx))),
            );
        }
        if writes && !running && run.state != RunState::ActionRequired {
            let button = Button::new("actions-rerun-all", "Re-run all jobs")
                .size(ButtonSize::Sm)
                .disabled(busy)
                .on_click(cx.listener(|this, _, window, cx| this.rerun_all(window, cx)));
            actions = actions.child(if failed { button } else { button.primary() });
        }
        if writes && running {
            actions = actions.child(
                Button::new("actions-cancel", "Cancel run")
                    .size(ButtonSize::Sm)
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
            );
        }
        if writes && running && self.force_offered {
            actions = actions.child(
                Button::new("actions-force-cancel", "Force cancel…")
                    .danger()
                    .size(ButtonSize::Sm)
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.ask_force_cancel(window, cx);
                    })),
            );
        }
        let picker = (latest > 1).then(|| {
            let view = cx.entity().downgrade();
            div()
                .debug_selector(|| "actions-attempt".into())
                .flex_none()
                .child(attempt_picker(
                    latest,
                    shown_attempt,
                    move |number, _, cx| {
                        view.update(cx, |this, cx| this.show_attempt(number, cx))
                            .ok();
                    },
                ))
        });
        let workflow_file = run.workflow_file_url().is_some().then(|| {
            let button = Button::new("actions-workflow-file", "Workflow file")
                .ghost()
                .size(ButtonSize::Sm)
                .icon(IconName::ExternalLink)
                .tooltip("Open the workflow file at this commit on GitHub", None)
                .on_click(cx.listener(|this, _, _, cx| this.open_workflow_file(cx)));
            // The first link lines up with the title above.
            if picker.is_none() {
                button.flush()
            } else {
                button
            }
        });
        let summary_leads = picker.is_none() && workflow_file.is_none();
        // The form starts on this run's workflow; the screen has the workflows to offer.
        let run_workflow = (writes && !elsewhere).then(|| {
            Button::new("actions-run-workflow", "Run workflow…")
                .ghost()
                .size(ButtonSize::Sm)
                .icon(IconName::CirclePlay)
                .tooltip("Start a run of a workflow by hand", None)
                .on_click(|_, window, cx| window.dispatch_action(Box::new(RunWorkflow), cx))
        });
        // Wraps like the title row: on a narrow detail the links go under the picker.
        let links = div()
            .debug_selector(|| "actions-detail-links".into())
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x_2()
            .gap_y_1()
            .children(picker)
            .children(workflow_file)
            .child(
                Button::new("actions-summary", "Summary on GitHub")
                    .ghost()
                    .when(summary_leads, Button::flush)
                    .size(ButtonSize::Sm)
                    .icon(IconName::ExternalLink)
                    .tooltip("Open the run's summary page on GitHub", None)
                    .on_click(cx.listener(|this, _, _, cx| this.open_on_github(cx))),
            )
            .children(run_workflow);
        let repository = elsewhere.then(|| {
            div()
                .debug_selector(|| "actions-detail-repository".into())
                .min_w_0()
                .truncate()
                .type_style(theme.typography.sm_medium())
                .text_color(colors.text_secondary)
                .child(format!("{}/{}", self.repo.owner, self.repo.name))
        });
        actions = actions.child(
            IconButton::new("actions-copy-link", IconName::Link)
                .size(IconButtonSize::Sm)
                .surface(Surface::Panel)
                .tooltip("Copy link", None)
                .on_click(cx.listener(|this, _, _, cx| this.copy_link(cx))),
        );
        actions = actions.child(
            IconButton::new("actions-open-on-github", IconName::ExternalLink)
                .size(IconButtonSize::Sm)
                .surface(Surface::Panel)
                .tooltip("Open on GitHub", None)
                .on_click(cx.listener(|this, _, _, cx| this.open_on_github(cx))),
        );
        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap_1()
            .px_4()
            .py_3()
            .border_b(metrics::HAIRLINE)
            .border_color(colors.border_subtle)
            .children(repository)
            // On a narrow detail the buttons wrap under the title instead of hiding it.
            .child(
                div()
                    .debug_selector(|| "actions-detail-title-row".into())
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_x_3()
                    .gap_y_2()
                    .child(
                        div()
                            .debug_selector(|| "actions-detail-title".into())
                            .flex_1()
                            .flex_basis(metrics::RUN_TITLE_MIN_WIDTH)
                            .min_w_0()
                            .truncate()
                            .type_style(theme.typography.xl())
                            .text_color(colors.text_primary)
                            .child(run.title.clone()),
                    )
                    .child(actions),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .min_w_0()
                    .type_style(theme.typography.sm())
                    .font_features(Typography::tabular_features())
                    .text_color(colors.text_secondary)
                    .child(div().flex_none().child(StateChip::new(
                        status.icon,
                        state_label(run.state),
                        status.tone,
                    )))
                    .child(
                        div()
                            .debug_selector(|| "actions-detail-meta".into())
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(header_meta(run)),
                    )
                    .child(div().flex_none().child(run_age(run))),
            )
            .child(links)
            .when_some(self.write_error.clone(), |header, error| {
                header.child(div().pt_2().child(Banner::new(
                    "actions-write-error",
                    Tone::Danger,
                    error,
                )))
            })
            .into_any_element()
    }

    fn render_annotations(
        &self,
        detail: &RunDetail,
        cx: &mut Context<'_, Self>,
    ) -> Option<AnyElement> {
        if detail.annotations.is_empty() {
            return None;
        }
        let theme = cx.theme();
        let colors = theme.colors;
        let count = |level| {
            detail
                .annotations
                .iter()
                .filter(|annotation| annotation.annotation.level == level)
                .count()
        };
        let plural = |count: usize, word: &str| {
            format!("{count} {word}{}", if count == 1 { "" } else { "s" })
        };
        let summary: Vec<String> = [
            (count(AnnotationLevel::Failure), "error"),
            (count(AnnotationLevel::Warning), "warning"),
            (count(AnnotationLevel::Notice), "notice"),
        ]
        .into_iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, word)| plural(count, word))
        .collect();
        let open = !self.annotations_folded;
        let header = div()
            .id("actions-annotations-toggle")
            .debug_selector(|| "actions-annotations-toggle".into())
            .flex()
            .items_center()
            .gap_1()
            .h(cx.theme().list_row_height())
            .px_2()
            .rounded(metrics::RADIUS_SM)
            .cursor_pointer()
            .hover_fill(colors.hover_panel)
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.annotations_folded = !this.annotations_folded;
                cx.notify();
            }))
            .child(
                Icon::new(if open {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                })
                .size(metrics::ICON_SM)
                .color(colors.text_tertiary),
            )
            .child(
                div()
                    .type_style(theme.typography.sm_medium())
                    .text_color(colors.text_primary)
                    .child(summary.join(", ")),
            );
        let rows = open.then(|| {
            div()
                .id("actions-annotation-rows")
                .debug_selector(|| "actions-annotation-rows".into())
                .flex()
                .flex_col()
                .gap_px()
                .max_h(cx.theme().list_row_height() * ANNOTATION_ROWS_SHOWN)
                .overflow_y_scroll()
                .children(
                    detail
                        .annotations
                        .iter()
                        .enumerate()
                        .map(|(index, item)| self.render_annotation(index, item, cx)),
                )
        });
        Some(
            div()
                .debug_selector(|| "actions-annotations".into())
                .flex()
                .flex_col()
                .flex_none()
                .px_2()
                .py_1()
                .border_b(metrics::HAIRLINE)
                .border_color(colors.border_subtle)
                .child(header)
                .children(rows)
                .into_any_element(),
        )
    }

    /// One annotation ([`annotations::annotation_row`]): a click selects its job and opens its
    /// file; the chevron opens a message of several lines.
    fn render_annotation(
        &self,
        index: usize,
        item: &JobAnnotation,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let path = item.annotation.path.clone();
        let line = item.annotation.start_line;
        let job_id = item.job_id;
        annotations::annotation_row(
            "actions-annotation",
            index,
            &item.annotation,
            self.open_annotations.contains(&index),
            cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.select_job(job_id, cx);
                this.open_annotation(&path, line, cx);
            }),
            cx.listener(move |this, _: &ClickEvent, _, cx| {
                if !this.open_annotations.remove(&index) {
                    this.open_annotations.insert(index);
                }
                cx.notify();
            }),
            cx,
        )
    }

    fn render_jobs(
        &mut self,
        detail: &RunDetail,
        window: &Window,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        // The artifacts are the run's, listed with its latest attempt.
        let artifacts = (!detail.artifacts.is_empty() && self.earlier_attempt().is_none())
            .then(|| self.artifacts.clone());
        let focused = self.jobs_focus.contains_focused(window, cx);
        let ring = panes::ring(&self.jobs_focus, window, cx);
        let shown = self.job(cx).map(|job| job.id);
        let complete = !self.sync.read(cx).is_partial();
        self.reveal_job(shown, complete, detail);
        let theme = cx.theme();
        let colors = theme.colors;
        // The chosen job reads as selected in a focused list while the jobs have focus.
        let selected_fill = if focused {
            colors.accent_subtle
        } else {
            colors.sel_panel
        };
        let rows = detail.jobs.iter().enumerate().map(|(index, job)| {
            let status = Status::of_run(job.state);
            let selected = shown == Some(job.id);
            let id = job.id;
            let icon: AnyElement = if status.spinning {
                Spinner::new(("actions-job-spinner", index))
                    .size(metrics::ICON_MD)
                    .color(status.tone.color(&colors))
                    .immediate()
                    .into_any_element()
            } else {
                Icon::new(status.icon)
                    .color(status.tone.color(&colors))
                    .into_any_element()
            };
            div()
                .id(("actions-job", index))
                .debug_selector(move || format!("actions-job-{index}"))
                .flex()
                .items_center()
                .gap_2()
                .h(cx.theme().list_row_height())
                .px_2()
                .rounded(metrics::RADIUS_MD)
                .cursor_pointer()
                .when(selected, |row| row.bg(selected_fill))
                .hover_fill((!selected).then_some(colors.hover_panel))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.select_job(id, cx)))
                .child(icon)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .type_style(theme.typography.md())
                        .text_color(colors.text_primary)
                        .child(job.name.clone()),
                )
                .child(
                    div()
                        .flex_none()
                        .type_style(theme.typography.sm())
                        .font_features(Typography::tabular_features())
                        .text_color(colors.text_secondary)
                        .child(duration_text(job.duration(now()))),
                )
        });
        let jobs = div()
            .id("actions-jobs")
            .debug_selector(|| "actions-jobs".into())
            .key_context("RunJobs Menu")
            .track_focus(&self.jobs_focus)
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.step_job(1, cx)))
            .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| this.step_job(-1, cx)))
            .on_action(cx.listener(|this, _: &SelectFirst, _, cx| this.step_job(isize::MIN, cx)))
            .on_action(cx.listener(|this, _: &SelectLast, _, cx| this.step_job(isize::MAX, cx)))
            .on_action(cx.listener(|this, _: &Confirm, window, cx| {
                this.log.focus_handle(cx).focus(window, cx);
            }))
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.jobs_scroll)
            .gap_px()
            .p_2()
            .border_r(metrics::HAIRLINE)
            .border_color(colors.border_subtle)
            .child(section_label("Jobs", cx))
            .children(rows)
            .children(artifacts)
            .children(ring);
        // The column narrows first when a small window leaves the log too little room.
        div()
            .relative()
            .flex_basis(metrics::RUN_JOBS_WIDTH)
            .flex_shrink_1()
            .min_w(metrics::RUN_JOBS_MIN_WIDTH)
            .h_full()
            .child(jobs)
            .child(
                ScrollbarOverlay::new("actions-jobs-scrollbar", self.jobs_scroll.clone())
                    .persistent(),
            )
            .into_any_element()
    }

    /// Brings the shown job into the jobs list's view when it changes, or when the run's
    /// partial value (run and jobs) becomes complete: a run with many jobs opens on its failed
    /// one, which can be far down.
    fn reveal_job(&mut self, shown: Option<u64>, complete: bool, detail: &RunDetail) {
        if self.revealed_job == Some((shown, complete)) {
            return;
        }
        self.revealed_job = Some((shown, complete));
        if let Some(index) = detail.jobs.iter().position(|job| Some(job.id) == shown) {
            // The list's first child is its "Jobs" heading.
            self.jobs_scroll.scroll_to_item(index + 1);
        }
    }

    fn render_log_pane(&self, cx: &mut Context<'_, Self>) -> AnyElement {
        let writes = self.may_write(cx) && self.earlier_attempt().is_none();
        let theme = cx.theme();
        let colors = theme.colors;
        let Some(job) = self.job(cx).cloned() else {
            return Placeholder::new(
                "actions-log-no-jobs",
                EmptyState::new("This run has no jobs yet."),
            )
            .into_any_element();
        };
        let running = !job.state.is_terminal();
        let error = self.log_errors.get(&(job.id, job.attempt)).cloned();
        let toolbar = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .h(cx.theme().panel_header_height())
            .px_3()
            .border_b(metrics::HAIRLINE)
            .border_color(colors.border_subtle)
            // The job's name keeps its width; the runner takes what is left, and its
            // ellipsis comes first.
            .child(
                div()
                    .debug_selector(|| "actions-job-title".into())
                    .min_w_0()
                    .truncate()
                    .type_style(theme.typography.md_medium())
                    .text_color(colors.text_primary)
                    .child(job.name.clone()),
            )
            .child(
                div()
                    .debug_selector(|| "actions-job-runner".into())
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .type_style(theme.typography.sm())
                    .text_color(colors.text_secondary)
                    .children(job.runner_name.clone().map(|runner| format!("Runner: {runner}"))),
            )
            .when(writes && job.state.is_terminal(), |bar| {
                let job_id = job.id;
                bar.child(
                    Button::new("actions-rerun-job", "Re-run job")
                        .ghost()
                        .size(ButtonSize::Sm)
                        .disabled(self.write_task.is_some())
                        .on_click(cx.listener(move |_, _, window, cx| {
                            Self::ask_rerun(RerunTarget::Job(job_id), window, cx);
                        })),
                )
            })
            .when_some(job.html_url.clone().filter(|_| running), |bar, url| {
                bar.child(
                    Button::new("actions-live-log", "Live log")
                        .ghost()
                        .size(ButtonSize::Sm)
                        .icon(IconName::ExternalLink)
                        .tooltip("Open the live log on GitHub", None)
                        .on_click(move |_, _, cx| github_status::open_web(&url, cx)),
                )
            })
            .when(self.whole_log(cx).is_some(), |bar| {
                bar.child(
                    IconButton::new("actions-copy-log", IconName::Copy)
                        .size(IconButtonSize::Sm)
                        .tooltip("Copy log", None)
                        .on_click(cx.listener(|this, _, _, cx| this.copy_log(cx))),
                )
                .child(
                    IconButton::new("actions-save-log", IconName::Download)
                        .size(IconButtonSize::Sm)
                        .tooltip("Save log…", None)
                        .on_click(cx.listener(|this, _, _, cx| this.save_log(cx))),
                )
            });
        let body: AnyElement = if job.steps.is_empty() {
            Placeholder::new(
                "actions-log-no-steps",
                EmptyState::new(if running {
                    "This job is waiting for a runner."
                } else {
                    "This job ran no steps."
                }),
            )
            .into_any_element()
        } else {
            self.log.clone().into_any_element()
        };
        div()
            .debug_selector(|| "actions-log-pane".into())
            .flex()
            .flex_col()
            .flex_1()
            .min_w(metrics::RUN_LOG_MIN_WIDTH)
            .h_full()
            .child(toolbar)
            .when_some(error, |pane, error| {
                pane.child(div().p_2().child(Banner::new(
                    "actions-log-error",
                    Tone::Warning,
                    error,
                )))
            })
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }
}

/// The header's line under the title: the workflow (unless the title is its name, which the
/// title then already says) and the run's details.
fn header_meta(run: &WorkflowRun) -> String {
    match distinct_title(run) {
        Some(_) => format!("{} · {}", run.workflow_name, run_meta(run)),
        None => run_meta(run),
    }
}

/// A small heading over a column's group ("Jobs", "Artifacts").
pub(super) fn section_label(label: &'static str, cx: &App) -> AnyElement {
    let theme = cx.theme();
    div()
        .px_2()
        .pb_1()
        .type_style(theme.typography.sm_medium())
        .text_color(theme.colors.text_tertiary)
        .child(label)
        .into_any_element()
}

/// The account `repo`'s logs are read with now.
fn reader_of(repo: &RemoteRepo, cx: &App) -> Option<AccountKey> {
    let session = AppState::global(cx).session.read(cx);
    session
        .account_for_repo(repo)
        .map(|account| account.key.clone())
}

/// The words for a log that could not be read.
fn log_error_text(error: &LogError) -> String {
    match error {
        LogError::Api(ApiError::NotFound) => {
            "This log is no longer available on GitHub (logs are kept for a limited time)."
                .to_owned()
        }
        other => format!("Couldn't load the log: {other}"),
    }
}

impl Focusable for RunDetailView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for RunDetailView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let sync = self.sync.read(cx);
        // The run and its jobs draw as soon as the first round trip brings them (the
        // progressive fetch's partial value); artifacts and annotations fill in after. Shared,
        // never copied per frame.
        let detail = match self.attempts.detail() {
            Some(earlier) => Some(earlier.clone()),
            None => sync.latest_arc(),
        };
        let reviewing = self.earlier_attempt().is_none() && self.deployments.read(cx).is_shown(cx);
        let loading = sync.is_loading() || sync.is_fetching();
        let problem = sync.problem().cloned();
        let synced_at = sync.synced_at();
        let content: AnyElement = match (detail, problem) {
            (Some(detail), problem) => div()
                .flex()
                .flex_col()
                .size_full()
                .child(self.render_header(&detail.run, &detail, cx))
                .children(problem.and_then(|problem| {
                    let this = cx.entity().downgrade();
                    github_status::banner("run-detail-banner", &problem, synced_at, move |_, cx| {
                        this.update(cx, Self::refresh).ok();
                    })
                    .map(|banner| div().flex_none().px_4().pt_2().child(banner))
                }))
                .children(reviewing.then(|| self.deployments.clone()))
                .children(self.render_annotations(&detail, cx))
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .min_h_0()
                        .child(self.render_jobs(&detail, window, cx))
                        .child(self.render_log_pane(cx)),
                )
                .into_any_element(),
            (None, Some(problem)) if !loading => {
                let text = match &problem {
                    lycoris_state::ScopeProblem::NoAccess => {
                        "This account can't see this workflow run.".to_owned()
                    }
                    other => github_status::message(other),
                };
                let this = cx.entity().downgrade();
                github_status::problem_state_with(
                    "actions-detail-problem",
                    "actions-detail-retry",
                    &problem,
                    text,
                    move |_, cx| {
                        // Gone with the run: nothing left to ask for.
                        this.update(cx, Self::refresh).ok();
                    },
                )
            }
            (None, _) => Placeholder::spinner("actions-detail-loading", "actions-detail-spinner")
                .into_any_element(),
        };
        div()
            .id("actions-detail")
            .track_focus(&self.focus)
            .size_full()
            .child(content)
    }
}
