//! GitHub Actions over REST (GraphQL has no Actions): workflow runs with the documented filters,
//! a run's jobs and steps, job and step logs, artifacts and
//! their download, an earlier attempt of a run with its jobs, and the run
//! controls as queued writes ([`RunWrite`]: re-run all, failed or one job, cancel, force
//! cancel, approve).
//!
//! Endpoints and fields follow docs.github.com for API version 2026-03-10 ("Workflow runs",
//! "Workflow jobs", "Workflows", "Artifacts"; "Download an artifact", "Force cancel a workflow
//! run", "Get a workflow run attempt" and "List jobs for a workflow run attempt" re-read in
//! GitHub's `OpenAPI` description for that version on 2026-12-06). "Get workflow run usage" is
//! closing down (GitHub changelog, 2025-02-02), so billable time is not read: a run shows its
//! duration only.
//!
//! # Artifacts
//!
//! `GET …/actions/artifacts/{id}/zip` answers **302** with a `Location` valid for one minute
//! (410 once retention removed the artifact). [`Client::download_artifact`] follows it at once
//! without the token, like a log's, and streams the zip into the caller's sink
//! ([`Transport::download`](crate::Transport::download)): an artifact reaches gigabytes and
//! is never held in memory. A link that expired between the two requests is asked for again
//! once.
//!
//! # Logs
//!
//! `GET …/actions/jobs/{id}/logs` and `…/jobs/{id}/steps/{n}/logs` answer **302** with a
//! `Location` on another host (Azure blob storage) that is valid for one minute. The
//! redirect is followed at once with a fresh request that carries no `Authorization` and no
//! GitHub headers, so the token never leaves the API host. A transport that follows redirects
//! itself returns the text directly, which is accepted too. The whole job log 404s until the
//! job completes; a single step's log is served as soon as that step finishes, even while the
//! job still runs (checked against a running job on 2026-12-04), and 404s before.
//!
//! # Status
//!
//! Runs, jobs and steps report a lifecycle `status` and, once completed, a `conclusion`.
//! [`RunState`] folds the two into what the UI distinguishes.

use chrono::{DateTime, Utc};
use http::header::{LOCATION, USER_AGENT};
use http::{HeaderValue, Method, StatusCode};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::client::{Conditional, FromBody, USER_AGENT_VALUE, WriteRequest, decode, etag_of};
use crate::error::{self, ApiError};
use crate::repos::{PER_PAGE, RepoRef};
use crate::transport::{DownloadProgress, DownloadProgressFn, DownloadSink, Request};
use crate::{Client, Fetched};

/// Runs per page of [`Client::workflow_runs`]: a screenful and a half of rows, small enough
/// that a page of run objects (several kilobytes each) stays quick to decode.
pub const RUNS_PER_PAGE: u32 = 50;

/// Pages of 100 jobs read at most for one run (a 1,000-job matrix).
const MAX_JOB_PAGES: usize = 10;

/// Pages of 100 artifacts read at most for one run.
const MAX_ARTIFACT_PAGES: usize = 5;

const RUNS_ROUTE: &str = "GET /repos/{owner}/{repo}/actions/runs";
const WORKFLOW_RUNS_ROUTE: &str = "GET /repos/{owner}/{repo}/actions/workflows/{workflow_id}/runs";
const RUN_ROUTE: &str = "GET /repos/{owner}/{repo}/actions/runs/{run_id}";
const WORKFLOWS_ROUTE: &str = "GET /repos/{owner}/{repo}/actions/workflows";
const JOBS_ROUTE: &str = "GET /repos/{owner}/{repo}/actions/runs/{run_id}/jobs";
const JOB_LOG_ROUTE: &str = "GET /repos/{owner}/{repo}/actions/jobs/{job_id}/logs";
const STEP_LOG_ROUTE: &str =
    "GET /repos/{owner}/{repo}/actions/jobs/{job_id}/steps/{step_number}/logs";
const LOG_DOWNLOAD_ROUTE: &str = "GET <log download location>";
const ARTIFACTS_ROUTE: &str = "GET /repos/{owner}/{repo}/actions/runs/{run_id}/artifacts";
const ARTIFACT_ZIP_ROUTE: &str = "GET /repos/{owner}/{repo}/actions/artifacts/{artifact_id}/zip";
const ARTIFACT_DOWNLOAD_ROUTE: &str = "GET <artifact download location>";
const ATTEMPT_ROUTE: &str =
    "GET /repos/{owner}/{repo}/actions/runs/{run_id}/attempts/{attempt_number}";
const ATTEMPT_JOBS_ROUTE: &str =
    "GET /repos/{owner}/{repo}/actions/runs/{run_id}/attempts/{attempt_number}/jobs";

/// Where a run, job or step stands: the lifecycle `status` and the `conclusion` folded into
/// the cases the UI draws.
///
/// Status `queued`, `requested` and `pending` are [`RunState::Queued`]; `waiting` (an
/// environment's protection rules) is [`RunState::Waiting`]; `in_progress` is
/// [`RunState::InProgress`]. Completed: `success`; `failure`, `timed_out` and
/// `startup_failure` are [`RunState::Failure`]; `cancelled`; `skipped`; `action_required`
/// (a fork's run awaiting approval) is [`RunState::ActionRequired`]; `neutral`, `stale` and
/// unknown conclusions are [`RunState::Neutral`]. An unknown status counts as queued, the
/// state that promises nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RunState {
    /// Waiting for a runner.
    Queued,
    /// Waiting for an environment's approval or timer.
    Waiting,
    /// Running now.
    InProgress,
    /// Finished and passed.
    Success,
    /// Finished and failed, timed out, or could not start.
    Failure,
    /// Cancelled before it finished.
    Cancelled,
    /// Skipped by a condition.
    Skipped,
    /// Finished without a verdict.
    Neutral,
    /// Needs a maintainer: a first-time contributor's fork run waiting for approval.
    ActionRequired,
}

