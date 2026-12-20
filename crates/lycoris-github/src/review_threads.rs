//! A pull request's review threads: the conversations on lines of
//! its diff, each with its comments (the opening one and its replies, from whichever review
//! each was posted in), whether it is resolved or outdated, and what the viewer may do.
//!
//! - Read: GraphQL `pullRequest.reviewThreads` (`review_threads.graphql`), 50 threads per
//!   page with each thread's first [`THREAD_COMMENTS_PAGE`] comments, at most
//!   [`MAX_THREAD_PAGES`] pages. GraphQL has no ETags: [`Client::review_threads`] always
//!   answers [`Fetched::Fresh`], with a body holding every page's raw `data`, which
//!   [`ReviewThreads::from_body`](FromBody::from_body) decodes again from a cache.
//! - Writes ([`WriteRequest`], GraphQL only; docs.github.com/en/graphql/reference/mutations,
//!   read 2026-12-05): `resolveReviewThread` and `unresolveReviewThread` take the thread's
//!   node id; `minimizeComment` (hide, with a [`HideReason`]) and `unminimizeComment` take
//!   the comment's; `deletePullRequestReviewComment` deletes one comment (the thread goes
//!   with its last one).
//!
//! Older servers: `PullRequestReviewComment.viewerCanUnminimize` exists only from
//! GitHub Enterprise Server 3.19 on, and an earlier release refuses the whole `ReviewThreads`
//! document for it. Such a host is read with `review_threads_basic.graphql`, the same query
//! without that field, after one refusal remembered for the run
//! ([`Client::graphql_or_basic`](crate::Client), whose module has the rules).
//! [`ThreadComment::viewer_can_unminimize`] then follows `viewerCanMinimize`: whoever may
//! hide a comment may show it again.
//!
//! Outdated threads keep their original position: `line` is `None` once the commented line
//! is gone from the head, and [`ReviewThread::shown_line`] falls back to `originalLine`,
//! which together with the opening comment's `diffHunk` (the hunk as it was) is what GitHub
//! shows for them.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::client::{FromBody, WriteRequest, decode};
use crate::error::ApiError;
use crate::graphql::{GraphQlOperation, OperationKind};
use crate::node_id::{CommentNodeId, ThreadNodeId};
use crate::older_servers::DocumentKind;
use crate::repos::RepoRef;
use crate::timeline::{
    Actor, Reaction, WireBigInt, WireOid, WirePageInfo, WireReactionGroup, reactions,
};
use crate::{Client, Fetched};

/// Pages of 50 threads read at most: 500 threads, at about 1 point each.
pub const MAX_THREAD_PAGES: usize = 10;

/// Comments read per thread (`comments(first: 50)` in `review_threads.graphql`). A longer
/// thread says how many more GitHub has ([`ReviewThread::comment_count`]).
pub const THREAD_COMMENTS_PAGE: usize = 50;

/// The route the threads are decoded under, for error messages.
const THREADS_ROUTE: &str = "POST /graphql ReviewThreads";

const RESOLVE: &str = include_str!("graphql/resolve_thread.graphql");
const UNRESOLVE: &str = include_str!("graphql/unresolve_thread.graphql");
const MINIMIZE: &str = include_str!("graphql/minimize_comment.graphql");
const UNMINIMIZE: &str = include_str!("graphql/unminimize_comment.graphql");
const DELETE_COMMENT: &str = include_str!("graphql/delete_review_comment.graphql");

/// Which side of a diff a thread is on: the old file (`Left`, removed lines) or the new one
/// (`Right`, added and context lines).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Deserialize, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum DiffSide {
    /// The old file.
    Left,
    /// The new file (GitHub's default).
    #[default]
    Right,
}

/// Why a comment is hidden: GitHub's `ReportedContentClassifiers`, in its "Hide" menu's
/// order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HideReason {
    /// Spam.
    Spam,
    /// Abuse.
    Abuse,
    /// Off topic.
    OffTopic,
    /// Outdated.
    Outdated,
    /// A duplicate.
    Duplicate,
    /// Resolved.
    Resolved,
}

impl HideReason {
    /// Every reason, in the menu's order.
    pub const ALL: [HideReason; 6] = [
        HideReason::Spam,
        HideReason::Abuse,
        HideReason::OffTopic,
        HideReason::Outdated,
        HideReason::Duplicate,
        HideReason::Resolved,
    ];

