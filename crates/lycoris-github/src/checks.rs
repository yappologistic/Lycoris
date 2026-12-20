//! CI for a commit: [`CheckRollup`] combines check runs (GitHub Actions and other apps) with
//! legacy commit statuses, for the title-bar dot and the checks popover, and
//! [`Client::rerun_failed`] re-runs a workflow's failed jobs.
//!
//! The checks view and the run detail read more: [`Client::commit_check_runs`] lists each
//! check run with its id, app and output (another app's summary, text and details link;
//! an Actions check run's id is its job's id), and [`Client::check_annotations`] lists the
//! file and line annotations a check run reported. [`Client::commit_statuses`] lists the
//! commit statuses with their descriptions, for the services that report that way and never
//! make a check run.
//!
//! The rollup is read over REST because REST has ETags: while checks run, the app polls every
//! few seconds, and an unchanged commit then costs nothing. It takes two requests (check runs,
//! then the combined status), so its validator combines both ETags.

use chrono::{DateTime, Utc};
use http::Method;
use serde::Deserialize;

use crate::client::{Conditional, FromBody, decode, etag_of};
use crate::error::ApiError;
use crate::repos::{PER_PAGE, RepoRef};
use crate::transport::Response;
use crate::{Client, Fetched};

/// Every check and status reported for one commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckRollup {
    /// Check runs in GitHub's order, then commit statuses. A workflow that ran for several
    /// events (`push` and `pull_request`) appears once per run, as on github.com.
    pub checks: Vec<Check>,
}

/// One check run or commit status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    /// The check run's name, or the status's context.
    pub name: String,
    /// Where it stands.
    pub outcome: CheckOutcome,
    /// When it started (check runs only).
    pub started_at: Option<DateTime<Utc>>,
    /// When it finished (completed check runs only).
    pub completed_at: Option<DateTime<Utc>>,
    /// The page with details: the Actions job, the app's page or the status's target.
    pub details_url: Option<String>,
    /// The GitHub Actions workflow run this check belongs to, needed to re-run it. `None` for
    /// other apps and for commit statuses.
    pub workflow_run_id: Option<u64>,
}

/// A check's state, reduced to what the UI distinguishes.
///
/// Check runs: anything not `completed` is `Pending`; `success` → `Success`; `failure`,
/// `timed_out`, `startup_failure` and `action_required` → `Failure`; `cancelled` →
/// `Cancelled`; `skipped` → `Skipped`; `neutral`, `stale` and unknown conclusions → `Neutral`.
/// Commit statuses: `pending` → `Pending`, `success` → `Success`, `failure` and `error` →
/// `Failure`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, Deserialize)]
pub enum CheckOutcome {
    /// Queued, waiting or running.
    Pending,
    /// Passed.
    Success,
    /// Failed, timed out, or needs action.
    Failure,
    /// Cancelled before it finished.
    Cancelled,
    /// Finished without a verdict.
    Neutral,
    /// Skipped by a condition.
    Skipped,
}

/// The overall state of a commit's checks: the title-bar dot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RollupState {
    /// Something is still running and nothing has failed.
    Pending,
    /// Everything finished and nothing failed (neutral and skipped checks pass).
    Success,
    /// At least one check failed or was cancelled.
    Failure,
}

/// How many checks are in each bucket of the rollup summary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CheckCounts {
    /// Still running.
    pub pending: usize,
    /// Passed.
    pub success: usize,
    /// Failed or cancelled.
    pub failure: usize,
    /// Neutral or skipped.
    pub neutral: usize,
}

impl CheckRollup {
    /// The overall state, `None` when the commit has no checks at all. A failure decides it
    /// even while other checks run, so the dot turns red as soon as anything breaks.
    pub fn state(&self) -> Option<RollupState> {
        let counts = self.counts();
        if self.checks.is_empty() {
            None
        } else if counts.failure > 0 {
            Some(RollupState::Failure)
        } else if counts.pending > 0 {
            Some(RollupState::Pending)
        } else {
            Some(RollupState::Success)
        }
    }

    /// The checks counted per bucket.
    pub fn counts(&self) -> CheckCounts {
        let mut counts = CheckCounts::default();
        for check in &self.checks {
            match check.outcome {
                CheckOutcome::Pending => counts.pending += 1,
                CheckOutcome::Success => counts.success += 1,
                CheckOutcome::Failure | CheckOutcome::Cancelled => counts.failure += 1,
                CheckOutcome::Neutral | CheckOutcome::Skipped => counts.neutral += 1,
            }
        }
        counts
    }

