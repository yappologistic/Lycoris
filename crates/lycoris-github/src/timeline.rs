//! Conversation timelines of pull requests and issues: comments, reviews, pushed commits
//! and events ([`TimelineItem`]), with their reactions ([`Reaction`]).
//!
//! The types are shared by every conversation: a pull request's timeline comes from
//! `graphql/pull_timeline.graphql` ([`Client::pull_conversation`](crate::Client)); an issue
//! query asks for the same item fields (copy the fragments of that file, keeping the
//! `issueState`, `pullState`, `referencedCommit` and `mergeCommit` aliases) and decodes its
//! nodes with [`WireItem`] and [`decode_items`]. Item types this client does not render, and
//! null nodes, are skipped.
//!
//! # Untrusted content
//!
//! Bodies, titles, labels and names come from anyone who can comment. They are carried
//! verbatim; the views render bodies through `lycoris-markdown`, which never interprets
//! HTML.

use chrono::{DateTime, Utc};
use serde::Deserialize;

use crate::checks::RollupState;
use crate::diffstat::DiffStat;
use crate::labels::Label;
use crate::pulls::PullState;

/// Someone who acted on GitHub: a user, a bot, an organisation or a mannequin. A deleted
/// account has no actor at all (`None` where an actor is optional); views call it "ghost",
/// as GitHub does.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Actor {
    /// The login (`monalisa`, `dependabot`).
    pub login: String,
    /// The avatar, 64 pixels square.
    #[serde(default)]
    pub avatar_url: String,
    /// Whether it is a bot (a GitHub App acting as itself, such as a review bot), which views
    /// label "bot" as GitHub does. Read from GraphQL's `__typename` (`Bot`) or REST's `type`
    /// (`Bot`); false when the answer names neither.
    #[serde(
        default,
        rename = "__typename",
        alias = "type",
        deserialize_with = "is_bot_kind"
    )]
    pub is_bot: bool,
}

/// Whether an actor's kind (`__typename` in GraphQL, `type` in REST) is `Bot`.
fn is_bot_kind<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    let kind = Option::<String>::deserialize(deserializer)?;
    Ok(kind.as_deref() == Some("Bot"))
}

/// The eight reactions GitHub offers, in its picker's order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ReactionContent {
    /// 👍
    ThumbsUp,
    /// 👎
    ThumbsDown,
    /// 😄
    Laugh,
    /// 🎉
    Hooray,
    /// 😕
    Confused,
    /// ❤️
    Heart,
    /// 🚀
    Rocket,
    /// 👀
    Eyes,
}

impl ReactionContent {
    /// Every reaction, in GitHub's picker order.
    pub const ALL: [ReactionContent; 8] = [
        ReactionContent::ThumbsUp,
        ReactionContent::ThumbsDown,
        ReactionContent::Laugh,
        ReactionContent::Hooray,
        ReactionContent::Confused,
        ReactionContent::Heart,
        ReactionContent::Rocket,
        ReactionContent::Eyes,
    ];

    /// Its name in words, for tooltips and screen readers.
    pub fn label(self) -> &'static str {
        match self {
            ReactionContent::ThumbsUp => "Thumbs up",
            ReactionContent::ThumbsDown => "Thumbs down",
            ReactionContent::Laugh => "Laugh",
            ReactionContent::Hooray => "Hooray",
            ReactionContent::Confused => "Confused",
            ReactionContent::Heart => "Heart",
            ReactionContent::Rocket => "Rocket",
            ReactionContent::Eyes => "Eyes",
        }
    }

    /// The `ReactionContent` value GraphQL takes.
    pub(crate) fn graphql_name(self) -> &'static str {
        match self {
            ReactionContent::ThumbsUp => "THUMBS_UP",
            ReactionContent::ThumbsDown => "THUMBS_DOWN",
            ReactionContent::Laugh => "LAUGH",
            ReactionContent::Hooray => "HOORAY",
            ReactionContent::Confused => "CONFUSED",
            ReactionContent::Heart => "HEART",
            ReactionContent::Rocket => "ROCKET",
            ReactionContent::Eyes => "EYES",
        }
    }
}

/// One kind of reaction on a body, with how many people chose it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reaction {
    /// Which reaction.
    pub content: ReactionContent,
    /// How many people reacted this way; at least 1.
    pub count: u64,
    /// Whether the signed-in user is one of them.
    pub viewer_reacted: bool,
}

/// A label on an issue or pull request, as a timeline event names it.
pub type LabelRef = Label;

/// Why a conversation was locked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[non_exhaustive]
pub enum LockReason {
    /// Off topic.
    OffTopic,
    /// Resolved.
    Resolved,
    /// Spam.
    Spam,
    /// Too heated.
    TooHeated,
    /// A reason this client does not know yet.
    #[serde(other)]
    Unknown,
}

impl LockReason {
    /// The reason as GitHub words it after "Locked as" (lower case), or `None` for an
    /// unknown reason.
    pub fn words(self) -> Option<&'static str> {
        match self {
            LockReason::OffTopic => Some("off-topic"),
            LockReason::Resolved => Some("resolved"),
            LockReason::Spam => Some("spam"),
            LockReason::TooHeated => Some("too heated"),
            LockReason::Unknown => None,
        }
    }
}

/// Why an issue was closed (`stateReason` in GraphQL, `state_reason` in REST).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[non_exhaustive]
pub enum CloseReason {
    /// Done.
    Completed,
    /// Won't be done.
    NotPlanned,
    /// A duplicate of another issue.
    Duplicate,
    /// Reopened (GitHub reports it on issues closed and reopened since); reads as no reason.
    Reopened,
    /// A reason this client does not know yet.
    #[serde(other)]
    Unknown,
}

/// The state of an issue or pull request another item refers to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReferenceState {
    /// An open issue or pull request (drafts included).
    Open,
    /// A closed issue, with why when GitHub says.
    ClosedIssue(Option<CloseReason>),
    /// A pull request closed without merging.
    ClosedPull,
    /// A merged pull request.
    Merged,
}

/// An issue or pull request named by another item: a cross reference or a linked issue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reference {
    /// Whether it is a pull request (else an issue).
    pub is_pull: bool,
    /// Its number.
    pub number: u64,
    /// Its title.
    pub title: String,
    /// Its page.
    pub url: String,
    /// Open, closed or merged.
    pub state: ReferenceState,
    /// `owner/name` of its repository.
    pub repository: String,
}