    /// The value the mutation takes.
    pub fn graphql_name(self) -> &'static str {
        match self {
            HideReason::Spam => "SPAM",
            HideReason::Abuse => "ABUSE",
            HideReason::OffTopic => "OFF_TOPIC",
            HideReason::Outdated => "OUTDATED",
            HideReason::Duplicate => "DUPLICATE",
            HideReason::Resolved => "RESOLVED",
        }
    }

    /// The menu's words.
    pub fn label(self) -> &'static str {
        match self {
            HideReason::Spam => "Spam",
            HideReason::Abuse => "Abuse",
            HideReason::OffTopic => "Off topic",
            HideReason::Outdated => "Outdated",
            HideReason::Duplicate => "Duplicate",
            HideReason::Resolved => "Resolved",
        }
    }

    /// How GitHub reports the reason on a hidden comment (`minimizedReason`, lower case
    /// here, as [`ThreadComment::minimized`] keeps it).
    pub fn reported(self) -> &'static str {
        match self {
            HideReason::Spam => "spam",
            HideReason::Abuse => "abuse",
            HideReason::OffTopic => "off-topic",
            HideReason::Outdated => "outdated",
            HideReason::Duplicate => "duplicate",
            HideReason::Resolved => "resolved",
        }
    }
}

/// One comment of a review thread.
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent permissions GitHub reports for the viewer"
)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadComment {
    /// The node id (reactions, hide, delete).
    pub id: String,
    /// The REST id, when GitHub sent it.
    pub database_id: Option<u64>,
    /// The author; `None` for a deleted account.
    pub author: Option<Actor>,
    /// The Markdown body.
    pub body: String,
    /// GitHub's rendering of the body to HTML, read for its image proxy URLs; may be empty.
    pub body_html: String,
    /// When it was written.
    pub created_at: DateTime<Utc>,
    /// Whether it was edited since.
    pub edited: bool,
    /// The diff hunk the comment was written on (as it was then).
    pub diff_hunk: String,
    /// The comment on the web.
    pub url: String,
    /// The node id of the review it was posted in.
    pub review_id: Option<String>,
    /// Whether it answers another comment of the thread.
    pub is_reply: bool,
    /// The commit it was written on.
    pub original_commit: Option<String>,
    /// Why it is hidden (lower case, as GitHub reports it: `outdated`, `spam`), or `None`
    /// when it is not.
    pub minimized: Option<String>,
    /// Whether the viewer may edit it.
    pub viewer_can_update: bool,
    /// Whether the viewer may delete it.
    pub viewer_can_delete: bool,
    /// Whether the viewer may hide it.
    pub viewer_can_minimize: bool,
    /// Whether the viewer may show it again once hidden. From a server too old to say
    /// (module docs, "Older servers"), the same as `viewer_can_minimize`.
    pub viewer_can_unminimize: bool,
    /// Whether the viewer may react to it.
    pub viewer_can_react: bool,
    /// Whether the viewer wrote it.
    pub viewer_did_author: bool,
    /// The reactions anyone chose.
    pub reactions: Vec<Reaction>,
}

/// One review thread: where it is in the diff, its state and its comments, oldest first.
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts GitHub reports about the thread"
)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewThread {
    /// The node id (resolve, unresolve).
    pub id: String,
    /// The file.
    pub path: String,
    /// The line in the head's version of the file; `None` once outdated.
    pub line: Option<u64>,
    /// The line when the thread was written.
    pub original_line: Option<u64>,
    /// The first line of a multi-line thread.
    pub start_line: Option<u64>,
    /// The first line of a multi-line thread when it was written.
    pub original_start_line: Option<u64>,
    /// The side of the diff `line` is on.
    pub side: DiffSide,
    /// The side of the diff `start_line` is on, for a multi-line thread.
    pub start_side: Option<DiffSide>,
    /// Whether it is resolved.
    pub resolved: bool,
    /// Who resolved it, when it is.
    pub resolved_by: Option<String>,
    /// Whether the commented lines changed since (an outdated thread).
    pub outdated: bool,
    /// Whether the thread is on the whole file rather than on lines.
    pub on_file: bool,
    /// Whether the viewer may resolve it.
    pub viewer_can_resolve: bool,
    /// Whether the viewer may unresolve it.
    pub viewer_can_unresolve: bool,
    /// Whether the viewer may reply.
    pub viewer_can_reply: bool,
    /// The comments read, oldest first (at most [`THREAD_COMMENTS_PAGE`]).
    pub comments: Vec<ThreadComment>,
    /// How many comments the thread has on GitHub.
    pub comment_count: u64,
}