    /// The workflow runs "Re-run failed jobs" applies to: runs with a failed or cancelled job
    /// and nothing still running (GitHub refuses to re-run a run in progress). Sorted, no
    /// duplicates.
    pub fn failed_runs(&self) -> Vec<u64> {
        let mut failed: Vec<u64> = self
            .checks
            .iter()
            .filter(|check| {
                matches!(
                    check.outcome,
                    CheckOutcome::Failure | CheckOutcome::Cancelled
                )
            })
            .filter_map(|check| check.workflow_run_id)
            .filter(|run| {
                !self.checks.iter().any(|check| {
                    check.workflow_run_id == Some(*run) && check.outcome == CheckOutcome::Pending
                })
            })
            .collect();
        failed.sort_unstable();
        failed.dedup();
        failed
    }
}

const RUNS_ROUTE: &str = "GET /repos/{owner}/{repo}/commits/{ref}/check-runs";
const STATUS_ROUTE: &str = "GET /repos/{owner}/{repo}/commits/{ref}/status";
const ROLLUP_ROUTE: &str = "check rollup";
const RERUN_ROUTE: &str = "POST /repos/{owner}/{repo}/actions/runs/{run_id}/rerun-failed-jobs";
const COMMIT_RUNS_ROUTE: &str = "GET /repos/{owner}/{repo}/commits/{ref}/check-runs (pages)";
const ANNOTATIONS_ROUTE: &str = "GET /repos/{owner}/{repo}/check-runs/{check_run_id}/annotations";

/// Pages of 100 annotations read at most for one check run.
const MAX_ANNOTATION_PAGES: usize = 10;

/// Pages of 100 check runs read at most (1,000 runs).
const MAX_RUN_PAGES: usize = 10;

/// The message of the 403 [`Client::commit_statuses`] repeats from memory.
const REFUSED_BEFORE: &str = "this token may not read the repository's commit statuses";

/// The combined status a rollup is built with when the token may not read the statuses.
const NO_STATUSES: &[u8] = br#"{"statuses":[]}"#;

/// Pages of 100 commit statuses read at most (1,000 contexts).
const MAX_STATUS_PAGES: usize = 10;

/// What the combined status says about its own length.
#[derive(Deserialize)]
struct WireStatusCount {
    #[serde(default)]
    total_count: usize,
    statuses: Vec<serde_json::Value>,
}

/// The cached body: every raw check-runs page and the raw combined status, wrapped in one JSON
/// object so [`CheckRollup::from_body`] can rebuild the rollup from the cache.
#[derive(Deserialize)]
struct WireRollup {
    check_runs: Vec<WireRunsPage>,
    status: WireCombinedStatus,
}

#[derive(Deserialize)]
struct WireRunsPage {
    check_runs: Vec<WireCheckRun>,
}

#[derive(Deserialize)]
struct WireCheckRun {
    name: String,
    status: String,
    conclusion: Option<String>,
    started_at: Option<DateTime<Utc>>,
    completed_at: Option<DateTime<Utc>>,
    details_url: Option<String>,
    html_url: Option<String>,
    app: Option<WireApp>,
}

#[derive(Deserialize)]
struct WireApp {
    slug: Option<String>,
}

#[derive(Deserialize)]
struct WireCombinedStatus {
    // `state` is deliberately not read: GitHub reports `pending` for a commit with no
    // statuses at all.
    statuses: Vec<WireStatus>,
}

#[derive(Deserialize)]
struct WireStatus {
    context: String,
    state: String,
    target_url: Option<String>,
}

/// A check run's wire status and conclusion as a [`CheckOutcome`].
fn run_outcome(status: &str, conclusion: Option<&str>) -> CheckOutcome {
    if status == "completed" {
        match conclusion {
            Some("success") => CheckOutcome::Success,
            Some("failure" | "timed_out" | "startup_failure" | "action_required") => {
                CheckOutcome::Failure
            }
            Some("cancelled") => CheckOutcome::Cancelled,
            Some("skipped") => CheckOutcome::Skipped,
            _ => CheckOutcome::Neutral,
        }
    } else {
        CheckOutcome::Pending
    }
}