/// Who was asked to review: a person (or bot) or a team.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum RequestedReviewer {
    /// A user, bot or mannequin.
    User(Actor),
    /// A team of the repository's organisation.
    Team {
        /// The team's slug (`core`), what the REST API takes.
        slug: String,
        /// Its display name.
        name: String,
    },
}

impl RequestedReviewer {
    /// The name the timeline and sidebar show: the login, or the team's name.
    pub fn display_name(&self) -> &str {
        match self {
            RequestedReviewer::User(actor) => &actor.login,
            RequestedReviewer::Team { name, .. } => name,
        }
    }
}

/// An issue comment (the conversation's comments, and the PR author's description is not
/// one: that is the pull request's own body).
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts GitHub reports about the comment"
)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Comment {
    /// The GraphQL node id.
    pub id: String,
    /// The REST id, which the edit and reaction endpoints take. `None` only when GitHub
    /// does not report it.
    pub database_id: Option<u64>,
    /// The author; `None` for a deleted account.
    pub author: Option<Actor>,
    /// The Markdown body.
    pub body: String,
    /// GitHub's rendering of the body to HTML (`bodyHTML`), read only for the image proxy
    /// URLs it carries; empty when the server did not send it.
    pub body_html: String,
    /// When it was posted.
    pub created_at: DateTime<Utc>,
    /// Whether it was edited after posting.
    pub edited: bool,
    /// Its page.
    pub url: String,
    /// Hidden by a maintainer, with GitHub's reason (`spam`, `outdated`, `off-topic`…);
    /// views collapse it.
    pub minimized: Option<String>,
    /// Whether the signed-in user may edit it.
    pub viewer_can_update: bool,
    /// Whether the signed-in user may react to it.
    pub viewer_can_react: bool,
    /// Whether the signed-in user wrote it.
    pub viewer_did_author: bool,
    /// Its reactions, in GitHub's order.
    pub reactions: Vec<Reaction>,
}

/// The state a review left a pull request in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[non_exhaustive]
pub enum ReviewState {
    /// Approved the changes.
    Approved,
    /// Asked for changes.
    ChangesRequested,
    /// Commented without a verdict.
    Commented,
    /// A verdict a maintainer dismissed later.
    Dismissed,
    /// Not submitted yet (only the author sees it).
    Pending,
    /// A state this client does not know yet.
    #[serde(other)]
    Unknown,
}

/// A submitted (or the viewer's pending) review with its inline comments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Review {
    /// The GraphQL node id.
    pub id: String,
    /// The reviewer; `None` for a deleted account.
    pub author: Option<Actor>,
    /// The verdict.
    pub state: ReviewState,
    /// The summary (often empty).
    pub body: String,
    /// GitHub's rendering of the body to HTML (`bodyHTML`), read only for the image proxy
    /// URLs it carries; empty when the server did not send it.
    pub body_html: String,
    /// When it was submitted (or created, while pending).
    pub at: DateTime<Utc>,
    /// Its page.
    pub url: String,
    /// The reactions on the summary.
    pub reactions: Vec<Reaction>,
    /// Its inline comments, oldest first: all of them, unless GitHub could not list them
    /// all (then fewer than [`Review::comment_count`]).
    pub comments: Vec<ReviewComment>,
    /// How many inline comments it has in all.
    pub comment_count: u64,
    /// The head commit it was submitted on (`commit.oid`), for "Since your last review";
    /// `None` when GitHub no longer has that commit (a force push dropped it).
    pub commit: Option<String>,
}

/// An inline comment of a review, with the diff it was written on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewComment {
    /// The GraphQL node id.
    pub id: String,
    /// The author; `None` for a deleted account.
    pub author: Option<Actor>,
    /// The Markdown body.
    pub body: String,
    /// GitHub's rendering of the body to HTML (`bodyHTML`), read only for the image proxy
    /// URLs it carries; empty when the server did not send it.
    pub body_html: String,
    /// When it was written.
    pub created_at: DateTime<Utc>,
    /// The file it is on.
    pub path: String,
    /// The line on the current head, `None` when the comment is outdated.
    pub line: Option<u64>,
    /// The line it was written on.
    pub original_line: Option<u64>,
    /// The first line of a multi-line comment on the current head.
    pub start_line: Option<u64>,
    /// The first line of a multi-line comment where it was written.
    pub original_start_line: Option<u64>,
    /// The unified diff hunk up to and including the commented line, as GitHub keeps it.
    pub diff_hunk: String,
    /// Whether the code changed under it since.
    pub outdated: bool,
    /// Its page.
    pub url: String,
    /// Whether it answers another comment of the thread.
    pub is_reply: bool,
}

/// A commit pushed to a pull request, with its CI state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushedCommit {
    /// The full object id.
    pub oid: String,
    /// The first line of the message.
    pub headline: String,
    /// The committer date.
    pub committed_at: DateTime<Utc>,
    /// The author's name as git recorded it.
    pub author_name: Option<String>,
    /// The author's GitHub account, when the email maps to one.
    pub author: Option<Actor>,
    /// The CI rollup of the commit, `None` without checks.
    pub checks: Option<RollupState>,
    /// What the commit changes. Only the Commits tab asks for it (`PullCommits`); `None` in
    /// timeline items.
    pub diffstat: Option<DiffStat>,
}

/// Something that happened to the conversation, drawn as one muted line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    /// Who did it; `None` for a deleted account.
    pub actor: Option<Actor>,
    /// When.
    pub at: DateTime<Utc>,
    /// What.
    pub kind: EventKind,
}

