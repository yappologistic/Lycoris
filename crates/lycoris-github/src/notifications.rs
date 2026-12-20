//! Notifications (INBOX): the signed-in user's notification threads, polled cheaply, and the
//! writes the inbox makes (mark read, mark done, mark all read, subscribe and unsubscribe).
//!
//! Checked against docs.github.com, "REST API endpoints for notifications" (API version
//! `2026-03-10`, read 2026-12-04):
//!
//! - The endpoints accept only classic tokens (`notifications` or `repo` scope); fine-grained
//!   tokens and GitHub App user tokens get no notifications at all, so the app explains that
//!   instead of polling.
//! - `GET /notifications` is "optimized for polling with the `Last-Modified` header" and sends
//!   `X-Poll-Interval`, the seconds to wait before the next poll, which "may increase" under
//!   load. Measured on 2026-12-04: `If-None-Match` alone answers 304 without spending the rate
//!   limit, `If-Modified-Since` alone answers 200 and spends it, and both together answer 304
//!   for free. [`Client::poll_notifications`] therefore sends both validators.
//! - `all=true` includes read threads; `is_done=false` leaves out threads marked done. The
//!   inbox lists exactly that set (what github.com's inbox shows) and filters unread,
//!   participating and saved threads locally, so one poll serves every view.
//!
//! The subject of a thread is named by `subject.url` (an API URL such as
//! `…/repos/{owner}/{repo}/pulls/{number}`), except for workflow-run threads (`CheckSuite`),
//! which carry no URL and say what happened in the title ("CI workflow run failed for main
//! branch"). [`Subject::target`] reads both into a [`SubjectTarget`].

use std::fmt::Write as _;
use std::time::Duration;

use bytes::Bytes;
use chrono::{DateTime, Utc};
use futures::future::BoxFuture;
use http::header::{IF_MODIFIED_SINCE, IF_NONE_MATCH, LAST_MODIFIED};
use http::{HeaderValue, Method, StatusCode};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::client::{decode, etag_of};
use crate::error::{self, ApiError};
use crate::transport::Response;
use crate::{Client, FromBody, Host, Page, PageCursor, RepoRef, ReviewDecision, WriteRequest};

const LIST_ROUTE: &str = "GET /notifications";

/// Threads per page; 50 is the documented maximum.
const PER_PAGE: &str = "50";

/// A notification thread's id: GitHub sends it as a string of digits.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ThreadId(String);

impl ThreadId {
    /// Names a thread.
    pub fn new(id: impl Into<String>) -> ThreadId {
        ThreadId(id.into())
    }

    /// The id as GitHub sent it.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for ThreadId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// One notification thread: a pull request, issue, workflow run, release or discussion the
/// user hears about, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotificationThread {
    /// The thread's id, used by every write.
    pub id: ThreadId,
    /// The repository the subject lives in.
    pub repository: RepoRef,
    /// What the thread is about.
    pub subject: Subject,
    /// Why the user is notified (the highest-priority reason when several apply).
    pub reason: Reason,
    /// Whether the thread has activity the user has not read.
    pub unread: bool,
    /// The thread's latest activity; listings are sorted by it, newest first.
    pub updated_at: DateTime<Utc>,
    /// When the user last read the thread, if ever.
    pub last_read_at: Option<DateTime<Utc>>,
}

/// The subject of a thread as GitHub describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subject {
    /// The subject's title (a pull request's title, or a sentence for workflow runs).
    pub title: String,
    /// The kind of subject.
    pub kind: SubjectKind,
    /// The subject's API URL; `None` for workflow runs and some other kinds.
    pub url: Option<String>,
    /// The API URL of the latest comment, when the latest activity was one.
    pub latest_comment_url: Option<String>,
}

/// `subject.type`. GitHub adds kinds over time; an unknown one keeps its name.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SubjectKind {
    /// `PullRequest`.
    PullRequest,
    /// `Issue`.
    Issue,
    /// `CheckSuite`: a GitHub Actions workflow run the user triggered finished.
    CheckSuite,
    /// `Release`.
    Release,
    /// `Discussion`.
    Discussion,
    /// `Commit`: a comment on a commit.
    Commit,
    /// Any other kind, by its wire name (`RepositoryVulnerabilityAlert`, …).
    Other(String),
}

impl SubjectKind {
    fn parse(name: &str) -> SubjectKind {
        match name {
            "PullRequest" => SubjectKind::PullRequest,
            "Issue" => SubjectKind::Issue,
            "CheckSuite" => SubjectKind::CheckSuite,
            "Release" => SubjectKind::Release,
            "Discussion" => SubjectKind::Discussion,
            "Commit" => SubjectKind::Commit,
            other => SubjectKind::Other(other.to_owned()),
        }
    }

