//! One pull request in full for its detail view: the header, description and sidebar
//! ([`PullDetail`]) with the conversation timeline ([`Conversation`]), the Commits tab
//! ([`Client::pull_commits`]), and the writes the detail makes on the pull request itself:
//! title, body, base and state ([`PullUpdate`]), review requests, draft and ready, and the
//! notification subscription.
//!
//! Reads are GraphQL (`pull_detail.graphql`, `pull_timeline.graphql`,
//! `review_comments.graphql`, `pull_commits.graphql`). The timeline reads each review's first
//! 20 inline comments with it; a review with more is completed with `ReviewComments` pages of
//! 100, so a conversation holds every inline comment, within two caps: ten such pages per
//! review and [`MAX_REVIEW_COMMENT_PAGES_TOTAL`] per conversation, shared out in timeline
//! order. The reviews' follow-ups run concurrently (pages of one review in order), paced by the
//! host's [`Scheduler`](crate::Scheduler). A follow-up page that fails (the review was deleted
//! meanwhile, a 502, a timeout) ends that review's paging and keeps what arrived: the review
//! then holds fewer comments than its `comment_count`. Only failures the account or the
//! scheduler must act on (sign-in, single sign-on, rate limits, no network) fail the whole
//! conversation.
//!
//! Follow-up pages are read again whenever the conversation is, even for reviews that did not
//! change: their comments carry `outdated`, `line` and `diffHunk`, which change when commits
//! are pushed without touching the review's comment count or `updatedAt`, and an edited
//! comment's body is not reflected in either. Reusing cached pages would show stale positions,
//! so the per-conversation cap bounds the cost instead (the conversation itself is only read
//! again when the pull request changed: its REST probe answers 304 otherwise).
//! Writes are queueable [`WriteRequest`]s: REST
//! `PATCH /pulls/{number}`, `POST`/`DELETE /pulls/{number}/requested_reviewers` and
//! `POST /pulls/{number}/requested_reviewers/rerequest`, GraphQL
//! `convertPullRequestToDraft`, `markPullRequestReadyForReview` (REST cannot make a draft)
//! and `updateSubscription` (REST has no per-issue subscription; GitHub requires the
//! `notifications` scope for it, which the `gh` CLI's token lacks, and refuses with 403).
//!
//! Older servers: `PullRequest.viewerCanAssign`, `stack` and `stackEntry` exist only from
//! GitHub Enterprise Server 3.23 on, and an earlier release refuses the whole `PullDetail`
//! document for them. Such a host is read with `pull_detail_basic.graphql`, the same query
//! without those fields (so no pull request there has a stack), after
//! one refusal remembered for the run ([`Client::graphql_or_basic`](crate::Client), whose
//! module has the rules). [`PullPermissions::assign`] then follows `viewerCanLabel`: GitHub
//! gives both to the same people (the triage role and above). The timeline, commits and review
//! comment documents have no field those releases lack.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::checks::RollupState;
use crate::client::{FromBody, WriteRequest, decode};
use crate::deployments::{Deployment, WireHeadDeployments, latest_per_environment};
use crate::diffstat::DiffStat;
use crate::error::ApiError;
use crate::graphql::{GraphQlOperation, OperationKind};
use crate::labels::{Label, Milestone};
use crate::merge::{MergeFacts, WireMergePull, WireMergeRepository, merge_facts};
use crate::older_servers::DocumentKind;
use crate::pulls::{PullHead, PullState, ReviewDecision};
use crate::repos::{RepoRef, WireRepoName};
use crate::stacks::{PullStack, WirePullStack};
use crate::timeline::{
    Actor, LockReason, PushedCommit, Reaction, Reference, RequestedReviewer, ReviewState,
    TimelineItem, WireCommit, WirePageInfo, WirePullState, WireReactionGroup, WireReviewComments,
    WireReviewer, WireRollup, WireSubject, WireTimeline, WireTotal, decode_items, reactions,
};
use crate::transport::TransportError;
use crate::{Client, Fetched};

/// A pull request as its detail view shows it, without the timeline.
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts GitHub reports about the pull request"
)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullDetail {
    /// The GraphQL node id, which the GraphQL mutations take.
    pub id: String,
    /// The number.
    pub number: u64,
    /// The title.
    pub title: String,
    /// The description (Markdown; may be empty).
    pub body: String,
    /// GitHub's rendering of the description to HTML (`bodyHTML`), read only for the image
    /// proxy URLs it carries; empty when the server did not send it.
    pub body_html: String,
    /// The page on the web.
    pub url: String,
    /// Open, closed or merged.
    pub state: PullState,
    /// Whether it is a draft.
    pub draft: bool,
    /// Locked conversations take comments only from collaborators: `Some` with GitHub's
    /// reason when locked ([`LockReason::Unknown`] when it gave none).
    pub locked: Option<LockReason>,
    /// The author; `None` for a deleted account.
    pub author: Option<Actor>,
    /// How the author relates to the repository (`authorAssociation`); `None` in bodies
    /// cached before it was read.
    pub author_association: Option<AuthorAssociation>,
    /// When it was opened.
    pub created_at: DateTime<Utc>,
    /// Last activity of any kind.
    pub updated_at: DateTime<Utc>,
    /// Whether the description was edited after opening.
    pub edited: bool,
    /// When it was merged.
    pub merged_at: Option<DateTime<Utc>>,
    /// Who merged it.
    pub merged_by: Option<String>,
    /// When it was closed (merged ones too).
    pub closed_at: Option<DateTime<Utc>>,
    /// The branch it merges into.
    pub base: String,
    /// The base branch's commit GitHub compares the head with (`baseRefOid`): its "Files
    /// changed" is the head against their merge base. Empty in bodies cached before it was
    /// read.
    pub base_oid: String,
    /// The repository's default branch; `None` from a server without stacks, in bodies cached
    /// before it was read and for an empty repository.
    pub default_branch: Option<String>,
    /// Where it comes from; `head.repo` is `None` when the fork was deleted.
    pub head: PullHead,
    /// Whether the head lives in another repository (a fork).
    pub cross_repository: bool,
    /// Whether maintainers may push to the head branch.
    pub maintainer_can_modify: bool,
    /// The review decision under branch protection, `None` when no review is required.
    pub review_decision: Option<ReviewDecision>,
    /// The head commit's CI rollup, `None` without checks.
    pub checks: Option<RollupState>,
    /// Lines added.
    pub additions: u64,
    /// Lines removed.
    pub deletions: u64,
    /// Files changed.
    pub changed_files: u64,
    /// Commits in the pull request.
    pub commit_count: u64,
    /// Comments of every kind (conversation and review comments).
    pub comment_count: u64,
    /// Its labels, in GitHub's order.
    pub labels: Vec<Label>,
    /// The people assigned.
    pub assignees: Vec<Actor>,
    /// Who reviewed or was asked to, with where each stands.
    pub reviewers: Vec<Reviewer>,
    /// The people GitHub suggests as reviewers (from the lines they wrote or reviewed), for
    /// the top of the reviewer picker.
    pub suggested_reviewers: Vec<SuggestedReviewer>,
    /// The head commit's latest deployment per environment, newest first.
    pub deployments: Vec<Deployment>,
    /// Its milestone.
    pub milestone: Option<Milestone>,
    /// The issues merging it closes (`closingIssuesReferences`).
    pub linked_issues: Vec<Reference>,
    /// Whether the viewer gets notifications for it; `None` when they cannot subscribe.
    pub subscription: Option<Subscription>,
    /// Reactions on the description.
    pub reactions: Vec<Reaction>,
    /// What the signed-in user may do.
    pub viewer: PullPermissions,
    /// Whether and how it can merge, for the merge box and the merge-status strip.
    pub merge: MergeFacts,
    /// The stack it belongs to, `None` for one that is in none (and from a server without
    /// stacks).
    pub stack: Option<PullStack>,
}