impl RunState {
    /// Folds a wire `status` and `conclusion`.
    pub fn from_wire(status: &str, conclusion: Option<&str>) -> RunState {
        match status {
            "completed" => match conclusion {
                Some("success") => RunState::Success,
                Some("failure" | "timed_out" | "startup_failure") => RunState::Failure,
                Some("cancelled") => RunState::Cancelled,
                Some("skipped") => RunState::Skipped,
                Some("action_required") => RunState::ActionRequired,
                _ => RunState::Neutral,
            },
            "in_progress" => RunState::InProgress,
            "waiting" => RunState::Waiting,
            _ => RunState::Queued,
        }
    }

    /// Whether it will not change any more on its own (a re-run starts a new attempt).
    pub fn is_terminal(self) -> bool {
        !matches!(
            self,
            RunState::Queued | RunState::Waiting | RunState::InProgress
        )
    }

    /// Whether it counts as broken: failed or cancelled. "Re-run failed jobs" re-runs both.
    pub fn is_failure(self) -> bool {
        matches!(self, RunState::Failure | RunState::Cancelled)
    }
}

/// One workflow run (`GET …/actions/runs`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowRun {
    /// The run id, stable across attempts.
    pub id: u64,
    /// The workflow this run belongs to.
    pub workflow_id: u64,
    /// The workflow's name, or its file path when the workflow has no name.
    pub workflow_name: String,
    /// The workflow's file in the repository (`.github/workflows/ci.yml`), without the
    /// `@ref` GitHub appends for a workflow required from another repository. Empty in a
    /// value cached before the field existed.
    #[serde(default)]
    pub workflow_path: String,
    /// The run's title: the commit message's first line, the pull request title, or the
    /// workflow's `run-name`.
    pub title: String,
    /// The per-workflow run number (`#1234`).
    pub run_number: u64,
    /// The attempt, 1 for the first; re-runs count up.
    pub attempt: u32,
    /// The triggering event (`push`, `pull_request`, `schedule`, …).
    pub event: String,
    /// Where it stands.
    pub state: RunState,
    /// The branch of the push or pull request head, when there is one.
    pub branch: Option<String>,
    /// The commit the run tested.
    pub head_sha: String,
    /// The login of whoever caused the run (the pusher), when GitHub names one.
    pub actor: Option<String>,
    /// When the run was created.
    pub created_at: DateTime<Utc>,
    /// When the current attempt started.
    pub started_at: Option<DateTime<Utc>>,
    /// When the run last changed; for a finished run, about when it finished.
    pub updated_at: DateTime<Utc>,
    /// The run's page on GitHub.
    pub html_url: String,
    /// The pull request numbers in the run's own repository, for `pull_request` runs.
    pub pull_requests: Vec<u64>,
    /// `owner/name` of the repository the tested commit came from, which differs from the
    /// run's repository for a fork's pull request.
    pub head_repository: Option<String>,
}

impl WorkflowRun {
    /// How long the current attempt took, or has taken by `updated_at` while it runs.
    /// `None` before it started.
    pub fn duration(&self) -> Option<chrono::TimeDelta> {
        let started = self.started_at?;
        (self.updated_at >= started).then(|| self.updated_at - started)
    }

    /// The page of `artifact` on GitHub, where it can be downloaded.
    pub fn artifact_url(&self, artifact: &Artifact) -> String {
        format!("{}/artifacts/{}", self.html_url, artifact.id)
    }

    /// The workflow's file as of the commit the run tested, on GitHub
    /// (`https://<host>/<owner>/<repo>/blob/<head_sha>/<path>`). `None` when the run's page
    /// is not under a repository's `/actions/` or the path is unknown.
    pub fn workflow_file_url(&self) -> Option<String> {
        let (repository, _) = self.html_url.split_once("/actions/")?;
        (!self.workflow_path.is_empty())
            .then(|| format!("{repository}/blob/{}/{}", self.head_sha, self.workflow_path))
    }
}

/// The ETags [`Client::run_with_jobs`] revalidates with, kept between polls.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunValidators {
    /// The run's ETag.
    pub run: Option<String>,
    /// The jobs listing's validator: opaque, and covering every page of a run with more
    /// than one page of jobs (each page is revalidated by its own ETag).
    pub jobs: Option<String>,
}

/// A page of workflow runs and how many match in all.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunPage {
    /// Newest first.
    pub runs: Vec<WorkflowRun>,
    /// How many runs match the filter. GitHub returns at most 1,000 for a filtered listing.
    pub total_count: u64,
}

impl RunPage {
    /// Whether a page after page `page` (1-based) exists.
    pub fn has_more(&self, page: u32) -> bool {
        u64::from(page) * u64::from(RUNS_PER_PAGE) < self.total_count
    }
}

/// What [`Client::workflow_runs`] lists. Every field narrows the list; `None` means any. The
/// fields map one to one onto the documented query parameters.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct RunFilter {
    /// Only this workflow's runs (`…/workflows/{id}/runs`).
    pub workflow: Option<u64>,
    /// `branch`: the branch of the push or pull request head.
    pub branch: Option<String>,
    /// `status`: a status or a conclusion.
    pub status: Option<StatusFilter>,
    /// `event`: `push`, `pull_request`, `schedule`, ….
    pub event: Option<String>,
    /// `actor`: the login of whoever pushed.
    pub actor: Option<String>,
    /// `head_sha`: one commit's runs.
    pub head_sha: Option<String>,
}

