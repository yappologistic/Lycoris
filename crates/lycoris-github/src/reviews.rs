//! Reviewing a pull request: the viewer's pending review, read and written.
//!
//! A pending review lives on GitHub and only its author sees it, so comments written into it
//! survive a restart and another device. The flow (docs.github.com/en/graphql/reference/mutations,
//! read 2026-12-05):
//!
//! 1. [`WriteRequest::start_review`]: `addPullRequestReview` without an event creates the
//!    pending review, with the first comment's thread when there is one.
//! 2. [`WriteRequest::add_review_thread`] (`addPullRequestReviewThread`) adds a comment on
//!    lines; [`WriteRequest::add_review_reply`] (`addPullRequestReviewThreadReply`) replies to an
//!    existing thread inside the review.
//! 3. [`WriteRequest::submit_review`] (`submitPullRequestReview`) submits it as one review with
//!    a [`ReviewEvent`] and the summary; [`WriteRequest::discard_review`]
//!    (`deletePullRequestReview`) throws it away with its comments.
//!
//! A submitted approval or change request can be dismissed by someone with write access:
//! [`WriteRequest::dismiss_review`] (`dismissPullRequestReview`), with the message GitHub
//! requires.
//!
//! A review with no pending comments is sent in one call: [`WriteRequest::review_now`]
//! (`addPullRequestReview` with the event), as GitHub's "Approve" without comments does, and
//! a comment on lines posted outside any review ("Add single comment") is
//! [`WriteRequest::comment_now`]: `addPullRequestReview` with the event `COMMENT` and that one
//! thread.
//!
//! [`Client::pending_review`] reads the pending review with the pull request's node id and head
//! (`pending_review.graphql`). GraphQL has no ETags: it always answers [`Fetched::Fresh`], with
//! the raw `data` as the body, which [`PendingReviewState::from_body`](FromBody::from_body)
//! decodes again from a cache.

use bytes::Bytes;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::client::{FromBody, WriteRequest, decode};
use crate::error::ApiError;
use crate::graphql::{GraphQlOperation, OperationKind};
use crate::node_id::{PullNodeId, ReviewNodeId, ThreadNodeId};
use crate::repos::RepoRef;
use crate::review_threads::DiffSide;
use crate::timeline::WireOid;
use crate::{Client, Fetched};

/// The route the pending review is decoded under, for error messages.
const PENDING_ROUTE: &str = "POST /graphql PendingReview";
/// The route write answers are decoded under.
const WRITE_ROUTE: &str = "POST /graphql review mutation";

const ADD_REVIEW: &str = include_str!("graphql/add_review.graphql");
const ADD_THREAD: &str = include_str!("graphql/add_review_thread.graphql");
const ADD_REPLY: &str = include_str!("graphql/add_review_reply.graphql");
const SUBMIT: &str = include_str!("graphql/submit_review.graphql");
const DELETE: &str = include_str!("graphql/delete_review.graphql");
const DISMISS: &str = include_str!("graphql/dismiss_review.graphql");

/// How a review is submitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ReviewEvent {
    /// Approve the changes.
    Approve,
    /// Request changes before merging.
    RequestChanges,
    /// Comment without approving or requesting changes.
    Comment,
}

impl ReviewEvent {
    /// Every event, in GitHub's submit dialog order.
    pub const ALL: [ReviewEvent; 3] = [
        ReviewEvent::Comment,
        ReviewEvent::Approve,
        ReviewEvent::RequestChanges,
    ];

    /// The value the mutations take.
    pub fn graphql_name(self) -> &'static str {
        match self {
            ReviewEvent::Approve => "APPROVE",
            ReviewEvent::RequestChanges => "REQUEST_CHANGES",
            ReviewEvent::Comment => "COMMENT",
        }
    }

    /// The choice's words in the submit dialog.
    pub fn label(self) -> &'static str {
        match self {
            ReviewEvent::Approve => "Approve",
            ReviewEvent::RequestChanges => "Request changes",
            ReviewEvent::Comment => "Comment",
        }
    }
}

/// A comment on lines of the diff, to add to a review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewReviewThread {
    /// The file.
    pub path: String,
    /// The last line of the range, in the numbering of `side`.
    pub line: u64,
    /// Which side `line` is on.
    pub side: DiffSide,
    /// The first line when the comment spans several.
    pub start_line: Option<u64>,
    /// Which side `start_line` is on (GitHub's default is the right side).
    pub start_side: Option<DiffSide>,
    /// The Markdown body.
    pub body: String,
}