impl ReviewThread {
    /// The line the thread shows against: the head's line, or for an outdated thread the
    /// line it was written on.
    pub fn shown_line(&self) -> Option<u64> {
        self.line.or(self.original_line)
    }

    /// The first line of the range the thread shows against, when it spans several.
    pub fn shown_start_line(&self) -> Option<u64> {
        if self.line.is_some() {
            self.start_line
        } else {
            self.original_start_line
        }
    }

    /// The node id of the review whose comment opened the thread.
    pub fn review_id(&self) -> Option<&str> {
        self.comments.first()?.review_id.as_deref()
    }

    /// Whether `login` wrote any of its comments ("mine" in the filters).
    pub fn has_comment_by(&self, login: &str) -> bool {
        self.comments.iter().any(|comment| {
            comment
                .author
                .as_ref()
                .is_some_and(|author| author.login.eq_ignore_ascii_case(login))
        })
    }

    /// Whether the viewer wrote any of its comments.
    pub fn viewer_commented(&self) -> bool {
        self.comments
            .iter()
            .any(|comment| comment.viewer_did_author)
    }
}

/// A pull request's review threads, in GitHub's order (by position of the first comment).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReviewThreads {
    /// The threads read.
    pub threads: Vec<ReviewThread>,
    /// How many threads the pull request has; more than `threads.len()` only past
    /// [`MAX_THREAD_PAGES`].
    pub total: u64,
}

impl ReviewThreads {
    /// The thread with node id `id`.
    pub fn get(&self, id: &str) -> Option<&ReviewThread> {
        self.threads.iter().find(|thread| thread.id == id)
    }

    /// The thread with node id `id`, to change.
    pub fn get_mut(&mut self, id: &str) -> Option<&mut ReviewThread> {
        self.threads.iter_mut().find(|thread| thread.id == id)
    }

    /// The thread holding the comment with node id `comment`, and the comment's index in it.
    pub fn find_comment(&self, comment: &str) -> Option<(&ReviewThread, usize)> {
        self.threads.iter().find_map(|thread| {
            thread
                .comments
                .iter()
                .position(|candidate| candidate.id == comment)
                .map(|index| (thread, index))
        })
    }

    /// The comment with node id `comment`, to change.
    pub fn comment_mut(&mut self, comment: &str) -> Option<&mut ThreadComment> {
        self.threads
            .iter_mut()
            .flat_map(|thread| thread.comments.iter_mut())
            .find(|candidate| candidate.id == comment)
    }
}

/// The cached form of [`ReviewThreads`]: each page's raw `data`.
#[derive(Serialize, Deserialize)]
struct ThreadsBody {
    pages: Vec<serde_json::Value>,
}

impl FromBody for ReviewThreads {
    fn from_body(body: &[u8]) -> Result<ReviewThreads, ApiError> {
        let cached: ThreadsBody = decode(THREADS_ROUTE, body)?;
        threads(cached)
    }
}

/// Variables of `review_threads.graphql`.
#[derive(Serialize)]
struct ThreadsPage {
    owner: String,
    name: String,
    number: u64,
    after: Option<String>,
}

/// `review_threads.graphql`.
struct ReviewThreadsQuery;

impl GraphQlOperation for ReviewThreadsQuery {
    const NAME: &'static str = "ReviewThreads";
    const DOCUMENT: &'static str = include_str!("graphql/review_threads.graphql");
    const KIND: OperationKind = OperationKind::Query;
    type Variables = ThreadsPage;
    type Data = serde_json::Value;
}

/// `review_threads_basic.graphql`: [`ReviewThreadsQuery`] for a server whose schema refuses
/// it.
struct ReviewThreadsBasicQuery;

impl GraphQlOperation for ReviewThreadsBasicQuery {
    const NAME: &'static str = "ReviewThreadsBasic";
    const DOCUMENT: &'static str = include_str!("graphql/review_threads_basic.graphql");
    const KIND: OperationKind = OperationKind::Query;
    type Variables = ThreadsPage;
    type Data = serde_json::Value;
}