impl From<WireCheckRun> for Check {
    fn from(run: WireCheckRun) -> Check {
        let outcome = run_outcome(&run.status, run.conclusion.as_deref());
        let is_actions = run
            .app
            .and_then(|app| app.slug)
            .is_some_and(|slug| slug == "github-actions");
        let details_url = run.details_url.or(run.html_url);
        let workflow_run_id = if is_actions {
            details_url.as_deref().and_then(workflow_run_id)
        } else {
            None
        };
        Check {
            name: run.name,
            outcome,
            started_at: run.started_at,
            completed_at: run.completed_at,
            details_url,
            workflow_run_id,
        }
    }
}

/// A commit status's wire state as a [`CheckOutcome`].
fn status_outcome(state: &str) -> CheckOutcome {
    match state {
        "success" => CheckOutcome::Success,
        "failure" | "error" => CheckOutcome::Failure,
        _ => CheckOutcome::Pending,
    }
}

impl From<WireStatus> for Check {
    fn from(status: WireStatus) -> Check {
        Check {
            name: status.context,
            outcome: status_outcome(&status.state),
            started_at: None,
            completed_at: None,
            details_url: status.target_url.filter(|url| !url.is_empty()),
            workflow_run_id: None,
        }
    }
}

/// The run id in an Actions job URL (`https://github.com/<o>/<r>/actions/runs/<run>/job/<job>`).
/// REST check runs do not carry it otherwise; the URL shape is the one GitHub links from every
/// Actions check.
fn workflow_run_id(details_url: &str) -> Option<u64> {
    let (_, after) = details_url.split_once("/actions/runs/")?;
    let digits = after.split('/').next()?;
    digits.parse().ok()
}

impl FromBody for CheckRollup {
    fn from_body(body: &[u8]) -> Result<CheckRollup, ApiError> {
        let wire: WireRollup = decode(ROLLUP_ROUTE, body)?;
        let runs = wire
            .check_runs
            .into_iter()
            .flat_map(|page| page.check_runs)
            .map(Check::from);
        let statuses = wire.status.statuses.into_iter().map(Check::from);
        Ok(CheckRollup {
            checks: runs.chain(statuses).collect(),
        })
    }
}

/// The two validators of a single-page rollup, joined by a newline (which no ETag contains).
fn join_validators(runs: Option<String>, status: Option<String>) -> Option<String> {
    Some(format!("{}\n{}", runs?, status?))
}

fn split_validators(etag: &str) -> Option<(&str, &str)> {
    etag.split_once('\n')
}

/// One check run of a commit with what the checks view shows of it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, Deserialize)]
pub struct CheckRunDetail {
    /// The check run id; for GitHub Actions also the job id.
    pub id: u64,
    /// The check's name.
    pub name: String,
    /// Where it stands.
    pub outcome: CheckOutcome,
    /// The reporting app's name ("GitHub Actions", "Codecov"), when GitHub names it.
    pub app_name: Option<String>,
    /// Whether GitHub Actions reported it (its details live in the run's jobs).
    pub is_actions: bool,
    /// The Actions workflow run it belongs to.
    pub workflow_run_id: Option<u64>,
    /// When it started.
    pub started_at: Option<DateTime<Utc>>,
    /// When it finished.
    pub completed_at: Option<DateTime<Utc>>,
    /// The app's page for it ("Details"), else its page on GitHub.
    pub details_url: Option<String>,
    /// The output's title.
    pub title: Option<String>,
    /// The output's summary (Markdown).
    pub summary: Option<String>,
    /// The output's details (Markdown).
    pub text: Option<String>,
    /// How many annotations it reported ([`Client::check_annotations`]).
    pub annotations_count: u64,
}

/// The check runs of one commit (the latest run of each check), in GitHub's order.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, Deserialize)]
pub struct CommitCheckRuns {
    /// The check runs.
    pub runs: Vec<CheckRunDetail>,
}

#[derive(Deserialize)]
struct WireDetailPage {
    check_runs: Vec<WireDetailRun>,
}

#[derive(Deserialize)]
struct WireDetailRun {
    id: u64,
    name: String,
    status: String,
    conclusion: Option<String>,
    started_at: Option<DateTime<Utc>>,
    completed_at: Option<DateTime<Utc>>,
    details_url: Option<String>,
    html_url: Option<String>,
    app: Option<WireDetailApp>,
    output: Option<WireOutput>,
}

#[derive(Deserialize)]
struct WireDetailApp {
    slug: Option<String>,
    name: Option<String>,
}

