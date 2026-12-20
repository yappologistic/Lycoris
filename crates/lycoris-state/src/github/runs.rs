//! GitHub Actions in the state layer: the scopes the Actions screen and the checks view render,
//! each over [`ScopeSync`](crate::ScopeSync), and the run controls as writes.
//!
//! - [`RunListScope`]: the first page of a repository's workflow runs for a [`RunFilter`].
//!   Cached in the `workflow_runs` table, so any filter shows the cached rows that
//!   match it before the first answer. Polled every 30 s while a listed run is in progress,
//!   else every 2 minutes; each poll is a conditional request, free when nothing changed.
//!   Views share one poller per repository and filter through [`RunLists`] (the sidebar's
//!   Actions badge and the Actions screen's list both show the current branch's runs), so a
//!   list shown twice is still asked once per poll.
//! - [`WorkflowsScope`]: the repository's workflows, for the Workflow filter. Read on show.
//! - [`RunDetailScope`]: one run with its jobs and steps, and once it finished its artifacts
//!   and its jobs' annotations. Polled every 5 s while anything runs
//!   and not at all once everything is terminal; the run and its jobs are both conditional
//!   requests, so a poll that finds nothing new costs two free 304s.
//! - [`CommitChecksScope`]: everything that ran for one commit: the latest run of each
//!   workflow with its jobs (jobs read for the runs that were not skipped, in parallel), and
//!   the check runs of other apps with their output, and the commit
//!   statuses of the services that report that way. Polled every 10 s while a check or a
//!   status is pending.
//!
//! Re-run, cancel and approve are [`RunWrite`]s sent through the write queue with
//! [`submit_run_write`], which shows the change on the run at once (the run turns queued) and
//! refreshes the scopes it names when GitHub confirms.
//!
//! # Deployment review
//!
//! A run in [`RunState::Waiting`] waits on protected environments. [`RunDetailScope`] reads
//! them (`pending_deployments`) in the same fetch as the run, and only when the run or its
//! jobs changed: a poll answered 304 keeps the list it has, so a waiting run costs no request
//! beyond its two conditional ones however long it waits. A review is a queued write
//! ([`submit_deployment_review`]): the reviewed environments leave the list at once and come
//! back if GitHub refuses.
//!
//! # Earlier attempts
//!
//! [`load_run_attempt`] reads one earlier attempt and its jobs, when the attempt picker asks
//! for it and never otherwise. A finished attempt no longer changes, so nothing polls it.
//!
//! # Running a workflow
//!
//! Whether a workflow can be started by hand, and with which inputs, is only written in its
//! file. [`load_dispatch_trigger`] reads the file from the default branch once per workflow
//! and default-branch head for the rest of the run and keeps the parsed trigger in memory;
//! [`cached_dispatch_trigger`] answers on the spot, so the form of a workflow opened before
//! draws in its first frame and sends nothing. [`submit_workflow_dispatch`] starts the run
//! through the write queue. Signing out and "Clear cache" forget the kept triggers
//! ([`crate::clear_github_memory`]).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use chrono::Utc;
use futures::FutureExt as _;
use futures::future::{BoxFuture, Shared};
use gpui::{
    App, AppContext as _, Context, Entity, EntityId, Global, Subscription, Task, WeakEntity,
};
use lycoris_git::RemoteRepo;
use lycoris_github::{
    Annotation, ApiError, Artifact, CheckOutcome, CheckRunDetail, Client, CommitStatus,
    DeploymentReview, DispatchTrigger, DispatchedRun, Fetched, Job, PendingDeployment, RepoRef,
    RunFilter, RunState, RunValidators, RunWrite, StatusFilter, Workflow, WorkflowDispatch,
    WorkflowRun,
};
use lycoris_store::{AccountKey, CacheDb, CachedDetail, CachedRun, StoreError};
use serde::{Deserialize, Serialize};

use super::hovercards::Recent;
use super::{cached_repo_id, repo_ref};
use crate::github::scope::{
    FetchContext, GitHubContext, GitHubScope, Partial, ScopeAnswer, ScopeSync,
};
use crate::github::writes::{NewWrite, WriteError};

/// How often a runs list is polled while one of its runs is queued or in progress.
pub const RUN_LIST_ACTIVE_POLL: Duration = Duration::from_secs(30);

/// How often a runs list is polled when nothing in it is running.
pub const RUN_LIST_IDLE_POLL: Duration = Duration::from_secs(120);

/// How often a run's jobs are polled while one of them is queued or running.
pub const RUN_DETAIL_POLL: Duration = Duration::from_secs(5);

/// How often a commit's checks are polled while one of them is pending.
pub const COMMIT_CHECKS_POLL: Duration = Duration::from_secs(10);

/// Cached runs read to answer a filter before the first fetch: the rows cache eviction keeps
/// for every repository whatever their age, so the list read back is never cut short.
const CACHED_RUNS: usize = lycoris_store::RUNS_KEPT;

/// Check runs whose annotations a finished run's detail reads at most.
const MAX_ANNOTATED_JOBS: usize = 10;

/// Workflow runs of one commit whose jobs the checks view reads at most (one request each,
/// all in flight together).
const MAX_COMMIT_RUNS: usize = 20;

/// How many workflow dispatch trigger definitions are kept in memory.
const DISPATCH_TRIGGERS_CAPACITY: usize = 128;

/// A stored detail body, `None` (with a log line) when this build cannot read it.
fn read_detail<T: for<'de> Deserialize<'de>>(
    cache: &CacheDb,
    key: &str,
) -> Result<Option<T>, StoreError> {
    let Some(row) = cache.detail(key)? else {
        return Ok(None);
    };
    match serde_json::from_slice(&row.body) {
        Ok(value) => Ok(Some(value)),
        Err(error) => {
            tracing::warn!(%error, "ignoring a cached Actions value this build cannot read");
            Ok(None)
        }
    }
}

fn write_detail<T: Serialize>(
    cache: &CacheDb,
    key: String,
    host: &str,
    closed: bool,
    updated_at: chrono::DateTime<Utc>,
    value: &T,
) -> Result<(), StoreError> {
    let Ok(body) = serde_json::to_vec(value) else {
        // Plain structs with string keys always serialize; nothing to cache otherwise.
        return Ok(());
    };
    cache.put_detail(&CachedDetail {
        scope: key,
        host: host.to_owned(),
        closed,
        updated_at,
        synced_at: Utc::now(),
        body,
    })
}