impl PullDetail {
    /// What the pull request changes, as the header shows it ("12 files +46 −15").
    pub fn diffstat(&self) -> DiffStat {
        DiffStat {
            additions: self.additions,
            deletions: self.deletions,
            changed_files: Some(self.changed_files),
        }
    }
}

/// A reviewer of a pull request and where their review stands.
#[expect(
    clippy::struct_field_names,
    reason = "`reviewer` (the person or team) is the established public field the views read"
)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reviewer {
    /// The person or team.
    pub reviewer: RequestedReviewer,
    /// Their latest verdict, or [`ReviewerState::Requested`] while a request is open
    /// (including a re-request after an earlier review).
    pub state: ReviewerState,
    /// How the reviewer relates to the repository, from their latest review
    /// (`authorAssociation`); `None` without a review (an open request, a team) and in bodies
    /// cached before it was read.
    pub association: Option<AuthorAssociation>,
    /// Whether the reviewer is an app's bot account (their latest review's author is a
    /// `Bot`). Bots cannot be asked for a review.
    pub bot: bool,
    /// Whether the open request was made because they own code it changes (`CODEOWNERS`).
    pub code_owner: bool,
}

/// A reviewer GitHub suggests (`suggestedReviewers`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SuggestedReviewer {
    /// The person suggested.
    pub reviewer: Actor,
    /// They wrote some of the lines it changes.
    pub author: bool,
    /// They commented on some of the lines it changes.
    pub commenter: bool,
}

impl Reviewer {
    /// Whether the viewer can ask this reviewer of `pull` to review it again
    /// ("Re-request review"), as far as the conversation can tell. GitHub refuses (422)
    /// requests it cannot honour; this leaves out the ones that are knowably refused:
    ///
    /// - the pull request is open: GitHub keeps no review requests on a closed or merged one;
    /// - the viewer must be able to update the pull request (requesting reviews needs write
    ///   access); a viewer who opened it must also be an owner, member or collaborator, since
    ///   "pull request authors can request reviews only if they are repository owners or
    ///   collaborators with write access" (docs.github.com, About pull request reviews);
    /// - the reviewer is a person (teams are re-requested through their members) whose review
    ///   is in (approved, changes requested, commented or dismissed) with no open request;
    /// - not the pull request's author (their own replies in review threads make reviews, and
    ///   GitHub never requests a review from the author), and not a bot;
    /// - not someone whose latest review shows no access to the repository: GitHub requests
    ///   reviews only from people with access ("422 if user is not a collaborator", REST
    ///   review requests, API version 2026-03-10), and [`AuthorAssociation::may_have_access`]
    ///   says which associations can have it. An unknown association (an older cached body)
    ///   is not held against them.
    ///
    /// See [`WriteRequest::re_request_review`].
    pub fn can_re_request(&self, pull: &PullDetail) -> bool {
        let RequestedReviewer::User(person) = &self.reviewer else {
            return false;
        };
        let viewer_may_request = pull.viewer.update
            && (!pull.viewer.is_author
                || pull
                    .author_association
                    .is_none_or(AuthorAssociation::may_have_access));
        let is_author = pull
            .author
            .as_ref()
            .is_some_and(|author| author.login.eq_ignore_ascii_case(&person.login));
        pull.state == PullState::Open
            && viewer_may_request
            && self.state != ReviewerState::Requested
            && !is_author
            && !self.bot
            && self
                .association
                .is_none_or(AuthorAssociation::may_have_access)
    }
}

/// How the author of a pull request, review or comment relates to its repository: GitHub's
/// `CommentAuthorAssociation` (descriptions from the GraphQL schema).
///
/// GitHub reports one value per person. The docs do not say which wins when several apply (a
/// collaborator who has also committed); this crate assumes the relationship that grants
/// access (`COLLABORATOR`) is reported over commit history (`CONTRIBUTOR`). Unverified.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AuthorAssociation {
    /// "Author is the owner of the repository."
    Owner,
    /// "Author is a member of the organization that owns the repository." Whether that gives
    /// access depends on the organization's base permission, which the conversation does not
    /// show.
    Member,
    /// "Author has been invited to collaborate on the repository."
    Collaborator,
    /// "Author has previously committed to the repository." Through a merged pull request
    /// from a fork, for example; it grants no access.
    Contributor,
    /// "Author has not previously committed to the repository."
    FirstTimeContributor,
    /// "Author has not previously committed to GitHub."
    FirstTimer,
    /// "Author is a placeholder for an unclaimed user" (an imported account).
    Mannequin,
    /// "Author has no association with the repository."
    None,
    /// A value this build does not know.
    #[serde(other)]
    Unknown,
}