/// What an [`Event`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EventKind {
    /// The head branch was force-pushed from `before` to `after` (either may be gone).
    ForcePushed {
        /// The old head commit.
        before: Option<String>,
        /// The new head commit.
        after: Option<String>,
    },
    /// A label was added.
    Labeled(LabelRef),
    /// A label was removed.
    Unlabeled(LabelRef),
    /// Someone was assigned (their login).
    Assigned(String),
    /// Someone was unassigned (their login).
    Unassigned(String),
    /// A review was requested. `None` when the reviewer no longer exists.
    ReviewRequested(Option<RequestedReviewer>),
    /// A review request was withdrawn.
    ReviewRequestRemoved(Option<RequestedReviewer>),
    /// A review was dismissed.
    ReviewDismissed {
        /// Whose review.
        reviewer: Option<String>,
        /// The dismissal message.
        message: Option<String>,
    },
    /// Another issue or pull request mentioned this one.
    CrossReferenced {
        /// The mentioning item.
        source: Reference,
        /// Whether merging or closing it closes this one.
        will_close: bool,
    },
    /// A commit mentioned this conversation.
    ReferencedByCommit {
        /// The commit.
        oid: String,
        /// Its message's first line.
        headline: String,
        /// `owner/name` of the repository holding it.
        repository: String,
    },
    /// Closed (for issues, with why).
    Closed(Option<CloseReason>),
    /// Reopened.
    Reopened,
    /// Merged into `into`, as commit `oid`.
    Merged {
        /// The merge commit.
        oid: Option<String>,
        /// The branch it was merged into.
        into: String,
    },
    /// A draft was marked ready for review.
    ReadyForReview,
    /// Converted back to a draft.
    ConvertedToDraft,
    /// The title changed.
    Renamed {
        /// The old title.
        from: String,
        /// The new title.
        to: String,
    },
    /// The base branch changed.
    BaseChanged {
        /// The old base.
        from: String,
        /// The new base.
        to: String,
    },
    /// The head branch was deleted.
    HeadRefDeleted(String),
    /// The head branch was restored.
    HeadRefRestored,
    /// Added to a milestone (its title).
    Milestoned(String),
    /// Removed from a milestone (its title).
    Demilestoned(String),
    /// The conversation was locked.
    Locked(Option<LockReason>),
    /// The conversation was unlocked.
    Unlocked,
    /// Auto-merge was turned on.
    AutoMergeEnabled,
    /// Auto-merge was turned off, with GitHub's reason when it gave one.
    AutoMergeDisabled(Option<String>),
    /// Added to the merge queue.
    AddedToMergeQueue,
    /// Removed from the merge queue, with GitHub's reason when it gave one.
    RemovedFromMergeQueue(Option<String>),
    /// GitHub moved the base branch by itself (after the old base was merged), or tried to.
    AutomaticBaseChange {
        /// The old base.
        from: String,
        /// The new base.
        to: String,
        /// Whether the change went through.
        succeeded: bool,
    },
    /// Linked with another issue or pull request. GitHub reports both ends; the view shows
    /// the one that is not this conversation.
    Connected {
        /// The item that made the link.
        source: Reference,
        /// The item that was linked.
        subject: Reference,
    },
    /// A link made by [`EventKind::Connected`] was removed.
    Disconnected {
        /// The item that removed the link.
        source: Reference,
        /// The item that was unlinked.
        subject: Reference,
    },
    /// Marked as a duplicate of `canonical` (`None` when it is gone or hidden from the viewer).
    MarkedAsDuplicate(Option<Reference>),
    /// Moved here from another repository (`owner/name`; `None` when it is gone).
    Transferred(Option<String>),
    /// Pinned to the repository.
    Pinned,
    /// Unpinned from the repository.
    Unpinned,
    /// An issue type was set (its name; `None` when the type was deleted since).
    IssueTypeAdded(Option<String>),
    /// The issue type changed (names; `None` for a type deleted since).
    IssueTypeChanged {
        /// The earlier type.
        from: Option<String>,
        /// The new type.
        to: Option<String>,
    },
    /// The issue type was removed (its name; `None` when the type was deleted since).
    IssueTypeRemoved(Option<String>),
    /// A sub-issue was added (`None` when it is gone or hidden from the viewer).
    SubIssueAdded(Option<Reference>),
    /// A sub-issue was removed.
    SubIssueRemoved(Option<Reference>),
    /// This issue became a sub-issue of a parent.
    ParentIssueAdded(Option<Reference>),
    /// This issue stopped being a sub-issue of a parent.
    ParentIssueRemoved(Option<Reference>),
    /// This issue was marked as blocked by another.
    BlockedByAdded(Option<Reference>),
    /// This issue is no longer blocked by another.
    BlockedByRemoved(Option<Reference>),
    /// This issue was marked as blocking another.
    BlockingAdded(Option<Reference>),
    /// This issue no longer blocks another.
    BlockingRemoved(Option<Reference>),
    /// Deployed, to the named environment when GitHub says which.
    Deployed(Option<String>),
    /// A deployment's environment changed state.
    DeploymentEnvironmentChanged {
        /// The environment, when GitHub says which.
        environment: Option<String>,
        /// The deployment's new state.
        state: DeploymentState,
    },
}

/// A deployment status as GitHub reports it (`DeploymentStatusState`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum DeploymentState {
    /// Deployed.
    Success,
    /// The deployment failed.
    Failure,
    /// The deployment errored.
    Error,
    /// No longer the active deployment.
    Inactive,
    /// Running.
    InProgress,
    /// Waiting to start.
    Pending,
    /// Queued.
    Queued,
    /// Waiting for approval.
    Waiting,
    /// A state GitHub added after this client was written.
    #[serde(other)]
    Other,
}

/// One entry of a conversation's timeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TimelineItem {
    /// A comment.
    Comment(Comment),
    /// A review with its inline comments.
    Review(Review),
    /// A pushed commit.
    Commit(PushedCommit),
    /// Anything else, one line each.
    Event(Event),
}

impl TimelineItem {
    /// When it happened.
    pub fn at(&self) -> DateTime<Utc> {
        match self {
            TimelineItem::Comment(comment) => comment.created_at,
            TimelineItem::Review(review) => review.at,
            TimelineItem::Commit(commit) => commit.committed_at,
            TimelineItem::Event(event) => event.at,
        }
    }
}