/// Whether `run` matches `filter` (for showing cached rows before the first fetch).
pub fn run_matches(run: &WorkflowRun, filter: &RunFilter) -> bool {
    let text = |wanted: &Option<String>, have: Option<&str>| {
        wanted
            .as_deref()
            .filter(|wanted| !wanted.is_empty())
            .is_none_or(|wanted| have == Some(wanted))
    };
    let status = filter.status.is_none_or(|status| match status {
        StatusFilter::Queued => run.state == RunState::Queued,
        StatusFilter::InProgress => run.state == RunState::InProgress,
        StatusFilter::Waiting => run.state == RunState::Waiting,
        StatusFilter::Completed => run.state.is_terminal(),
        StatusFilter::Success => run.state == RunState::Success,
        StatusFilter::Failure => run.state == RunState::Failure,
        StatusFilter::Cancelled => run.state == RunState::Cancelled,
        StatusFilter::Skipped => run.state == RunState::Skipped,
        StatusFilter::ActionRequired => run.state == RunState::ActionRequired,
    });
    filter.workflow.is_none_or(|id| run.workflow_id == id)
        && text(&filter.branch, run.branch.as_deref())
        && text(&filter.event, Some(&run.event))
        && text(&filter.actor, run.actor.as_deref())
        && text(&filter.head_sha, Some(&run.head_sha))
        && status
}

/// What a runs list shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunList {
    /// Newest first.
    pub runs: Vec<WorkflowRun>,
    /// How many runs match in all; `None` while only the cache was read.
    pub total_count: Option<u64>,
}

impl RunList {
    /// Whether a listed run is queued, waiting or in progress.
    pub fn any_running(&self) -> bool {
        self.runs.iter().any(|run| !run.state.is_terminal())
    }

    /// The newest run of each workflow, in list order: the default view.
    pub fn latest_per_workflow(&self) -> Vec<&WorkflowRun> {
        let mut seen = HashSet::new();
        self.runs
            .iter()
            .filter(|run| seen.insert(run.workflow_id))
            .collect()
    }
}

/// The first page of a repository's runs for one filter ([`ScopeSync`] scope).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunListScope {
    /// The repository.
    pub repo: RemoteRepo,
    /// What to list.
    pub filter: RunFilter,
}

impl GitHubScope for RunListScope {
    type Value = RunList;

    fn host(&self) -> &str {
        &self.repo.host
    }

    fn key(&self) -> String {
        let filter = &self.filter;
        let mut key = format!("repos/{}/{}/actions/runs", self.repo.owner, self.repo.name);
        let fields = [
            ("workflow", filter.workflow.map(|id| id.to_string())),
            ("branch", filter.branch.clone()),
            (
                "status",
                filter.status.map(|status| status.as_query().to_owned()),
            ),
            ("event", filter.event.clone()),
            ("actor", filter.actor.clone()),
            ("head_sha", filter.head_sha.clone()),
        ];
        let mut separator = '?';
        for (name, value) in fields {
            if let Some(value) = value.filter(|value| !value.is_empty()) {
                key.push(separator);
                key.push_str(name);
                key.push('=');
                key.push_str(&value);
                separator = '&';
            }
        }
        key
    }

    fn read_cache(&self, cache: &CacheDb) -> Result<Option<RunList>, StoreError> {
        let Some(repo) = cache.repo_id(&self.repo.host, &self.repo.owner, &self.repo.name)? else {
            return Ok(None);
        };
        let runs: Vec<WorkflowRun> = cache
            .runs(repo, CACHED_RUNS)?
            .iter()
            // A row this build cannot read is left out rather than failing the list.
            .filter_map(|row| serde_json::from_str::<WorkflowRun>(&row.json).ok())
            .filter(|run| run_matches(run, &self.filter))
            .take(lycoris_github::RUNS_PER_PAGE as usize)
            .collect();
        Ok((!runs.is_empty()).then_some(RunList {
            runs,
            total_count: None,
        }))
    }

    fn write_cache(&self, cache: &CacheDb, value: &RunList) -> Result<(), StoreError> {
        let repo = cached_repo_id(cache, &self.repo.host, &self.repo.owner, &self.repo.name)?;
        let rows: Vec<CachedRun> = value
            .runs
            .iter()
            .filter_map(|run| {
                let json = serde_json::to_string(run).ok()?;
                Some(CachedRun {
                    repo,
                    id: i64::try_from(run.id).ok()?,
                    workflow_id: i64::try_from(run.workflow_id).ok()?,
                    head_branch: run.branch.clone(),
                    event: run.event.clone(),
                    status: state_word(run.state).to_owned(),
                    conclusion: None,
                    actor: run.actor.clone(),
                    updated_at: run.updated_at,
                    json,
                })
            })
            .collect();
        cache.upsert_runs(&rows)
    }

    fn fetch(
        &self,
        client: Client,
        context: FetchContext,
    ) -> BoxFuture<'static, Result<ScopeAnswer<RunList>, ApiError>> {
        let repo = repo_ref(&self.repo);
        let filter = self.filter.clone();
        Box::pin(async move {
            let fetched = client
                .workflow_runs(&repo, &filter, 1, context.etag.as_deref())
                .await?;
            Ok(match fetched {
                Fetched::Fresh { value, etag, .. } => ScopeAnswer::Fresh {
                    value: RunList {
                        runs: value.runs,
                        total_count: Some(value.total_count),
                    },
                    etag,
                    last_modified: None,
                    cursor: None,
                },
                Fetched::NotModified => ScopeAnswer::NotModified,
            })
        })
    }

    fn next_poll(&self, value: Option<&RunList>) -> Option<Duration> {
        Some(if value.is_some_and(RunList::any_running) {
            RUN_LIST_ACTIVE_POLL
        } else {
            RUN_LIST_IDLE_POLL
        })
    }
}

/// The `status` column word of a run's state, for the cache's index columns.
fn state_word(state: RunState) -> &'static str {
    match state {
        RunState::Queued => "queued",
        RunState::Waiting => "waiting",
        RunState::InProgress => "in_progress",
        RunState::Success
        | RunState::Failure
        | RunState::Cancelled
        | RunState::Skipped
        | RunState::Neutral
        | RunState::ActionRequired => "completed",
    }
}

/// The runs-list pollers of the app, one per repository and filter however many views show
/// it: a GPUI entity, one per app. A view asks [`RunLists::watch`] for its scope and gets a
/// [`RunListWatch`]; every watch of the same scope shares one [`ScopeSync`], which polls
/// while any of its watches is shown and stops when the last shown one hides or is dropped.
/// The poller itself goes with the last watch.
pub struct RunLists {
    context: GitHubContext,
    /// By host and scope key.
    entries: HashMap<String, RunListEntry>,
}

/// One shared poller and who watches it.
struct RunListEntry {
    sync: WeakEntity<ScopeSync<RunListScope>>,
    /// Each live watch: whether it is shown, and the subscription that forgets it on release.
    watchers: HashMap<EntityId, (bool, Subscription)>,
}

impl std::fmt::Debug for RunLists {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunLists")
            .field("pollers", &self.entries.len())
            .finish_non_exhaustive()
    }
}