    /// The wire name.
    pub fn as_str(&self) -> &str {
        match self {
            SubjectKind::PullRequest => "PullRequest",
            SubjectKind::Issue => "Issue",
            SubjectKind::CheckSuite => "CheckSuite",
            SubjectKind::Release => "Release",
            SubjectKind::Discussion => "Discussion",
            SubjectKind::Commit => "Commit",
            SubjectKind::Other(name) => name,
        }
    }
}

/// Why the user receives a thread (`reason`), from the docs' table of reasons. Unknown
/// reasons, and the documented ones that concern features Lycoris leaves out, keep their
/// wire name in [`Reason::Other`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Reason {
    /// `approval_requested`: a deployment awaits the user's review.
    ApprovalRequested,
    /// `assign`: the user was assigned.
    Assign,
    /// `author`: the user created the thread.
    Author,
    /// `ci_activity`: a workflow run the user triggered finished.
    CiActivity,
    /// `comment`: the user commented on the thread.
    Comment,
    /// `invitation`: the user accepted an invitation to the repository.
    Invitation,
    /// `manual`: the user subscribed to the thread.
    Manual,
    /// `mention`: the user was @mentioned.
    Mention,
    /// `review_requested`: the user, or a team of theirs, was asked to review.
    ReviewRequested,
    /// `security_advisory_credit`: the user was credited on an advisory.
    SecurityAdvisoryCredit,
    /// `security_alert`: a vulnerability was found in the user's repository.
    SecurityAlert,
    /// `state_change`: the user changed the thread's state (closed, merged).
    StateChange,
    /// `subscribed`: the user watches the repository.
    Subscribed,
    /// `team_mention`: a team of the user's was mentioned.
    TeamMention,
    /// Any other reason, by its wire name.
    Other(String),
}

impl Reason {
    fn parse(name: &str) -> Reason {
        match name {
            "approval_requested" => Reason::ApprovalRequested,
            "assign" => Reason::Assign,
            "author" => Reason::Author,
            "ci_activity" => Reason::CiActivity,
            "comment" => Reason::Comment,
            "invitation" => Reason::Invitation,
            "manual" => Reason::Manual,
            "mention" => Reason::Mention,
            "review_requested" => Reason::ReviewRequested,
            "security_advisory_credit" => Reason::SecurityAdvisoryCredit,
            "security_alert" => Reason::SecurityAlert,
            "state_change" => Reason::StateChange,
            "subscribed" => Reason::Subscribed,
            "team_mention" => Reason::TeamMention,
            other => Reason::Other(other.to_owned()),
        }
    }

    /// The wire name.
    pub fn as_str(&self) -> &str {
        match self {
            Reason::ApprovalRequested => "approval_requested",
            Reason::Assign => "assign",
            Reason::Author => "author",
            Reason::CiActivity => "ci_activity",
            Reason::Comment => "comment",
            Reason::Invitation => "invitation",
            Reason::Manual => "manual",
            Reason::Mention => "mention",
            Reason::ReviewRequested => "review_requested",
            Reason::SecurityAdvisoryCredit => "security_advisory_credit",
            Reason::SecurityAlert => "security_alert",
            Reason::StateChange => "state_change",
            Reason::Subscribed => "subscribed",
            Reason::TeamMention => "team_mention",
            Reason::Other(name) => name,
        }
    }

    /// Whether the reason means the user takes part in the thread rather than watching it:
    /// they wrote, commented, were mentioned (alone or through a team), assigned, asked to
    /// review, or changed its state. This is the inbox's local "Participating" filter, the
    /// same set GitHub's `participating=true` describes ("directly participating or
    /// mentioned").
    pub fn is_participating(&self) -> bool {
        matches!(
            self,
            Reason::Assign
                | Reason::Author
                | Reason::Comment
                | Reason::Mention
                | Reason::ReviewRequested
                | Reason::StateChange
                | Reason::TeamMention
        )
    }
}

/// Where a thread's subject leads, read from its URL (or a workflow run's title).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubjectTarget {
    /// A pull request of [`NotificationThread::repository`].
    PullRequest {
        /// Its number.
        number: u64,
    },
    /// An issue.
    Issue {
        /// Its number.
        number: u64,
    },
    /// A discussion.
    Discussion {
        /// Its number.
        number: u64,
    },
    /// A commit (a commit comment thread).
    Commit {
        /// The commit id.
        sha: String,
    },
    /// A release, by its numeric id (the tag is not in the URL).
    Release,
    /// A finished workflow run, described by the thread title.
    WorkflowRun(WorkflowRunSubject),
    /// Nothing the inbox can open in place; the repository page stands in.
    Unknown,
}

/// A workflow-run thread's title, "`<workflow>` workflow run `<outcome>` for `<branch>` branch".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowRunSubject {
    /// The workflow's name.
    pub workflow: String,
    /// How the run ended.
    pub outcome: RunOutcome,
    /// The branch it ran on.
    pub branch: String,
}