impl Client {
    /// The review threads of pull request `number` in `repo`, every page up to
    /// [`MAX_THREAD_PAGES`] (pages need the previous cursor, so they are read one after
    /// another). A pull request that does not exist, or that the token cannot see, is
    /// [`ApiError::NotFound`].
    #[tracing::instrument(skip_all)]
    pub async fn review_threads(
        &self,
        repo: &RepoRef,
        number: u64,
    ) -> Result<Fetched<ReviewThreads>, ApiError> {
        let mut pages = Vec::new();
        let mut after = None;
        loop {
            let variables = ThreadsPage {
                owner: repo.owner.clone(),
                name: repo.name.clone(),
                number,
                after: after.take(),
            };
            // An older server refuses the full document once (module docs).
            let (page, _) = self
                .graphql_or_basic::<ReviewThreadsQuery, ReviewThreadsBasicQuery>(
                    DocumentKind::ReviewThreads,
                    &variables,
                )
                .await?;
            after = page
                .pointer("/repository/pullRequest/reviewThreads/pageInfo")
                .cloned()
                .and_then(|info| serde_json::from_value::<WirePageInfo>(info).ok())
                .and_then(WirePageInfo::next);
            pages.push(page);
            if after.is_none() || pages.len() >= MAX_THREAD_PAGES {
                break;
            }
        }
        let body = ThreadsBody { pages };
        let raw = serde_json::to_vec(&body).map_err(|source| ApiError::Decode {
            route: THREADS_ROUTE,
            source,
        })?;
        Ok(Fetched::Fresh {
            value: threads(body)?,
            etag: None,
            body: raw.into(),
        })
    }
}

impl WriteRequest {
    /// Resolves the review thread with node id `thread_id`.
    pub fn resolve_thread(thread_id: &ThreadNodeId) -> WriteRequest {
        id_mutation("ResolveReviewThread", RESOLVE, thread_id.as_str())
    }

    /// Unresolves the review thread with node id `thread_id`.
    pub fn unresolve_thread(thread_id: &ThreadNodeId) -> WriteRequest {
        id_mutation("UnresolveReviewThread", UNRESOLVE, thread_id.as_str())
    }

    /// Hides the comment with node id `comment_id` (any comment kind GitHub can hide) as
    /// `reason`.
    pub fn hide_comment(comment_id: &CommentNodeId, reason: HideReason) -> WriteRequest {
        WriteRequest::GraphQl {
            operation: "MinimizeComment".to_owned(),
            document: MINIMIZE.to_owned(),
            variables: serde_json::json!({
                "id": comment_id,
                "classifier": reason.graphql_name(),
            }),
        }
    }

    /// Shows the hidden comment with node id `comment_id` again.
    pub fn unhide_comment(comment_id: &CommentNodeId) -> WriteRequest {
        id_mutation("UnminimizeComment", UNMINIMIZE, comment_id.as_str())
    }

    /// Deletes the review comment with node id `comment_id`.
    pub fn delete_review_comment(comment_id: &CommentNodeId) -> WriteRequest {
        id_mutation("DeleteReviewComment", DELETE_COMMENT, comment_id.as_str())
    }
}

fn id_mutation(operation: &str, document: &str, id: &str) -> WriteRequest {
    WriteRequest::GraphQl {
        operation: operation.to_owned(),
        document: document.to_owned(),
        variables: serde_json::json!({ "id": id }),
    }
}