/// The `status` values the runs list offers. The parameter takes a status or a conclusion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StatusFilter {
    /// `queued`.
    Queued,
    /// `in_progress`.
    InProgress,
    /// `waiting`.
    Waiting,
    /// `completed`: any conclusion.
    Completed,
    /// `success`.
    Success,
    /// `failure`.
    Failure,
    /// `cancelled`.
    Cancelled,
    /// `skipped`.
    Skipped,
    /// `action_required`.
    ActionRequired,
}

impl StatusFilter {
    /// Every value, in the order a menu lists them.
    pub const ALL: [StatusFilter; 9] = [
        StatusFilter::InProgress,
        StatusFilter::Queued,
        StatusFilter::Waiting,
        StatusFilter::Completed,
        StatusFilter::Success,
        StatusFilter::Failure,
        StatusFilter::Cancelled,
        StatusFilter::Skipped,
        StatusFilter::ActionRequired,
    ];

    /// The query value.
    pub fn as_query(self) -> &'static str {
        match self {
            StatusFilter::Queued => "queued",
            StatusFilter::InProgress => "in_progress",
            StatusFilter::Waiting => "waiting",
            StatusFilter::Completed => "completed",
            StatusFilter::Success => "success",
            StatusFilter::Failure => "failure",
            StatusFilter::Cancelled => "cancelled",
            StatusFilter::Skipped => "skipped",
            StatusFilter::ActionRequired => "action_required",
        }
    }
}

/// A workflow defined in the repository (`GET …/actions/workflows`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Workflow {
    /// The workflow id.
    pub id: u64,
    /// Its `name:`, or the file path when it has none.
    pub name: String,
    /// The file, such as `.github/workflows/ci.yml`.
    pub path: String,
    /// Whether it can run; disabled and deleted workflows stay listed by GitHub.
    pub active: bool,
}

/// One job of a run (`GET …/actions/runs/{id}/jobs`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Job {
    /// The job id, which is also its check run's id.
    pub id: u64,
    /// The run it belongs to.
    pub run_id: u64,
    /// The run attempt it belongs to; logs are cached per job and attempt.
    pub attempt: u32,
    /// The job's name, matrix values included (`test (ubuntu-latest, 1.80)`).
    pub name: String,
    /// Where it stands.
    pub state: RunState,
    /// When it started on a runner.
    pub started_at: Option<DateTime<Utc>>,
    /// When it finished.
    pub completed_at: Option<DateTime<Utc>>,
    /// The job's page on GitHub, which streams the live log.
    pub html_url: Option<String>,
    /// The runner's name, once one picked it up.
    pub runner_name: Option<String>,
    /// The steps in order.
    pub steps: Vec<Step>,
}

impl Job {
    /// How long it ran: until it finished, else until `now`. `None` before it started.
    pub fn duration(&self, now: DateTime<Utc>) -> Option<chrono::TimeDelta> {
        span(self.started_at, self.completed_at, now)
    }
}

/// One step of a job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Step {
    /// The step number, 1-based; also the key of its log ([`Client::step_log`]). Numbers can
    /// skip (post steps are numbered after the job's last regular step).
    pub number: u32,
    /// The step's name (`Run cargo test`).
    pub name: String,
    /// Where it stands.
    pub state: RunState,
    /// When it started.
    pub started_at: Option<DateTime<Utc>>,
    /// When it finished.
    pub completed_at: Option<DateTime<Utc>>,
}

impl Step {
    /// How long it ran: until it finished, else until `now`. `None` before it started.
    pub fn duration(&self, now: DateTime<Utc>) -> Option<chrono::TimeDelta> {
        span(self.started_at, self.completed_at, now)
    }
}

fn span(
    started: Option<DateTime<Utc>>,
    completed: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> Option<chrono::TimeDelta> {
    let started = started?;
    let end = completed.unwrap_or(now);
    (end >= started).then(|| end - started)
}

/// One artifact a run uploaded (`GET …/actions/runs/{id}/artifacts`), downloaded with
/// [`Client::download_artifact`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Artifact {
    /// The artifact id.
    pub id: u64,
    /// Its name.
    pub name: String,
    /// The zip's size in bytes.
    pub size_in_bytes: u64,
    /// Whether retention removed it.
    pub expired: bool,
    /// When retention removes it (or removed it).
    pub expires_at: Option<DateTime<Utc>>,
}

/// The repository part of a URL path: `["repos", owner, name]`.
fn repo_segments(repo: &RepoRef) -> [&str; 3] {
    ["repos", repo.owner.as_str(), repo.name.as_str()]
}

#[derive(Deserialize)]
struct WireRunPage {
    total_count: u64,
    workflow_runs: Vec<WireRun>,
}

#[derive(Deserialize)]
struct WireRun {
    id: u64,
    workflow_id: u64,
    name: Option<String>,
    path: String,
    display_title: Option<String>,
    run_number: u64,
    #[serde(default = "first_attempt")]
    run_attempt: u32,
    event: String,
    status: Option<String>,
    conclusion: Option<String>,
    head_branch: Option<String>,
    head_sha: String,
    actor: Option<WireLogin>,
    created_at: DateTime<Utc>,
    run_started_at: Option<DateTime<Utc>>,
    updated_at: DateTime<Utc>,
    html_url: String,
    #[serde(default)]
    pull_requests: Option<Vec<WireRunPull>>,
    head_repository: Option<WireFullName>,
}

fn first_attempt() -> u32 {
    1
}