/// How a notified workflow run ended, from its title.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RunOutcome {
    /// "succeeded".
    Succeeded,
    /// "failed".
    Failed,
    /// "cancelled".
    Cancelled,
    /// Any other word GitHub uses.
    Other,
}

impl WorkflowRunSubject {
    /// Reads a workflow-run title. `None` when the title does not have the documented shape.
    pub fn parse(title: &str) -> Option<WorkflowRunSubject> {
        let (workflow, rest) = title.split_once(" workflow run ")?;
        let (outcome, rest) = rest.split_once(" for ")?;
        let branch = rest.strip_suffix(" branch")?;
        if workflow.is_empty() || branch.is_empty() {
            return None;
        }
        let outcome = match outcome {
            "succeeded" => RunOutcome::Succeeded,
            "failed" => RunOutcome::Failed,
            "cancelled" => RunOutcome::Cancelled,
            _ => RunOutcome::Other,
        };
        Some(WorkflowRunSubject {
            workflow: workflow.to_owned(),
            outcome,
            branch: branch.to_owned(),
        })
    }
}

impl Subject {
    /// Where the subject leads. Only the path after `/repos/{owner}/{repo}/` is read, so API
    /// URLs of github.com and Enterprise servers (`/api/v3/repos/…`) read alike.
    pub fn target(&self) -> SubjectTarget {
        if self.kind == SubjectKind::CheckSuite {
            return WorkflowRunSubject::parse(&self.title)
                .map_or(SubjectTarget::Unknown, SubjectTarget::WorkflowRun);
        }
        let Some(rest) = self.url.as_deref().and_then(repo_path) else {
            return SubjectTarget::Unknown;
        };
        let number = || rest.get(1).and_then(|id| id.parse::<u64>().ok());
        let target = match rest.first().copied() {
            Some("pulls") => number().map(|number| SubjectTarget::PullRequest { number }),
            Some("issues") => number().map(|number| SubjectTarget::Issue { number }),
            Some("discussions") => number().map(|number| SubjectTarget::Discussion { number }),
            Some("commits") => rest.get(1).map(|sha| SubjectTarget::Commit {
                sha: (*sha).to_owned(),
            }),
            Some("releases") => Some(SubjectTarget::Release),
            _ => None,
        };
        target.unwrap_or(SubjectTarget::Unknown)
    }

    /// The id of the latest comment when it is an issue or pull request conversation comment
    /// (`…/issues/comments/{id}`), for the `#issuecomment-{id}` anchor on the web.
    fn latest_issue_comment(&self) -> Option<u64> {
        let rest = repo_path(self.latest_comment_url.as_deref()?)?;
        match rest.as_slice() {
            ["issues", "comments", id] => id.parse().ok(),
            _ => None,
        }
    }
}

/// The path segments after `/repos/{owner}/{repo}/` of an API URL.
fn repo_path(url: &str) -> Option<Vec<&str>> {
    let path = url.split_once("/repos/")?.1;
    let path = path.split(['?', '#']).next()?;
    let segments: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    segments.get(2..).map(<[&str]>::to_vec)
}

impl NotificationThread {
    /// The subject's page on the web, for "Open on GitHub" and for kinds the app cannot open
    /// in place. Points at the latest conversation comment when there is one.
    pub fn web_url(&self, host: &Host) -> Url {
        let owner = self.repository.owner.as_str();
        let name = self.repository.name.as_str();
        let mut url = match self.subject.target() {
            SubjectTarget::PullRequest { number } => {
                host.web(&[owner, name, "pull", &number.to_string()])
            }
            SubjectTarget::Issue { number } => {
                host.web(&[owner, name, "issues", &number.to_string()])
            }
            SubjectTarget::Discussion { number } => {
                host.web(&[owner, name, "discussions", &number.to_string()])
            }
            SubjectTarget::Commit { sha } => host.web(&[owner, name, "commit", &sha]),
            SubjectTarget::Release => host.web(&[owner, name, "releases"]),
            SubjectTarget::WorkflowRun(_) => host.web(&[owner, name, "actions"]),
            SubjectTarget::Unknown => host.web(&[owner, name]),
        };
        if let Some(comment) = self.subject.latest_issue_comment() {
            url.set_fragment(Some(&format!("issuecomment-{comment}")));
        }
        url
    }

    /// The thread as JSON in GitHub's own shape (only the fields read here), for the cache.
    /// [`FromBody`] reads it back.
    pub fn to_body(&self) -> Bytes {
        let wire = WireThread {
            id: self.id.0.clone(),
            repository: WireRepository {
                full_name: self.repository.to_string(),
            },
            subject: WireSubject {
                title: self.subject.title.clone(),
                url: self.subject.url.clone(),
                latest_comment_url: self.subject.latest_comment_url.clone(),
                kind: self.subject.kind.as_str().to_owned(),
            },
            reason: self.reason.as_str().to_owned(),
            unread: self.unread,
            updated_at: self.updated_at,
            last_read_at: self.last_read_at,
        };
        // Encoding plain strings, booleans and timestamps cannot fail; an empty body would
        // only make the cached row unreadable, which the reader treats as absent.
        serde_json::to_vec(&wire).map_or_else(|_| Bytes::new(), Bytes::from)
    }
}