impl AuthorAssociation {
    /// Whether a person with this association can have access to the repository, so can be
    /// asked for a review: owners, organization members and collaborators. The others name
    /// commit history or nothing, never access. An unknown value is given the benefit of the
    /// doubt.
    pub fn may_have_access(self) -> bool {
        matches!(
            self,
            AuthorAssociation::Owner
                | AuthorAssociation::Member
                | AuthorAssociation::Collaborator
                | AuthorAssociation::Unknown
        )
    }
}

/// Where one reviewer stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewerState {
    /// Asked to review and not done yet.
    Requested,
    /// Approved.
    Approved,
    /// Asked for changes.
    ChangesRequested,
    /// Commented without a verdict.
    Commented,
    /// Their verdict was dismissed.
    Dismissed,
}

/// The viewer's notification subscription to an issue or pull request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Subscription {
    /// Notified of all activity.
    Subscribed,
    /// Notified only when participating or mentioned.
    Unsubscribed,
    /// Never notified.
    Ignored,
}

/// What the signed-in user may do with a pull request, as GitHub reports it.
#[expect(
    clippy::struct_excessive_bools,
    reason = "one flag per permission GitHub reports"
)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PullPermissions {
    /// Edit the title, body and base, and convert to draft or ready.
    pub update: bool,
    /// React.
    pub react: bool,
    /// Close it.
    pub close: bool,
    /// Reopen it.
    pub reopen: bool,
    /// Change its labels.
    pub label: bool,
    /// Change its assignees. From a server too old to say (module docs, "Older servers"),
    /// the same as [`PullPermissions::label`].
    pub assign: bool,
    /// Change their subscription.
    pub subscribe: bool,
    /// They opened it.
    pub is_author: bool,
}

/// A pull request with its timeline, the unit the detail view caches and renders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conversation {
    /// The header, description and sidebar.
    pub pull: PullDetail,
    /// The rendered timeline items, oldest first.
    pub timeline: Vec<TimelineItem>,
    /// How many items GitHub has for the requested types.
    pub timeline_total: u64,
    /// Whether every page was read. A timeline longer than [`MAX_TIMELINE_PAGES`] pages
    /// stops there; the view says the rest is on GitHub.
    pub timeline_complete: bool,
}

/// Fields to change with `PATCH /repos/{owner}/{repo}/pulls/{number}`; `None` leaves a field
/// as it is.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct PullUpdate {
    /// A new title.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// A new description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    /// `open` or `closed` (reopening or closing).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<PullStateChange>,
    /// A new base branch in the same repository.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// Whether the base's maintainers may push to the head branch (a fork's pull request,
    /// changed by its author).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub maintainer_can_modify: Option<bool>,
}

/// The `state` a [`PullUpdate`] asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PullStateChange {
    /// Reopen.
    Open,
    /// Close without merging.
    Closed,
}

/// Pages of 100 timeline items read at most per conversation.
pub const MAX_TIMELINE_PAGES: usize = 10;

/// Pages of 100 inline comments read at most per review after the 20 the timeline carries:
/// 1,020 comments, beyond any review a person writes by hand.
const MAX_REVIEW_COMMENT_PAGES: usize = 10;

/// Pages of 100 inline comments read at most per conversation, over all its reviews, shared
/// out in timeline order: 2,000 comments past the timeline's own, at 1 point each. Reviews
/// beyond it keep the comments the timeline carries.
pub const MAX_REVIEW_COMMENT_PAGES_TOTAL: usize = 20;

/// Comments per `ReviewComments` page (`comments(first: 100)` in `review_comments.graphql`).
const REVIEW_COMMENT_PAGE: usize = 100;

/// Pages of 100 commits read at most for the Commits tab (GitHub lists at most 250).
const MAX_COMMIT_PAGES: usize = 3;

/// The route a cached conversation body is decoded under, for error messages.
const CONVERSATION_ROUTE: &str = "POST /graphql PullDetail+PullTimeline";

/// Variables of the queries that name one pull request and a page.
#[derive(Serialize)]
struct PullPage {
    owner: String,
    name: String,
    number: u64,
    after: Option<String>,
}

#[derive(Serialize)]
struct PullNumber {
    owner: String,
    name: String,
    number: u64,
}

const CONVERT_TO_DRAFT: &str = include_str!("../graphql/convert_pull_to_draft.graphql");
const MARK_READY: &str = include_str!("../graphql/mark_pull_ready.graphql");
const REVERT_PULL: &str = include_str!("../graphql/revert_pull.graphql");
const UPDATE_SUBSCRIPTION: &str = include_str!("../graphql/update_subscription.graphql");

/// `pull_detail.graphql`.
struct PullDetailQuery;

impl GraphQlOperation for PullDetailQuery {
    const NAME: &'static str = "PullDetail";
    const DOCUMENT: &'static str = include_str!("../graphql/pull_detail.graphql");
    const KIND: OperationKind = OperationKind::Query;
    type Variables = PullNumber;
    type Data = serde_json::Value;
}

/// `pull_detail_basic.graphql`: [`PullDetailQuery`] for a server whose schema refuses it.
struct PullDetailBasicQuery;

impl GraphQlOperation for PullDetailBasicQuery {
    const NAME: &'static str = "PullDetailBasic";
    const DOCUMENT: &'static str = include_str!("../graphql/pull_detail_basic.graphql");
    const KIND: OperationKind = OperationKind::Query;
    type Variables = PullNumber;
    type Data = serde_json::Value;
}

/// `pull_timeline.graphql`.
struct PullTimelineQuery;

impl GraphQlOperation for PullTimelineQuery {
    const NAME: &'static str = "PullTimeline";
    const DOCUMENT: &'static str = include_str!("../graphql/pull_timeline.graphql");
    const KIND: OperationKind = OperationKind::Query;
    type Variables = PullPage;
    type Data = serde_json::Value;
}

/// Variables of `review_comments.graphql`: one review and a page.
#[derive(Serialize)]
struct ReviewPage {
    id: String,
    after: Option<String>,
}

/// `review_comments.graphql`.
struct ReviewCommentsQuery;

impl GraphQlOperation for ReviewCommentsQuery {
    const NAME: &'static str = "ReviewComments";
    const DOCUMENT: &'static str = include_str!("../graphql/review_comments.graphql");
    const KIND: OperationKind = OperationKind::Query;
    type Variables = ReviewPage;
    type Data = serde_json::Value;
}

/// `pull_commits.graphql`.
struct PullCommitsQuery;