#[derive(Deserialize)]
struct WireOutput {
    title: Option<String>,
    summary: Option<String>,
    text: Option<String>,
    #[serde(default)]
    annotations_count: u64,
}

impl From<WireDetailRun> for CheckRunDetail {
    fn from(run: WireDetailRun) -> CheckRunDetail {
        let (slug, app_name) = run.app.map_or_default(|app| (app.slug, app.name));
        let is_actions = slug.as_deref() == Some("github-actions");
        let details_url = run
            .details_url
            .filter(|url| !url.is_empty())
            .or(run.html_url);
        let output = run.output;
        let text_of = |pick: fn(&WireOutput) -> &Option<String>| {
            output
                .as_ref()
                .and_then(|output| pick(output).clone())
                .filter(|text| !text.trim().is_empty())
        };
        CheckRunDetail {
            id: run.id,
            outcome: run_outcome(&run.status, run.conclusion.as_deref()),
            workflow_run_id: if is_actions {
                details_url.as_deref().and_then(workflow_run_id)
            } else {
                None
            },
            name: run.name,
            app_name: app_name.filter(|name| !name.is_empty()),
            is_actions,
            started_at: run.started_at,
            completed_at: run.completed_at,
            title: text_of(|output| &output.title),
            summary: text_of(|output| &output.summary),
            text: text_of(|output| &output.text),
            annotations_count: output.as_ref().map_or(0, |output| output.annotations_count),
            details_url,
        }
    }
}

impl FromBody for CommitCheckRuns {
    fn from_body(body: &[u8]) -> Result<CommitCheckRuns, ApiError> {
        let pages: Vec<WireDetailPage> = decode(COMMIT_RUNS_ROUTE, body)?;
        Ok(CommitCheckRuns {
            runs: pages
                .into_iter()
                .flat_map(|page| page.check_runs)
                .map(CheckRunDetail::from)
                .collect(),
        })
    }
}

/// One commit status: what a service reported for a commit under one context, through the
/// statuses API (it makes no check run).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, Deserialize)]
pub struct CommitStatus {
    /// The status's id.
    pub id: u64,
    /// The context it reports for ("ci/build", "deploy/preview"): its name in the list.
    pub context: String,
    /// Where it stands.
    pub outcome: CheckOutcome,
    /// The service's one line about it ("Build passed"), with runs of spaces folded.
    pub description: Option<String>,
    /// The service's page for it.
    pub target_url: Option<String>,
    /// When the service last reported it.
    pub updated_at: Option<DateTime<Utc>>,
}

/// The commit statuses of one commit: the latest of each context, in GitHub's order.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, Deserialize)]
pub struct CommitStatuses {
    /// The statuses.
    pub statuses: Vec<CommitStatus>,
}

#[derive(Deserialize)]
struct WireStatusList {
    // `state` is not read, as in the rollup: it is `pending` for a commit without statuses.
    statuses: Vec<WireDetailStatus>,
}

#[derive(Deserialize)]
struct WireDetailStatus {
    #[serde(default)]
    id: u64,
    context: String,
    state: String,
    description: Option<String>,
    target_url: Option<String>,
    updated_at: Option<DateTime<Utc>>,
}

impl From<WireDetailStatus> for CommitStatus {
    fn from(status: WireDetailStatus) -> CommitStatus {
        // Services pad their descriptions ("Job failed.            BaseSHA:…").
        let description = status
            .description
            .map(|text| text.split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|text| !text.is_empty());
        CommitStatus {
            id: status.id,
            context: status.context,
            outcome: status_outcome(&status.state),
            description,
            target_url: status.target_url.filter(|url| !url.is_empty()),
            updated_at: status.updated_at,
        }
    }
}

impl FromBody for CommitStatuses {
    fn from_body(body: &[u8]) -> Result<CommitStatuses, ApiError> {
        let wire: WireStatusList = decode(STATUS_ROUTE, body)?;
        Ok(CommitStatuses {
            statuses: wire.statuses.into_iter().map(CommitStatus::from).collect(),
        })
    }
}

/// How serious an annotation is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, Deserialize)]
pub enum AnnotationLevel {
    /// `notice`.
    Notice,
    /// `warning`.
    Warning,
    /// `failure`: an error.
    Failure,
}