impl RunLists {
    /// No pollers yet; they are made over `context` as views ask for them.
    pub fn new(context: GitHubContext) -> RunLists {
        RunLists {
            context,
            entries: HashMap::new(),
        }
    }

    /// A watch of `scope`'s runs, sharing the poller of every other watch of the same
    /// repository and filter (made now when there is none). The watch starts hidden.
    pub fn watch(
        &mut self,
        scope: RunListScope,
        cx: &mut Context<'_, Self>,
    ) -> Entity<RunListWatch> {
        let key = format!("{}/{}", scope.repo.host, scope.key());
        let existing = self
            .entries
            .get(&key)
            .and_then(|entry| entry.sync.upgrade());
        let sync = existing.unwrap_or_else(|| {
            let context = self.context.clone();
            let sync = cx.new(|cx| ScopeSync::new(scope, context, cx));
            self.entries.insert(
                key.clone(),
                RunListEntry {
                    sync: sync.downgrade(),
                    watchers: HashMap::new(),
                },
            );
            sync
        });
        let lists = cx.weak_entity();
        let watch = cx.new(|_| RunListWatch {
            sync,
            key: key.clone(),
            lists,
        });
        let id = watch.entity_id();
        let release = cx.observe_release(&watch, move |lists, _, cx| lists.forget(&key, id, cx));
        if let Some(entry) = self.entries.get_mut(&watch.read(cx).key) {
            entry.watchers.insert(id, (false, release));
        }
        watch
    }

    /// Records whether watch `id` of `key` is shown, and shows or hides the poller.
    fn set_shown(&mut self, key: &str, id: EntityId, shown: bool, cx: &mut Context<'_, Self>) {
        if let Some((watch_shown, _)) = self
            .entries
            .get_mut(key)
            .and_then(|entry| entry.watchers.get_mut(&id))
        {
            *watch_shown = shown;
        }
        self.apply_shown(key, cx);
    }

    /// Forgets a released watch; the poller hides if no other watch shows it.
    fn forget(&mut self, key: &str, id: EntityId, cx: &mut Context<'_, Self>) {
        let Some(entry) = self.entries.get_mut(key) else {
            return;
        };
        entry.watchers.remove(&id);
        if entry.watchers.is_empty() {
            self.entries.remove(key);
        } else {
            self.apply_shown(key, cx);
        }
    }

    /// Shows the poller of `key` while any of its watches is shown.
    fn apply_shown(&self, key: &str, cx: &mut Context<'_, Self>) {
        let Some(entry) = self.entries.get(key) else {
            return;
        };
        let shown = entry.watchers.values().any(|(shown, _)| *shown);
        if let Some(sync) = entry.sync.upgrade() {
            sync.update(cx, |sync, cx| sync.set_shown(shown, cx));
        }
    }
}

/// One view's watch of a shared runs list ([`RunLists::watch`]): a GPUI entity the view keeps
/// as long as it shows the list. Dropping it is the same as hiding it.
pub struct RunListWatch {
    sync: Entity<ScopeSync<RunListScope>>,
    key: String,
    lists: WeakEntity<RunLists>,
}

impl std::fmt::Debug for RunListWatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunListWatch")
            .field("key", &self.key)
            .finish_non_exhaustive()
    }
}

impl RunListWatch {
    /// The shared poller: its value, problem and refresh. Subscribe to it for changes; leave
    /// [`ScopeSync::set_shown`] to [`RunListWatch::set_shown`], or one view would hide the
    /// list from another.
    pub fn sync(&self) -> &Entity<ScopeSync<RunListScope>> {
        &self.sync
    }

    /// This view shows the list (`true`) or no longer does. The shared poller polls while
    /// any watch is shown.
    pub fn set_shown(&mut self, shown: bool, cx: &mut Context<'_, Self>) {
        let (key, id) = (self.key.clone(), cx.entity_id());
        if let Some(lists) = self.lists.upgrade() {
            lists.update(cx, |lists, cx| lists.set_shown(&key, id, shown, cx));
        }
    }
}

/// A repository's workflows ([`ScopeSync`] scope), for the runs list's Workflow filter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowsScope {
    /// The repository.
    pub repo: RemoteRepo,
}

impl GitHubScope for WorkflowsScope {
    type Value = Vec<Workflow>;

    fn host(&self) -> &str {
        &self.repo.host
    }

    fn key(&self) -> String {
        format!(
            "repos/{}/{}/actions/workflows",
            self.repo.owner, self.repo.name
        )
    }

    fn read_cache(&self, cache: &CacheDb) -> Result<Option<Vec<Workflow>>, StoreError> {
        read_detail(cache, &format!("workflows:{}", self.key()))
    }

    fn write_cache(&self, cache: &CacheDb, value: &Vec<Workflow>) -> Result<(), StoreError> {
        let key = format!("workflows:{}", self.key());
        write_detail(cache, key, &self.repo.host, false, Utc::now(), value)
    }

    fn fetch(
        &self,
        client: Client,
        context: FetchContext,
    ) -> BoxFuture<'static, Result<ScopeAnswer<Vec<Workflow>>, ApiError>> {
        let repo = repo_ref(&self.repo);
        Box::pin(async move {
            Ok(client
                .workflows(&repo, context.etag.as_deref())
                .await?
                .into())
        })
    }

    fn next_poll(&self, _value: Option<&Vec<Workflow>>) -> Option<Duration> {
        None
    }
}

/// A job's annotation, with the job it came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobAnnotation {
    /// The job (check run) that reported it.
    pub job_id: u64,
    /// The annotation.
    pub annotation: Annotation,
}

/// What a run's detail shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunDetail {
    /// The run.
    pub run: WorkflowRun,
    /// Its latest attempt's jobs, with steps.
    pub jobs: Vec<Job>,
    /// Its artifacts (read once the run finished).
    pub artifacts: Vec<Artifact>,
    /// Its jobs' annotations (read once the run finished).
    pub annotations: Vec<JobAnnotation>,
    /// The environments it waits on (read while the run is waiting; empty otherwise).
    #[serde(default)]
    pub pending_deployments: Vec<PendingDeployment>,
}

impl RunDetail {
    /// Whether the run or a job still runs, so the detail keeps polling.
    pub fn is_running(&self) -> bool {
        !self.run.state.is_terminal() || self.jobs.iter().any(|job| !job.state.is_terminal())
    }

    /// Whether a job failed or was cancelled ("Re-run failed jobs" is the primary action).
    pub fn has_failures(&self) -> bool {
        self.jobs.iter().any(|job| job.state.is_failure())
    }