impl GraphQlOperation for PullCommitsQuery {
    const NAME: &'static str = "PullCommits";
    const DOCUMENT: &'static str = include_str!("../graphql/pull_commits.graphql");
    const KIND: OperationKind = OperationKind::Query;
    type Variables = PullPage;
    type Data = CommitsData;
}

/// The cached form of a [`Conversation`]: each query's raw `data`, so the models can change
/// without cache migrations.
#[derive(Serialize, Deserialize)]
struct ConversationBody {
    pull: serde_json::Value,
    timeline: Vec<serde_json::Value>,
    /// `ReviewComments` pages completing reviews with more inline comments than the timeline
    /// carries, in the order read; absent from bodies cached before they were read.
    #[serde(default)]
    review_comments: Vec<serde_json::Value>,
}

impl FromBody for Conversation {
    fn from_body(body: &[u8]) -> Result<Conversation, ApiError> {
        let cached: ConversationBody = decode(CONVERSATION_ROUTE, body)?;
        conversation(cached)
    }
}

/// Builds the model from the raw query data.
fn conversation(body: ConversationBody) -> Result<Conversation, ApiError> {
    let invalid = |source| ApiError::Decode {
        route: CONVERSATION_ROUTE,
        source,
    };
    let detail: DetailData = serde_json::from_value(body.pull).map_err(invalid)?;
    let repository = detail.repository.ok_or(ApiError::NotFound)?;
    let mut pull = repository.pull_request.ok_or(ApiError::NotFound)?;
    let merge = merge_facts(std::mem::take(&mut pull.merge), &repository.merge);
    let mut timeline = Vec::new();
    let mut total = 0;
    let mut complete = true;
    for page in body.timeline {
        let page: TimelineData = serde_json::from_value(page).map_err(invalid)?;
        let connection = page
            .repository
            .and_then(|repository| repository.pull_request)
            .ok_or(ApiError::NotFound)?
            .timeline_items;
        total = connection.total_count;
        complete = !connection.page_info.has_next_page;
        timeline.extend(decode_items(connection.nodes));
    }
    for page in body.review_comments {
        let page: ReviewCommentsData = serde_json::from_value(page).map_err(invalid)?;
        let Some(more) = page.node else {
            // The review was deleted between the timeline page and this one.
            continue;
        };
        let review = timeline.iter_mut().find_map(|item| match item {
            TimelineItem::Review(review) if review.id == more.id => Some(review),
            _ => None,
        });
        if let Some(review) = review {
            review.comments.extend(more.comments.comments());
        }
    }
    Ok(Conversation {
        pull: PullDetail {
            merge,
            default_branch: repository.default_branch_ref.map(|branch| branch.name),
            ..pull.into()
        },
        timeline,
        timeline_total: total,
        timeline_complete: complete,
    })
}