/// A file and line a check run commented on (`##[error file=…,line=…]` in Actions).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, Deserialize)]
pub struct Annotation {
    /// The file, relative to the repository root.
    pub path: String,
    /// The first line, 1-based.
    pub start_line: u32,
    /// The last line.
    pub end_line: u32,
    /// How serious it is (unknown levels count as notices).
    pub level: AnnotationLevel,
    /// A short title, when given.
    pub title: Option<String>,
    /// The message.
    pub message: String,
}

#[derive(Deserialize)]
struct WireAnnotation {
    path: String,
    start_line: u32,
    end_line: u32,
    annotation_level: Option<String>,
    title: Option<String>,
    message: Option<String>,
}

/// Every annotation of one check run.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, Deserialize)]
pub struct CheckAnnotations {
    /// In GitHub's order.
    pub annotations: Vec<Annotation>,
}

impl FromBody for CheckAnnotations {
    fn from_body(body: &[u8]) -> Result<CheckAnnotations, ApiError> {
        let pages: Vec<Vec<WireAnnotation>> = decode(ANNOTATIONS_ROUTE, body)?;
        Ok(CheckAnnotations {
            annotations: pages
                .into_iter()
                .flatten()
                .map(|wire| Annotation {
                    level: match wire.annotation_level.as_deref() {
                        Some("failure") => AnnotationLevel::Failure,
                        Some("warning") => AnnotationLevel::Warning,
                        _ => AnnotationLevel::Notice,
                    },
                    path: wire.path,
                    start_line: wire.start_line,
                    end_line: wire.end_line.max(wire.start_line),
                    title: wire.title.filter(|title| !title.is_empty()),
                    message: wire.message.unwrap_or_default(),
                })
                .collect(),
        })
    }
}

impl Client {
    /// All checks and statuses of commit `sha`, revalidated with `etag`.
    ///
    /// Two conditional requests: the check runs, then the combined status. When both answer
    /// 304 the result is [`Fetched::NotModified`]. A commit with more than 100 check runs is
    /// read page by page (up to 1,000 runs) and comes back without an ETag, because later pages
    /// cannot be revalidated reliably; so does one with more than 100 commit statuses
    /// (read page by page, up to 1,000). A commit GitHub does not know (not pushed yet) is
    /// [`ApiError::NotFound`].
    ///
    /// A plain 403 on the combined status (a token that may read the checks but not the
    /// statuses) does not fail the rollup: it is then the check runs alone, as the checks view
    /// lists them. The refusal is remembered as [`Client::commit_statuses`] remembers it, so
    /// later reads ask for the check runs only, and the returned validator has an empty status
    /// half, which a client with another token does not send.
    #[tracing::instrument(skip_all)]
    pub async fn check_rollup(
        &self,
        repo: &RepoRef,
        sha: &str,
        etag: Option<&str>,
    ) -> Result<Fetched<CheckRollup>, ApiError> {
        let (runs_etag, status_etag) = etag.and_then(split_validators).unzip();
        let mut runs_url = self.rest_url(&[
            "repos",
            &repo.owner,
            &repo.name,
            "commits",
            sha,
            "check-runs",
        ]);
        runs_url.query_pairs_mut().append_pair("per_page", PER_PAGE);
        // The combined status lists 30 statuses unless asked for more; 100 is the maximum.
        let mut status_url =
            self.rest_url(&["repos", &repo.owner, &repo.name, "commits", sha, "status"]);
        status_url
            .query_pairs_mut()
            .append_pair("per_page", PER_PAGE);

        // The check-runs endpoint answers 422 for a commit it does not know; the status
        // endpoint would answer 200 with nothing in it.
        let runs = self
            .get_conditional(runs_url.clone(), RUNS_ROUTE, runs_etag)
            .await
            .map_err(|error| match error {
                ApiError::Validation { .. } => ApiError::NotFound,
                other => other,
            })?;
        // An empty status half was stored by a rollup read without statuses (see below): it
        // validates nothing, so a token that may read them now is answered in full.
        let cached_without_statuses = status_etag.is_some_and(str::is_empty);
        let status_etag = status_etag.filter(|etag| !etag.is_empty());
        let status = if self.statuses_refused(repo) {
            None
        } else {
            match self
                .get_conditional(status_url.clone(), STATUS_ROUTE, status_etag)
                .await
            {
                Ok(status) => Some(status),
                Err(ApiError::Http { status, .. }) if status == http::StatusCode::FORBIDDEN => {
                    self.refuse_statuses(repo);
                    None
                }
                Err(error) => return Err(error),
            }
        };
        let status_unchanged = match &status {
            Some(status) => matches!(status, Conditional::NotModified),
            // Refused: unchanged only if the cached rollup was already read without them.
            None => cached_without_statuses,
        };
        if matches!(runs, Conditional::NotModified) && status_unchanged {
            return Ok(Fetched::NotModified);
        }

        // Something changed, so the whole rollup is rebuilt. A part that answered 304 has no
        // body in hand and is fetched again unconditionally.
        let first_page = self.fresh(runs, runs_url.clone(), RUNS_ROUTE).await?;
        let (status_etag, status_body, statuses_paged) = match status {
            Some(status) => {
                let status = self.fresh(status, status_url.clone(), STATUS_ROUTE).await?;
                let status_etag = etag_of(&status);
                let (body, paged) = self.whole_combined_status(&status_url, status.body).await?;
                (status_etag, body, paged)
            }
            // The rollup is the check runs alone; the empty status half of its validator says
            // so to the next read.
            None => (
                Some(String::new()),
                bytes::Bytes::from_static(NO_STATUSES),
                false,
            ),
        };
        let mut pages = vec![(runs_url.clone(), first_page)];
        self.follow_pages(&mut pages, &runs_url, RUNS_ROUTE, MAX_RUN_PAGES)
            .await?;

        let etag = match pages.as_slice() {
            [(_, only)] if !statuses_paged => join_validators(etag_of(only), status_etag),
            _ => None,
        };
        let body = rollup_body(&pages, &status_body);
        Ok(Fetched::Fresh {
            value: CheckRollup::from_body(&body)?,
            etag,
            body: body.into(),
        })
    }