    /// Applies `write`'s visible effect: a re-run or approval queues the run (and a job
    /// re-run that job). Idempotent; cancelling shows nothing until GitHub reports it.
    pub fn apply(&mut self, write: RunWrite) {
        match write {
            RunWrite::RerunAll { .. } | RunWrite::RerunFailed { .. } | RunWrite::Approve { .. } => {
                self.run.state = RunState::Queued;
            }
            RunWrite::RerunJob { job_id, .. } => {
                self.run.state = RunState::Queued;
                for job in &mut self.jobs {
                    if job.id == job_id {
                        job.state = RunState::Queued;
                    }
                }
            }
            RunWrite::Cancel { .. } | RunWrite::ForceCancel { .. } => {}
        }
    }

    /// Applies `review`'s visible effect: the reviewed environments no longer wait for the
    /// account. Idempotent. The run itself changes when GitHub reports it (an approval may
    /// still wait on a timer or on another environment).
    pub fn apply_review(&mut self, review: &DeploymentReview) {
        self.pending_deployments
            .retain(|pending| !review.environment_ids.contains(&pending.environment_id));
    }
}

/// One workflow run with its jobs ([`ScopeSync`] scope).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunDetailScope {
    /// The repository.
    pub repo: RemoteRepo,
    /// The run.
    pub run_id: u64,
}

impl RunDetailScope {
    fn detail_key(&self) -> String {
        format!(
            "run:{}/{}/{}#{}",
            self.repo.host, self.repo.owner, self.repo.name, self.run_id
        )
    }
}

impl GitHubScope for RunDetailScope {
    type Value = RunDetail;

    fn host(&self) -> &str {
        &self.repo.host
    }

    fn key(&self) -> String {
        format!(
            "repos/{}/{}/actions/runs/{}",
            self.repo.owner, self.repo.name, self.run_id
        )
    }

    fn read_cache(&self, cache: &CacheDb) -> Result<Option<RunDetail>, StoreError> {
        read_detail(cache, &self.detail_key())
    }

    fn write_cache(&self, cache: &CacheDb, value: &RunDetail) -> Result<(), StoreError> {
        write_detail(
            cache,
            self.detail_key(),
            &self.repo.host,
            !value.is_running(),
            value.run.updated_at,
            value,
        )
    }

    fn fetch(
        &self,
        client: Client,
        context: FetchContext,
    ) -> BoxFuture<'static, Result<ScopeAnswer<RunDetail>, ApiError>> {
        self.fetch_progressive(client, context, Partial::discard())
    }

    /// The run and its jobs (together), then, once the run finished, its artifacts and its
    /// jobs' annotations (together). `partial` gets the run and its jobs before the second
    /// round, so the job list (and the selected job's log) can start a round trip earlier.
    /// A waiting run's environments are read after a run or jobs answer that changed, and
    /// never after a 304.
    fn fetch_progressive(
        &self,
        client: Client,
        context: FetchContext,
        partial: Partial<RunDetail>,
    ) -> BoxFuture<'static, Result<ScopeAnswer<RunDetail>, ApiError>> {
        let repo = repo_ref(&self.repo);
        let run_id = self.run_id;
        Box::pin(async move {
            let validators: RunValidators = context
                .cursor
                .as_deref()
                .and_then(|text| serde_json::from_str(text).ok())
                .unwrap_or_default();
            let Some((run, jobs, validators)) =
                client.run_with_jobs(&repo, run_id, &validators).await?
            else {
                return Ok(ScopeAnswer::NotModified);
            };
            let mut detail = RunDetail {
                run,
                jobs: jobs.jobs,
                artifacts: Vec::new(),
                annotations: Vec::new(),
                pending_deployments: Vec::new(),
            };
            if detail.run.state == RunState::Waiting {
                detail.pending_deployments = waiting_on(&client, &repo, run_id).await?;
            }
            if !detail.is_running() {
                partial.send(detail.clone());
                let artifacts = async {
                    match client.run_artifacts(&repo, run_id, None).await? {
                        Fetched::Fresh { value, .. } => Ok(value.artifacts),
                        Fetched::NotModified => Ok(Vec::new()),
                    }
                };
                let (artifacts, annotations) =
                    futures::future::try_join(artifacts, run_annotations(&client, &repo, &detail))
                        .await?;
                detail.artifacts = artifacts;
                detail.annotations = annotations;
            }
            let cursor = serde_json::to_string(&validators).ok();
            Ok(ScopeAnswer::Fresh {
                value: detail,
                etag: None,
                last_modified: None,
                cursor,
            })
        })
    }

    fn next_poll(&self, value: Option<&RunDetail>) -> Option<Duration> {
        // A run not loaded yet polls like a running one until it is known.
        value
            .is_none_or(RunDetail::is_running)
            .then_some(RUN_DETAIL_POLL)
    }

    fn fresh_for(&self) -> Duration {
        RUN_DETAIL_POLL
    }
}

/// The environments a waiting run waits on. An account that may not see them (GitHub answers
/// 403 or 404 to a reader) sees none, which is not a failure of the run's detail.
async fn waiting_on(
    client: &Client,
    repo: &RepoRef,
    run_id: u64,
) -> Result<Vec<PendingDeployment>, ApiError> {
    match client.pending_deployments(repo, run_id).await {
        Ok(pending) => Ok(pending),
        Err(ApiError::NotFound) => Ok(Vec::new()),
        Err(ApiError::Http { status, .. }) if status.as_u16() == 403 => Ok(Vec::new()),
        Err(error) => Err(error),
    }
}

/// The annotations of a finished run's jobs: the commit's check runs say which jobs (check
/// runs share the job's id) reported any, and only those are read.
async fn run_annotations(
    client: &Client,
    repo: &RepoRef,
    detail: &RunDetail,
) -> Result<Vec<JobAnnotation>, ApiError> {
    let jobs: HashSet<u64> = detail.jobs.iter().map(|job| job.id).collect();
    let check_runs = match client
        .commit_check_runs(repo, &detail.run.head_sha, None)
        .await
    {
        Ok(Fetched::Fresh { value, .. }) => value.runs,
        Ok(Fetched::NotModified) | Err(ApiError::NotFound) => Vec::new(),
        Err(error) => return Err(error),
    };
    let annotated = check_runs
        .iter()
        .filter(|check| jobs.contains(&check.id) && check.annotations_count > 0)
        .take(MAX_ANNOTATED_JOBS)
        .map(|check| async move {
            let fetched = client.check_annotations(repo, check.id, None).await?;
            Ok::<_, ApiError>((check.id, fetched))
        });
    // Each job's annotations are their own request: all in flight together, within the
    // scheduler's per-host limit; kept in the check runs' order.
    let mut annotations = Vec::new();
    for (job_id, fetched) in futures::future::try_join_all(annotated).await? {
        if let Fetched::Fresh { value, .. } = fetched {
            annotations.extend(
                value
                    .annotations
                    .into_iter()
                    .map(|annotation| JobAnnotation { job_id, annotation }),
            );
        }
    }
    Ok(annotations)
}

/// A workflow run of a commit with its jobs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunWithJobs {
    /// The run.
    pub run: WorkflowRun,
    /// Its latest attempt's jobs.
    pub jobs: Vec<Job>,
}