/// A timeline item node as GraphQL sends it, tagged by `__typename`. Shared with the issue
/// query (see the module docs); decode a page with [`decode_items`].
#[derive(Deserialize)]
#[serde(tag = "__typename")]
pub(crate) enum WireItem {
    IssueComment(WireComment),
    PullRequestReview(WireReview),
    PullRequestCommit {
        commit: WireCommit,
    },
    HeadRefForcePushedEvent {
        #[serde(flatten)]
        base: WireEventBase,
        #[serde(rename = "beforeCommit")]
        before: Option<WireOid>,
        #[serde(rename = "afterCommit")]
        after: Option<WireOid>,
    },
    LabeledEvent {
        #[serde(flatten)]
        base: WireEventBase,
        label: Label,
    },
    UnlabeledEvent {
        #[serde(flatten)]
        base: WireEventBase,
        label: Label,
    },
    AssignedEvent {
        #[serde(flatten)]
        base: WireEventBase,
        assignee: Option<WireLogin>,
    },
    UnassignedEvent {
        #[serde(flatten)]
        base: WireEventBase,
        assignee: Option<WireLogin>,
    },
    ReviewRequestedEvent {
        #[serde(flatten)]
        base: WireEventBase,
        #[serde(rename = "requestedReviewer")]
        reviewer: Option<WireReviewer>,
    },
    ReviewRequestRemovedEvent {
        #[serde(flatten)]
        base: WireEventBase,
        #[serde(rename = "requestedReviewer")]
        reviewer: Option<WireReviewer>,
    },
    ReviewDismissedEvent {
        #[serde(flatten)]
        base: WireEventBase,
        #[serde(rename = "dismissalMessage")]
        message: Option<String>,
        review: Option<WireDismissedReview>,
    },
    CrossReferencedEvent {
        #[serde(flatten)]
        base: WireEventBase,
        #[serde(rename = "willCloseTarget")]
        will_close: bool,
        source: WireSubject,
    },
    ReferencedEvent {
        #[serde(flatten)]
        base: WireEventBase,
        #[serde(rename = "referencedCommit")]
        commit: Option<WireReferencedCommit>,
        #[serde(rename = "commitRepository")]
        repository: WireRepositoryName,
    },
    ClosedEvent {
        #[serde(flatten)]
        base: WireEventBase,
        #[serde(rename = "stateReason")]
        reason: Option<CloseReason>,
    },
    ReopenedEvent {
        #[serde(flatten)]
        base: WireEventBase,
    },
    MergedEvent {
        #[serde(flatten)]
        base: WireEventBase,
        #[serde(rename = "mergeCommit")]
        commit: Option<WireOid>,
        #[serde(rename = "mergeRefName")]
        into: String,
    },
    ReadyForReviewEvent {
        #[serde(flatten)]
        base: WireEventBase,
    },
    ConvertToDraftEvent {
        #[serde(flatten)]
        base: WireEventBase,
    },
    RenamedTitleEvent {
        #[serde(flatten)]
        base: WireEventBase,
        #[serde(rename = "previousTitle")]
        from: String,
        #[serde(rename = "currentTitle")]
        to: String,
    },
    BaseRefChangedEvent {
        #[serde(flatten)]
        base: WireEventBase,
        #[serde(rename = "previousRefName")]
        from: String,
        #[serde(rename = "currentRefName")]
        to: String,
    },
    HeadRefDeletedEvent {
        #[serde(flatten)]
        base: WireEventBase,
        #[serde(rename = "headRefName")]
        branch: String,
    },
    HeadRefRestoredEvent {
        #[serde(flatten)]
        base: WireEventBase,
    },
    MilestonedEvent {
        #[serde(flatten)]
        base: WireEventBase,
        #[serde(rename = "milestoneTitle")]
        title: String,
    },
    DemilestonedEvent {
        #[serde(flatten)]
        base: WireEventBase,
        #[serde(rename = "milestoneTitle")]
        title: String,
    },
    LockedEvent {
        #[serde(flatten)]
        base: WireEventBase,
        #[serde(rename = "lockReason")]
        reason: Option<LockReason>,
    },
    UnlockedEvent {
        #[serde(flatten)]
        base: WireEventBase,
    },
    AutoMergeEnabledEvent {
        #[serde(flatten)]
        base: WireEventBase,
    },
    AutoMergeDisabledEvent {
        #[serde(flatten)]
        base: WireEventBase,
        reason: Option<String>,
    },
    AddedToMergeQueueEvent {
        #[serde(flatten)]
        base: WireEventBase,
    },
    RemovedFromMergeQueueEvent {
        #[serde(flatten)]
        base: WireEventBase,
        reason: Option<String>,
    },
    AutomaticBaseChangeSucceededEvent {
        #[serde(flatten)]
        base: WireEventBase,
        #[serde(rename = "oldBase")]
        from: String,
        #[serde(rename = "newBase")]
        to: String,
    },
    AutomaticBaseChangeFailedEvent {
        #[serde(flatten)]
        base: WireEventBase,
        #[serde(rename = "oldBase")]
        from: String,
        #[serde(rename = "newBase")]
        to: String,
    },
    ConnectedEvent {
        #[serde(flatten)]
        base: WireEventBase,
        source: WireSubject,
        subject: WireSubject,
    },
    DisconnectedEvent {
        #[serde(flatten)]
        base: WireEventBase,
        source: WireSubject,
        subject: WireSubject,
    },
    MarkedAsDuplicateEvent {
        #[serde(flatten)]
        base: WireEventBase,
        canonical: Option<WireSubject>,
    },
    TransferredEvent {
        #[serde(flatten)]
        base: WireEventBase,
        #[serde(rename = "fromRepository")]
        from: Option<WireRepositoryName>,
    },
    PinnedEvent {
        #[serde(flatten)]
        base: WireEventBase,
    },
    UnpinnedEvent {
        #[serde(flatten)]
        base: WireEventBase,
    },
    IssueTypeAddedEvent {
        #[serde(flatten)]
        base: WireEventBase,
        #[serde(rename = "issueType")]
        kind: Option<WireTypeName>,
    },
    IssueTypeChangedEvent {
        #[serde(flatten)]
        base: WireEventBase,
        #[serde(rename = "prevIssueType")]
        from: Option<WireTypeName>,
        #[serde(rename = "issueType")]
        to: Option<WireTypeName>,
    },
    IssueTypeRemovedEvent {
        #[serde(flatten)]
        base: WireEventBase,
        #[serde(rename = "issueType")]
        kind: Option<WireTypeName>,
    },
    SubIssueAddedEvent {
        #[serde(flatten)]
        base: WireEventBase,
        #[serde(rename = "subIssue")]
        issue: Option<WireSubject>,
    },
    SubIssueRemovedEvent {
        #[serde(flatten)]
        base: WireEventBase,
        #[serde(rename = "subIssue")]
        issue: Option<WireSubject>,
    },
    ParentIssueAddedEvent {
        #[serde(flatten)]
        base: WireEventBase,
        parent: Option<WireSubject>,
    },
    ParentIssueRemovedEvent {
        #[serde(flatten)]
        base: WireEventBase,
        parent: Option<WireSubject>,
    },
    BlockedByAddedEvent {
        #[serde(flatten)]
        base: WireEventBase,
        #[serde(rename = "blockingIssue")]
        issue: Option<WireSubject>,
    },
    BlockedByRemovedEvent {
        #[serde(flatten)]
        base: WireEventBase,
        #[serde(rename = "blockingIssue")]
        issue: Option<WireSubject>,
    },
    BlockingAddedEvent {
        #[serde(flatten)]
        base: WireEventBase,
        #[serde(rename = "blockedIssue")]
        issue: Option<WireSubject>,
    },
    BlockingRemovedEvent {
        #[serde(flatten)]
        base: WireEventBase,
        #[serde(rename = "blockedIssue")]
        issue: Option<WireSubject>,
    },
    DeployedEvent {
        #[serde(flatten)]
        base: WireEventBase,
        deployment: WireDeployment,
    },
    DeploymentEnvironmentChangedEvent {
        #[serde(flatten)]
        base: WireEventBase,
        #[serde(rename = "deploymentStatus")]
        status: WireDeploymentStatus,
    },
    /// A type this client does not render.
    #[serde(other)]
    Unknown,
}