    /// The response itself, or (after a 304) the resource fetched again without a validator.
    pub(crate) async fn fresh(
        &self,
        conditional: Conditional,
        url: url::Url,
        route: &'static str,
    ) -> Result<Response, ApiError> {
        match conditional {
            Conditional::Fresh(response) => Ok(response),
            Conditional::NotModified => self.send_ok(self.request(Method::GET, url, route)?).await,
        }
    }

    /// The latest check run of each check on commit `sha` with its app and output
    /// (`filter=latest`), up to 1,000, revalidated with `etag` while it fits one page.
    #[tracing::instrument(skip_all)]
    pub async fn commit_check_runs(
        &self,
        repo: &RepoRef,
        sha: &str,
        etag: Option<&str>,
    ) -> Result<Fetched<CommitCheckRuns>, ApiError> {
        let mut url = self.rest_url(&[
            "repos",
            &repo.owner,
            &repo.name,
            "commits",
            sha,
            "check-runs",
        ]);
        url.query_pairs_mut()
            .append_pair("filter", "latest")
            .append_pair("per_page", PER_PAGE);
        self.paged_fetched(url, RUNS_ROUTE, etag, MAX_RUN_PAGES)
            .await
            .map_err(|error| match error {
                // A commit GitHub does not know.
                ApiError::Validation { .. } => ApiError::NotFound,
                other => other,
            })
    }

    /// The commit statuses of commit `sha`: the latest status of each context, revalidated
    /// with `etag`. A commit GitHub does not know has none.
    ///
    /// A plain 403 (a token that may read the checks but not the statuses) is remembered for
    /// the repository: later calls on this client, every clone of it included, answer the same
    /// 403 without a request, until the account's token changes (a new [`Client`]). Rate
    /// limits and single sign-on ([`ApiError::RateLimited`], [`ApiError::SsoRequired`]) are
    /// not remembered.
    ///
    /// More than 100 contexts are read page by page (up to
    /// 1,000; see `whole_combined_status`) and then come back without an ETag, as the check
    /// runs do.
    #[tracing::instrument(skip_all)]
    pub async fn commit_statuses(
        &self,
        repo: &RepoRef,
        sha: &str,
        etag: Option<&str>,
    ) -> Result<Fetched<CommitStatuses>, ApiError> {
        if self.statuses_refused(repo) {
            return Err(ApiError::Http {
                status: http::StatusCode::FORBIDDEN,
                message: Some(REFUSED_BEFORE.to_owned()),
            });
        }
        let mut url = self.rest_url(&["repos", &repo.owner, &repo.name, "commits", sha, "status"]);
        url.query_pairs_mut().append_pair("per_page", PER_PAGE);
        let answer = self.get_conditional(url.clone(), STATUS_ROUTE, etag).await;
        if let Err(ApiError::Http { status, .. }) = &answer
            && *status == http::StatusCode::FORBIDDEN
        {
            self.refuse_statuses(repo);
        }
        match answer? {
            Conditional::NotModified => Ok(Fetched::NotModified),
            Conditional::Fresh(response) => {
                let validator = etag_of(&response);
                let (body, paged) = self.whole_combined_status(&url, response.body).await?;
                Ok(Fetched::Fresh {
                    value: CommitStatuses::from_body(&body)?,
                    etag: if paged { None } else { validator },
                    body,
                })
            }
        }
    }