/// Everything that ran for one commit.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitChecks {
    /// The latest GitHub Actions run of each workflow per trigger (`workflow_id` and
    /// `event`), newest first, with its jobs; runs a newer one superseded are left out, as
    /// GitHub's checks tab leaves them. A skipped run's jobs come from the commit's check runs
    /// (they never have steps), so only the other runs' jobs are read.
    pub workflows: Vec<RunWithJobs>,
    /// The check runs other apps reported.
    pub others: Vec<CheckRunDetail>,
    /// The commit statuses reported for the commit: the latest of each context, in GitHub's
    /// order. Absent from a value cached before statuses were read.
    #[serde(default)]
    pub statuses: Vec<CommitStatus>,
}

impl CommitChecks {
    /// Whether anything is still pending, so the view keeps polling.
    pub fn any_pending(&self) -> bool {
        self.workflows.iter().any(|workflow| {
            !workflow.run.state.is_terminal()
                || workflow.jobs.iter().any(|job| !job.state.is_terminal())
        }) || self
            .others
            .iter()
            .any(|check| check.outcome == CheckOutcome::Pending)
            || self
                .statuses
                .iter()
                .any(|status| status.outcome == CheckOutcome::Pending)
    }

    /// Whether nothing ran or reported for the commit.
    pub fn is_empty(&self) -> bool {
        self.workflows.is_empty() && self.others.is_empty() && self.statuses.is_empty()
    }
}

/// The checks of one commit ([`ScopeSync`] scope): the latest run of each workflow with its
/// jobs, other apps' check runs, and the commit statuses. The commit's check-runs listing and
/// its combined status are the conditional requests, sent together: while both answer 304
/// nothing else is read. When either changed the value is rebuilt (the half that answered 304
/// is read again without its validator): the commit's runs are listed once and jobs are read
/// only for the runs worth them ([`CommitChecks::workflows`]), all in flight together, so a
/// commit with many superseded or skipped runs costs a few requests in one round trip, not
/// one serial request per run.
///
/// Statuses that cannot be read (a token allowed to read checks but not statuses) are left
/// out; the checks still show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitChecksScope {
    /// The repository.
    pub repo: RemoteRepo,
    /// The commit, as a full hex id.
    pub sha: String,
}

impl CommitChecksScope {
    fn detail_key(&self) -> String {
        format!(
            "checks:{}/{}/{}@{}",
            self.repo.host, self.repo.owner, self.repo.name, self.sha
        )
    }
}

impl GitHubScope for CommitChecksScope {
    type Value = CommitChecks;

    fn host(&self) -> &str {
        &self.repo.host
    }

    fn key(&self) -> String {
        format!(
            "repos/{}/{}/commits/{}/check-runs#tree",
            self.repo.owner, self.repo.name, self.sha
        )
    }

    fn read_cache(&self, cache: &CacheDb) -> Result<Option<CommitChecks>, StoreError> {
        read_detail(cache, &self.detail_key())
    }

    fn write_cache(&self, cache: &CacheDb, value: &CommitChecks) -> Result<(), StoreError> {
        write_detail(
            cache,
            self.detail_key(),
            &self.repo.host,
            !value.any_pending(),
            Utc::now(),
            value,
        )
    }

    fn fetch(
        &self,
        client: Client,
        context: FetchContext,
    ) -> BoxFuture<'static, Result<ScopeAnswer<CommitChecks>, ApiError>> {
        let repo = repo_ref(&self.repo);
        let sha = self.sha.clone();
        Box::pin(async move {
            let (runs_etag, statuses_etag) = split_validators(context.etag.as_deref());
            let (runs, statuses) = futures::future::join(
                read_check_runs(&client, &repo, &sha, runs_etag),
                read_statuses(&client, &repo, &sha, statuses_etag),
            )
            .await;
            let (runs, statuses) = (runs?, statuses?);
            if runs.is_none() && !matches!(statuses, StatusRead::Fresh(..)) {
                return Ok(ScopeAnswer::NotModified);
            }
            // Something changed, so the value is rebuilt: a half that answered 304 has
            // nothing in hand and is read again without its validator.
            let (check_runs, runs_etag) = match runs {
                Some(read) => read,
                None => read_check_runs(&client, &repo, &sha, None)
                    .await?
                    .unwrap_or_default(),
            };
            let (statuses, statuses_etag) = match statuses {
                StatusRead::Fresh(statuses, etag) => (statuses, etag),
                StatusRead::Unreadable => (Vec::new(), None),
                StatusRead::Unchanged => match read_statuses(&client, &repo, &sha, None).await? {
                    StatusRead::Fresh(statuses, etag) => (statuses, etag),
                    StatusRead::Unchanged | StatusRead::Unreadable => (Vec::new(), None),
                },
            };
            let mut checks = CommitChecks {
                statuses,
                ..CommitChecks::default()
            };
            if check_runs.iter().any(|check| check.is_actions) {
                let filter = RunFilter {
                    head_sha: Some(sha.clone()),
                    ..RunFilter::default()
                };
                if let Fetched::Fresh { value, .. } =
                    client.workflow_runs(&repo, &filter, 1, None).await?
                {
                    checks.workflows =
                        latest_with_jobs(&client, &repo, value.runs, &check_runs).await?;
                }
            }
            checks.others = check_runs
                .into_iter()
                .filter(|check| !check.is_actions)
                .collect();
            Ok(ScopeAnswer::Fresh {
                value: checks,
                etag: join_validators(runs_etag, statuses_etag),
                last_modified: None,
                cursor: None,
            })
        })
    }

    fn next_poll(&self, value: Option<&CommitChecks>) -> Option<Duration> {
        value
            .is_none_or(CommitChecks::any_pending)
            .then_some(COMMIT_CHECKS_POLL)
    }
}

/// The validators of the two reads behind a commit's checks, kept as one text: the check
/// runs' ETag, a newline (which no ETag contains), then the statuses' ETag, empty when they
/// came without one. `None` when the check runs came without one (several pages), as before
/// statuses were read: the next fetch then asks for both afresh.
fn join_validators(runs: Option<String>, statuses: Option<String>) -> Option<String> {
    Some(format!("{}\n{}", runs?, statuses.unwrap_or_default()))
}

/// The check runs' and the statuses' validators of [`join_validators`]. A text without a
/// newline is the check runs' alone, kept by a version that read no statuses.
fn split_validators(etag: Option<&str>) -> (Option<&str>, Option<&str>) {
    match etag.map(|etag| etag.split_once('\n').unwrap_or((etag, ""))) {
        Some((runs, statuses)) => (Some(runs), Some(statuses).filter(|etag| !etag.is_empty())),
        None => (None, None),
    }
}