impl FromBody for NotificationThread {
    fn from_body(body: &[u8]) -> Result<NotificationThread, ApiError> {
        let wire: WireThread = decode(LIST_ROUTE, body)?;
        Ok(NotificationThread::from(wire))
    }
}

/// The validators of the last listing GitHub returned, replayed on the next poll.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PollValidators {
    /// The `ETag`, verbatim.
    pub etag: Option<String>,
    /// The `Last-Modified` date, verbatim.
    pub last_modified: Option<String>,
}

/// What a poll of the inbox found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotificationPoll {
    /// The listing changed: its first page, and the validators to send next time.
    Changed {
        /// The newest threads; [`Page::next`] continues with [`Client::notification_page`].
        page: Page<NotificationThread>,
        /// The response's validators.
        validators: PollValidators,
        /// `X-Poll-Interval`: the shortest wait before the next poll, when GitHub sent one.
        poll_interval: Option<Duration>,
    },
    /// 304: nothing changed since the validators were issued. Costs no rate limit.
    NotModified {
        /// `X-Poll-Interval`, when GitHub sent one.
        poll_interval: Option<Duration>,
    },
}

#[derive(Serialize, Deserialize)]
struct WireThread {
    id: String,
    repository: WireRepository,
    subject: WireSubject,
    reason: String,
    unread: bool,
    updated_at: DateTime<Utc>,
    last_read_at: Option<DateTime<Utc>>,
}

#[derive(Serialize, Deserialize)]
struct WireRepository {
    full_name: String,
}

#[derive(Serialize, Deserialize)]
struct WireSubject {
    title: String,
    url: Option<String>,
    latest_comment_url: Option<String>,
    #[serde(rename = "type")]
    kind: String,
}

impl From<WireThread> for NotificationThread {
    fn from(wire: WireThread) -> NotificationThread {
        let repository = match wire.repository.full_name.split_once('/') {
            Some((owner, name)) => RepoRef::new(owner, name),
            None => RepoRef::new(wire.repository.full_name.clone(), String::new()),
        };
        NotificationThread {
            id: ThreadId(wire.id),
            repository,
            subject: Subject {
                title: wire.subject.title,
                kind: SubjectKind::parse(&wire.subject.kind),
                url: wire.subject.url,
                latest_comment_url: wire.subject.latest_comment_url,
            },
            reason: Reason::parse(&wire.reason),
            unread: wire.unread,
            updated_at: wire.updated_at,
            last_read_at: wire.last_read_at,
        }
    }
}

/// `X-Poll-Interval` in seconds.
fn poll_interval(response: &Response) -> Option<Duration> {
    let seconds = response
        .headers
        .get("x-poll-interval")?
        .to_str()
        .ok()?
        .trim()
        .parse::<u64>()
        .ok()?;
    Some(Duration::from_secs(seconds))
}

fn last_modified(response: &Response) -> Option<String> {
    response
        .headers
        .get(LAST_MODIFIED)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
}

fn decode_threads(body: &[u8]) -> Result<Vec<NotificationThread>, ApiError> {
    let wire: Vec<WireThread> = decode(LIST_ROUTE, body)?;
    Ok(wire.into_iter().map(NotificationThread::from).collect())
}

impl Client {
    /// The inbox listing's first URL: read and unread threads, not those marked done.
    fn notifications_url(&self) -> Url {
        let mut url = self.rest_url(&["notifications"]);
        url.query_pairs_mut()
            .append_pair("all", "true")
            .append_pair("is_done", "false")
            .append_pair("per_page", PER_PAGE);
        url
    }

    /// Polls the inbox: the newest page of threads (read and unread, not done), asked
    /// conditionally with both validators so an unchanged inbox answers 304 at no cost.
    /// Callers wait at least [`NotificationPoll`]'s `poll_interval` before polling again.
    #[tracing::instrument(skip_all)]
    pub async fn poll_notifications(
        &self,
        validators: &PollValidators,
    ) -> Result<NotificationPoll, ApiError> {
        let mut request = self.request(Method::GET, self.notifications_url(), LIST_ROUTE)?;
        // A validator that is not a valid header value cannot have come from GitHub; leaving
        // it out only makes the request unconditional.
        let etag = validators
            .etag
            .as_deref()
            .and_then(|etag| HeaderValue::from_str(etag).ok());
        let modified = validators
            .last_modified
            .as_deref()
            .and_then(|date| HeaderValue::from_str(date).ok());
        let conditional = etag.is_some() || modified.is_some();
        if let Some(etag) = etag {
            request = request.header(IF_NONE_MATCH, etag);
        }
        if let Some(modified) = modified {
            request = request.header(IF_MODIFIED_SINCE, modified);
        }
        let response = self.send(request).await?;
        let interval = poll_interval(&response);
        if response.status == StatusCode::NOT_MODIFIED && conditional {
            return Ok(NotificationPoll::NotModified {
                poll_interval: interval,
            });
        }
        if !response.status.is_success() {
            return Err(error::from_response(&response));
        }
        Ok(NotificationPoll::Changed {
            page: Page {
                items: decode_threads(&response.body)?,
                next: self.next_cursor(&response),
            },
            validators: PollValidators {
                etag: etag_of(&response),
                last_modified: last_modified(&response),
            },
            poll_interval: interval,
        })
    }