    /// The combined status `first` (the answer to `url`), with the statuses of its later
    /// pages appended, and whether any later page was read.
    ///
    /// The combined status lists at most 100 statuses per answer and says how many there are
    /// in `total_count`. Only a full first page that falls short of the total is continued,
    /// with `page=2`, `page=3`, … until the total is reached, a page comes back empty, or
    /// [`MAX_STATUS_PAGES`] were read (then the list is cut, with a warning in the log). The
    /// result keeps the first page's shape, so [`FromBody`] reads it like a single page.
    async fn whole_combined_status(
        &self,
        url: &url::Url,
        first: bytes::Bytes,
    ) -> Result<(bytes::Bytes, bool), ApiError> {
        let count: WireStatusCount = decode(STATUS_ROUTE, &first)?;
        let page_size: usize = PER_PAGE.parse().unwrap_or(100);
        if count.statuses.len() < page_size || count.statuses.len() >= count.total_count {
            return Ok((first, false));
        }
        let mut whole: serde_json::Map<String, serde_json::Value> = decode(STATUS_ROUTE, &first)?;
        let mut statuses = count.statuses;
        let mut page = 1;
        while statuses.len() < count.total_count {
            if page >= MAX_STATUS_PAGES {
                tracing::warn!(
                    total = count.total_count,
                    read = statuses.len(),
                    "commit statuses truncated after {MAX_STATUS_PAGES} pages"
                );
                break;
            }
            page += 1;
            let mut page_url = url.clone();
            page_url
                .query_pairs_mut()
                .append_pair("page", &page.to_string());
            let response = self
                .send_ok(self.request(Method::GET, page_url, STATUS_ROUTE)?)
                .await?;
            let more: WireStatusCount = decode(STATUS_ROUTE, &response.body)?;
            if more.statuses.is_empty() {
                break;
            }
            statuses.extend(more.statuses);
        }
        whole.insert("statuses".to_owned(), serde_json::Value::Array(statuses));
        let body = serde_json::to_vec(&whole).map_err(|source| ApiError::Decode {
            route: STATUS_ROUTE,
            source,
        })?;
        Ok((body.into(), true))
    }

    /// The annotations of check run `check_run_id` (up to 1,000).
    #[tracing::instrument(skip_all)]
    pub async fn check_annotations(
        &self,
        repo: &RepoRef,
        check_run_id: u64,
        etag: Option<&str>,
    ) -> Result<Fetched<CheckAnnotations>, ApiError> {
        let id = check_run_id.to_string();
        let mut url = self.rest_url(&[
            "repos",
            &repo.owner,
            &repo.name,
            "check-runs",
            &id,
            "annotations",
        ]);
        url.query_pairs_mut().append_pair("per_page", PER_PAGE);
        self.paged_fetched(url, ANNOTATIONS_ROUTE, etag, MAX_ANNOTATION_PAGES)
            .await
    }

    /// Re-runs the failed (and cancelled) jobs of workflow run `run_id`, with the jobs that
    /// depend on them. Never retried automatically.
    #[tracing::instrument(skip_all)]
    pub async fn rerun_failed(&self, repo: &RepoRef, run_id: u64) -> Result<(), ApiError> {
        let run = run_id.to_string();
        let url = self.rest_url(&[
            "repos",
            &repo.owner,
            &repo.name,
            "actions",
            "runs",
            &run,
            "rerun-failed-jobs",
        ]);
        self.send_ok(self.request(Method::POST, url, RERUN_ROUTE)?)
            .await
            .map(drop)
    }
}