/// One comment of the viewer's pending review.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingComment {
    /// The node id (delete).
    pub id: String,
    /// The REST id, when GitHub sent it.
    pub database_id: Option<u64>,
    /// The Markdown body.
    pub body: String,
    /// The file.
    pub path: String,
    /// The line at the head; `None` once outdated.
    pub line: Option<u64>,
    /// The first line of a range at the head.
    pub start_line: Option<u64>,
    /// The line as written.
    pub original_line: Option<u64>,
    /// The first line of a range as written.
    pub original_start_line: Option<u64>,
    /// Whether the head moved past the line since.
    pub outdated: bool,
    /// When it was written.
    pub created_at: DateTime<Utc>,
    /// The comment this one replies to (a reply in an existing thread).
    pub reply_to: Option<String>,
}

impl PendingComment {
    /// The line to show it against: the head's line, else the original one.
    pub fn shown_line(&self) -> Option<u64> {
        self.line.or(self.original_line)
    }
}

/// The viewer's pending review.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingReviewData {
    /// The review's node id (submit, discard, adding comments).
    pub id: String,
    /// The REST id, when GitHub sent it.
    pub database_id: Option<u64>,
    /// The summary written so far (usually empty until submitted).
    pub body: String,
    /// When it was started.
    pub created_at: DateTime<Utc>,
    /// The commit it was started on.
    pub commit: Option<String>,
    /// Its comments, oldest first (the first 100).
    pub comments: Vec<PendingComment>,
    /// How many comments it has, also beyond the first 100.
    pub comment_count: usize,
}

/// A pull request's review state as the viewer sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingReviewState {
    /// The pull request's node id (starting a review).
    pub pull_id: String,
    /// The head commit (a new review is started on it).
    pub head: String,
    /// The viewer's pending review, if one is started.
    pub review: Option<PendingReviewData>,
}

impl FromBody for PendingReviewState {
    fn from_body(body: &[u8]) -> Result<Self, ApiError> {
        let data: serde_json::Value = decode(PENDING_ROUTE, body)?;
        pending_state(&data)
    }
}

/// What GitHub answered to a review write (the ids the next write needs).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReviewWriteAnswer {
    /// The review's node id (`addPullRequestReview`, `submitPullRequestReview`).
    pub review_id: Option<String>,
    /// The review's state (`PENDING`, `APPROVED`, `CHANGES_REQUESTED`, `COMMENTED`).
    pub review_state: Option<String>,
    /// The new thread's node id (`addPullRequestReviewThread`).
    pub thread_id: Option<String>,
    /// The new comment's node id (`addPullRequestReviewThread`, `…Reply`).
    pub comment_id: Option<String>,
}

impl ReviewWriteAnswer {
    /// Decodes the `data` a review mutation answered ([`Client::write`] returns it). Fields an
    /// answer does not carry stay `None`.
    pub fn from_body(body: &Bytes) -> Result<ReviewWriteAnswer, ApiError> {
        let data: serde_json::Value = decode(WRITE_ROUTE, body)?;
        let text = |pointer: &str| {
            data.pointer(pointer)
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        };
        let review = ["addPullRequestReview", "submitPullRequestReview"]
            .iter()
            .find(|name| data.get(**name).is_some_and(|value| !value.is_null()));
        Ok(ReviewWriteAnswer {
            review_id: review.and_then(|name| text(&format!("/{name}/pullRequestReview/id"))),
            review_state: review.and_then(|name| text(&format!("/{name}/pullRequestReview/state"))),
            thread_id: text("/addPullRequestReviewThread/thread/id"),
            comment_id: text("/addPullRequestReviewThread/thread/comments/nodes/0/id")
                .or_else(|| text("/addPullRequestReviewThreadReply/comment/id")),
        })
    }
}

/// `pending_review.graphql`.
struct PendingReviewQuery;

#[derive(Serialize)]
struct PendingVars {
    owner: String,
    name: String,
    number: u64,
}

impl GraphQlOperation for PendingReviewQuery {
    const NAME: &'static str = "PendingReview";
    const DOCUMENT: &'static str = include_str!("graphql/pending_review.graphql");
    const KIND: OperationKind = OperationKind::Query;
    type Variables = PendingVars;
    type Data = serde_json::Value;
}