/// The commit's check runs with their validator, or `None` when `etag` still stands (304). A
/// commit not pushed yet has no check runs.
async fn read_check_runs(
    client: &Client,
    repo: &RepoRef,
    sha: &str,
    etag: Option<&str>,
) -> Result<Option<(Vec<CheckRunDetail>, Option<String>)>, ApiError> {
    match client.commit_check_runs(repo, sha, etag).await {
        Ok(Fetched::Fresh { value, etag, .. }) => Ok(Some((value.runs, etag))),
        Ok(Fetched::NotModified) => Ok(None),
        Err(ApiError::NotFound) => Ok(Some((Vec::new(), None))),
        Err(error) => Err(error),
    }
}

/// How the read of a commit's statuses answered.
enum StatusRead {
    /// The statuses, with their validator.
    Fresh(Vec<CommitStatus>, Option<String>),
    /// 304: the statuses the last fetch returned still stand.
    Unchanged,
    /// This account may not read statuses here (403 or 404 while the check runs answer): the
    /// checks show without them, and a later fetch that finds the check runs unchanged has
    /// nothing new to show. The client remembers a 403 for the repository until the token
    /// changes, so later polls do not ask again ([`Client::commit_statuses`]).
    Unreadable,
}

/// The commit's statuses, revalidated with `etag`.
async fn read_statuses(
    client: &Client,
    repo: &RepoRef,
    sha: &str,
    etag: Option<&str>,
) -> Result<StatusRead, ApiError> {
    match client.commit_statuses(repo, sha, etag).await {
        Ok(Fetched::Fresh { value, etag, .. }) => Ok(StatusRead::Fresh(value.statuses, etag)),
        Ok(Fetched::NotModified) => Ok(StatusRead::Unchanged),
        Err(ApiError::NotFound) => Ok(StatusRead::Unreadable),
        Err(ApiError::Http { status, .. }) if status.as_u16() == 403 => Ok(StatusRead::Unreadable),
        Err(error) => Err(error),
    }
}

/// The latest of `runs` (newest first) for each workflow per trigger, with their jobs: read
/// for at most [`MAX_COMMIT_RUNS`] runs, all requests in flight together; a skipped run's
/// jobs are taken from the commit's `check_runs` instead (every Actions job is a check run
/// naming its run), and so is a run past the cap.
async fn latest_with_jobs(
    client: &Client,
    repo: &RepoRef,
    runs: Vec<WorkflowRun>,
    check_runs: &[CheckRunDetail],
) -> Result<Vec<RunWithJobs>, ApiError> {
    let mut seen = HashSet::new();
    let latest: Vec<WorkflowRun> = runs
        .into_iter()
        .filter(|run| seen.insert((run.workflow_id, run.event.clone())))
        .collect();
    let read: HashSet<u64> = latest
        .iter()
        .filter(|run| run.state != RunState::Skipped)
        .take(MAX_COMMIT_RUNS)
        .map(|run| run.id)
        .collect();
    let reads = latest
        .iter()
        .filter(|run| read.contains(&run.id))
        .map(|run| async move {
            let jobs = match client.run_jobs(repo, run.id, None).await? {
                Fetched::Fresh { value, .. } => value.jobs,
                Fetched::NotModified => Vec::new(),
            };
            Ok::<_, ApiError>((run.id, jobs))
        });
    let mut jobs: HashMap<u64, Vec<Job>> = futures::future::try_join_all(reads)
        .await?
        .into_iter()
        .collect();
    Ok(latest
        .into_iter()
        .map(|run| {
            let jobs = jobs
                .remove(&run.id)
                .unwrap_or_else(|| jobs_from_check_runs(&run, check_runs));
            RunWithJobs { run, jobs }
        })
        .collect())
}

/// The jobs of `run` as the commit's check runs list them (no steps, no runner), in the order
/// GitHub made them.
fn jobs_from_check_runs(run: &WorkflowRun, check_runs: &[CheckRunDetail]) -> Vec<Job> {
    let mut jobs: Vec<Job> = check_runs
        .iter()
        .filter(|check| check.is_actions && check.workflow_run_id == Some(run.id))
        .map(|check| Job {
            id: check.id,
            run_id: run.id,
            attempt: run.attempt,
            name: check.name.clone(),
            state: match check.outcome {
                CheckOutcome::Pending => RunState::Queued,
                CheckOutcome::Success => RunState::Success,
                CheckOutcome::Failure => RunState::Failure,
                CheckOutcome::Cancelled => RunState::Cancelled,
                CheckOutcome::Skipped => RunState::Skipped,
                CheckOutcome::Neutral => RunState::Neutral,
            },
            started_at: check.started_at,
            completed_at: check.completed_at,
            html_url: check.details_url.clone(),
            runner_name: None,
            steps: Vec::new(),
        })
        .collect();
    jobs.sort_by_key(|job| job.id);
    jobs
}

/// Sends `write` by `account` for the run `sync` shows and shows its effect at once
/// ([`RunDetail::apply`]); `also` names more scopes to refresh when GitHub confirms (the runs
/// list). The task ends with GitHub's answer or the inline [`WriteError`]; a failure has
/// already rolled the change back.
pub fn submit_run_write(
    sync: &mut ScopeSync<RunDetailScope>,
    account: AccountKey,
    write: RunWrite,
    also: &[String],
    cx: &mut Context<'_, ScopeSync<RunDetailScope>>,
) -> Task<Result<Bytes, WriteError>> {
    let scope = sync.scope();
    let request = write.request(&repo_ref(&scope.repo));
    let new_write = also.iter().fold(
        NewWrite::new(account, write.label(), request),
        |new_write, key| new_write.refreshes(key.clone()),
    );
    sync.write(
        new_write,
        move |detail: &mut RunDetail| detail.apply(write),
        cx,
    )
}

/// Sends `review` by `account` for the waiting run `sync` shows and shows its effect at once
/// ([`RunDetail::apply_review`]); `also` names more scopes to refresh when GitHub confirms.
/// The task ends with GitHub's answer or the inline [`WriteError`]; a refusal has already
/// brought the reviewed environments back.
pub fn submit_deployment_review(
    sync: &mut ScopeSync<RunDetailScope>,
    account: AccountKey,
    review: DeploymentReview,
    also: &[String],
    cx: &mut Context<'_, ScopeSync<RunDetailScope>>,
) -> Task<Result<Bytes, WriteError>> {
    let scope = sync.scope();
    let request = review.request(&repo_ref(&scope.repo));
    let new_write = also.iter().fold(
        NewWrite::new(account, review.label(), request),
        |new_write, key| new_write.refreshes(key.clone()),
    );
    sync.write(
        new_write,
        move |detail: &mut RunDetail| detail.apply_review(&review),
        cx,
    )
}