/// `{"check_runs":[<page>,…],"status":<status>}` from the raw bodies, byte for byte.
fn rollup_body(pages: &[(url::Url, Response)], status: &[u8]) -> Vec<u8> {
    let mut body = b"{\"check_runs\":[".to_vec();
    for (index, (_, page)) in pages.iter().enumerate() {
        if index > 0 {
            body.push(b',');
        }
        body.extend_from_slice(&page.body);
    }
    body.extend_from_slice(b"],\"status\":");
    body.extend_from_slice(status);
    body.push(b'}');
    body
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(outcome: CheckOutcome, run: Option<u64>) -> Check {
        Check {
            name: "job".to_owned(),
            outcome,
            started_at: None,
            completed_at: None,
            details_url: None,
            workflow_run_id: run,
        }
    }

    fn rollup(checks: Vec<Check>) -> CheckRollup {
        CheckRollup { checks }
    }

    #[test]
    fn state_prefers_failure_then_pending() {
        use CheckOutcome::*;
        assert_eq!(rollup(vec![]).state(), None);
        assert_eq!(
            rollup(vec![
                check(Success, None),
                check(Skipped, None),
                check(Neutral, None)
            ])
            .state(),
            Some(RollupState::Success)
        );
        assert_eq!(
            rollup(vec![check(Success, None), check(Pending, None)]).state(),
            Some(RollupState::Pending)
        );
        assert_eq!(
            rollup(vec![check(Pending, None), check(Cancelled, None)]).state(),
            Some(RollupState::Failure)
        );
        assert_eq!(
            rollup(vec![
                check(Pending, None),
                check(Failure, None),
                check(Success, None)
            ])
            .counts(),
            CheckCounts {
                pending: 1,
                success: 1,
                failure: 1,
                neutral: 0
            }
        );
    }

    #[test]
    fn failed_runs_skip_runs_still_in_progress() {
        use CheckOutcome::*;
        let checks = rollup(vec![
            check(Failure, Some(7)),
            check(Cancelled, Some(7)),
            check(Failure, Some(3)),
            check(Failure, Some(9)),
            check(Pending, Some(9)),
            check(Failure, None),
            check(Success, Some(5)),
        ]);
        assert_eq!(checks.failed_runs(), vec![3, 7]);
    }

    #[test]
    fn run_ids_come_from_actions_job_urls() {
        assert_eq!(
            workflow_run_id(
                "https://github.com/cli/go-gh/actions/runs/47232207697/job/144701954156"
            ),
            Some(47_232_207_697)
        );
        assert_eq!(
            workflow_run_id("https://github.com/cli/go-gh/runs/144702303468"),
            None
        );
        assert_eq!(
            workflow_run_id("https://github.com/o/r/actions/runs/x/job/1"),
            None
        );
    }

    #[test]
    fn conclusions_map_to_outcomes() {
        use CheckOutcome::*;
        let run = |status: &str, conclusion: Option<&str>| {
            Check::from(WireCheckRun {
                name: "n".to_owned(),
                status: status.to_owned(),
                conclusion: conclusion.map(str::to_owned),
                started_at: None,
                completed_at: None,
                details_url: None,
                html_url: None,
                app: None,
            })
            .outcome
        };
        for (status, conclusion, expected) in [
            ("queued", None, Pending),
            ("in_progress", None, Pending),
            ("waiting", None, Pending),
            ("completed", Some("success"), Success),
            ("completed", Some("failure"), Failure),
            ("completed", Some("timed_out"), Failure),
            ("completed", Some("startup_failure"), Failure),
            ("completed", Some("action_required"), Failure),
            ("completed", Some("cancelled"), Cancelled),
            ("completed", Some("skipped"), Skipped),
            ("completed", Some("neutral"), Neutral),
            ("completed", Some("stale"), Neutral),
            ("completed", Some("something_new"), Neutral),
        ] {
            assert_eq!(run(status, conclusion), expected, "{status} {conclusion:?}");
        }
    }

    #[test]
    fn validators_round_trip() {
        let joined = join_validators(Some("W/\"a\"".to_owned()), Some("\"b\"".to_owned()));
        assert_eq!(joined.as_deref(), Some("W/\"a\"\n\"b\""));
        assert_eq!(
            split_validators(joined.as_deref().unwrap()),
            Some(("W/\"a\"", "\"b\""))
        );
        assert_eq!(join_validators(None, Some("\"b\"".to_owned())), None);
        assert_eq!(split_validators("\"single\""), None);
    }
}