impl Client {
    /// The viewer's pending review of pull request `number` in `repo`, with the pull request's
    /// node id and head. A pull request that does not exist, or that the token cannot see, is
    /// [`ApiError::NotFound`].
    #[tracing::instrument(skip_all)]
    pub async fn pending_review(
        &self,
        repo: &RepoRef,
        number: u64,
    ) -> Result<Fetched<PendingReviewState>, ApiError> {
        let data = self
            .graphql::<PendingReviewQuery>(&PendingVars {
                owner: repo.owner.clone(),
                name: repo.name.clone(),
                number,
            })
            .await?;
        let body = Bytes::from(data.to_string());
        Ok(Fetched::Fresh {
            value: pending_state(&data)?,
            etag: None,
            body,
        })
    }
}

/// The variables of `add_review.graphql`; absent fields are left out of the request.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AddReviewVars<'a> {
    pull_request_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    commit_oid: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    event: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    body: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    threads: Option<Vec<ThreadVars<'a>>>,
}

/// A thread in the variables, as `DraftPullRequestReviewThread` and
/// `addPullRequestReviewThread` both take it.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ThreadVars<'a> {
    path: &'a str,
    line: u64,
    side: DiffSide,
    #[serde(skip_serializing_if = "Option::is_none")]
    start_line: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    start_side: Option<DiffSide>,
    body: &'a str,
}

impl<'a> From<&'a NewReviewThread> for ThreadVars<'a> {
    fn from(thread: &'a NewReviewThread) -> ThreadVars<'a> {
        ThreadVars {
            path: &thread.path,
            line: thread.line,
            side: thread.side,
            start_line: thread.start_line,
            start_side: thread.start_line.and(thread.start_side),
            body: &thread.body,
        }
    }
}

impl WriteRequest {
    /// Starts the viewer's pending review of the pull request with node id `pull_id` on commit
    /// `head`, with `thread` as its first comment when given.
    pub fn start_review(
        pull_id: &PullNodeId,
        head: &str,
        thread: Option<&NewReviewThread>,
    ) -> WriteRequest {
        add_review(&AddReviewVars {
            pull_request_id: pull_id.as_str(),
            commit_oid: Some(head),
            event: None,
            body: None,
            threads: thread.map(|thread| vec![ThreadVars::from(thread)]),
        })
    }

    /// Reviews the pull request with node id `pull_id` at once (no pending comments): `event`
    /// with the summary `body` (left out when empty), on commit `head`.
    pub fn review_now(
        pull_id: &PullNodeId,
        head: &str,
        event: ReviewEvent,
        body: &str,
    ) -> WriteRequest {
        add_review(&AddReviewVars {
            pull_request_id: pull_id.as_str(),
            commit_oid: Some(head),
            event: Some(event.graphql_name()),
            body: (!body.is_empty()).then_some(body),
            threads: None,
        })
    }

    /// Posts `thread` at once, outside any pending review, on the pull request with node id
    /// `pull_id` at commit `head`: github.com's "Add single comment", which is a review of
    /// that one comment with the event `COMMENT` and no summary.
    pub fn comment_now(pull_id: &PullNodeId, head: &str, thread: &NewReviewThread) -> WriteRequest {
        add_review(&AddReviewVars {
            pull_request_id: pull_id.as_str(),
            commit_oid: Some(head),
            event: Some(ReviewEvent::Comment.graphql_name()),
            body: None,
            threads: Some(vec![ThreadVars::from(thread)]),
        })
    }

    /// Adds `thread` to the pending review with node id `review_id`.
    pub fn add_review_thread(review_id: &ReviewNodeId, thread: &NewReviewThread) -> WriteRequest {
        let thread = ThreadVars::from(thread);
        let mut variables = serde_json::json!({ "reviewId": review_id });
        if let (Some(target), Ok(serde_json::Value::Object(fields))) =
            (variables.as_object_mut(), serde_json::to_value(&thread))
        {
            target.extend(fields);
        }
        WriteRequest::GraphQl {
            operation: "AddPullRequestReviewThread".to_owned(),
            document: ADD_THREAD.to_owned(),
            variables,
        }
    }

    /// Replies `body` to the thread with node id `thread_id` inside the pending review
    /// `review_id`.
    pub fn add_review_reply(
        review_id: &ReviewNodeId,
        thread_id: &ThreadNodeId,
        body: &str,
    ) -> WriteRequest {
        WriteRequest::GraphQl {
            operation: "AddPullRequestReviewThreadReply".to_owned(),
            document: ADD_REPLY.to_owned(),
            variables: serde_json::json!({
                "reviewId": review_id,
                "threadId": thread_id,
                "body": body,
            }),
        }
    }