/// Why an Actions read outside a scope (an earlier attempt, a workflow file) gave nothing.
/// Cheap to clone, as one read may answer several askers.
#[derive(Debug, Clone, thiserror::Error)]
pub enum ActionsReadError {
    /// Nobody is signed in to the repository's host.
    #[error("sign in to {0} first")]
    NoAccount(String),
    /// GitHub refused or failed.
    #[error("{0}")]
    Api(Arc<ApiError>),
}

impl From<ApiError> for ActionsReadError {
    fn from(error: ApiError) -> ActionsReadError {
        ActionsReadError::Api(Arc::new(error))
    }
}

/// The client that reads `repo`'s runs: its bound account's
/// ([`Session::client_for_repo`]), else the host's default.
///
/// [`Session::client_for_repo`]: crate::Session::client_for_repo
fn reading_client(
    github: &GitHubContext,
    repo: &RemoteRepo,
    cx: &App,
) -> Result<Client, ActionsReadError> {
    github
        .session
        .read(cx)
        .client_for_repo(repo)
        .ok_or_else(|| ActionsReadError::NoAccount(repo.host.clone()))
}

/// Attempt `attempt` of run `run_id` with its jobs: two requests, in flight together. For the
/// attempt picker; nothing else asks for an earlier attempt.
pub fn load_run_attempt(
    github: &GitHubContext,
    repo: &RemoteRepo,
    run_id: u64,
    attempt: u32,
    cx: &mut App,
) -> Task<Result<RunWithJobs, ActionsReadError>> {
    let client = match reading_client(github, repo, cx) {
        Ok(client) => client,
        Err(error) => return Task::ready(Err(error)),
    };
    let repo = repo_ref(repo);
    cx.background_spawn(async move {
        let (run, jobs) = futures::future::try_join(
            client.run_attempt(&repo, run_id, attempt),
            client.attempt_jobs(&repo, run_id, attempt),
        )
        .await?;
        Ok(RunWithJobs {
            run,
            jobs: jobs.jobs,
        })
    })
}

/// Which workflow file's trigger is asked for.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DispatchFormKey {
    /// The repository.
    pub repo: RemoteRepo,
    /// The workflow's file, such as `.github/workflows/deploy.yml`.
    pub path: String,
    /// The default branch's head commit when it is known (the local remote-tracking branch):
    /// a trigger read for another head is read again. `None` reads once per run.
    pub head: Option<String>,
}

impl DispatchFormKey {
    fn file(&self) -> (RemoteRepo, String) {
        (self.repo.clone(), self.path.clone())
    }
}

type TriggerRead = Shared<Task<Result<Arc<DispatchTrigger>, ActionsReadError>>>;

/// The `workflow_dispatch` triggers read this run, by workflow file, each for the default
/// branch head it was read at, and the reads in flight. A GPUI global, bounded to
/// [`DISPATCH_TRIGGERS_CAPACITY`] entries.
struct DispatchTriggers {
    known: Recent<(RemoteRepo, String), (Option<String>, Arc<DispatchTrigger>)>,
    reading: HashMap<DispatchFormKey, TriggerRead>,
    /// Counts [`DispatchTriggers::clear`]s: a read that started before one is not kept.
    clears: u64,
}

impl Default for DispatchTriggers {
    fn default() -> Self {
        DispatchTriggers {
            known: Recent::new(DISPATCH_TRIGGERS_CAPACITY),
            reading: HashMap::new(),
            clears: 0,
        }
    }
}

impl Global for DispatchTriggers {}

impl DispatchTriggers {
    fn get(&self, key: &DispatchFormKey) -> Option<Arc<DispatchTrigger>> {
        let (head, trigger) = self.known.peek(&key.file())?;
        (*head == key.head).then(|| trigger.clone())
    }

    fn clear(&mut self, host: Option<&str>) {
        let kept = |repo: &RemoteRepo| host.is_some_and(|host| repo.host != host);
        self.known.retain(|(repo, _), _| kept(repo));
        self.reading.retain(|key, _| kept(&key.repo));
        self.clears = self.clears.wrapping_add(1);
    }
}

/// Forgets the workflow triggers kept in memory for `host` (every host when `None`).
pub(crate) fn clear_dispatch_triggers(host: Option<&str>, cx: &mut App) {
    if cx.has_global::<DispatchTriggers>() {
        cx.global_mut::<DispatchTriggers>().clear(host);
    }
}

/// The trigger of `key`'s workflow if it was read this run for the same default-branch head;
/// `None` means [`load_dispatch_trigger`] reads the file. Never blocks, so the form of a
/// workflow opened before draws in its first frame.
pub fn cached_dispatch_trigger(key: &DispatchFormKey, cx: &App) -> Option<Arc<DispatchTrigger>> {
    cx.try_global::<DispatchTriggers>()?.get(key)
}

/// The `workflow_dispatch` trigger of `key`'s workflow: the one kept in memory, or read from
/// the workflow file on the default branch (one request) and kept. Askers of a read in flight
/// share it. A file GitHub no longer has on the default branch reads as
/// [`DispatchTrigger::Absent`]: such a workflow cannot be started by hand.
pub fn load_dispatch_trigger(
    github: &GitHubContext,
    key: DispatchFormKey,
    cx: &mut App,
) -> Task<Result<Arc<DispatchTrigger>, ActionsReadError>> {
    if let Some(trigger) = cached_dispatch_trigger(&key, cx) {
        return Task::ready(Ok(trigger));
    }
    if let Some(read) = cx.default_global::<DispatchTriggers>().reading.get(&key) {
        let read = read.clone();
        return cx.background_spawn(read);
    }
    let client = match reading_client(github, &key.repo, cx) {
        Ok(client) => client,
        Err(error) => return Task::ready(Err(error)),
    };
    let since = cx.default_global::<DispatchTriggers>().clears;
    let read: TriggerRead = cx
        .spawn({
            let key = key.clone();
            async move |cx| {
                let repo = repo_ref(&key.repo);
                let trigger = match client.workflow_file(&repo, &key.path).await {
                    Ok(text) => Ok(Arc::new(DispatchTrigger::parse(&text))),
                    Err(ApiError::NotFound) => Ok(Arc::new(DispatchTrigger::Absent)),
                    Err(error) => Err(ActionsReadError::from(error)),
                };
                cx.update(|cx| {
                    let triggers = cx.default_global::<DispatchTriggers>();
                    triggers.reading.remove(&key);
                    if let Ok(trigger) = &trigger
                        && triggers.clears == since
                    {
                        triggers
                            .known
                            .insert(key.file(), (key.head.clone(), trigger.clone()));
                    }
                });
                trigger
            }
        })
        .shared();
    cx.default_global::<DispatchTriggers>()
        .reading
        .insert(key, read.clone());
    cx.background_spawn(read)
}