    /// One page of the inbox listing, unconditionally: the first page for a full reload, or
    /// a page after one that [`Client::poll_notifications`] or this method returned.
    #[tracing::instrument(skip_all)]
    pub async fn notification_page(
        &self,
        cursor: PageCursor,
    ) -> Result<Page<NotificationThread>, ApiError> {
        let url = self.page_url(cursor, self.notifications_url())?;
        let response = self
            .send_ok(self.request(Method::GET, url, LIST_ROUTE)?)
            .await?;
        Ok(Page {
            items: decode_threads(&response.body)?,
            next: self.next_cursor(&response),
        })
    }
}

/// The inbox's writes, as plain data for the write queue (`GitHubWrites` in the app's state
/// layer sends them with [`Client::write`] and keeps them across a restart). Each endpoint
/// answers 304 "not modified" when the thread is already in the asked-for state.
impl WriteRequest {
    /// `PATCH /notifications/threads/{id}`: marks a thread read, as opening it on github.com
    /// does (205).
    pub fn mark_thread_read(thread: &ThreadId) -> WriteRequest {
        WriteRequest::rest(
            Method::PATCH,
            &["notifications", "threads", thread.as_str()],
            None,
        )
    }

    /// `DELETE /notifications/threads/{id}`: marks a thread done; it leaves the inbox until new
    /// activity brings it back (204).
    pub fn mark_thread_done(thread: &ThreadId) -> WriteRequest {
        WriteRequest::delete(&["notifications", "threads", thread.as_str()], None)
    }

    /// `PUT /notifications`: marks every thread updated up to `last_read_at` read ("Mark all
    /// as read"). Pass the time of the listing the user saw, so threads that arrived since
    /// stay unread. GitHub answers 205, or 202 when it marks a large inbox in the background.
    pub fn mark_all_notifications_read(last_read_at: DateTime<Utc>) -> WriteRequest {
        WriteRequest::put(
            &["notifications"],
            Some(serde_json::json!({
                "last_read_at": last_read_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                "read": true,
            })),
        )
    }

    /// `PUT /notifications/threads/{id}/subscription`: unsubscribes from a thread
    /// (`ignored: true`; it notifies nobody until the user comments or is mentioned, even in a
    /// watched repository) or subscribes again (`ignored: false`).
    pub fn set_thread_subscription(thread: &ThreadId, ignored: bool) -> WriteRequest {
        WriteRequest::put(
            &["notifications", "threads", thread.as_str(), "subscription"],
            Some(serde_json::json!({ "ignored": ignored })),
        )
    }
}

/// The one-subject form of the subject-state query, validated against the schema.
const SUBJECTS_DOCUMENT: &str = include_str!("graphql/notification_subjects.graphql");
const SUBJECTS_OPERATION: &str = "NotificationSubjects";
/// Subjects per query. Each alias costs about one point; 50 keeps a query cheap and well
/// under GitHub's node limits.
const SUBJECTS_PER_QUERY: usize = 50;

/// A pull request or issue a thread is about, for [`Client::notification_subjects`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SubjectRef {
    /// Its repository.
    pub repository: RepoRef,
    /// Its number.
    pub number: u64,
}

/// A subject's state, as the inbox's state icon shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubjectState {
    /// An open issue or a pull request ready for review.
    Open,
    /// An open draft pull request.
    Draft,
    /// A merged pull request.
    Merged,
    /// A pull request closed without merging.
    Closed,
    /// An issue closed as completed (or without a reason).
    Completed,
    /// An issue closed as not planned or as a duplicate.
    NotPlanned,
}

/// What [`Client::notification_subjects`] reads of one subject.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubjectStatus {
    /// Open, merged, closed and how.
    pub state: SubjectState,
    /// A pull request's review decision; `None` for issues and when no review is required.
    pub review_decision: Option<ReviewDecision>,
}

#[derive(Deserialize)]
struct WireRepositorySubject {
    #[serde(rename = "issueOrPullRequest")]
    issue_or_pull_request: Option<WireSubjectState>,
}