    /// Submits the pending review `review_id` as `event` with the summary `body` (left out
    /// when empty).
    pub fn submit_review(review_id: &ReviewNodeId, event: ReviewEvent, body: &str) -> WriteRequest {
        let mut variables = serde_json::json!({
            "reviewId": review_id,
            "event": event.graphql_name(),
        });
        if !body.is_empty()
            && let Some(fields) = variables.as_object_mut()
        {
            fields.insert("body".to_owned(), body.into());
        }
        WriteRequest::GraphQl {
            operation: "SubmitPullRequestReview".to_owned(),
            document: SUBMIT.to_owned(),
            variables,
        }
    }

    /// Discards the pending review `review_id` with its comments.
    pub fn discard_review(review_id: &ReviewNodeId) -> WriteRequest {
        WriteRequest::GraphQl {
            operation: "DeletePullRequestReview".to_owned(),
            document: DELETE.to_owned(),
            variables: serde_json::json!({ "reviewId": review_id }),
        }
    }

    /// Dismisses the submitted review `review` (an approval or a change request) with
    /// `message`, which GitHub requires and shows in the review's place
    /// (`dismissPullRequestReview`). Only someone with write access may; GitHub refuses a
    /// comment-only review.
    pub fn dismiss_review(review: &ReviewNodeId, message: &str) -> WriteRequest {
        WriteRequest::GraphQl {
            operation: "DismissPullRequestReview".to_owned(),
            document: DISMISS.to_owned(),
            variables: serde_json::json!({ "reviewId": review, "message": message }),
        }
    }
}

fn add_review(variables: &AddReviewVars<'_>) -> WriteRequest {
    WriteRequest::GraphQl {
        operation: "AddPullRequestReview".to_owned(),
        document: ADD_REVIEW.to_owned(),
        variables: serde_json::to_value(variables).unwrap_or_default(),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WirePull {
    id: String,
    head_ref_oid: String,
    reviews: WireNodes<WireReview>,
}

#[derive(Deserialize)]
struct WireNodes<T> {
    #[serde(default = "Vec::new")]
    nodes: Vec<Option<T>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireReview {
    id: String,
    database_id: Option<u64>,
    #[serde(default)]
    body: String,
    created_at: DateTime<Utc>,
    commit: Option<WireOid>,
    comments: WireComments,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireComments {
    total_count: usize,
    #[serde(default)]
    nodes: Vec<Option<WireComment>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireComment {
    id: String,
    database_id: Option<u64>,
    #[serde(default)]
    body: String,
    path: String,
    line: Option<u64>,
    start_line: Option<u64>,
    original_line: Option<u64>,
    original_start_line: Option<u64>,
    #[serde(default)]
    outdated: bool,
    created_at: DateTime<Utc>,
    reply_to: Option<WireId>,
}

#[derive(Deserialize)]
struct WireId {
    id: String,
}

/// Builds the state from the query's `data`; a missing pull request is [`ApiError::NotFound`].
/// GitHub shows a pending review only to its author, so the one listed is the viewer's.
fn pending_state(data: &serde_json::Value) -> Result<PendingReviewState, ApiError> {
    let Some(pull) = data
        .pointer("/repository/pullRequest")
        .filter(|pull| !pull.is_null())
        .cloned()
    else {
        return Err(ApiError::NotFound);
    };
    let pull: WirePull = serde_json::from_value(pull).map_err(|source| ApiError::Decode {
        route: PENDING_ROUTE,
        source,
    })?;
    let review = pull
        .reviews
        .nodes
        .into_iter()
        .flatten()
        .next()
        .map(|review| PendingReviewData {
            id: review.id,
            database_id: review.database_id,
            body: review.body,
            created_at: review.created_at,
            commit: review.commit.map(|commit| commit.oid),
            comment_count: review.comments.total_count,
            comments: review
                .comments
                .nodes
                .into_iter()
                .flatten()
                .map(|comment| PendingComment {
                    id: comment.id,
                    database_id: comment.database_id,
                    body: comment.body,
                    path: comment.path,
                    line: comment.line,
                    start_line: comment.start_line,
                    original_line: comment.original_line,
                    original_start_line: comment.original_start_line,
                    outdated: comment.outdated,
                    created_at: comment.created_at,
                    reply_to: comment.reply_to.map(|reply| reply.id),
                })
                .collect(),
        });
    Ok(PendingReviewState {
        pull_id: pull.id,
        head: pull.head_ref_oid,
        review,
    })
}