/// Starts a workflow run by `account` through the write queue. The task ends with the new
/// run when GitHub names it (API version 2026-03-10 does), `None` when it only accepted the
/// event (an older server), or the inline [`WriteError`]. Nothing is refreshed: the new run
/// is not listed the moment the event is accepted, so the caller opens the named run or
/// refreshes its list a little later.
pub fn submit_workflow_dispatch(
    github: &GitHubContext,
    account: AccountKey,
    repo: &RemoteRepo,
    dispatch: &WorkflowDispatch,
    cx: &mut App,
) -> Task<Result<Option<DispatchedRun>, WriteError>> {
    let write = NewWrite::new(
        account,
        WorkflowDispatch::LABEL,
        dispatch.request(&repo_ref(repo)),
    );
    let submitted = github
        .writes
        .update(cx, |writes, cx| writes.submit(write, cx));
    cx.background_spawn(async move {
        let answer = submitted.result.await?;
        Ok(DispatchedRun::from_answer(&answer))
    })
}

#[cfg(test)]
mod tests {
    use chrono::DateTime;

    use super::*;

    fn run(id: u64, workflow_id: u64, state: RunState) -> WorkflowRun {
        let at = DateTime::from_timestamp(1_796_365_210, 0).unwrap_or_default();
        WorkflowRun {
            id,
            workflow_id,
            workflow_name: "CI".to_owned(),
            title: "Fix the flaky retry test".to_owned(),
            run_number: id,
            attempt: 1,
            event: "push".to_owned(),
            state,
            branch: Some("main".to_owned()),
            head_sha: "acb5820".to_owned(),
            actor: Some("monalisa".to_owned()),
            created_at: at,
            started_at: Some(at),
            updated_at: at,
            html_url: format!("https://github.com/octocat/Hello-World/actions/runs/{id}"),
            pull_requests: Vec::new(),
            head_repository: None,
            workflow_path: ".github/workflows/ci.yml".to_owned(),
        }
    }

    #[test]
    fn cached_rows_are_filtered_like_github_filters() {
        let failed = run(1, 10, RunState::Failure);
        let filter = |edit: fn(&mut RunFilter)| {
            let mut filter = RunFilter::default();
            edit(&mut filter);
            filter
        };
        assert!(run_matches(&failed, &RunFilter::default()));
        assert!(run_matches(
            &failed,
            &filter(|f| f.branch = Some("main".into()))
        ));
        assert!(!run_matches(
            &failed,
            &filter(|f| f.branch = Some("dev".into()))
        ));
        assert!(run_matches(
            &failed,
            &filter(|f| f.status = Some(StatusFilter::Failure))
        ));
        assert!(run_matches(
            &failed,
            &filter(|f| f.status = Some(StatusFilter::Completed))
        ));
        assert!(!run_matches(
            &failed,
            &filter(|f| f.status = Some(StatusFilter::InProgress))
        ));
        assert!(!run_matches(&failed, &filter(|f| f.workflow = Some(11))));
        assert!(!run_matches(
            &failed,
            &filter(|f| f.actor = Some("hubot".into()))
        ));
        assert!(!run_matches(
            &failed,
            &filter(|f| f.event = Some("schedule".into()))
        ));
        // An empty text field filters nothing, as GitHub ignores an empty parameter.
        assert!(run_matches(
            &failed,
            &filter(|f| f.actor = Some(String::new()))
        ));
    }

    #[test]
    fn list_cadence_follows_running_runs() {
        let scope = RunListScope {
            repo: RemoteRepo {
                host: "github.com".into(),
                owner: "octocat".into(),
                name: "Hello-World".into(),
            },
            filter: RunFilter::default(),
        };
        let list = |states: &[RunState]| RunList {
            runs: states
                .iter()
                .enumerate()
                .map(|(index, &state)| run(index as u64, 10, state))
                .collect(),
            total_count: None,
        };
        assert_eq!(
            scope.next_poll(Some(&list(&[RunState::Success, RunState::InProgress]))),
            Some(RUN_LIST_ACTIVE_POLL)
        );
        assert_eq!(
            scope.next_poll(Some(&list(&[RunState::Success, RunState::Failure]))),
            Some(RUN_LIST_IDLE_POLL)
        );
        assert_eq!(scope.next_poll(None), Some(RUN_LIST_IDLE_POLL));
    }

    #[test]
    fn the_default_view_keeps_each_workflows_newest_run() {
        let list = RunList {
            runs: vec![
                run(3, 10, RunState::InProgress),
                run(2, 20, RunState::Success),
                run(1, 10, RunState::Failure),
            ],
            total_count: Some(3),
        };
        let latest: Vec<u64> = list
            .latest_per_workflow()
            .iter()
            .map(|run| run.id)
            .collect();
        assert_eq!(latest, [3, 2]);
    }

    #[test]
    fn detail_polls_only_while_something_runs_and_writes_apply_idempotently() {
        let scope = RunDetailScope {
            repo: RemoteRepo {
                host: "github.com".into(),
                owner: "octocat".into(),
                name: "Hello-World".into(),
            },
            run_id: 1,
        };
        let job = |id, state| Job {
            id,
            run_id: 1,
            attempt: 1,
            name: "test".to_owned(),
            state,
            started_at: None,
            completed_at: None,
            html_url: None,
            runner_name: None,
            steps: Vec::new(),
        };
        let mut detail = RunDetail {
            run: run(1, 10, RunState::Failure),
            jobs: vec![job(7, RunState::Failure), job(8, RunState::Success)],
            artifacts: Vec::new(),
            annotations: Vec::new(),
            pending_deployments: Vec::new(),
        };
        assert!(detail.has_failures());
        assert_eq!(
            scope.next_poll(Some(&detail)),
            None,
            "a finished run stops polling"
        );
        assert_eq!(scope.next_poll(None), Some(RUN_DETAIL_POLL));
        let rerun = RunWrite::RerunJob {
            job_id: 7,
            debug_logging: false,
        };
        detail.apply(rerun);
        let once = detail.clone();
        detail.apply(rerun);
        assert_eq!(detail, once);
        assert_eq!(detail.jobs[0].state, RunState::Queued);
        assert_eq!(detail.jobs[1].state, RunState::Success);
        assert_eq!(scope.next_poll(Some(&detail)), Some(RUN_DETAIL_POLL));
    }

    #[test]
    fn dispatch_triggers_cache_stays_bounded_by_capacity() {
        let mut triggers = DispatchTriggers::default();
        for idx in 0..(DISPATCH_TRIGGERS_CAPACITY + 40) {
            let repo = RemoteRepo {
                host: "github.com".to_owned(),
                owner: "octo".to_owned(),
                name: format!("repo-{idx}"),
            };
            triggers.known.insert(
                (repo, ".github/workflows/ci.yml".to_owned()),
                (Some("abc".to_owned()), Arc::new(DispatchTrigger::Absent)),
            );
        }
        assert_eq!(triggers.known.len(), DISPATCH_TRIGGERS_CAPACITY);
    }
}