/// The fields every event shares.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WireEventBase {
    actor: Option<Actor>,
    created_at: DateTime<Utc>,
}

#[derive(Deserialize)]
pub(crate) struct WireOid {
    pub(crate) oid: String,
}

#[derive(Deserialize)]
pub(crate) struct WireLogin {
    login: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WireRepositoryName {
    name_with_owner: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WireReferencedCommit {
    oid: String,
    message_headline: String,
}

/// An `IssueType` as events name it.
#[derive(Deserialize)]
pub(crate) struct WireTypeName {
    name: String,
}

#[derive(Deserialize)]
pub(crate) struct WireDeployment {
    environment: Option<String>,
}

/// A `DeploymentStatus`; `state` is aliased to `deploymentState` in the query.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WireDeploymentStatus {
    environment: Option<String>,
    deployment_state: DeploymentState,
}

#[derive(Deserialize)]
pub(crate) struct WireDismissedReview {
    author: Option<WireLogin>,
}

/// A `RequestedReviewer`: a user-like actor (login) or a team (slug and name). Any other
/// member of the union arrives as an empty object and decodes to `None`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WireReviewer {
    /// The union member's type (`User`, `Bot`, `Team`, …).
    #[serde(default, rename = "__typename")]
    typename: Option<String>,
    login: Option<String>,
    #[serde(default)]
    avatar_url: String,
    slug: Option<String>,
    name: Option<String>,
}

impl WireReviewer {
    pub(crate) fn reviewer(self) -> Option<RequestedReviewer> {
        match (self.login, self.slug) {
            (Some(login), _) => Some(RequestedReviewer::User(Actor {
                login,
                avatar_url: self.avatar_url,
                is_bot: self.typename.as_deref() == Some("Bot"),
            })),
            (None, Some(slug)) => Some(RequestedReviewer::Team {
                name: self.name.unwrap_or_else(|| slug.clone()),
                slug,
            }),
            (None, None) => None,
        }
    }
}

/// A `ReferencedSubject` (issue or pull request). The query aliases the two `state` fields
/// (`issueState`, `pullState`) because their enums differ.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WireSubject {
    number: u64,
    title: String,
    url: String,
    issue_state: Option<WireIssueState>,
    state_reason: Option<CloseReason>,
    pull_state: Option<WirePullState>,
    repository: WireRepositoryName,
}

#[derive(Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub(crate) enum WireIssueState {
    Open,
    Closed,
    #[serde(other)]
    Unknown,
}

/// GraphQL's `PullRequestState`.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub(crate) enum WirePullState {
    Open,
    Closed,
    Merged,
    /// A state GitHub added after this client was written.
    #[serde(other)]
    Unknown,
}

impl WirePullState {
    /// The state as the UI knows it; an unknown state reads as closed.
    pub(crate) fn pull_state(self) -> PullState {
        match self {
            WirePullState::Open => PullState::Open,
            WirePullState::Merged => PullState::Merged,
            WirePullState::Closed | WirePullState::Unknown => PullState::Closed,
        }
    }
}

impl WireSubject {
    pub(crate) fn reference(self) -> Reference {
        let (is_pull, state) = match (self.pull_state, self.issue_state) {
            (Some(pull), _) => (
                true,
                match pull.pull_state() {
                    PullState::Open => ReferenceState::Open,
                    PullState::Merged => ReferenceState::Merged,
                    PullState::Closed => ReferenceState::ClosedPull,
                },
            ),
            (None, Some(WireIssueState::Open)) => (false, ReferenceState::Open),
            (None, Some(WireIssueState::Closed | WireIssueState::Unknown) | None) => (
                false,
                ReferenceState::ClosedIssue(
                    self.state_reason
                        .filter(|reason| !matches!(reason, CloseReason::Reopened)),
                ),
            ),
        };
        Reference {
            is_pull,
            number: self.number,
            title: self.title,
            url: self.url,
            state,
            repository: self.repository.name_with_owner,
        }
    }
}

/// A `ReactionGroup`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WireReactionGroup {
    content: Option<WireReactionContent>,
    viewer_has_reacted: bool,
    reactors: WireTotal,
}

/// A reaction content that tolerates values added after this client was written.
#[derive(Deserialize)]
#[serde(untagged)]
pub(crate) enum WireReactionContent {
    Known(ReactionContent),
    Other(#[expect(dead_code, reason = "kept only so an unknown reaction still decodes")] String),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WireTotal {
    pub(crate) total_count: u64,
}

/// The reactions anyone chose, in GitHub's order; groups nobody chose are dropped.
pub(crate) fn reactions(groups: Option<Vec<WireReactionGroup>>) -> Vec<Reaction> {
    groups
        .unwrap_or_default()
        .into_iter()
        .filter_map(|group| match group.content? {
            WireReactionContent::Known(content) if group.reactors.total_count > 0 => {
                Some(Reaction {
                    content,
                    count: group.reactors.total_count,
                    viewer_reacted: group.viewer_has_reacted,
                })
            }
            WireReactionContent::Known(_) | WireReactionContent::Other(_) => None,
        })
        .collect()
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "the wire shape of GitHub's response"
)]
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WireComment {
    id: String,
    full_database_id: Option<WireBigInt>,
    author: Option<Actor>,
    body: String,
    #[serde(default, rename = "bodyHTML")]
    body_html: String,
    created_at: DateTime<Utc>,
    last_edited_at: Option<DateTime<Utc>>,
    url: String,
    is_minimized: bool,
    minimized_reason: Option<String>,
    viewer_can_update: bool,
    viewer_can_react: bool,
    viewer_did_author: bool,
    reaction_groups: Option<Vec<WireReactionGroup>>,
}

/// GraphQL's `BigInt`, which GitHub serialises as a string (and some servers as a number).
#[derive(Deserialize)]
#[serde(untagged)]
pub(crate) enum WireBigInt {
    Text(String),
    Number(u64),
}