#[derive(Deserialize)]
struct WireLogin {
    login: String,
}

#[derive(Deserialize)]
struct WireRunPull {
    number: u64,
}

#[derive(Deserialize)]
struct WireFullName {
    full_name: String,
}

impl From<WireRun> for WorkflowRun {
    fn from(wire: WireRun) -> WorkflowRun {
        let workflow_name = wire
            .name
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| wire.path.clone());
        let workflow_path = wire
            .path
            .split_once('@')
            .map_or(wire.path.as_str(), |(path, _)| path)
            .to_owned();
        WorkflowRun {
            id: wire.id,
            workflow_id: wire.workflow_id,
            workflow_path,
            title: wire
                .display_title
                .filter(|title| !title.is_empty())
                .unwrap_or_else(|| workflow_name.clone()),
            workflow_name,
            run_number: wire.run_number,
            attempt: wire.run_attempt,
            event: wire.event,
            state: RunState::from_wire(
                wire.status.as_deref().unwrap_or("queued"),
                wire.conclusion.as_deref(),
            ),
            branch: wire.head_branch.filter(|branch| !branch.is_empty()),
            head_sha: wire.head_sha,
            actor: wire.actor.map(|actor| actor.login),
            created_at: wire.created_at,
            started_at: wire.run_started_at,
            updated_at: wire.updated_at,
            html_url: wire.html_url,
            pull_requests: wire
                .pull_requests
                .unwrap_or_default()
                .into_iter()
                .map(|pull| pull.number)
                .collect(),
            head_repository: wire.head_repository.map(|repo| repo.full_name),
        }
    }
}

impl FromBody for RunPage {
    fn from_body(body: &[u8]) -> Result<RunPage, ApiError> {
        let wire: WireRunPage = decode(RUNS_ROUTE, body)?;
        Ok(RunPage {
            total_count: wire.total_count,
            runs: wire
                .workflow_runs
                .into_iter()
                .map(WorkflowRun::from)
                .collect(),
        })
    }
}

impl FromBody for WorkflowRun {
    fn from_body(body: &[u8]) -> Result<WorkflowRun, ApiError> {
        decode::<WireRun>(RUN_ROUTE, body).map(WorkflowRun::from)
    }
}

#[derive(Deserialize)]
struct WireWorkflows {
    workflows: Vec<WireWorkflow>,
}

#[derive(Deserialize)]
struct WireWorkflow {
    id: u64,
    name: String,
    path: String,
    state: String,
}

impl FromBody for Vec<Workflow> {
    fn from_body(body: &[u8]) -> Result<Vec<Workflow>, ApiError> {
        let wire: WireWorkflows = decode(WORKFLOWS_ROUTE, body)?;
        Ok(wire
            .workflows
            .into_iter()
            .map(|workflow| Workflow {
                id: workflow.id,
                name: if workflow.name.is_empty() {
                    workflow.path.clone()
                } else {
                    workflow.name
                },
                path: workflow.path,
                active: workflow.state == "active",
            })
            .collect())
    }
}

#[derive(Deserialize)]
struct WireJobPage {
    jobs: Vec<WireJob>,
}

#[derive(Deserialize)]
struct WireJob {
    id: u64,
    run_id: u64,
    #[serde(default = "first_attempt")]
    run_attempt: u32,
    name: String,
    status: String,
    conclusion: Option<String>,
    started_at: Option<DateTime<Utc>>,
    completed_at: Option<DateTime<Utc>>,
    html_url: Option<String>,
    runner_name: Option<String>,
    #[serde(default)]
    steps: Vec<WireStep>,
}

#[derive(Deserialize)]
struct WireStep {
    number: u32,
    name: String,
    status: String,
    conclusion: Option<String>,
    started_at: Option<DateTime<Utc>>,
    completed_at: Option<DateTime<Utc>>,
}

impl From<WireJob> for Job {
    fn from(wire: WireJob) -> Job {
        // A job that never reached a runner reports `started_at` equal to `created_at` on some
        // hosts and nothing on others; GitHub's own page shows no duration for it either way.
        let runner_name = wire.runner_name.filter(|name| !name.is_empty());
        Job {
            id: wire.id,
            run_id: wire.run_id,
            attempt: wire.run_attempt,
            name: wire.name,
            state: RunState::from_wire(&wire.status, wire.conclusion.as_deref()),
            started_at: wire.started_at,
            completed_at: wire.completed_at,
            html_url: wire.html_url,
            runner_name,
            steps: wire
                .steps
                .into_iter()
                .map(|step| Step {
                    number: step.number,
                    name: step.name,
                    state: RunState::from_wire(&step.status, step.conclusion.as_deref()),
                    started_at: step.started_at,
                    completed_at: step.completed_at,
                })
                .collect(),
        }
    }
}

/// The jobs of one run, cached as every raw page in one JSON array.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunJobs {
    /// GitHub's order (the workflow's order, matrix entries together).
    pub jobs: Vec<Job>,
}

impl RunJobs {
    /// Whether every job is terminal, so polling can stop. A run with no jobs yet is not.
    pub fn all_terminal(&self) -> bool {
        !self.jobs.is_empty() && self.jobs.iter().all(|job| job.state.is_terminal())
    }
}

impl FromBody for RunJobs {
    fn from_body(body: &[u8]) -> Result<RunJobs, ApiError> {
        let pages: Vec<WireJobPage> = decode(JOBS_ROUTE, body)?;
        Ok(RunJobs {
            jobs: pages
                .into_iter()
                .flat_map(|page| page.jobs)
                .map(Job::from)
                .collect(),
        })
    }
}