#[derive(Deserialize)]
struct DetailData {
    repository: Option<DetailRepository>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DetailRepository {
    pull_request: Option<WireDetail>,
    default_branch_ref: Option<WireBranchRef>,
    /// The repository's merge settings and the viewer's permission there.
    #[serde(flatten)]
    merge: WireMergeRepository,
}

#[derive(Deserialize)]
struct WireBranchRef {
    name: String,
}

#[derive(Deserialize)]
struct TimelineData {
    repository: Option<TimelineRepository>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TimelineRepository {
    pull_request: Option<TimelinePull>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TimelinePull {
    timeline_items: WireTimeline,
}

/// The `data` of a `ReviewComments` page.
#[derive(Deserialize)]
struct ReviewCommentsData {
    node: Option<ReviewNode>,
}

#[derive(Deserialize)]
struct ReviewNode {
    id: String,
    comments: WireReviewComments,
}

#[derive(Deserialize)]
struct CommitsData {
    repository: Option<CommitsRepository>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CommitsRepository {
    pull_request: Option<CommitsPull>,
}

#[derive(Deserialize)]
struct CommitsPull {
    commits: WireCommits,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireCommits {
    page_info: WirePageInfo,
    nodes: Vec<Option<WireCommitNode>>,
}

#[derive(Deserialize)]
struct WireCommitNode {
    commit: WireCommit,
}

#[derive(Deserialize)]
struct Nodes<T> {
    nodes: Vec<Option<T>>,
}

#[derive(Deserialize)]
struct WireLogin {
    login: String,
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "the wire shape of GitHub's response"
)]
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireDetail {
    id: String,
    number: u64,
    title: String,
    body: String,
    #[serde(default, rename = "bodyHTML")]
    body_html: String,
    url: String,
    state: WirePullState,
    is_draft: bool,
    locked: bool,
    active_lock_reason: Option<LockReason>,
    author: Option<Actor>,
    #[serde(default)]
    author_association: Option<AuthorAssociation>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    last_edited_at: Option<DateTime<Utc>>,
    closed_at: Option<DateTime<Utc>>,
    merged_at: Option<DateTime<Utc>>,
    merged_by: Option<WireLogin>,
    base_ref_name: String,
    #[serde(default)]
    base_ref_oid: String,
    head_ref_name: String,
    head_ref_oid: String,
    head_repository: Option<WireRepoName>,
    is_cross_repository: bool,
    maintainer_can_modify: bool,
    review_decision: Option<ReviewDecision>,
    additions: u64,
    deletions: u64,
    changed_files: u64,
    commits: WireTotal,
    total_comments_count: Option<u64>,
    status_check_rollup: Option<WireRollup>,
    labels: Option<Nodes<Label>>,
    assignees: Nodes<Actor>,
    review_requests: Option<Nodes<WireReviewRequest>>,
    #[serde(default)]
    suggested_reviewers: Vec<Option<WireSuggestedReviewer>>,
    /// The last commit's deployments; absent in bodies cached before they were read.
    #[serde(default)]
    head_deployments: WireHeadDeployments,
    latest_reviews: Option<Nodes<WireLatestReview>>,
    milestone: Option<Milestone>,
    closing_issues_references: Option<Nodes<WireLinkedIssue>>,
    viewer_subscription: Option<Subscription>,
    viewer_can_update: bool,
    viewer_can_react: bool,
    viewer_can_close: bool,
    viewer_can_reopen: bool,
    viewer_can_label: bool,
    /// Absent from the basic document: `PullRequest.viewerCanAssign` is newer than the
    /// servers it is for.
    #[serde(default)]
    viewer_can_assign: Option<bool>,
    viewer_can_subscribe: bool,
    viewer_did_author: bool,
    reaction_groups: Option<Vec<WireReactionGroup>>,
    /// The merge fields, decoded by `merge.rs`.
    #[serde(flatten)]
    merge: WireMergePull,
    /// The stack fields, decoded by `stacks.rs`; absent from the basic document and from
    /// bodies cached before they were read.
    #[serde(flatten)]
    stack: WirePullStack,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireReviewRequest {
    #[serde(default)]
    as_code_owner: bool,
    requested_reviewer: Option<WireReviewer>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireSuggestedReviewer {
    is_author: bool,
    is_commenter: bool,
    reviewer: Option<Actor>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireLatestReview {
    state: ReviewState,
    /// The author, whose GraphQL type tells bots apart ([`Actor::is_bot`]).
    author: Option<Actor>,
    #[serde(default)]
    author_association: Option<AuthorAssociation>,
}

/// A closing issue; decoded through the shared subject shape (it is always an issue).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireLinkedIssue {
    number: u64,
    title: String,
    url: String,
    state: serde_json::Value,
    repository: serde_json::Value,
}

impl WireLinkedIssue {
    fn reference(self) -> Option<Reference> {
        let subject: WireSubject = serde_json::from_value(serde_json::json!({
            "number": self.number,
            "title": self.title,
            "url": self.url,
            "issueState": self.state,
            "repository": self.repository,
        }))
        .ok()?;
        Some(subject.reference())
    }
}

/// Merges the latest reviews with the open requests: a requested reviewer reads as
/// requested even after an earlier review (a re-request); pending reviews are the viewer's
/// own drafts and do not count.
fn reviewers(
    requests: Vec<Option<WireReviewRequest>>,
    latest: Vec<Option<WireLatestReview>>,
) -> Vec<Reviewer> {
    let mut reviewers: Vec<Reviewer> = latest
        .into_iter()
        .flatten()
        .filter_map(|review| {
            let state = match review.state {
                ReviewState::Approved => ReviewerState::Approved,
                ReviewState::ChangesRequested => ReviewerState::ChangesRequested,
                ReviewState::Commented => ReviewerState::Commented,
                ReviewState::Dismissed => ReviewerState::Dismissed,
                ReviewState::Pending | ReviewState::Unknown => return None,
            };
            let author = review.author?;
            Some(Reviewer {
                bot: author.is_bot,
                reviewer: RequestedReviewer::User(author),
                state,
                association: review.author_association,
                code_owner: false,
            })
        })
        .collect();
    for (requested, code_owner) in requests.into_iter().flatten().filter_map(|request| {
        Some((
            request.requested_reviewer?.reviewer()?,
            request.as_code_owner,
        ))
    }) {
        let existing = reviewers.iter_mut().find(|known| {
            known.reviewer.display_name() == requested.display_name()
                && matches!(
                    (&known.reviewer, &requested),
                    (RequestedReviewer::User(_), RequestedReviewer::User(_))
                        | (
                            RequestedReviewer::Team { .. },
                            RequestedReviewer::Team { .. }
                        )
                )
        });
        match existing {
            Some(known) => {
                known.state = ReviewerState::Requested;
                known.code_owner = code_owner;
            }
            None => reviewers.push(Reviewer {
                reviewer: requested,
                state: ReviewerState::Requested,
                association: None,
                bot: false,
                code_owner,
            }),
        }
    }
    reviewers
}

impl From<WireDetail> for PullDetail {
    fn from(wire: WireDetail) -> PullDetail {
        let stack = wire.stack.stack(&wire.base_ref_name);
        PullDetail {
            id: wire.id,
            number: wire.number,
            title: wire.title,
            body: wire.body,
            body_html: wire.body_html,
            url: wire.url,
            state: wire.state.pull_state(),
            draft: wire.is_draft,
            locked: wire
                .locked
                .then(|| wire.active_lock_reason.unwrap_or(LockReason::Unknown)),
            author: wire.author,
            author_association: wire.author_association,
            created_at: wire.created_at,
            updated_at: wire.updated_at,
            edited: wire.last_edited_at.is_some(),
            merged_at: wire.merged_at,
            merged_by: wire.merged_by.map(|login| login.login),
            closed_at: wire.closed_at,
            base: wire.base_ref_name,
            base_oid: wire.base_ref_oid,
            head: PullHead {
                branch: wire.head_ref_name,
                sha: wire.head_ref_oid,
                repo: wire.head_repository.map(RepoRef::from),
            },
            cross_repository: wire.is_cross_repository,
            maintainer_can_modify: wire.maintainer_can_modify,
            review_decision: wire.review_decision,
            checks: wire.status_check_rollup.and_then(WireRollup::rollup),
            additions: wire.additions,
            deletions: wire.deletions,
            changed_files: wire.changed_files,
            commit_count: wire.commits.total_count,
            comment_count: wire.total_comments_count.unwrap_or_default(),
            labels: wire.labels.map_or_else(Vec::new, |labels| {
                labels.nodes.into_iter().flatten().collect()
            }),
            assignees: wire.assignees.nodes.into_iter().flatten().collect(),
            reviewers: reviewers(
                wire.review_requests
                    .map_or_else(Vec::new, |requests| requests.nodes),
                wire.latest_reviews
                    .map_or_else(Vec::new, |reviews| reviews.nodes),
            ),
            suggested_reviewers: wire
                .suggested_reviewers
                .into_iter()
                .flatten()
                .filter_map(|suggested| {
                    Some(SuggestedReviewer {
                        reviewer: suggested.reviewer?,
                        author: suggested.is_author,
                        commenter: suggested.is_commenter,
                    })
                })
                .collect(),
            deployments: latest_per_environment(wire.head_deployments),
            milestone: wire.milestone,
            linked_issues: wire
                .closing_issues_references
                .map_or_else(Vec::new, |issues| {
                    issues
                        .nodes
                        .into_iter()
                        .flatten()
                        .filter_map(WireLinkedIssue::reference)
                        .collect()
                }),
            subscription: wire
                .viewer_subscription
                .filter(|_| wire.viewer_can_subscribe),
            reactions: reactions(wire.reaction_groups),
            viewer: PullPermissions {
                update: wire.viewer_can_update,
                react: wire.viewer_can_react,
                close: wire.viewer_can_close,
                reopen: wire.viewer_can_reopen,
                label: wire.viewer_can_label,
                assign: wire.viewer_can_assign.unwrap_or(wire.viewer_can_label),
                subscribe: wire.viewer_can_subscribe,
                is_author: wire.viewer_did_author,
            },
            // The repository's half comes from outside the pull request: `conversation`
            // builds the facts and sets them.
            merge: MergeFacts::default(),
            default_branch: None,
            stack,
        }
    }
}

impl Client {
    /// Pull request `number` of `repo` with its timeline: the `PullDetail` query and the first
    /// `PullTimeline` page together, then the later pages of 100 until the end or
    /// [`MAX_TIMELINE_PAGES`], then the inline comments of long reviews (concurrently). GraphQL
    /// has no ETags, so the result is always [`Fetched::Fresh`] without one; its body holds
    /// every query's raw `data`, which [`Conversation::from_body`](FromBody::from_body) decodes
    /// again from a cache. A pull request that does not exist (or that the token cannot see)
    /// is [`ApiError::NotFound`].
    #[tracing::instrument(skip_all)]
    pub async fn pull_conversation(
        &self,
        repo: &RepoRef,
        number: u64,
    ) -> Result<Fetched<Conversation>, ApiError> {
        self.pull_conversation_progressive(repo, number, |_| {})
            .await
    }

    /// [`Client::pull_conversation`], handing `partial` the conversation read so far while
    /// more requests are still to come, so a screen can draw the header and the first items
    /// after one round trip: once the detail and the first page answered, then after the
    /// 2nd, 4th and 8th pages (doubling, so decoding the partial values stays linear in the
    /// pages read), and once more before the inline-comment follow-ups when there are any. A
    /// partial conversation's `timeline_complete` is false while pages remain, and its long
    /// reviews carry only the inline comments the timeline brought.
    ///
    /// When the detail answered but the first timeline page failed (GitHub sometimes answers
    /// a long timeline with 502), `partial` gets the header alone (no items,
    /// `timeline_complete` false) before the error is returned, so the screen keeps the header
    /// while the timeline is asked again.
    #[tracing::instrument(skip_all)]
    pub async fn pull_conversation_progressive(
        &self,
        repo: &RepoRef,
        number: u64,
        mut partial: impl FnMut(Conversation) + Send,
    ) -> Result<Fetched<Conversation>, ApiError> {
        let page = |after: Option<String>| PullPage {
            owner: repo.owner.clone(),
            name: repo.name.clone(),
            number,
            after,
        };
        let detail = PullNumber {
            owner: repo.owner.clone(),
            name: repo.name.clone(),
            number,
        };
        let first = page(None);
        // Independent queries: in flight together, within the scheduler's per-host limit. A
        // failed detail ends the read at once; a failed first timeline page waits for the
        // detail, which is handed over as the header before the error is returned.
        let timeline = async { Ok(self.graphql::<PullTimelineQuery>(&first).await) };
        // An older server refuses the full detail once; it is then read without the field
        // that server lacks (module docs).
        let pull = self.graphql_or_basic::<PullDetailQuery, PullDetailBasicQuery>(
            DocumentKind::PullDetail,
            &detail,
        );
        let ((pull, _), first) = futures::future::try_join(pull, timeline).await?;
        let first = first.inspect_err(|_| send_header(&pull, &mut partial))?;
        let mut after = next_timeline_cursor(&first);
        let mut pages = vec![first];
        let mut shown = 0;
        while let Some(cursor) = after.take() {
            if pages.len() >= MAX_TIMELINE_PAGES {
                break;
            }
            if hands_over_after(pages.len()) {
                send_partial(&pull, &pages, &mut shown, &mut partial);
            }
            let next = self
                .graphql::<PullTimelineQuery>(&page(Some(cursor)))
                .await?;
            after = next_timeline_cursor(&next);
            pages.push(next);
        }
        let follow_ups = review_follow_ups(&pages);
        if !follow_ups.is_empty() {
            send_partial(&pull, &pages, &mut shown, &mut partial);
        }
        let follow_ups = follow_ups
            .into_iter()
            .map(|follow_up| self.review_comment_pages(follow_up));
        let mut review_comments = Vec::new();
        for pages in futures::future::join_all(follow_ups).await {
            review_comments.extend(pages?);
        }
        let body = ConversationBody {
            pull,
            timeline: pages,
            review_comments,
        };
        let raw = serde_json::to_vec(&body).map_err(|source| ApiError::Decode {
            route: CONVERSATION_ROUTE,
            source,
        })?;
        Ok(Fetched::Fresh {
            value: conversation(body)?,
            etag: None,
            body: raw.into(),
        })
    }

    /// The `ReviewComments` pages of one review, in order, up to `follow_up.pages`. A page that
    /// fails ends the paging and the pages read so far are kept (module docs); only an error
    /// the caller must see ([`fails_the_conversation`]) is returned.
    async fn review_comment_pages(
        &self,
        follow_up: FollowUp,
    ) -> Result<Vec<serde_json::Value>, ApiError> {
        let FollowUp {
            review,
            mut after,
            pages: limit,
        } = follow_up;
        let mut pages = Vec::new();
        for _ in 0..limit {
            let page = match self
                .graphql::<ReviewCommentsQuery>(&ReviewPage {
                    id: review.clone(),
                    after: Some(after),
                })
                .await
            {
                Ok(page) => page,
                Err(error) if fails_the_conversation(&error) => return Err(error),
                Err(error) => {
                    tracing::warn!(%error, %review, "stopped reading a review's inline comments");
                    break;
                }
            };
            let next = page
                .pointer("/node/comments/pageInfo")
                .cloned()
                .and_then(|info| serde_json::from_value::<WirePageInfo>(info).ok())
                .and_then(WirePageInfo::next);
            pages.push(page);
            match next {
                Some(cursor) => after = cursor,
                None => break,
            }
        }
        Ok(pages)
    }

    /// The commits of pull request `number`, oldest first (up to 300; GitHub lists at most
    /// 250), with each one's CI rollup, for the Commits tab.
    #[tracing::instrument(skip_all)]
    pub async fn pull_commits(
        &self,
        repo: &RepoRef,
        number: u64,
    ) -> Result<Vec<PushedCommit>, ApiError> {
        let mut commits = Vec::new();
        let mut after = None;
        for _ in 0..MAX_COMMIT_PAGES {
            let data = self
                .graphql::<PullCommitsQuery>(&PullPage {
                    owner: repo.owner.clone(),
                    name: repo.name.clone(),
                    number,
                    after: after.take(),
                })
                .await?;
            let page = data
                .repository
                .and_then(|repository| repository.pull_request)
                .ok_or(ApiError::NotFound)?
                .commits;
            commits.extend(
                page.nodes
                    .into_iter()
                    .flatten()
                    .map(|node| PushedCommit::from(node.commit)),
            );
            after = page.page_info.next();
            if after.is_none() {
                break;
            }
        }
        Ok(commits)
    }
}

impl WriteRequest {
    /// Changes the title, body, base or state of pull request `number`
    /// (`PATCH /repos/{owner}/{repo}/pulls/{number}`).
    pub fn update_pull(repo: &RepoRef, number: u64, update: &PullUpdate) -> WriteRequest {
        let number = number.to_string();
        // A struct of strings and unit enums always serializes.
        let body = serde_json::to_value(update).unwrap_or_default();
        WriteRequest::patch(&["repos", &repo.owner, &repo.name, "pulls", &number], body)
    }

    /// Asks `logins` to review pull request `number`. GitHub answers 422 when a login cannot
    /// review (not a collaborator, or the author).
    pub fn request_reviewers(repo: &RepoRef, number: u64, logins: &[String]) -> WriteRequest {
        let number = number.to_string();
        WriteRequest::post(
            &reviewers_path(repo, &number),
            Some(serde_json::json!({ "reviewers": logins })),
        )
    }

    /// Asks the team `slug` to review pull request `number`: the same
    /// `POST /pulls/{number}/requested_reviewers` with `{"team_reviewers": [slug]}`. GitHub
    /// answers 422 when the team has no access to the repository.
    pub fn request_team_review(repo: &RepoRef, number: u64, slug: &str) -> WriteRequest {
        let number = number.to_string();
        WriteRequest::post(
            &reviewers_path(repo, &number),
            Some(serde_json::json!({ "team_reviewers": [slug] })),
        )
    }

    /// Asks `login`, who has already reviewed pull request `number`, to review it again:
    /// `POST /repos/{owner}/{repo}/pulls/{number}/requested_reviewers/rerequest`
    /// with `{"reviewers": [login]}` (docs.github.com/en/rest/pulls/review-requests, API
    /// version 2026-03-10: "Rerequest reviewers for a pull request"). Their entry goes back to
    /// awaiting review and they are notified. 201 on success, 422 when the login cannot review
    /// (not a collaborator). The GraphQL `rerequestReviews` mutation does the same but takes
    /// user node ids, which the conversation does not carry.
    pub fn re_request_review(repo: &RepoRef, number: u64, login: &str) -> WriteRequest {
        let number = number.to_string();
        let [repos, owner, name, pulls, number, reviewers] = reviewers_path(repo, &number);
        WriteRequest::post(
            &[repos, owner, name, pulls, number, reviewers, "rerequest"],
            Some(serde_json::json!({ "reviewers": [login] })),
        )
    }

    /// Withdraws the review requests of `logins` and of the teams `team_slugs`.
    pub fn remove_reviewers(
        repo: &RepoRef,
        number: u64,
        logins: &[String],
        team_slugs: &[String],
    ) -> WriteRequest {
        let number = number.to_string();
        WriteRequest::delete(
            &reviewers_path(repo, &number),
            Some(serde_json::json!({ "reviewers": logins, "team_reviewers": team_slugs })),
        )
    }

    /// Converts the pull request with node id `pull_id` to a draft (GraphQL only).
    pub fn convert_to_draft(pull_id: &str) -> WriteRequest {
        node_mutation("ConvertPullToDraft", CONVERT_TO_DRAFT, pull_id)
    }

    /// Marks the draft with node id `pull_id` ready for review.
    pub fn mark_ready_for_review(pull_id: &str) -> WriteRequest {
        node_mutation("MarkPullReady", MARK_READY, pull_id)
    }

    /// Opens a pull request that reverts the merged one with node id `pull_id`, on a new
    /// branch GitHub makes from its base (`revertPullRequest`). [`reverted_pull_number`]
    /// reads the new pull request's number from the answer.
    pub fn revert_pull_request(pull_id: &str) -> WriteRequest {
        node_mutation("RevertPull", REVERT_PULL, pull_id)
    }

    /// Sets the viewer's subscription to the issue or pull request with node id
    /// `subject_id`. GitHub requires the `notifications` scope: without it the answer is a
    /// 403 and the control hides for this token.
    pub fn set_subscription(subject_id: &str, state: Subscription) -> WriteRequest {
        WriteRequest::GraphQl {
            operation: "UpdateSubscription".to_owned(),
            document: UPDATE_SUBSCRIPTION.to_owned(),
            variables: serde_json::json!({ "id": subject_id, "state": state }),
        }
    }
}

fn reviewers_path<'a>(repo: &'a RepoRef, number: &'a str) -> [&'a str; 6] {
    [
        "repos",
        &repo.owner,
        &repo.name,
        "pulls",
        number,
        "requested_reviewers",
    ]
}

/// The number of the pull request a [`WriteRequest::revert_pull_request`] opened, from the
/// mutation's `data` as [`Client::write`](crate::Client::write) returns it; `None` when the
/// answer names none.
pub fn reverted_pull_number(answer: &[u8]) -> Option<u64> {
    let data: serde_json::Value = serde_json::from_slice(answer).ok()?;
    data.pointer("/revertPullRequest/revertPullRequest/number")?
        .as_u64()
}

fn node_mutation(operation: &str, document: &str, id: &str) -> WriteRequest {
    WriteRequest::GraphQl {
        operation: operation.to_owned(),
        document: document.to_owned(),
        variables: serde_json::json!({ "id": id }),
    }
}

/// One review's inline comments still to read: from `after`, at most `pages` pages.
#[derive(Debug, PartialEq, Eq)]
struct FollowUp {
    review: String,
    after: String,
    pages: usize,
}

/// The reviews in timeline `pages` whose inline comments continue past the page read with
/// them, in timeline order, each with the cursor to continue from and its share of
/// [`MAX_REVIEW_COMMENT_PAGES_TOTAL`]: the pages its `totalCount` needs, at most
/// [`MAX_REVIEW_COMMENT_PAGES`], while the total lasts.
fn review_follow_ups(pages: &[serde_json::Value]) -> Vec<FollowUp> {
    let mut budget = MAX_REVIEW_COMMENT_PAGES_TOTAL;
    let mut follow_ups = Vec::new();
    let reviews = pages
        .iter()
        .filter_map(|page| page.pointer("/repository/pullRequest/timelineItems/nodes"))
        .filter_map(serde_json::Value::as_array)
        .flatten()
        .filter(|node| node["__typename"] == "PullRequestReview");
    for node in reviews {
        if budget == 0 {
            break;
        }
        let (Some(id), Some(comments)) = (node["id"].as_str(), node.get("comments")) else {
            continue;
        };
        let Some(info) = comments.get("pageInfo") else {
            debug_assert!(
                false,
                "pull_timeline.graphql selects comments.pageInfo: {id}"
            );
            continue;
        };
        let Some(after) = serde_json::from_value::<WirePageInfo>(info.clone())
            .ok()
            .and_then(WirePageInfo::next)
        else {
            continue;
        };
        let read = comments["nodes"].as_array().map_or(0, Vec::len);
        let needed = comments["totalCount"]
            .as_u64()
            .and_then(|total| usize::try_from(total).ok())
            .map_or(MAX_REVIEW_COMMENT_PAGES, |total| {
                total.saturating_sub(read).div_ceil(REVIEW_COMMENT_PAGE)
            })
            .clamp(1, MAX_REVIEW_COMMENT_PAGES);
        let share = needed.min(budget);
        budget -= share;
        follow_ups.push(FollowUp {
            review: id.to_owned(),
            after,
            pages: share,
        });
    }
    follow_ups
}

/// Whether a failed follow-up page must fail the whole conversation: the account must sign in
/// again or authorise single sign-on, the scheduler must back off a rate limit, or the network
/// is gone (so the scope goes offline instead of keeping a half-read conversation as fresh).
/// Anything else only ends that review's paging.
fn fails_the_conversation(error: &ApiError) -> bool {
    matches!(
        error,
        ApiError::Unauthorized
            | ApiError::SsoRequired { .. }
            | ApiError::RateLimited { .. }
            | ApiError::Transport(TransportError::Connect(_))
    )
}

/// Whether a progressive read hands over a partial conversation once `pages` timeline pages
/// are read and more are coming: after the 1st, 2nd, 4th, 8th… page, so decoding the partial
/// values (each decodes every page read so far) stays linear in the pages read.
fn hands_over_after(pages: usize) -> bool {
    pages.is_power_of_two()
}

/// Hands `partial` the conversation of `pull` and `pages`, unless it already had these pages
/// (`shown` counts the pages of the last one sent). A partial value that cannot be decoded is
/// skipped: the whole answer reports the error.
fn send_partial(
    pull: &serde_json::Value,
    pages: &[serde_json::Value],
    shown: &mut usize,
    partial: &mut impl FnMut(Conversation),
) {
    if *shown == pages.len() {
        return;
    }
    *shown = pages.len();
    let body = ConversationBody {
        pull: pull.clone(),
        timeline: pages.to_vec(),
        review_comments: Vec::new(),
    };
    if let Ok(conversation) = conversation(body) {
        partial(conversation);
    }
}

/// Hands `partial` the header of `pull` without any timeline items, marked incomplete: the
/// timeline query failed and will be asked again.
fn send_header(pull: &serde_json::Value, partial: &mut impl FnMut(Conversation)) {
    let body = ConversationBody {
        pull: pull.clone(),
        timeline: Vec::new(),
        review_comments: Vec::new(),
    };
    if let Ok(mut conversation) = conversation(body) {
        conversation.timeline_complete = false;
        partial(conversation);
    }
}

/// The cursor after a raw `PullTimeline` page, when GitHub has more.
fn next_timeline_cursor(page: &serde_json::Value) -> Option<String> {
    let info = page
        .pointer("/repository/pullRequest/timelineItems/pageInfo")?
        .clone();
    serde_json::from_value::<WirePageInfo>(info).ok()?.next()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Partial conversations of a long timeline come after pages 1, 2, 4, 8 and 16 of up to
    /// 30: five decodes of 31 pages in all, not one per page (30 decodes of 465 pages).
    #[test]
    fn partial_conversations_come_after_doubling_page_counts() {
        let handed: Vec<usize> = (1..=30).filter(|&pages| hands_over_after(pages)).collect();
        assert_eq!(handed, [1, 2, 4, 8, 16]);
    }

    /// A raw `PullTimeline` page holding a review per `(id, totalCount, read, hasNextPage)`.
    fn timeline(reviews: &[(&str, Option<u64>, usize, bool)]) -> serde_json::Value {
        let nodes: Vec<serde_json::Value> = reviews
            .iter()
            .map(|&(id, total, read, more)| {
                serde_json::json!({
                    "__typename": "PullRequestReview",
                    "id": id,
                    "comments": {
                        "totalCount": total,
                        "pageInfo": { "endCursor": format!("after-{id}"), "hasNextPage": more },
                        "nodes": vec![serde_json::json!({}); read],
                    },
                })
            })
            .collect();
        serde_json::json!({ "repository": { "pullRequest": { "timelineItems": { "nodes": nodes } } } })
    }

    fn follow_up(review: &str, pages: usize) -> FollowUp {
        FollowUp {
            review: review.to_owned(),
            after: format!("after-{review}"),
            pages,
        }
    }

    #[test]
    fn follow_up_pages_are_shared_out_in_timeline_order_within_the_total() {
        let pages = [
            timeline(&[
                ("short", Some(2), 2, false),
                ("medium", Some(145), 20, true),
                ("huge", Some(5_000), 20, true),
            ]),
            timeline(&[
                ("unknown-size", None, 20, true),
                ("late", Some(500), 20, true),
            ]),
        ];
        assert_eq!(
            review_follow_ups(&pages),
            [
                // 125 comments to go: two pages.
                follow_up("medium", 2),
                // Capped per review.
                follow_up("huge", MAX_REVIEW_COMMENT_PAGES),
                // No count: as many as a review may have, but only what the total has left.
                follow_up("unknown-size", MAX_REVIEW_COMMENT_PAGES_TOTAL - 2 - 10),
                // Nothing left for the last one.
            ]
        );
    }
}