#[derive(Deserialize)]
#[serde(tag = "__typename")]
enum WireSubjectState {
    Issue {
        #[serde(rename = "issueState")]
        state: String,
        #[serde(rename = "stateReason")]
        state_reason: Option<String>,
    },
    PullRequest {
        #[serde(rename = "pullState")]
        state: String,
        #[serde(rename = "isDraft")]
        is_draft: bool,
        #[serde(rename = "reviewDecision")]
        review_decision: Option<ReviewDecision>,
    },
}

impl From<WireSubjectState> for SubjectStatus {
    fn from(wire: WireSubjectState) -> SubjectStatus {
        match wire {
            WireSubjectState::Issue {
                state,
                state_reason,
            } => SubjectStatus {
                state: match (state.as_str(), state_reason.as_deref()) {
                    ("OPEN", _) => SubjectState::Open,
                    (_, Some("NOT_PLANNED" | "DUPLICATE")) => SubjectState::NotPlanned,
                    _ => SubjectState::Completed,
                },
                review_decision: None,
            },
            WireSubjectState::PullRequest {
                state,
                is_draft,
                review_decision,
            } => SubjectStatus {
                state: match state.as_str() {
                    "MERGED" => SubjectState::Merged,
                    "OPEN" if is_draft => SubjectState::Draft,
                    "OPEN" => SubjectState::Open,
                    _ => SubjectState::Closed,
                },
                review_decision,
            },
        }
    }
}

/// The query for `count` subjects: the one-subject document's selection repeated with
/// numbered aliases and variables.
fn subjects_document(count: usize) -> String {
    let variables: Vec<String> = (0..count)
        .map(|i| format!("$owner{i}: String!, $name{i}: String!, $number{i}: Int!"))
        .collect();
    let mut selections = String::new();
    for i in 0..count {
        // Writing to a `String` cannot fail.
        let _ = write!(
            selections,
            "  subject{i}: repository(owner: $owner{i}, name: $name{i}) {{\n    \
             issueOrPullRequest(number: $number{i}) {{\n      ...SubjectState\n    }}\n  }}\n"
        );
    }
    let fragment = SUBJECTS_DOCUMENT
        .find("fragment SubjectState")
        .and_then(|at| SUBJECTS_DOCUMENT.get(at..))
        .unwrap_or_default();
    format!(
        "query {SUBJECTS_OPERATION}({}) {{\n  rateLimit {{\n    cost\n    remaining\n    resetAt\n  }}\n{selections}}}\n\n{fragment}",
        variables.join(", ")
    )
}

impl Client {
    /// The state of each subject, in order: one query per 50 subjects. `None` for a subject
    /// that no longer exists or that the token cannot see.
    ///
    /// GitHub fails a whole query when one alias is refused: `NOT_FOUND` for a deleted
    /// repository, `FORBIDDEN` for an organization whose single sign-on the token is not
    /// authorized for, or whose access was revoked. Such a batch is split in half and each
    /// half asked again, down to the refused subjects alone, so one refused subject costs a
    /// few queries (about two per halving) instead of every other subject's state.
    #[tracing::instrument(skip_all, fields(subjects = subjects.len()))]
    pub async fn notification_subjects(
        &self,
        subjects: &[SubjectRef],
    ) -> Result<Vec<Option<SubjectStatus>>, ApiError> {
        let mut states = Vec::with_capacity(subjects.len());
        for batch in subjects.chunks(SUBJECTS_PER_QUERY) {
            states.extend(self.subject_states(batch).await?);
        }
        Ok(states)
    }

    /// The states of one batch, halving it while GitHub refuses one of its subjects
    /// ([`refuses_a_subject`]).
    fn subject_states<'a>(
        &'a self,
        batch: &'a [SubjectRef],
    ) -> BoxFuture<'a, Result<Vec<Option<SubjectStatus>>, ApiError>> {
        Box::pin(async move {
            match self.subject_batch(batch).await {
                Ok(found) => Ok(found),
                Err(error) if refuses_a_subject(&error) => {
                    if batch.len() == 1 {
                        return Ok(vec![None]);
                    }
                    let (first, second) = batch.split_at(batch.len() / 2);
                    let mut states = self.subject_states(first).await?;
                    states.extend(self.subject_states(second).await?);
                    Ok(states)
                }
                Err(error) => Err(error),
            }
        })
    }

    async fn subject_batch(
        &self,
        batch: &[SubjectRef],
    ) -> Result<Vec<Option<SubjectStatus>>, ApiError> {
        let mut variables = serde_json::Map::new();
        for (i, subject) in batch.iter().enumerate() {
            variables.insert(format!("owner{i}"), subject.repository.owner.clone().into());
            variables.insert(format!("name{i}"), subject.repository.name.clone().into());
            variables.insert(format!("number{i}"), subject.number.into());
        }
        let mut data: serde_json::Map<String, serde_json::Value> = self
            .graphql_document(
                SUBJECTS_OPERATION,
                subjects_document(batch.len()),
                variables.into(),
            )
            .await?;
        (0..batch.len())
            .map(|i| {
                let value = data.remove(&format!("subject{i}"));
                let repository: Option<WireRepositorySubject> = match value {
                    Some(value) => {
                        serde_json::from_value(value).map_err(|source| ApiError::Decode {
                            route: SUBJECTS_OPERATION,
                            source,
                        })?
                    }
                    None => None,
                };
                Ok(repository
                    .and_then(|repository| repository.issue_or_pull_request)
                    .map(SubjectStatus::from))
            })
            .collect()
    }
}