#[derive(Deserialize)]
struct WireArtifactPage {
    artifacts: Vec<WireArtifact>,
}

#[derive(Deserialize)]
struct WireArtifact {
    id: u64,
    name: String,
    size_in_bytes: u64,
    expired: bool,
    expires_at: Option<DateTime<Utc>>,
}

/// The artifacts of one run, cached as every raw page in one JSON array.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunArtifacts {
    /// GitHub's order (newest first).
    pub artifacts: Vec<Artifact>,
}

impl FromBody for RunArtifacts {
    fn from_body(body: &[u8]) -> Result<RunArtifacts, ApiError> {
        let pages: Vec<WireArtifactPage> = decode(ARTIFACTS_ROUTE, body)?;
        Ok(RunArtifacts {
            artifacts: pages
                .into_iter()
                .flat_map(|page| page.artifacts)
                .map(|artifact| Artifact {
                    id: artifact.id,
                    name: artifact.name,
                    size_in_bytes: artifact.size_in_bytes,
                    expired: artifact.expired,
                    expires_at: artifact.expires_at,
                })
                .collect(),
        })
    }
}

impl Client {
    /// Page `page` (1-based) of the repository's workflow runs matching `filter`, newest
    /// first, [`RUNS_PER_PAGE`] at a time. With [`RunFilter::workflow`] set it lists that
    /// workflow's runs (`…/workflows/{id}/runs`), otherwise the repository's
    /// (`…/actions/runs`); the other fields become query parameters. `etag` revalidates the
    /// page: a 304 is [`Fetched::NotModified`] and costs no rate limit.
    #[tracing::instrument(skip_all)]
    pub async fn workflow_runs(
        &self,
        repo: &RepoRef,
        filter: &RunFilter,
        page: u32,
        etag: Option<&str>,
    ) -> Result<Fetched<RunPage>, ApiError> {
        let [repos, owner, name] = repo_segments(repo);
        let workflow = filter.workflow.map(|id| id.to_string());
        let (mut url, route) = match &workflow {
            Some(id) => (
                self.rest_url(&[repos, owner, name, "actions", "workflows", id, "runs"]),
                WORKFLOW_RUNS_ROUTE,
            ),
            None => (
                self.rest_url(&[repos, owner, name, "actions", "runs"]),
                RUNS_ROUTE,
            ),
        };
        {
            let mut query = url.query_pairs_mut();
            for (key, value) in [
                ("branch", filter.branch.as_deref()),
                ("status", filter.status.map(StatusFilter::as_query)),
                ("event", filter.event.as_deref()),
                ("actor", filter.actor.as_deref()),
                ("head_sha", filter.head_sha.as_deref()),
            ] {
                if let Some(value) = value.filter(|value| !value.is_empty()) {
                    query.append_pair(key, value);
                }
            }
            query.append_pair("per_page", &RUNS_PER_PAGE.to_string());
            query.append_pair("page", &page.max(1).to_string());
        }
        self.get_fetched(url, route, etag).await
    }

    /// One workflow run, for opening a run that no loaded list holds (a link from the inbox or
    /// a pull request).
    #[tracing::instrument(skip_all)]
    pub async fn workflow_run(
        &self,
        repo: &RepoRef,
        run_id: u64,
        etag: Option<&str>,
    ) -> Result<Fetched<WorkflowRun>, ApiError> {
        let [repos, owner, name] = repo_segments(repo);
        let run = run_id.to_string();
        let url = self.rest_url(&[repos, owner, name, "actions", "runs", &run]);
        self.get_fetched(url, RUN_ROUTE, etag).await
    }

    /// A run and its latest attempt's jobs together (both requests in flight at once), for a
    /// run detail that polls both. Each
    /// is a conditional request with its own ETag in `validators`; when both answer 304 the
    /// result is `None` (nothing changed, nothing charged), otherwise both values and their new
    /// ETags, the unchanged part fetched again unconditionally.
    #[tracing::instrument(skip_all)]
    pub async fn run_with_jobs(
        &self,
        repo: &RepoRef,
        run_id: u64,
        validators: &RunValidators,
    ) -> Result<Option<(WorkflowRun, RunJobs, RunValidators)>, ApiError> {
        let [repos, owner, name] = repo_segments(repo);
        let run = run_id.to_string();
        let run_url = self.rest_url(&[repos, owner, name, "actions", "runs", &run]);
        let mut jobs_url = self.rest_url(&[repos, owner, name, "actions", "runs", &run, "jobs"]);
        jobs_url
            .query_pairs_mut()
            .append_pair("filter", "latest")
            .append_pair("per_page", PER_PAGE);
        // Independent URLs: in flight together, within the scheduler's per-host limit.
        let (run_answer, jobs) = futures::future::try_join(
            self.get_conditional(run_url.clone(), RUN_ROUTE, validators.run.as_deref()),
            self.paged_fetched::<RunJobs>(
                jobs_url.clone(),
                JOBS_ROUTE,
                validators.jobs.as_deref(),
                MAX_JOB_PAGES,
            ),
        )
        .await?;
        let (jobs, jobs_etag) = match (jobs, &run_answer) {
            (Fetched::NotModified, Conditional::NotModified) => return Ok(None),
            (Fetched::Fresh { value, etag, .. }, _) => (value, etag),
            (Fetched::NotModified, Conditional::Fresh(_)) => {
                match self
                    .paged_fetched::<RunJobs>(jobs_url, JOBS_ROUTE, None, MAX_JOB_PAGES)
                    .await?
                {
                    Fetched::Fresh { value, etag, .. } => (value, etag),
                    Fetched::NotModified => (RunJobs::default(), None),
                }
            }
        };
        let run_response = self.fresh(run_answer, run_url, RUN_ROUTE).await?;
        let run = WorkflowRun::from_body(&run_response.body)?;
        let validators = RunValidators {
            run: etag_of(&run_response),
            jobs: jobs_etag,
        };
        Ok(Some((run, jobs, validators)))
    }