impl WireBigInt {
    pub(crate) fn value(&self) -> Option<u64> {
        match self {
            WireBigInt::Text(text) => text.parse().ok(),
            WireBigInt::Number(number) => Some(*number),
        }
    }
}

impl From<WireComment> for Comment {
    fn from(wire: WireComment) -> Comment {
        Comment {
            id: wire.id,
            database_id: wire.full_database_id.as_ref().and_then(WireBigInt::value),
            author: wire.author,
            body: wire.body,
            body_html: wire.body_html,
            created_at: wire.created_at,
            edited: wire.last_edited_at.is_some(),
            url: wire.url,
            minimized: wire
                .is_minimized
                .then(|| wire.minimized_reason.unwrap_or_default().to_lowercase()),
            viewer_can_update: wire.viewer_can_update,
            viewer_can_react: wire.viewer_can_react,
            viewer_did_author: wire.viewer_did_author,
            reactions: reactions(wire.reaction_groups),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WireReview {
    id: String,
    author: Option<Actor>,
    state: ReviewState,
    body: String,
    #[serde(default, rename = "bodyHTML")]
    body_html: String,
    created_at: DateTime<Utc>,
    submitted_at: Option<DateTime<Utc>>,
    url: String,
    review_commit: Option<WireOid>,
    reaction_groups: Option<Vec<WireReactionGroup>>,
    comments: WireReviewComments,
}

/// A review's `comments` connection page: the first page in the timeline, later pages from
/// `review_comments.graphql`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WireReviewComments {
    pub(crate) total_count: u64,
    pub(crate) nodes: Vec<Option<WireReviewComment>>,
}

impl WireReviewComments {
    /// The page's comments, null nodes skipped.
    pub(crate) fn comments(self) -> impl Iterator<Item = ReviewComment> {
        self.nodes.into_iter().flatten().map(ReviewComment::from)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WireReviewComment {
    id: String,
    author: Option<Actor>,
    body: String,
    #[serde(default, rename = "bodyHTML")]
    body_html: String,
    created_at: DateTime<Utc>,
    path: String,
    line: Option<u64>,
    original_line: Option<u64>,
    start_line: Option<u64>,
    original_start_line: Option<u64>,
    diff_hunk: String,
    outdated: bool,
    url: String,
    reply_to: Option<serde_json::Value>,
}

impl From<WireReview> for Review {
    fn from(wire: WireReview) -> Review {
        Review {
            id: wire.id,
            author: wire.author,
            state: wire.state,
            body: wire.body,
            body_html: wire.body_html,
            at: wire.submitted_at.unwrap_or(wire.created_at),
            url: wire.url,
            commit: wire.review_commit.map(|commit| commit.oid),
            reactions: reactions(wire.reaction_groups),
            comment_count: wire.comments.total_count,
            comments: wire.comments.comments().collect(),
        }
    }
}

impl From<WireReviewComment> for ReviewComment {
    fn from(comment: WireReviewComment) -> ReviewComment {
        ReviewComment {
            id: comment.id,
            author: comment.author,
            body: comment.body,
            body_html: comment.body_html,
            created_at: comment.created_at,
            path: comment.path,
            line: comment.line,
            original_line: comment.original_line,
            start_line: comment.start_line,
            original_start_line: comment.original_start_line,
            diff_hunk: comment.diff_hunk,
            outdated: comment.outdated,
            url: comment.url,
            is_reply: comment.reply_to.is_some_and(|reply| !reply.is_null()),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WireCommit {
    oid: String,
    message_headline: String,
    committed_date: DateTime<Utc>,
    author: Option<WireGitActor>,
    status_check_rollup: Option<WireRollup>,
    // Asked for by `PullCommits` only.
    additions: Option<u64>,
    deletions: Option<u64>,
    changed_files_if_available: Option<u64>,
}

#[derive(Deserialize)]
pub(crate) struct WireGitActor {
    name: Option<String>,
    user: Option<Actor>,
}

#[derive(Deserialize)]
pub(crate) struct WireRollup {
    state: WireStatusState,
}

/// GraphQL's `StatusState`.
#[derive(Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub(crate) enum WireStatusState {
    Expected,
    Pending,
    Success,
    Failure,
    Error,
    #[serde(other)]
    Unknown,
}

impl WireStatusState {
    pub(crate) fn rollup(self) -> Option<RollupState> {
        match self {
            WireStatusState::Expected | WireStatusState::Pending => Some(RollupState::Pending),
            WireStatusState::Success => Some(RollupState::Success),
            WireStatusState::Failure | WireStatusState::Error => Some(RollupState::Failure),
            WireStatusState::Unknown => None,
        }
    }
}

impl WireRollup {
    pub(crate) fn rollup(self) -> Option<RollupState> {
        self.state.rollup()
    }
}

impl From<WireCommit> for PushedCommit {
    fn from(wire: WireCommit) -> PushedCommit {
        let (author_name, author) = wire
            .author
            .map_or((None, None), |author| (author.name, author.user));
        PushedCommit {
            oid: wire.oid,
            headline: wire.message_headline,
            committed_at: wire.committed_date,
            author_name,
            author,
            checks: wire.status_check_rollup.and_then(WireRollup::rollup),
            diffstat: DiffStat::from_wire(
                wire.additions,
                wire.deletions,
                wire.changed_files_if_available,
            ),
        }
    }
}

impl WireItem {
    /// The item as the views know it; `None` for types this client does not render.
    fn item(self) -> Option<TimelineItem> {
        let event = |base: WireEventBase, kind: EventKind| {
            Some(TimelineItem::Event(Event {
                actor: base.actor,
                at: base.created_at,
                kind,
            }))
        };
        let login = |assignee: Option<WireLogin>| {
            assignee.map_or_else(|| "ghost".to_owned(), |assignee| assignee.login)
        };
        match self {
            WireItem::IssueComment(comment) => Some(TimelineItem::Comment(comment.into())),
            WireItem::PullRequestReview(review) => Some(TimelineItem::Review(review.into())),
            WireItem::PullRequestCommit { commit } => Some(TimelineItem::Commit(commit.into())),
            WireItem::HeadRefForcePushedEvent {
                base,
                before,
                after,
            } => event(
                base,
                EventKind::ForcePushed {
                    before: before.map(|commit| commit.oid),
                    after: after.map(|commit| commit.oid),
                },
            ),
            WireItem::LabeledEvent { base, label } => event(base, EventKind::Labeled(label)),
            WireItem::UnlabeledEvent { base, label } => event(base, EventKind::Unlabeled(label)),
            WireItem::AssignedEvent { base, assignee } => {
                event(base, EventKind::Assigned(login(assignee)))
            }
            WireItem::UnassignedEvent { base, assignee } => {
                event(base, EventKind::Unassigned(login(assignee)))
            }
            WireItem::ReviewRequestedEvent { base, reviewer } => event(
                base,
                EventKind::ReviewRequested(reviewer.and_then(WireReviewer::reviewer)),
            ),
            WireItem::ReviewRequestRemovedEvent { base, reviewer } => event(
                base,
                EventKind::ReviewRequestRemoved(reviewer.and_then(WireReviewer::reviewer)),
            ),
            WireItem::ReviewDismissedEvent {
                base,
                message,
                review,
            } => event(
                base,
                EventKind::ReviewDismissed {
                    reviewer: review.and_then(|review| review.author).map(|a| a.login),
                    message: message.filter(|message| !message.trim().is_empty()),
                },
            ),
            WireItem::CrossReferencedEvent {
                base,
                will_close,
                source,
            } => event(
                base,
                EventKind::CrossReferenced {
                    source: source.reference(),
                    will_close,
                },
            ),
            WireItem::ReferencedEvent {
                base,
                commit,
                repository,
            } => {
                // A reference by a commit the token cannot see carries no commit; it says
                // nothing the reader can follow, so it is left out.
                let commit = commit?;
                event(
                    base,
                    EventKind::ReferencedByCommit {
                        oid: commit.oid,
                        headline: commit.message_headline,
                        repository: repository.name_with_owner,
                    },
                )
            }
            WireItem::ClosedEvent { base, reason } => event(
                base,
                EventKind::Closed(reason.filter(|reason| !matches!(reason, CloseReason::Reopened))),
            ),
            WireItem::ReopenedEvent { base } => event(base, EventKind::Reopened),
            WireItem::MergedEvent { base, commit, into } => event(
                base,
                EventKind::Merged {
                    oid: commit.map(|commit| commit.oid),
                    into,
                },
            ),
            WireItem::ReadyForReviewEvent { base } => event(base, EventKind::ReadyForReview),
            WireItem::ConvertToDraftEvent { base } => event(base, EventKind::ConvertedToDraft),
            WireItem::RenamedTitleEvent { base, from, to } => {
                event(base, EventKind::Renamed { from, to })
            }
            WireItem::BaseRefChangedEvent { base, from, to } => {
                event(base, EventKind::BaseChanged { from, to })
            }
            WireItem::HeadRefDeletedEvent { base, branch } => {
                event(base, EventKind::HeadRefDeleted(branch))
            }
            WireItem::HeadRefRestoredEvent { base } => event(base, EventKind::HeadRefRestored),
            WireItem::MilestonedEvent { base, title } => event(base, EventKind::Milestoned(title)),
            WireItem::DemilestonedEvent { base, title } => {
                event(base, EventKind::Demilestoned(title))
            }
            WireItem::LockedEvent { base, reason } => event(base, EventKind::Locked(reason)),
            WireItem::UnlockedEvent { base } => event(base, EventKind::Unlocked),
            WireItem::AutoMergeEnabledEvent { base } => event(base, EventKind::AutoMergeEnabled),
            WireItem::AutoMergeDisabledEvent { base, reason } => {
                event(base, EventKind::AutoMergeDisabled(reason))
            }
            WireItem::AddedToMergeQueueEvent { base } => event(base, EventKind::AddedToMergeQueue),
            WireItem::RemovedFromMergeQueueEvent { base, reason } => {
                event(base, EventKind::RemovedFromMergeQueue(reason))
            }
            WireItem::AutomaticBaseChangeSucceededEvent { base, from, to } => event(
                base,
                EventKind::AutomaticBaseChange {
                    from,
                    to,
                    succeeded: true,
                },
            ),
            WireItem::AutomaticBaseChangeFailedEvent { base, from, to } => event(
                base,
                EventKind::AutomaticBaseChange {
                    from,
                    to,
                    succeeded: false,
                },
            ),
            WireItem::ConnectedEvent {
                base,
                source,
                subject,
            } => event(
                base,
                EventKind::Connected {
                    source: source.reference(),
                    subject: subject.reference(),
                },
            ),
            WireItem::DisconnectedEvent {
                base,
                source,
                subject,
            } => event(
                base,
                EventKind::Disconnected {
                    source: source.reference(),
                    subject: subject.reference(),
                },
            ),
            WireItem::MarkedAsDuplicateEvent { base, canonical } => event(
                base,
                EventKind::MarkedAsDuplicate(canonical.map(WireSubject::reference)),
            ),
            WireItem::TransferredEvent { base, from } => event(
                base,
                EventKind::Transferred(from.map(|repository| repository.name_with_owner)),
            ),
            WireItem::PinnedEvent { base } => event(base, EventKind::Pinned),
            WireItem::UnpinnedEvent { base } => event(base, EventKind::Unpinned),
            WireItem::IssueTypeAddedEvent { base, kind } => {
                event(base, EventKind::IssueTypeAdded(kind.map(|kind| kind.name)))
            }
            WireItem::IssueTypeChangedEvent { base, from, to } => event(
                base,
                EventKind::IssueTypeChanged {
                    from: from.map(|kind| kind.name),
                    to: to.map(|kind| kind.name),
                },
            ),
            WireItem::IssueTypeRemovedEvent { base, kind } => event(
                base,
                EventKind::IssueTypeRemoved(kind.map(|kind| kind.name)),
            ),
            WireItem::SubIssueAddedEvent { base, issue } => event(
                base,
                EventKind::SubIssueAdded(issue.map(WireSubject::reference)),
            ),
            WireItem::SubIssueRemovedEvent { base, issue } => event(
                base,
                EventKind::SubIssueRemoved(issue.map(WireSubject::reference)),
            ),
            WireItem::ParentIssueAddedEvent { base, parent } => event(
                base,
                EventKind::ParentIssueAdded(parent.map(WireSubject::reference)),
            ),
            WireItem::ParentIssueRemovedEvent { base, parent } => event(
                base,
                EventKind::ParentIssueRemoved(parent.map(WireSubject::reference)),
            ),
            WireItem::BlockedByAddedEvent { base, issue } => event(
                base,
                EventKind::BlockedByAdded(issue.map(WireSubject::reference)),
            ),
            WireItem::BlockedByRemovedEvent { base, issue } => event(
                base,
                EventKind::BlockedByRemoved(issue.map(WireSubject::reference)),
            ),
            WireItem::BlockingAddedEvent { base, issue } => event(
                base,
                EventKind::BlockingAdded(issue.map(WireSubject::reference)),
            ),
            WireItem::BlockingRemovedEvent { base, issue } => event(
                base,
                EventKind::BlockingRemoved(issue.map(WireSubject::reference)),
            ),
            WireItem::DeployedEvent { base, deployment } => {
                event(base, EventKind::Deployed(deployment.environment))
            }
            WireItem::DeploymentEnvironmentChangedEvent { base, status } => event(
                base,
                EventKind::DeploymentEnvironmentChanged {
                    environment: status.environment,
                    state: status.deployment_state,
                },
            ),
            WireItem::Unknown => None,
        }
    }
}

/// Decodes one page of timeline nodes, skipping null nodes and types this client does not
/// render.
pub(crate) fn decode_items(nodes: Vec<Option<WireItem>>) -> Vec<TimelineItem> {
    nodes
        .into_iter()
        .flatten()
        .filter_map(WireItem::item)
        .collect()
}

/// A `timelineItems` connection page.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WireTimeline {
    pub(crate) total_count: u64,
    pub(crate) page_info: WirePageInfo,
    pub(crate) nodes: Vec<Option<WireItem>>,
}

/// A GraphQL connection's `pageInfo`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WirePageInfo {
    pub(crate) end_cursor: Option<String>,
    pub(crate) has_next_page: bool,
}

impl WirePageInfo {
    /// The cursor of the next page, when there is one.
    pub(crate) fn next(self) -> Option<String> {
        self.end_cursor.filter(|_| self.has_next_page)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_actor_is_a_bot_only_when_github_says_so() {
        let actor = |json: serde_json::Value| serde_json::from_value::<Actor>(json).unwrap();
        // GraphQL names the type; REST calls it `type`.
        assert!(actor(serde_json::json!({ "__typename": "Bot", "login": "coderabbitai" })).is_bot);
        assert!(actor(serde_json::json!({ "type": "Bot", "login": "dependabot[bot]" })).is_bot);
        assert!(!actor(serde_json::json!({ "__typename": "User", "login": "monalisa" })).is_bot);
        assert!(!actor(serde_json::json!({ "type": "Organization", "login": "octo" })).is_bot);
        assert!(
            !actor(serde_json::json!({ "login": "hubot" })).is_bot,
            "unsaid is a person"
        );
        let reviewer: WireReviewer = serde_json::from_value(
            serde_json::json!({ "__typename": "Bot", "login": "copilot", "avatarUrl": "" }),
        )
        .unwrap();
        assert!(matches!(
            reviewer.reviewer(),
            Some(RequestedReviewer::User(Actor { is_bot: true, .. }))
        ));
    }

    fn decode(json: serde_json::Value) -> Vec<TimelineItem> {
        let nodes: Vec<Option<WireItem>> = serde_json::from_value(json).unwrap();
        decode_items(nodes)
    }

    #[test]
    fn unknown_types_and_null_nodes_are_skipped() {
        let items = decode(serde_json::json!([
            null,
            { "__typename": "AddedToProjectV2Event", "createdAt": "2026-12-01T10:00:00Z" },
            {
                "__typename": "ReopenedEvent",
                "actor": null,
                "createdAt": "2026-12-01T10:00:00Z"
            }
        ]));
        assert_eq!(items.len(), 1);
        let TimelineItem::Event(event) = &items[0] else {
            panic!("expected an event, got {items:?}");
        };
        assert_eq!(event.kind, EventKind::Reopened);
        assert_eq!(event.actor, None);
    }

    #[test]
    fn reactions_nobody_chose_or_unknown_ones_are_dropped() {
        let groups: Vec<WireReactionGroup> = serde_json::from_value(serde_json::json!([
            { "content": "THUMBS_UP", "viewerHasReacted": true, "reactors": { "totalCount": 3 } },
            { "content": "HEART", "viewerHasReacted": false, "reactors": { "totalCount": 0 } },
            { "content": "SOMETHING_NEW", "viewerHasReacted": false, "reactors": { "totalCount": 9 } }
        ]))
        .unwrap();
        assert_eq!(
            reactions(Some(groups)),
            vec![Reaction {
                content: ReactionContent::ThumbsUp,
                count: 3,
                viewer_reacted: true,
            }]
        );
    }

    #[test]
    fn team_and_user_reviewers_decode_and_others_are_none() {
        let reviewer = |json| {
            serde_json::from_value::<WireReviewer>(json)
                .unwrap()
                .reviewer()
        };
        assert_eq!(
            reviewer(serde_json::json!({ "slug": "core", "name": "Core" })),
            Some(RequestedReviewer::Team {
                slug: "core".to_owned(),
                name: "Core".to_owned(),
            })
        );
        assert_eq!(
            reviewer(serde_json::json!({ "login": "hubot", "avatarUrl": "a" }))
                .map(|reviewer| reviewer.display_name().to_owned()),
            Some("hubot".to_owned())
        );
        assert_eq!(reviewer(serde_json::json!({})), None);
    }

    #[test]
    fn cross_references_carry_the_subject_state() {
        let subject = |json| {
            serde_json::from_value::<WireSubject>(json)
                .unwrap()
                .reference()
                .state
        };
        let base = |extra: serde_json::Value| {
            let mut json = serde_json::json!({
                "number": 4,
                "title": "t",
                "url": "u",
                "repository": { "nameWithOwner": "o/r" }
            });
            json.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            json
        };
        assert_eq!(
            subject(base(serde_json::json!({ "pullState": "MERGED" }))),
            ReferenceState::Merged
        );
        assert_eq!(
            subject(base(
                serde_json::json!({ "issueState": "CLOSED", "stateReason": "NOT_PLANNED" })
            )),
            ReferenceState::ClosedIssue(Some(CloseReason::NotPlanned))
        );
        assert_eq!(
            subject(base(
                serde_json::json!({ "issueState": "OPEN", "stateReason": "REOPENED" })
            )),
            ReferenceState::Open
        );
    }

    #[test]
    fn graphql_names_round_trip_through_serde() {
        for content in ReactionContent::ALL {
            let decoded: ReactionContent =
                serde_json::from_value(serde_json::Value::from(content.graphql_name())).unwrap();
            assert_eq!(decoded, content);
        }
    }
}