/// Whether `error` is GitHub refusing one subject of a batch rather than the whole query: a
/// missing repository or issue, or a forbidden one (single sign-on, revoked access). Transport
/// failures, rate limits and a signed-out token fail every subject alike.
fn refuses_a_subject(error: &ApiError) -> bool {
    match error {
        ApiError::NotFound | ApiError::SsoRequired { .. } => true,
        ApiError::Http { status, .. } => *status == StatusCode::FORBIDDEN,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn subject(kind: &str, title: &str, url: Option<&str>, comment: Option<&str>) -> Subject {
        Subject {
            title: title.to_owned(),
            kind: SubjectKind::parse(kind),
            url: url.map(str::to_owned),
            latest_comment_url: comment.map(str::to_owned),
        }
    }

    #[test]
    fn subject_urls_name_their_target_on_any_host() {
        let cases = [
            (
                "PullRequest",
                "https://api.github.com/repos/octo/hello/pulls/42",
                SubjectTarget::PullRequest { number: 42 },
            ),
            (
                "Issue",
                "https://ghe.example.com/api/v3/repos/team/app/issues/7",
                SubjectTarget::Issue { number: 7 },
            ),
            (
                "Discussion",
                "https://api.github.com/repos/octo/hello/discussions/3",
                SubjectTarget::Discussion { number: 3 },
            ),
            (
                "Commit",
                "https://api.github.com/repos/octo/hello/commits/0a1b2c3d",
                SubjectTarget::Commit {
                    sha: "0a1b2c3d".to_owned(),
                },
            ),
            (
                "Release",
                "https://api.github.com/repos/octo/hello/releases/991",
                SubjectTarget::Release,
            ),
            (
                "RepositoryVulnerabilityAlert",
                "https://api.github.com/repos/octo/hello",
                SubjectTarget::Unknown,
            ),
            (
                "PullRequest",
                "https://api.github.com/repos/octo/hello/pulls/not-a-number",
                SubjectTarget::Unknown,
            ),
        ];
        for (kind, url, expected) in cases {
            assert_eq!(
                subject(kind, "t", Some(url), None).target(),
                expected,
                "{url}"
            );
        }
        assert_eq!(
            subject("Issue", "t", None, None).target(),
            SubjectTarget::Unknown
        );
    }

    #[test]
    fn workflow_run_titles_name_the_workflow_outcome_and_branch() {
        let run = subject(
            "CheckSuite",
            "Docs site workflow run failed for release/2.0 branch",
            None,
            None,
        );
        assert_eq!(
            run.target(),
            SubjectTarget::WorkflowRun(WorkflowRunSubject {
                workflow: "Docs site".to_owned(),
                outcome: RunOutcome::Failed,
                branch: "release/2.0".to_owned(),
            })
        );
        assert_eq!(
            WorkflowRunSubject::parse("CI workflow run succeeded for main branch")
                .map(|run| run.outcome),
            Some(RunOutcome::Succeeded)
        );
        assert_eq!(
            WorkflowRunSubject::parse("CI workflow run was skipped for main branch")
                .map(|run| run.outcome),
            Some(RunOutcome::Other)
        );
        assert_eq!(WorkflowRunSubject::parse("Weekly digest"), None);
        assert_eq!(
            subject("CheckSuite", "Weekly digest", None, None).target(),
            SubjectTarget::Unknown
        );
    }

    #[test]
    fn web_urls_follow_the_subject_and_its_latest_comment() {
        let host = Host::new("github.com").unwrap();
        let thread = |subject: Subject| NotificationThread {
            id: ThreadId::new("1"),
            repository: RepoRef::new("octo", "hello"),
            subject,
            reason: Reason::Comment,
            unread: true,
            updated_at: DateTime::UNIX_EPOCH,
            last_read_at: None,
        };
        let pull = thread(subject(
            "PullRequest",
            "t",
            Some("https://api.github.com/repos/octo/hello/pulls/42"),
            Some("https://api.github.com/repos/octo/hello/issues/comments/555"),
        ));
        assert_eq!(
            pull.web_url(&host).as_str(),
            "https://github.com/octo/hello/pull/42#issuecomment-555"
        );
        let review_comment = thread(subject(
            "PullRequest",
            "t",
            Some("https://api.github.com/repos/octo/hello/pulls/42"),
            Some("https://api.github.com/repos/octo/hello/pulls/42"),
        ));
        assert_eq!(
            review_comment.web_url(&host).as_str(),
            "https://github.com/octo/hello/pull/42"
        );
        let run = thread(subject(
            "CheckSuite",
            "CI workflow run failed for main branch",
            None,
            None,
        ));
        assert_eq!(
            run.web_url(&host).as_str(),
            "https://github.com/octo/hello/actions"
        );
        let enterprise = Host::new("ghe.example.com").unwrap();
        let issue = thread(subject(
            "Issue",
            "t",
            Some("https://ghe.example.com/api/v3/repos/octo/hello/issues/9"),
            None,
        ));
        assert_eq!(
            issue.web_url(&enterprise).as_str(),
            "https://ghe.example.com/octo/hello/issues/9"
        );
    }

    #[test]
    fn participating_reasons_exclude_watching_and_ci() {
        for reason in ["author", "comment", "mention", "team_mention", "assign"] {
            assert!(Reason::parse(reason).is_participating(), "{reason}");
        }
        for reason in ["subscribed", "ci_activity", "manual", "security_alert", "x"] {
            assert!(!Reason::parse(reason).is_participating(), "{reason}");
        }
    }

    #[test]
    fn wire_names_round_trip_and_unknown_ones_survive() {
        for name in [
            "approval_requested",
            "assign",
            "author",
            "ci_activity",
            "comment",
            "invitation",
            "manual",
            "mention",
            "review_requested",
            "security_advisory_credit",
            "security_alert",
            "state_change",
            "subscribed",
            "team_mention",
            "agent_session_finished",
        ] {
            assert_eq!(Reason::parse(name).as_str(), name);
        }
        for name in [
            "PullRequest",
            "Issue",
            "CheckSuite",
            "Release",
            "Discussion",
            "Commit",
            "RepositoryDependabotAlertsThread",
        ] {
            assert_eq!(SubjectKind::parse(name).as_str(), name);
        }
    }

    #[test]
    fn a_thread_survives_the_cache_shape() {
        let thread = NotificationThread {
            id: ThreadId::new("123"),
            repository: RepoRef::new("octo", "hello"),
            subject: subject(
                "PullRequest",
                "Speed up the scheduler",
                Some("https://api.github.com/repos/octo/hello/pulls/42"),
                None,
            ),
            reason: Reason::Other("member_feature_requested".to_owned()),
            unread: false,
            updated_at: DateTime::from_timestamp(1_796_000_000, 0).unwrap(),
            last_read_at: DateTime::from_timestamp(1_796_000_100, 0),
        };
        let decoded = NotificationThread::from_body(&thread.to_body()).unwrap();
        assert_eq!(decoded, thread);
    }

    /// The document for one subject is the validated `.graphql` file, so the schema test
    /// covers every field the built documents ask for.
    #[test]
    fn the_built_document_for_one_subject_is_the_validated_file() {
        let normalize = |text: &str| -> String {
            text.lines()
                .filter(|line| !line.trim_start().starts_with('#'))
                .flat_map(str::split_whitespace)
                .collect::<Vec<_>>()
                .join(" ")
        };
        assert_eq!(
            normalize(&subjects_document(1)),
            normalize(SUBJECTS_DOCUMENT)
        );
        let three = subjects_document(3);
        assert!(three.contains("subject2: repository(owner: $owner2, name: $name2)"));
        assert!(three.contains("$number2: Int!"));
        assert_eq!(three.matches("fragment SubjectState").count(), 1);
    }

    #[test]
    fn subject_states_fold_draft_and_close_reasons() {
        let issue = |state: &str, reason: Option<&str>| {
            SubjectStatus::from(WireSubjectState::Issue {
                state: state.to_owned(),
                state_reason: reason.map(str::to_owned),
            })
            .state
        };
        assert_eq!(issue("OPEN", Some("REOPENED")), SubjectState::Open);
        assert_eq!(issue("CLOSED", Some("COMPLETED")), SubjectState::Completed);
        assert_eq!(issue("CLOSED", None), SubjectState::Completed);
        assert_eq!(
            issue("CLOSED", Some("NOT_PLANNED")),
            SubjectState::NotPlanned
        );
        assert_eq!(issue("CLOSED", Some("DUPLICATE")), SubjectState::NotPlanned);
        let pull = |state: &str, is_draft: bool| {
            SubjectStatus::from(WireSubjectState::PullRequest {
                state: state.to_owned(),
                is_draft,
                review_decision: None,
            })
            .state
        };
        assert_eq!(pull("OPEN", true), SubjectState::Draft);
        assert_eq!(pull("OPEN", false), SubjectState::Open);
        assert_eq!(pull("MERGED", false), SubjectState::Merged);
        assert_eq!(pull("CLOSED", true), SubjectState::Closed);
    }
}