    /// The repository's workflows (the runs list's Workflow filter), up to 100.
    #[tracing::instrument(skip_all)]
    pub async fn workflows(
        &self,
        repo: &RepoRef,
        etag: Option<&str>,
    ) -> Result<Fetched<Vec<Workflow>>, ApiError> {
        let [repos, owner, name] = repo_segments(repo);
        let mut url = self.rest_url(&[repos, owner, name, "actions", "workflows"]);
        url.query_pairs_mut().append_pair("per_page", PER_PAGE);
        self.get_fetched(url, WORKFLOWS_ROUTE, etag).await
    }

    /// The jobs of the run's latest attempt with their steps (`filter=latest`), up to 1,000,
    /// revalidated with `etag`: every page is sent conditionally, so an unchanged run costs
    /// one 304 per page of 100.
    #[tracing::instrument(skip_all)]
    pub async fn run_jobs(
        &self,
        repo: &RepoRef,
        run_id: u64,
        etag: Option<&str>,
    ) -> Result<Fetched<RunJobs>, ApiError> {
        let [repos, owner, name] = repo_segments(repo);
        let run = run_id.to_string();
        let mut url = self.rest_url(&[repos, owner, name, "actions", "runs", &run, "jobs"]);
        url.query_pairs_mut()
            .append_pair("filter", "latest")
            .append_pair("per_page", PER_PAGE);
        self.paged_fetched(url, JOBS_ROUTE, etag, MAX_JOB_PAGES)
            .await
    }

    /// The artifacts of a run, newest first (up to 500).
    #[tracing::instrument(skip_all)]
    pub async fn run_artifacts(
        &self,
        repo: &RepoRef,
        run_id: u64,
        etag: Option<&str>,
    ) -> Result<Fetched<RunArtifacts>, ApiError> {
        let [repos, owner, name] = repo_segments(repo);
        let run = run_id.to_string();
        let mut url = self.rest_url(&[repos, owner, name, "actions", "runs", &run, "artifacts"]);
        url.query_pairs_mut().append_pair("per_page", PER_PAGE);
        self.paged_fetched(url, ARTIFACTS_ROUTE, etag, MAX_ARTIFACT_PAGES)
            .await
    }

    /// The whole log of a completed job as plain text (UTF-8, often with a byte-order mark,
    /// each line prefixed with its timestamp). [`ApiError::NotFound`] while the job runs, after
    /// retention removed it, or when the token cannot see it. Logs are immutable once the job
    /// completed, so callers cache them per job and attempt.
    #[tracing::instrument(skip_all)]
    pub async fn job_log(&self, repo: &RepoRef, job_id: u64) -> Result<bytes::Bytes, ApiError> {
        let [repos, owner, name] = repo_segments(repo);
        let job = job_id.to_string();
        let url = self.rest_url(&[repos, owner, name, "actions", "jobs", &job, "logs"]);
        self.download_log(url, JOB_LOG_ROUTE).await
    }

    /// The log of one finished step, available as soon as that step finishes, even while
    /// the rest of its job runs. [`ApiError::NotFound`] before the step finished.
    #[tracing::instrument(skip_all)]
    pub async fn step_log(
        &self,
        repo: &RepoRef,
        job_id: u64,
        step_number: u32,
    ) -> Result<bytes::Bytes, ApiError> {
        let [repos, owner, name] = repo_segments(repo);
        let job = job_id.to_string();
        let step = step_number.to_string();
        let url = self.rest_url(&[
            repos, owner, name, "actions", "jobs", &job, "steps", &step, "logs",
        ]);
        self.download_log(url, STEP_LOG_ROUTE).await
    }

    /// Attempt `attempt` (1-based) of a run: the run as it stood then (its state, start and
    /// end), for the attempt picker. Read only when the picker is used.
    #[tracing::instrument(skip_all)]
    pub async fn run_attempt(
        &self,
        repo: &RepoRef,
        run_id: u64,
        attempt: u32,
    ) -> Result<WorkflowRun, ApiError> {
        let [repos, owner, name] = repo_segments(repo);
        let (run, attempt) = (run_id.to_string(), attempt.to_string());
        let url = self.rest_url(&[
            repos, owner, name, "actions", "runs", &run, "attempts", &attempt,
        ]);
        let response = self
            .send_ok(self.request(Method::GET, url, ATTEMPT_ROUTE)?)
            .await?;
        decode::<WireRun>(ATTEMPT_ROUTE, &response.body).map(WorkflowRun::from)
    }

    /// The jobs of attempt `attempt` (1-based) of a run with their steps, up to 1,000.
    /// [`ApiError::NotFound`] for an attempt the run never had.
    #[tracing::instrument(skip_all)]
    pub async fn attempt_jobs(
        &self,
        repo: &RepoRef,
        run_id: u64,
        attempt: u32,
    ) -> Result<RunJobs, ApiError> {
        let [repos, owner, name] = repo_segments(repo);
        let (run, attempt) = (run_id.to_string(), attempt.to_string());
        let mut url = self.rest_url(&[
            repos, owner, name, "actions", "runs", &run, "attempts", &attempt, "jobs",
        ]);
        url.query_pairs_mut().append_pair("per_page", PER_PAGE);
        match self
            .paged_fetched(url, ATTEMPT_JOBS_ROUTE, None, MAX_JOB_PAGES)
            .await?
        {
            Fetched::Fresh { value, .. } => Ok(value),
            // Asked without a validator, so there is nothing to be unmodified against.
            Fetched::NotModified => Ok(RunJobs::default()),
        }
    }