/// Builds the model from the raw pages. A page without the pull request is
/// [`ApiError::NotFound`].
fn threads(body: ThreadsBody) -> Result<ReviewThreads, ApiError> {
    let mut threads = Vec::new();
    let mut total = 0;
    for page in body.pages {
        let Some(connection) = page
            .pointer("/repository/pullRequest/reviewThreads")
            .cloned()
        else {
            return Err(ApiError::NotFound);
        };
        let wire: WireThreads =
            serde_json::from_value(connection).map_err(|source| ApiError::Decode {
                route: THREADS_ROUTE,
                source,
            })?;
        total = wire.total_count;
        threads.extend(wire.nodes.into_iter().flatten().map(ReviewThread::from));
    }
    Ok(ReviewThreads { threads, total })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireThreads {
    total_count: u64,
    nodes: Vec<Option<WireThread>>,
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "the wire shape of GitHub's response"
)]
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireThread {
    id: String,
    path: String,
    line: Option<u64>,
    original_line: Option<u64>,
    start_line: Option<u64>,
    original_start_line: Option<u64>,
    #[serde(default)]
    diff_side: DiffSide,
    start_diff_side: Option<DiffSide>,
    is_resolved: bool,
    is_outdated: bool,
    /// `LINE` or `FILE`; read as text so a new kind still decodes.
    subject_type: Option<String>,
    resolved_by: Option<WireLoginOnly>,
    viewer_can_resolve: bool,
    viewer_can_unresolve: bool,
    viewer_can_reply: bool,
    comments: WireThreadComments,
}

#[derive(Deserialize)]
struct WireLoginOnly {
    login: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireThreadComments {
    total_count: u64,
    nodes: Vec<Option<WireThreadComment>>,
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "the wire shape of GitHub's response"
)]
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireThreadComment {
    id: String,
    full_database_id: Option<WireBigInt>,
    author: Option<Actor>,
    body: String,
    #[serde(default, rename = "bodyHTML")]
    body_html: String,
    created_at: DateTime<Utc>,
    last_edited_at: Option<DateTime<Utc>>,
    diff_hunk: String,
    url: String,
    pull_request_review: Option<WireNodeId>,
    reply_to: Option<WireNodeId>,
    original_commit: Option<WireOid>,
    is_minimized: bool,
    minimized_reason: Option<String>,
    viewer_can_update: bool,
    viewer_can_delete: bool,
    viewer_can_minimize: bool,
    /// Absent from the basic document, and from a body cached before the field was read.
    #[serde(default)]
    viewer_can_unminimize: Option<bool>,
    viewer_can_react: bool,
    viewer_did_author: bool,
    reaction_groups: Option<Vec<WireReactionGroup>>,
}

#[derive(Deserialize)]
struct WireNodeId {
    id: String,
}

impl From<WireThread> for ReviewThread {
    fn from(wire: WireThread) -> ReviewThread {
        ReviewThread {
            id: wire.id,
            path: wire.path,
            line: wire.line,
            original_line: wire.original_line,
            start_line: wire.start_line,
            original_start_line: wire.original_start_line,
            side: wire.diff_side,
            start_side: wire.start_diff_side,
            resolved: wire.is_resolved,
            resolved_by: wire.resolved_by.map(|actor| actor.login),
            outdated: wire.is_outdated,
            on_file: wire.subject_type.as_deref() == Some("FILE"),
            viewer_can_resolve: wire.viewer_can_resolve,
            viewer_can_unresolve: wire.viewer_can_unresolve,
            viewer_can_reply: wire.viewer_can_reply,
            comment_count: wire.comments.total_count,
            comments: wire
                .comments
                .nodes
                .into_iter()
                .flatten()
                .map(ThreadComment::from)
                .collect(),
        }
    }
}

impl From<WireThreadComment> for ThreadComment {
    fn from(wire: WireThreadComment) -> ThreadComment {
        ThreadComment {
            id: wire.id,
            database_id: wire.full_database_id.as_ref().and_then(WireBigInt::value),
            author: wire.author,
            body: wire.body,
            body_html: wire.body_html,
            created_at: wire.created_at,
            edited: wire.last_edited_at.is_some(),
            diff_hunk: wire.diff_hunk,
            url: wire.url,
            review_id: wire.pull_request_review.map(|review| review.id),
            is_reply: wire.reply_to.is_some(),
            original_commit: wire.original_commit.map(|commit| commit.oid),
            minimized: wire
                .is_minimized
                .then(|| wire.minimized_reason.unwrap_or_default().to_lowercase()),
            viewer_can_update: wire.viewer_can_update,
            viewer_can_delete: wire.viewer_can_delete,
            viewer_can_minimize: wire.viewer_can_minimize,
            viewer_can_unminimize: wire
                .viewer_can_unminimize
                .unwrap_or(wire.viewer_can_minimize),
            viewer_can_react: wire.viewer_can_react,
            viewer_did_author: wire.viewer_did_author,
            reactions: reactions(wire.reaction_groups),
        }
    }
}