    /// Streams artifact `artifact_id`'s zip into `sink` (module docs, "Artifacts") and
    /// returns its length. `progress` hears the running total. [`ApiError::Http`] with 410
    /// when retention removed the artifact; [`ApiError::NotFound`] when the token cannot see
    /// it. A failure after the first byte leaves what the sink already took: the caller
    /// discards it.
    #[tracing::instrument(skip_all)]
    pub async fn download_artifact(
        &self,
        repo: &RepoRef,
        artifact_id: u64,
        sink: Box<dyn DownloadSink>,
        progress: DownloadProgressFn,
    ) -> Result<u64, ApiError> {
        let [repos, owner, name] = repo_segments(repo);
        let artifact = artifact_id.to_string();
        let url = self.rest_url(&[repos, owner, name, "actions", "artifacts", &artifact, "zip"]);
        let target = SharedTarget::new(sink, progress);
        let mut asked_again = false;
        loop {
            let request = self.request(Method::GET, url.clone(), ARTIFACT_ZIP_ROUTE)?;
            let (sink, progress) = target.handles();
            let response = self.download(request, sink, progress).await?;
            if response.status.is_success() {
                // The server sent the zip itself (no redirect in between).
                return Ok(target.received());
            }
            if !response.status.is_redirection() {
                return Err(error::from_response(&response));
            }
            let location = https_location(&response).ok_or_else(|| ApiError::Http {
                status: response.status,
                message: Some("the artifact redirect has no usable https location".to_owned()),
            })?;
            // A plain request, as for a log: the signed URL is the credential.
            let download = Request::new(Method::GET, location, ARTIFACT_DOWNLOAD_ROUTE)
                .header(USER_AGENT, HeaderValue::from_static(USER_AGENT_VALUE));
            let (sink, progress) = target.handles();
            let blob = self.download(download, sink, progress).await?;
            if blob.status.is_success() {
                return Ok(target.received());
            }
            // Blob storage refuses a signed link past its minute with 403 (or 404): nothing
            // reached the sink, so the link is asked for again, once.
            let expired = matches!(blob.status, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND);
            if expired && !asked_again {
                asked_again = true;
                continue;
            }
            return Err(if blob.status == StatusCode::NOT_FOUND {
                ApiError::NotFound
            } else {
                ApiError::Http {
                    status: blob.status,
                    message: None,
                }
            });
        }
    }

    /// Asks the API for a log, then follows its one-minute `Location` without the token.
    async fn download_log(&self, url: Url, route: &'static str) -> Result<bytes::Bytes, ApiError> {
        let response = self.send(self.request(Method::GET, url, route)?).await?;
        if response.status.is_success() {
            // The transport followed the redirect itself (and dropped the token on the way).
            return Ok(response.body);
        }
        if !response.status.is_redirection() {
            return Err(error::from_response(&response));
        }
        let location = https_location(&response).ok_or_else(|| ApiError::Http {
            status: response.status,
            message: Some("the log redirect has no usable https location".to_owned()),
        })?;
        // A plain request: no Authorization, no GitHub media type or version. The signed URL
        // is the credential.
        let download = Request::new(Method::GET, location, LOG_DOWNLOAD_ROUTE)
            .header(USER_AGENT, HeaderValue::from_static(USER_AGENT_VALUE));
        let blob = self.send(download).await?;
        if blob.status.is_success() {
            Ok(blob.body)
        } else if blob.status == StatusCode::NOT_FOUND {
            Err(ApiError::NotFound)
        } else {
            // Blob storage answers in XML, so there is no GitHub message to read.
            Err(ApiError::Http {
                status: blob.status,
                message: None,
            })
        }
    }
}

/// The `Location` of a redirect, when it is an `https` URL.
fn https_location(response: &crate::transport::Response) -> Option<Url> {
    response
        .headers
        .get(LOCATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| Url::parse(value).ok())
        .filter(|location| location.scheme() == "https")
}

/// One caller's sink and progress callback, lent to each request of a download that may ask
/// twice (the API's redirect, then the blob; and both again after an expired link). Only a
/// 2xx body is ever written, so at most one request writes.
struct SharedTarget {
    sink: std::sync::Arc<parking_lot::Mutex<Box<dyn DownloadSink>>>,
    progress: std::sync::Arc<parking_lot::Mutex<DownloadProgressFn>>,
    received: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

impl SharedTarget {
    fn new(sink: Box<dyn DownloadSink>, progress: DownloadProgressFn) -> SharedTarget {
        SharedTarget {
            sink: std::sync::Arc::new(parking_lot::Mutex::new(sink)),
            progress: std::sync::Arc::new(parking_lot::Mutex::new(progress)),
            received: std::sync::Arc::default(),
        }
    }

    /// A sink and a progress callback for one request, both forwarding to the caller's.
    fn handles(&self) -> (Box<dyn DownloadSink>, DownloadProgressFn) {
        let sink = self.sink.clone();
        let progress = self.progress.clone();
        let received = self.received.clone();
        (
            Box::new(move |chunk: &[u8]| sink.lock().write(chunk)),
            Box::new(move |report: DownloadProgress| {
                received.store(report.received, std::sync::atomic::Ordering::Relaxed);
                (progress.lock())(report);
            }),
        )
    }

    /// Body bytes written so far.
    fn received(&self) -> u64 {
        self.received.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// A run control as a [`WriteRequest`] for the write queue: GitHub answers each with
/// an empty 201 or 202, and the queue sends it exactly once.
///
/// Re-runs always send `enable_debug_logging` (GitHub's default is `false`), so the request
/// says exactly what the user chose. Cancelling a run that already finished answers 409, which
/// the queue reports as "changed on GitHub"; the run's next refresh shows its end state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RunWrite {
    /// `POST …/runs/{id}/rerun`: every job, as a new attempt.
    RerunAll {
        /// The run.
        run_id: u64,
        /// Re-run with step debug logging.
        debug_logging: bool,
    },
    /// `POST …/runs/{id}/rerun-failed-jobs`: the failed and cancelled jobs and their
    /// dependents.
    RerunFailed {
        /// The run.
        run_id: u64,
        /// Re-run with step debug logging.
        debug_logging: bool,
    },
    /// `POST …/jobs/{id}/rerun`: one job and the jobs that depend on it.
    RerunJob {
        /// The job.
        job_id: u64,
        /// Re-run with step debug logging.
        debug_logging: bool,
    },
    /// `POST …/runs/{id}/cancel`.
    Cancel {
        /// The run.
        run_id: u64,
    },
    /// `POST …/runs/{id}/approve`: lets a first-time contributor's fork run start.
    Approve {
        /// The run.
        run_id: u64,
    },
    /// `POST …/runs/{id}/force-cancel`: stops a run that does not respond to
    /// [`RunWrite::Cancel`], skipping the conditions that keep jobs alive (`always()`), so
    /// its jobs get no chance to clean up. Answers 202, or 409 when the run already ended.
    ForceCancel {
        /// The run.
        run_id: u64,
    },
}

impl RunWrite {
    /// The request for `repo`.
    pub fn request(self, repo: &RepoRef) -> WriteRequest {
        let [repos, owner, name] = repo_segments(repo);
        let debug = |debug_logging: bool| {
            Some(serde_json::json!({ "enable_debug_logging": debug_logging }))
        };
        let (kind, id, action, body) = match self {
            RunWrite::RerunAll {
                run_id,
                debug_logging,
            } => ("runs", run_id, "rerun", debug(debug_logging)),
            RunWrite::RerunFailed {
                run_id,
                debug_logging,
            } => ("runs", run_id, "rerun-failed-jobs", debug(debug_logging)),
            RunWrite::RerunJob {
                job_id,
                debug_logging,
            } => ("jobs", job_id, "rerun", debug(debug_logging)),
            RunWrite::Cancel { run_id } => ("runs", run_id, "cancel", None),
            RunWrite::Approve { run_id } => ("runs", run_id, "approve", None),
            RunWrite::ForceCancel { run_id } => ("runs", run_id, "force-cancel", None),
        };
        let id = id.to_string();
        WriteRequest::post(&[repos, owner, name, "actions", kind, &id, action], body)
    }

    /// What the write does, in plain words, for the list of pending writes.
    pub fn label(self) -> &'static str {
        match self {
            RunWrite::RerunAll { .. } => "Re-run all jobs",
            RunWrite::RerunFailed { .. } => "Re-run failed jobs",
            RunWrite::RerunJob { .. } => "Re-run job",
            RunWrite::Cancel { .. } => "Cancel workflow run",
            RunWrite::Approve { .. } => "Approve workflow run",
            RunWrite::ForceCancel { .. } => "Force cancel workflow run",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn states_fold_status_and_conclusion() {
        use RunState::*;
        for (status, conclusion, expected) in [
            ("queued", None, Queued),
            ("requested", None, Queued),
            ("pending", None, Queued),
            ("something_new", None, Queued),
            ("waiting", None, Waiting),
            ("in_progress", None, InProgress),
            ("completed", Some("success"), Success),
            ("completed", Some("failure"), Failure),
            ("completed", Some("timed_out"), Failure),
            ("completed", Some("startup_failure"), Failure),
            ("completed", Some("cancelled"), Cancelled),
            ("completed", Some("skipped"), Skipped),
            ("completed", Some("action_required"), ActionRequired),
            ("completed", Some("neutral"), Neutral),
            ("completed", Some("stale"), Neutral),
            ("completed", None, Neutral),
        ] {
            assert_eq!(
                RunState::from_wire(status, conclusion),
                expected,
                "{status} {conclusion:?}"
            );
        }
        assert!(!InProgress.is_terminal() && !Waiting.is_terminal() && !Queued.is_terminal());
        assert!(Success.is_terminal() && ActionRequired.is_terminal());
        assert!(Failure.is_failure() && Cancelled.is_failure() && !Neutral.is_failure());
    }

    #[test]
    fn durations_need_a_start_and_never_go_negative() {
        let at = |seconds| DateTime::from_timestamp(seconds, 0).unwrap();
        assert_eq!(span(None, Some(at(10)), at(20)), None);
        assert_eq!(
            span(Some(at(10)), Some(at(70)), at(500)),
            Some(chrono::TimeDelta::seconds(60))
        );
        assert_eq!(
            span(Some(at(10)), None, at(25)),
            Some(chrono::TimeDelta::seconds(15))
        );
        assert_eq!(span(Some(at(10)), Some(at(5)), at(25)), None);
    }

    #[test]
    fn has_more_counts_whole_pages() {
        let page = |total_count| RunPage {
            runs: Vec::new(),
            total_count,
        };
        assert!(!page(50).has_more(1));
        assert!(page(51).has_more(1));
        assert!(!page(100).has_more(2));
        assert!(!page(0).has_more(1));
    }
}
