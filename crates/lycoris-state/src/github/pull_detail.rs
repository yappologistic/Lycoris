//! A pull request's detail as GitHub scopes: the conversation
//! ([`PullDetailScope`], header, sidebar and timeline in one cached value) and the Commits
//! tab ([`PullCommitsScope`]), with every change the detail makes as a [`PullChange`] that
//! shows at once and is sent through [`GitHubWrites`](crate::GitHubWrites).
//!
//! # Revalidation
//!
//! The conversation is read with GraphQL (no ETags), gated by a conditional REST probe of
//! `GET /repos/{owner}/{repo}/pulls/{number}`, whose ETag changes with the pull request
//! (title, state, head, comment counts): an unchanged pull request costs a free 304. It
//! revalidates on open, on focus and every [`DETAIL_POLL`] while shown, and an answer
//! younger than [`DETAIL_POLL`] is good enough on show and focus. The commits are read when
//! the Commits tab shows and on F5, never polled.
//!
//! # Cache
//!
//! The conversation is cached in the `details` table under [`PullDetailScope::detail_key`]
//! as GraphQL's raw answer, so the model can change without a migration; a body this build
//! cannot read is ignored (the next fetch replaces it). Commits are not cached.
//!
//! # Writes
//!
//! [`submit`] turns a [`PullChange`] into its documented request ([`PullChange::request`])
//! and an optimistic edit ([`PullChange::apply`]) on the shown value; a refusal rolls the
//! edit back and comes back as the task's [`WriteError`] for the inline message. Edits are
//! idempotent, as [`ScopeSync::write`] requires. A task-list checkbox goes through
//! [`toggle_task`], which first reads the body GitHub has now (see `task_toggle`), so an edit
//! made on GitHub meanwhile is never undone.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use bytes::Bytes;
use chrono::{DateTime, Utc};
use futures::future::BoxFuture;
use gpui::{App, Context, Entity, Task};
use lycoris_git::RemoteRepo;
use lycoris_github::{
    Actor, ApiError, AutoMerge, BodyOf, Client, Comment, CommentNodeId, Conversation, Fetched,
    FromBody, HideReason, Label, MergeMessage, MergeMethod, MergeRequest, MergeStateStatus,
    Milestone, PullDetail, PullNodeId, PullStack, PullState, PullStateChange, PullUpdate,
    PushedCommit, Reaction, ReactionContent, RepoRef, RequestedReviewer, ReviewNodeId, ReviewState,
    Reviewer, ReviewerState, Subscription, TimelineItem, WriteRequest,
};
use lycoris_store::{AccountKey, CacheDb, CachedDetail, StoreError};

use crate::github::scope::{
    FetchContext, GitHubScope, Partial, ProbeRequest, ScopeAnswer, ScopeSync,
};
use crate::github::task_toggle::{TaskToggle, current_toggle};
use crate::github::writes::{NewWrite, WriteError};

/// How often a shown pull request revalidates, and how long an answer stays fresh enough
/// on show and focus.
pub const DETAIL_POLL: Duration = Duration::from_secs(60);

/// The prefix of the node id of a comment that is still being posted
/// ([`is_pending_comment`]).
const PENDING_PREFIX: &str = "pending:";

/// Numbers the comments posted this run, so each optimistic one has its own id.
static NEXT_PENDING: AtomicU64 = AtomicU64::new(1);

/// Whether `comment` is one the viewer just posted and GitHub has not confirmed yet.
pub fn is_pending_comment(comment: &Comment) -> bool {
    comment.id.starts_with(PENDING_PREFIX)
}

/// A pull request's conversation with the raw answer it was decoded from (kept for the
/// cache).
#[derive(Debug, Clone)]
pub struct PullConversation {
    /// The decoded conversation; optimistic edits change this.
    pub conversation: Conversation,
    body: Bytes,
}

impl PullConversation {
    /// The pull request's header, description and sidebar.
    pub fn pull(&self) -> &PullDetail {
        &self.conversation.pull
    }
}

/// The detail of pull request `number` in `repo` (any repository, added or not).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PullDetailScope {
    /// The repository: host, owner and name.
    pub repo: RemoteRepo,
    /// The pull request's number.
    pub number: u64,
}

impl PullDetailScope {
    /// The scope of pull request `number` of `repo`.
    pub fn new(repo: RemoteRepo, number: u64) -> PullDetailScope {
        PullDetailScope { repo, number }
    }

    /// `owner/name` for the client.
    pub fn repo_ref(&self) -> RepoRef {
        RepoRef::new(&self.repo.owner, &self.repo.name)
    }

    /// The row key in the `details` table: `pull:<host>/<owner>/<name>#<number>`.
    pub fn detail_key(&self) -> String {
        format!(
            "pull:{}/{}/{}#{}",
            self.repo.host, self.repo.owner, self.repo.name, self.number
        )
    }
}

impl GitHubScope for PullDetailScope {
    type Value = PullConversation;

    fn host(&self) -> &str {
        &self.repo.host
    }

    fn key(&self) -> String {
        format!(
            "repos/{}/{}/pulls/{}#conversation",
            self.repo.owner, self.repo.name, self.number
        )
    }

    fn read_cache(&self, cache: &CacheDb) -> Result<Option<PullConversation>, StoreError> {
        let Some(row) = cache.detail(&self.detail_key())? else {
            return Ok(None);
        };
        match Conversation::from_body(&row.body) {
            Ok(conversation) => Ok(Some(PullConversation {
                conversation,
                body: row.body.into(),
            })),
            Err(error) => {
                tracing::warn!(%error, "ignoring a cached pull request this build cannot read");
                Ok(None)
            }
        }
    }

    fn write_cache(&self, cache: &CacheDb, value: &PullConversation) -> Result<(), StoreError> {
        let pull = value.pull();
        cache.put_detail(&CachedDetail {
            scope: self.detail_key(),
            host: self.repo.host.clone(),
            closed: pull.state != PullState::Open,
            updated_at: pull.updated_at,
            synced_at: Utc::now(),
            body: value.body.to_vec(),
        })
    }

    fn probe(&self) -> Option<ProbeRequest> {
        let number = self.number.to_string();
        Some(ProbeRequest::new(
            &["repos", &self.repo.owner, &self.repo.name, "pulls", &number],
            &[],
        ))
    }

    /// The probe is the pull request's own resource, which a change to another layer of its
    /// stack leaves as it was. The detail shows every layer, and the merge box says what lands
    /// and whether a layer above keeps the branch, also once this one is merged or closed: so
    /// while other layers are open the detail is read every time.
    fn probe_covers(&self, value: &PullConversation) -> bool {
        value
            .pull()
            .stack
            .as_ref()
            .is_none_or(PullStack::is_last_open)
    }

    fn fetch(
        &self,
        client: Client,
        context: FetchContext,
    ) -> BoxFuture<'static, Result<ScopeAnswer<PullConversation>, ApiError>> {
        self.fetch_progressive(client, context, Partial::discard())
    }

    /// The conversation, with the header and first timeline page handed to `partial` while
    /// later pages and inline comments load (`Client::pull_conversation_progressive`). A
    /// partial conversation has no cache body: it is never stored.
    fn fetch_progressive(
        &self,
        client: Client,
        _context: FetchContext,
        partial: Partial<PullConversation>,
    ) -> BoxFuture<'static, Result<ScopeAnswer<PullConversation>, ApiError>> {
        let repo = self.repo_ref();
        let number = self.number;
        Box::pin(async move {
            let shown = |conversation| {
                partial.send(PullConversation {
                    conversation,
                    body: Bytes::new(),
                });
            };
            match client
                .pull_conversation_progressive(&repo, number, shown)
                .await?
            {
                Fetched::Fresh { value, body, .. } => Ok(ScopeAnswer::fresh(PullConversation {
                    conversation: value,
                    body,
                })),
                Fetched::NotModified => Ok(ScopeAnswer::NotModified),
            }
        })
    }

    fn next_poll(&self, _value: Option<&PullConversation>) -> Option<Duration> {
        Some(DETAIL_POLL)
    }

    fn fresh_for(&self) -> Duration {
        DETAIL_POLL
    }
}

/// The commits of pull request `number` in `repo`, for the Commits tab.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PullCommitsScope {
    /// The repository: host, owner and name.
    pub repo: RemoteRepo,
    /// The pull request's number.
    pub number: u64,
}

impl GitHubScope for PullCommitsScope {
    type Value = Vec<PushedCommit>;

    fn host(&self) -> &str {
        &self.repo.host
    }

    fn key(&self) -> String {
        format!(
            "repos/{}/{}/pulls/{}#commits",
            self.repo.owner, self.repo.name, self.number
        )
    }

    fn read_cache(&self, _cache: &CacheDb) -> Result<Option<Vec<PushedCommit>>, StoreError> {
        Ok(None)
    }

    fn write_cache(&self, _cache: &CacheDb, _value: &Vec<PushedCommit>) -> Result<(), StoreError> {
        Ok(())
    }

    fn fetch(
        &self,
        client: Client,
        _context: FetchContext,
    ) -> BoxFuture<'static, Result<ScopeAnswer<Vec<PushedCommit>>, ApiError>> {
        let repo = RepoRef::new(&self.repo.owner, &self.repo.name);
        let number = self.number;
        Box::pin(async move {
            let commits = client.pull_commits(&repo, number).await?;
            Ok(ScopeAnswer::fresh(commits))
        })
    }

    fn next_poll(&self, _value: Option<&Vec<PushedCommit>>) -> Option<Duration> {
        None
    }

    fn fresh_for(&self) -> Duration {
        DETAIL_POLL
    }
}

/// A change the detail makes to a pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PullChange {
    /// Post a comment. `author` and `at` draw it until GitHub confirms.
    Comment {
        /// The Markdown body.
        body: String,
        /// The viewer, as the pending comment shows them.
        author: Actor,
        /// When it was written.
        at: DateTime<Utc>,
    },
    /// Replace the description (also how a task-list checkbox toggles).
    Body(String),
    /// Replace a comment's body.
    EditComment {
        /// The comment's REST id.
        id: u64,
        /// The new body.
        body: String,
    },
    /// Delete a comment (the viewer's own, or any as a maintainer): it leaves the
    /// conversation at once and comes back if GitHub refuses.
    DeleteComment {
        /// The comment's REST id.
        id: u64,
    },
    /// Hide a comment as `reason` (`minimizeComment`): it collapses at once.
    HideComment {
        /// The comment's node id.
        node: String,
        /// Why.
        reason: HideReason,
    },
    /// Add (`add`) or remove the viewer's reaction on the description, a comment or a
    /// review, named by node id.
    React {
        /// The node id of what is reacted to.
        subject: String,
        /// Which reaction.
        content: ReactionContent,
        /// Add or remove.
        add: bool,
    },
    /// A new title.
    Title(String),
    /// A new base branch.
    Base(String),
    /// Close or reopen.
    State(PullStateChange),
    /// Add labels.
    AddLabels(Vec<Label>),
    /// Remove a label.
    RemoveLabel(Label),
    /// Assign people.
    AddAssignees(Vec<Actor>),
    /// Unassign someone.
    RemoveAssignee(Actor),
    /// Ask people to review.
    RequestReviewers(Vec<Actor>),
    /// Ask a team to review.
    RequestTeamReview {
        /// The team's slug, which the request takes.
        slug: String,
        /// Its display name, shown until GitHub answers.
        name: String,
    },
    /// Ask someone who already reviewed to review again; offer it for the reviewers
    /// [`Reviewer::can_re_request`] accepts.
    ReRequestReview(Actor),
    /// Dismiss a submitted approval or change request, with the message GitHub requires;
    /// offer it to someone with write access. The review shows as dismissed at once.
    DismissReview {
        /// The review's node id.
        review: ReviewNodeId,
        /// Why, shown in the review's place.
        message: String,
    },
    /// Withdraw a review request.
    RemoveReviewer(RequestedReviewer),
    /// Set or clear the milestone.
    Milestone(Option<Milestone>),
    /// Convert to a draft (`true`) or mark ready for review.
    Draft(bool),
    /// Subscribe or unsubscribe.
    Subscription(Subscription),
    /// Merge, or add to the merge queue (`merge-async`). Nothing changes on the value until
    /// GitHub has merged: the merge box draws "Merging…" itself, and the write's answer
    /// ([`MergeAsync`](lycoris_github::MergeAsync)) says whether to follow it with a
    /// [`MergeJob`](crate::MergeJob).
    Merge(MergeRequest),
    /// Turn auto-merge on with `method` (and the commit message of a merge or squash), for
    /// the head the viewer saw.
    EnableAutoMerge {
        /// The method it will merge with.
        method: MergeMethod,
        /// The commit message; `None` keeps GitHub's.
        message: Option<MergeMessage>,
        /// Who turns it on, as the merge box shows until GitHub confirms.
        by: String,
    },
    /// Turn auto-merge off.
    DisableAutoMerge,
    /// Bring the head up to date with the base, by a rebase when `rebase`, for the head the
    /// viewer saw. GitHub recomputes the merge state after it.
    UpdateBranch {
        /// Rebase instead of a merge commit.
        rebase: bool,
    },
    /// Delete the head branch of a merged or closed pull request.
    DeleteBranch,
    /// Restore the deleted head branch at the pull request's head commit.
    RestoreBranch,
    /// Let the base's maintainers push to the head branch, or not (a fork's pull request,
    /// by its author).
    MaintainerEdits(bool),
    /// Open a pull request that reverts this merged one, on a branch GitHub makes
    /// (`revertPullRequest`). Nothing changes on this value; the answer names the new pull
    /// request ([`reverted_pull_number`](lycoris_github::reverted_pull_number)).
    Revert,
    /// Take the pull requests that have not landed out of stack `stack`, this one among them.
    /// They stay open on their branches; queued ones stay in the stack.
    Unstack {
        /// The stack's number in the repository.
        stack: u64,
    },
}

impl PullChange {
    /// The write that makes this change on GitHub.
    pub fn request(&self, repo: &RepoRef, pull: &PullDetail) -> WriteRequest {
        let number = pull.number;
        let update = |update: PullUpdate| WriteRequest::update_pull(repo, number, &update);
        match self {
            PullChange::Comment { body, .. } => WriteRequest::add_comment(repo, number, body),
            PullChange::Body(body) => update(PullUpdate {
                body: Some(body.clone()),
                ..PullUpdate::default()
            }),
            PullChange::EditComment { id, body } => WriteRequest::edit_comment(repo, *id, body),
            PullChange::DeleteComment { id } => WriteRequest::delete_comment(repo, *id),
            PullChange::HideComment { node, reason } => {
                WriteRequest::hide_comment(&CommentNodeId::new(node.as_str()), *reason)
            }
            PullChange::React {
                subject,
                content,
                add: true,
            } => WriteRequest::add_reaction(subject, *content),
            PullChange::React {
                subject,
                content,
                add: false,
            } => WriteRequest::remove_reaction(subject, *content),
            PullChange::Title(title) => update(PullUpdate {
                title: Some(title.clone()),
                ..PullUpdate::default()
            }),
            PullChange::Base(base) => update(PullUpdate {
                base: Some(base.clone()),
                ..PullUpdate::default()
            }),
            PullChange::State(state) => update(PullUpdate {
                state: Some(*state),
                ..PullUpdate::default()
            }),
            PullChange::AddLabels(labels) => WriteRequest::add_labels(
                repo,
                number,
                &labels
                    .iter()
                    .map(|label| label.name.clone())
                    .collect::<Vec<_>>(),
            ),
            PullChange::RemoveLabel(label) => WriteRequest::remove_label(repo, number, &label.name),
            PullChange::AddAssignees(people) => {
                WriteRequest::add_assignees(repo, number, &logins(people))
            }
            PullChange::RemoveAssignee(person) => {
                WriteRequest::remove_assignees(repo, number, std::slice::from_ref(&person.login))
            }
            PullChange::RequestReviewers(people) => {
                WriteRequest::request_reviewers(repo, number, &logins(people))
            }
            PullChange::RequestTeamReview { slug, .. } => {
                WriteRequest::request_team_review(repo, number, slug)
            }
            PullChange::ReRequestReview(person) => {
                WriteRequest::re_request_review(repo, number, &person.login)
            }
            PullChange::DismissReview { review, message } => {
                WriteRequest::dismiss_review(review, message)
            }
            PullChange::RemoveReviewer(RequestedReviewer::User(person)) => {
                WriteRequest::remove_reviewers(
                    repo,
                    number,
                    std::slice::from_ref(&person.login),
                    &[],
                )
            }
            PullChange::RemoveReviewer(RequestedReviewer::Team { slug, .. }) => {
                WriteRequest::remove_reviewers(repo, number, &[], std::slice::from_ref(slug))
            }
            PullChange::Milestone(milestone) => WriteRequest::set_milestone(
                repo,
                number,
                milestone.as_ref().map(|milestone| milestone.number),
            ),
            PullChange::Draft(true) => WriteRequest::convert_to_draft(&pull.id),
            PullChange::Draft(false) => WriteRequest::mark_ready_for_review(&pull.id),
            PullChange::Subscription(state) => WriteRequest::set_subscription(&pull.id, *state),
            PullChange::Merge(merge) => WriteRequest::merge_async(repo, number, merge),
            PullChange::EnableAutoMerge {
                method, message, ..
            } => WriteRequest::enable_auto_merge(
                &PullNodeId::new(pull.id.as_str()),
                *method,
                &pull.head.sha,
                message.as_ref(),
            ),
            PullChange::DisableAutoMerge => {
                WriteRequest::disable_auto_merge(&PullNodeId::new(pull.id.as_str()))
            }
            PullChange::UpdateBranch { rebase } => WriteRequest::update_pull_branch(
                &PullNodeId::new(pull.id.as_str()),
                &pull.head.sha,
                *rebase,
            ),
            PullChange::DeleteBranch => {
                WriteRequest::delete_branch(head_repo(repo, pull), &pull.head.branch)
            }
            PullChange::RestoreBranch => WriteRequest::restore_branch(
                head_repo(repo, pull),
                &pull.head.branch,
                &pull.head.sha,
            ),
            PullChange::Revert => WriteRequest::revert_pull_request(&pull.id),
            PullChange::Unstack { stack } => WriteRequest::unstack(repo, *stack),
            PullChange::MaintainerEdits(allowed) => update(PullUpdate {
                maintainer_can_modify: Some(*allowed),
                ..PullUpdate::default()
            }),
        }
    }

    /// What the change does, in plain words, for the list of pending writes.
    pub fn label(&self, number: u64) -> String {
        let what = match self {
            PullChange::Comment { .. } => "Comment on",
            PullChange::Body(_) => "Edit the description of",
            PullChange::EditComment { .. } => "Edit a comment on",
            PullChange::DeleteComment { .. } => "Delete a comment on",
            PullChange::HideComment { .. } => "Hide a comment on",
            PullChange::React { add: true, .. } => "React on",
            PullChange::React { add: false, .. } => "Remove a reaction on",
            PullChange::Title(_) => "Rename",
            PullChange::Base(_) => "Change the base of",
            PullChange::State(PullStateChange::Closed) => "Close",
            PullChange::State(PullStateChange::Open) => "Reopen",
            PullChange::AddLabels(_) => "Add labels to",
            PullChange::RemoveLabel(_) => "Remove a label from",
            PullChange::AddAssignees(_) => "Assign",
            PullChange::RemoveAssignee(_) => "Unassign",
            PullChange::RequestReviewers(_) | PullChange::RequestTeamReview { .. } => {
                "Request reviews on"
            }
            PullChange::ReRequestReview(_) => "Re-request a review on",
            PullChange::DismissReview { .. } => "Dismiss a review on",
            PullChange::RemoveReviewer(_) => "Withdraw a review request on",
            PullChange::Milestone(_) => "Change the milestone of",
            PullChange::Draft(true) => "Convert to draft",
            PullChange::Draft(false) => "Mark ready for review",
            PullChange::Subscription(_) => "Change notifications for",
            PullChange::Merge(_) => "Merge",
            PullChange::EnableAutoMerge { .. } => "Turn on auto-merge for",
            PullChange::DisableAutoMerge => "Turn off auto-merge for",
            PullChange::UpdateBranch { .. } => "Update the branch of",
            PullChange::DeleteBranch => "Delete the branch of",
            PullChange::RestoreBranch => "Restore the branch of",
            PullChange::Revert => "Revert",
            PullChange::Unstack { .. } => "Dissolve the stack of",
            PullChange::MaintainerEdits(true) => "Allow edits from maintainers on",
            PullChange::MaintainerEdits(false) => "Stop edits from maintainers on",
        };
        format!("{what} #{number}")
    }

    /// Shows the change on `value` before GitHub confirms it. Applying it twice changes
    /// nothing more. `local_id` names a pending comment.
    fn apply(&self, value: &mut Conversation, local_id: &str) {
        let pull = &mut value.pull;
        match self {
            PullChange::Comment { body, author, at } => {
                let posted = value.timeline.iter().any(
                    |item| matches!(item, TimelineItem::Comment(comment) if comment.id == local_id),
                );
                if !posted {
                    value.timeline.push(TimelineItem::Comment(Comment {
                        id: local_id.to_owned(),
                        database_id: None,
                        author: Some(author.clone()),
                        body: body.clone(),
                        body_html: String::new(),
                        created_at: *at,
                        edited: false,
                        url: String::new(),
                        minimized: None,
                        viewer_can_update: false,
                        viewer_can_react: false,
                        viewer_did_author: true,
                        reactions: Vec::new(),
                    }));
                }
            }
            PullChange::Body(body) => pull.body.clone_from(body),
            PullChange::EditComment { id, body } => {
                for item in &mut value.timeline {
                    if let TimelineItem::Comment(comment) = item
                        && comment.database_id == Some(*id)
                    {
                        comment.body.clone_from(body);
                    }
                }
            }
            PullChange::DeleteComment { id } => value.timeline.retain(|item| {
                !matches!(item, TimelineItem::Comment(comment) if comment.database_id == Some(*id))
            }),
            PullChange::HideComment { node, reason } => {
                for item in &mut value.timeline {
                    if let TimelineItem::Comment(comment) = item
                        && comment.id == *node
                    {
                        comment.minimized = Some(reason.reported().to_owned());
                    }
                }
            }
            PullChange::React {
                subject,
                content,
                add,
            } => {
                if let Some(reactions) = reactions_of(value, subject) {
                    set_reaction(reactions, *content, *add);
                }
            }
            PullChange::Title(title) => pull.title.clone_from(title),
            PullChange::Base(base) => pull.base.clone_from(base),
            PullChange::State(PullStateChange::Closed) => {
                if pull.state == PullState::Open {
                    pull.state = PullState::Closed;
                }
            }
            PullChange::State(PullStateChange::Open) => {
                if pull.state == PullState::Closed {
                    pull.state = PullState::Open;
                }
            }
            PullChange::AddLabels(labels) => {
                for label in labels {
                    if !pull.labels.iter().any(|known| known.name == label.name) {
                        pull.labels.push(label.clone());
                    }
                }
            }
            PullChange::RemoveLabel(label) => pull.labels.retain(|known| known.name != label.name),
            PullChange::AddAssignees(people) => {
                for person in people {
                    if !pull
                        .assignees
                        .iter()
                        .any(|known| known.login == person.login)
                    {
                        pull.assignees.push(person.clone());
                    }
                }
            }
            PullChange::RemoveAssignee(person) => {
                pull.assignees.retain(|known| known.login != person.login);
            }
            PullChange::RequestReviewers(people) => {
                for person in people {
                    mark_requested(pull, person);
                }
            }
            PullChange::RequestTeamReview { slug, name } => {
                let team = RequestedReviewer::Team {
                    slug: slug.clone(),
                    name: name.clone(),
                };
                if !pull
                    .reviewers
                    .iter()
                    .any(|known| same_reviewer(&known.reviewer, &team))
                {
                    pull.reviewers.push(Reviewer {
                        reviewer: team,
                        state: ReviewerState::Requested,
                        association: None,
                        bot: false,
                        code_owner: false,
                    });
                }
            }
            PullChange::ReRequestReview(person) => mark_requested(pull, person),
            PullChange::DismissReview { review, .. } => {
                for item in &mut value.timeline {
                    if let TimelineItem::Review(shown) = item
                        && shown.id == review.as_str()
                    {
                        shown.state = ReviewState::Dismissed;
                    }
                }
            }
            PullChange::RemoveReviewer(reviewer) => pull.reviewers.retain(|known| {
                !(known.state == ReviewerState::Requested
                    && same_reviewer(&known.reviewer, reviewer))
            }),
            PullChange::Milestone(milestone) => pull.milestone.clone_from(milestone),
            PullChange::Draft(draft) => pull.draft = *draft,
            PullChange::Subscription(state) => pull.subscription = Some(*state),
            // Shown by the merge box while it runs; the value changes once GitHub merged. The
            // revert is a new pull request; this one stays as it is.
            PullChange::Merge(_) | PullChange::UpdateBranch { .. } | PullChange::Revert => {}
            PullChange::MaintainerEdits(allowed) => pull.maintainer_can_modify = *allowed,
            PullChange::EnableAutoMerge { method, by, .. } => {
                if pull.merge.auto_merge.is_none() {
                    pull.merge.auto_merge = Some(AutoMerge {
                        method: *method,
                        enabled_by: Some(by.clone()),
                        enabled_at: None,
                    });
                }
            }
            PullChange::DisableAutoMerge => pull.merge.auto_merge = None,
            PullChange::DeleteBranch => pull.merge.head_branch_exists = false,
            PullChange::RestoreBranch => pull.merge.head_branch_exists = true,
            // Until GitHub has answered and the pull request is read again, it may still be in
            // the stack (refused, or queued) and a merge would land the ones below: nothing is
            // offered meanwhile.
            PullChange::Unstack { .. } => {
                pull.stack = None;
                pull.merge.state = MergeStateStatus::Unknown;
            }
        }
    }
}

/// The repository holding the head branch: the base repository unless it comes from a fork.
fn head_repo<'a>(repo: &'a RepoRef, pull: &'a PullDetail) -> &'a RepoRef {
    pull.head.repo.as_ref().unwrap_or(repo)
}

/// Shows `person` as awaiting review: their entry (an earlier verdict included) goes back to
/// [`ReviewerState::Requested`], or a new entry is added.
fn mark_requested(pull: &mut PullDetail, person: &Actor) {
    let requested = RequestedReviewer::User(person.clone());
    match pull
        .reviewers
        .iter_mut()
        .find(|known| same_reviewer(&known.reviewer, &requested))
    {
        Some(known) => known.state = ReviewerState::Requested,
        None => pull.reviewers.push(Reviewer {
            reviewer: requested,
            state: ReviewerState::Requested,
            association: None,
            bot: false,
            code_owner: false,
        }),
    }
}

fn logins(people: &[Actor]) -> Vec<String> {
    people.iter().map(|person| person.login.clone()).collect()
}

/// Whether two reviewers are the same person or team.
fn same_reviewer(a: &RequestedReviewer, b: &RequestedReviewer) -> bool {
    match (a, b) {
        (RequestedReviewer::User(a), RequestedReviewer::User(b)) => a.login == b.login,
        (RequestedReviewer::Team { slug: a, .. }, RequestedReviewer::Team { slug: b, .. }) => {
            a == b
        }
        _ => false,
    }
}

/// The reactions of the description, comment or review with node id `subject`.
fn reactions_of<'a>(value: &'a mut Conversation, subject: &str) -> Option<&'a mut Vec<Reaction>> {
    if value.pull.id == subject {
        return Some(&mut value.pull.reactions);
    }
    value.timeline.iter_mut().find_map(|item| match item {
        TimelineItem::Comment(comment) if comment.id == subject => Some(&mut comment.reactions),
        TimelineItem::Review(review) if review.id == subject => Some(&mut review.reactions),
        _ => None,
    })
}

/// Sets whether the viewer reacted with `content`, adjusting the count only when that
/// changes; a reaction nobody has left is removed.
pub(crate) fn set_reaction(reactions: &mut Vec<Reaction>, content: ReactionContent, on: bool) {
    match reactions.iter_mut().find(|r| r.content == content) {
        Some(reaction) => {
            if reaction.viewer_reacted != on {
                reaction.viewer_reacted = on;
                if on {
                    reaction.count += 1;
                } else {
                    reaction.count = reaction.count.saturating_sub(1);
                }
            }
            if reaction.count == 0 {
                reactions.retain(|r| r.content != content);
            }
        }
        None if on => reactions.push(Reaction {
            content,
            count: 1,
            viewer_reacted: true,
        }),
        None => {}
    }
}

/// Sends `change` by `account` and shows it on `sync`'s value at once. Returns `None` when
/// the pull request is not loaded yet (nothing to change). The task ends with GitHub's
/// answer or the [`WriteError`] for the inline message; a failure has already rolled the
/// change back.
pub fn submit(
    sync: &mut ScopeSync<PullDetailScope>,
    account: AccountKey,
    change: PullChange,
    cx: &mut Context<'_, ScopeSync<PullDetailScope>>,
) -> Option<Task<Result<Bytes, WriteError>>> {
    let pull = sync.value()?.pull();
    let request = change.request(&sync.scope().repo_ref(), pull);
    let write = NewWrite::new(account, change.label(pull.number), request);
    let local_id = format!(
        "{PENDING_PREFIX}{}",
        NEXT_PENDING.fetch_add(1, Ordering::Relaxed)
    );
    Some(sync.write(
        write,
        move |value: &mut PullConversation| change.apply(&mut value.conversation, &local_id),
        cx,
    ))
}

/// The message for a refused [`PullChange::Base`] to `base`, in place of GitHub's terse
/// `PullRequest.base invalid`, which is what `PATCH /pulls/{number}` answers (422) when the
/// branch does not exist on GitHub (it may exist only locally, or have been deleted). `None`
/// for any other error, whose own message stands.
pub fn base_refusal(error: &WriteError, base: &str) -> Option<String> {
    match error {
        WriteError::Refused(reason) if reason.contains("PullRequest.base invalid") => Some(
            format!("There's no branch named “{base}” on GitHub to merge into."),
        ),
        _ => None,
    }
}

/// Flips a task-list checkbox in the description or a comment of `sync`'s pull request:
/// reads the body GitHub has now with `client`, makes the same one-character change there
/// (`TaskToggle::reapply`) and submits it by `account` as [`PullChange::Body`] or
/// [`PullChange::EditComment`], shown at once. The task ends with GitHub's answer; when the
/// checkbox's line changed on GitHub it ends with [`WriteError::Changed`] without sending
/// anything, and the conversation is read again so the current text shows.
pub fn toggle_task(
    sync: &Entity<ScopeSync<PullDetailScope>>,
    client: Client,
    account: AccountKey,
    toggle: TaskToggle,
    cx: &mut App,
) -> Task<Result<(), WriteError>> {
    let repo = sync.read(cx).scope().repo_ref();
    let sync = sync.downgrade();
    cx.spawn(async move |cx| {
        let body = match current_toggle(&client, &repo, &toggle).await {
            Ok(body) => body,
            Err(error) => {
                if error == WriteError::Changed {
                    let _ = sync.update(cx, ScopeSync::refresh);
                }
                return Err(error);
            }
        };
        let change = match toggle.of {
            BodyOf::Issue(_) => PullChange::Body(body),
            BodyOf::Comment(id) => PullChange::EditComment { id, body },
        };
        let sent = sync
            .update(cx, |sync, cx| submit(sync, account, change, cx))
            .ok()
            .flatten();
        match sent {
            Some(task) => task.await.map(drop),
            None => Ok(()),
        }
    })
}

#[cfg(test)]
mod tests {
    use lycoris_github::AuthorAssociation;

    use super::*;

    /// The conversation of lycoris-github's `pull_conversation` fixture (octocat/Hello-World
    /// #1347): the detail and one timeline page, as the cache stores them.
    fn conversation() -> Conversation {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../../lycoris-github/tests/fixtures/pull_conversation.json"
        ))
        .unwrap();
        let data = |index: usize| fixture["exchanges"][index]["response"]["body"]["data"].clone();
        let body = serde_json::json!({ "pull": data(0), "timeline": [data(1)] });
        Conversation::from_body(body.to_string().as_bytes()).unwrap()
    }

    fn repo() -> RepoRef {
        RepoRef::new("octocat", "Hello-World")
    }

    fn mona() -> Actor {
        Actor {
            login: "monalisa".to_owned(),
            avatar_url: "https://avatars.githubusercontent.com/u/2?v=4".to_owned(),
            is_bot: false,
        }
    }

    /// Until GitHub has dissolved the stack, a merge would still land the ones below, which
    /// the box no longer names: it offers none.
    #[test]
    fn nothing_merges_while_the_stack_is_being_dissolved() {
        use crate::github::merge::{MergeStatus, tests::pull};

        let mut value = conversation();
        value.pull = pull();
        value.pull.merge.viewer.merge_as_admin = true;
        value.pull.stack = Some(PullStack {
            number: 4,
            base: "main".to_owned(),
            size: 1,
            position: 1,
            layers: Vec::new(),
        });
        assert!(MergeStatus::of(&value.pull).offer.route.is_some());
        apply_twice(&mut value, &PullChange::Unstack { stack: 4 });
        assert_eq!(value.pull.stack, None);
        let offer = MergeStatus::of(&value.pull).offer;
        assert_eq!(offer.route, None);
        assert!(!offer.bypass && !offer.enable_auto_merge);
    }

    /// The stack stays on the page of a merged or closed pull request, whose own probe no
    /// longer changes: only once every other layer has landed does that vouch for all of it.
    #[test]
    fn a_probe_covers_a_stack_only_once_the_other_layers_have_landed() {
        use crate::github::stack::tests::stacked;

        let scope = PullDetailScope::new(
            RemoteRepo {
                host: "github.com".to_owned(),
                owner: "octocat".to_owned(),
                name: "Hello-World".to_owned(),
            },
            1347,
        );
        let covers = |state, above| {
            let mut value = conversation();
            value.pull = stacked(1, |pull, layers| {
                pull.state = state;
                layers[0].state = state;
                layers[1].state = PullState::Merged;
                layers[2].state = above;
            });
            scope.probe_covers(&PullConversation {
                conversation: value,
                body: Bytes::new(),
            })
        };
        for state in [PullState::Open, PullState::Merged, PullState::Closed] {
            assert!(!covers(state, PullState::Open), "{state:?}, one open above");
            assert!(covers(state, PullState::Merged), "{state:?}, all landed");
        }
    }

    /// Applies `change` twice: the second time must change nothing.
    fn apply_twice(value: &mut Conversation, change: &PullChange) {
        change.apply(value, "pending:1");
        let once = format!("{value:?}");
        change.apply(value, "pending:1");
        assert_eq!(once, format!("{value:?}"), "{change:?} is not idempotent");
    }

    fn rest(request: &WriteRequest) -> (String, String, Option<serde_json::Value>) {
        match request {
            WriteRequest::Rest { method, path, body } => {
                (method.clone(), path.join("/"), body.clone())
            }
            WriteRequest::GraphQl { .. } => panic!("expected a REST write, got {request:?}"),
        }
    }

    fn graphql(request: &WriteRequest) -> (String, serde_json::Value) {
        match request {
            WriteRequest::GraphQl {
                operation,
                variables,
                ..
            } => (operation.clone(), variables.clone()),
            WriteRequest::Rest { .. } => panic!("expected a GraphQL write, got {request:?}"),
        }
    }

    #[test]
    fn each_change_sends_its_documented_request() {
        let value = conversation();
        let pull = &value.pull;
        let request = |change: PullChange| change.request(&repo(), pull);
        let issue = "repos/octocat/Hello-World/issues/1347";

        let comment = request(PullChange::Comment {
            body: "Ship it".to_owned(),
            author: mona(),
            at: Utc::now(),
        });
        assert_eq!(
            rest(&comment),
            (
                "POST".to_owned(),
                format!("{issue}/comments"),
                Some(serde_json::json!({ "body": "Ship it" }))
            )
        );
        assert_eq!(
            rest(&request(PullChange::Base("develop".to_owned()))),
            (
                "PATCH".to_owned(),
                "repos/octocat/Hello-World/pulls/1347".to_owned(),
                Some(serde_json::json!({ "base": "develop" }))
            ),
            "only the base, so nothing else on the pull request is overwritten"
        );
        let closed = rest(&request(PullChange::State(PullStateChange::Closed)));
        assert_eq!(closed.2, Some(serde_json::json!({ "state": "closed" })));
        assert_eq!(closed.1, "repos/octocat/Hello-World/pulls/1347");
        let labels = rest(&request(PullChange::AddLabels(vec![Label {
            name: "bug".to_owned(),
            color: "d73a4a".to_owned(),
            description: None,
        }])));
        assert_eq!(labels.1, format!("{issue}/labels"));
        assert_eq!(labels.2, Some(serde_json::json!({ "labels": ["bug"] })));
        let unassign = rest(&request(PullChange::RemoveAssignee(mona())));
        assert_eq!(unassign.0, "DELETE");
        assert_eq!(
            unassign.2,
            Some(serde_json::json!({ "assignees": ["monalisa"] }))
        );
        let team = rest(&request(PullChange::RemoveReviewer(
            RequestedReviewer::Team {
                slug: "docs".to_owned(),
                name: "Docs".to_owned(),
            },
        )));
        assert_eq!(
            team.2,
            Some(serde_json::json!({ "reviewers": [], "team_reviewers": ["docs"] }))
        );
        let ask_team = PullChange::RequestTeamReview {
            slug: "docs".to_owned(),
            name: "Docs".to_owned(),
        };
        let asked = rest(&request(ask_team.clone()));
        assert_eq!(
            (asked.0.as_str(), asked.2),
            (
                "POST",
                Some(serde_json::json!({ "team_reviewers": ["docs"] }))
            )
        );
        let mut shown = value.clone();
        ask_team.apply(&mut shown, "pending:team");
        ask_team.apply(&mut shown, "pending:team");
        let docs: Vec<_> = shown
            .pull
            .reviewers
            .iter()
            .filter(|known| known.reviewer.display_name() == "Docs")
            .map(|known| known.state)
            .collect();
        assert_eq!(docs, [ReviewerState::Requested], "shown once, at once");
        let milestone = rest(&request(PullChange::Milestone(None)));
        assert_eq!(milestone.2, Some(serde_json::json!({ "milestone": null })));

        let draft = graphql(&request(PullChange::Draft(true)));
        assert_eq!(draft.0, "ConvertPullToDraft");
        assert_eq!(draft.1, serde_json::json!({ "id": pull.id }));
        assert_eq!(
            graphql(&request(PullChange::Draft(false))).0,
            "MarkPullReady"
        );
        let edits = rest(&request(PullChange::MaintainerEdits(false)));
        assert_eq!(
            edits.2,
            Some(serde_json::json!({ "maintainer_can_modify": false }))
        );
        let mut shown = value.clone();
        PullChange::MaintainerEdits(true).apply(&mut shown, "pending:edits");
        assert!(shown.pull.maintainer_can_modify, "shown at once");
        PullChange::MaintainerEdits(false).apply(&mut shown, "pending:edits");
        assert!(!shown.pull.maintainer_can_modify, "and back");
        let revert = graphql(&request(PullChange::Revert));
        assert_eq!(revert.0, "RevertPull");
        assert_eq!(revert.1, serde_json::json!({ "id": pull.id }));
        let mut reverted = value.clone();
        PullChange::Revert.apply(&mut reverted, "pending:revert");
        assert_eq!(
            reverted, value,
            "a revert leaves the reverted pull request as it is"
        );
        let react = graphql(&request(PullChange::React {
            subject: pull.id.clone(),
            content: ReactionContent::Heart,
            add: true,
        }));
        assert_eq!(react.0, "AddReaction");
        assert_eq!(
            react.1,
            serde_json::json!({ "id": pull.id, "content": "HEART" })
        );
    }

    #[test]
    fn a_deleted_comment_leaves_and_a_hidden_one_collapses_at_once() {
        let mut value = conversation();
        let comments = |value: &Conversation| -> Vec<Comment> {
            value
                .timeline
                .iter()
                .filter_map(|item| match item {
                    TimelineItem::Comment(comment) => Some(comment.clone()),
                    _ => None,
                })
                .collect()
        };
        let [first, second, ..] = &comments(&value)[..] else {
            panic!("the fixture has two conversation comments");
        };
        let (first, second) = (first.clone(), second.clone());
        let request = PullChange::DeleteComment {
            id: first.database_id.unwrap(),
        }
        .request(&repo(), &value.pull);
        assert_eq!(
            rest(&request),
            (
                "DELETE".to_owned(),
                format!(
                    "repos/octocat/Hello-World/issues/comments/{}",
                    first.database_id.unwrap()
                ),
                None
            )
        );
        let hide = PullChange::HideComment {
            node: second.id.clone(),
            reason: HideReason::OffTopic,
        };
        assert_eq!(
            graphql(&hide.request(&repo(), &value.pull)),
            (
                "MinimizeComment".to_owned(),
                serde_json::json!({ "id": second.id, "classifier": "OFF_TOPIC" })
            )
        );

        let before = value.timeline.len();
        apply_twice(
            &mut value,
            &PullChange::DeleteComment {
                id: first.database_id.unwrap(),
            },
        );
        assert_eq!(value.timeline.len(), before - 1);
        assert!(
            comments(&value)
                .iter()
                .all(|comment| comment.id != first.id)
        );
        apply_twice(&mut value, &hide);
        let hidden = comments(&value)
            .into_iter()
            .find(|comment| comment.id == second.id)
            .unwrap();
        assert_eq!(hidden.minimized.as_deref(), Some("off-topic"));
        assert_eq!(hidden.body, second.body, "only collapsed, not changed");
    }

    #[test]
    fn every_change_shows_at_once_and_applies_idempotently() {
        let mut value = conversation();
        let pull_id = value.pull.id.clone();
        let comments_before = value.timeline.len();
        let changes = [
            PullChange::Comment {
                body: "Ship it".to_owned(),
                author: mona(),
                at: Utc::now(),
            },
            PullChange::Title("Back off politely".to_owned()),
            PullChange::Body("- [x] done".to_owned()),
            PullChange::State(PullStateChange::Closed),
            PullChange::AddLabels(vec![Label {
                name: "bug".to_owned(),
                color: "d73a4a".to_owned(),
                description: None,
            }]),
            PullChange::AddAssignees(vec![mona()]),
            PullChange::RequestReviewers(vec![mona()]),
            PullChange::Draft(true),
            PullChange::React {
                subject: pull_id,
                content: ReactionContent::Rocket,
                add: true,
            },
        ];
        for change in &changes {
            apply_twice(&mut value, change);
        }
        assert_eq!(value.timeline.len(), comments_before + 1);
        let TimelineItem::Comment(pending) = value.timeline.last().unwrap() else {
            panic!("the comment is last");
        };
        assert!(is_pending_comment(pending));
        assert_eq!(pending.body, "Ship it");
        let pull = &value.pull;
        assert_eq!(pull.title, "Back off politely");
        assert_eq!(pull.state, PullState::Closed);
        assert!(pull.draft);
        assert!(pull.labels.iter().any(|label| label.name == "bug"));
        assert!(
            pull.assignees
                .iter()
                .any(|person| person.login == "monalisa")
        );
        assert!(pull.reviewers.iter().any(|reviewer| {
            reviewer.state == ReviewerState::Requested
                && reviewer.reviewer.display_name() == "monalisa"
        }));
        assert!(
            pull.reactions
                .iter()
                .any(|r| r.content == ReactionContent::Rocket && r.viewer_reacted)
        );

        apply_twice(&mut value, &PullChange::State(PullStateChange::Open));
        assert_eq!(value.pull.state, PullState::Open);
        apply_twice(&mut value, &PullChange::RemoveAssignee(mona()));
        assert!(!value.pull.assignees.iter().any(|p| p.login == "monalisa"));
        apply_twice(
            &mut value,
            &PullChange::RemoveReviewer(RequestedReviewer::User(mona())),
        );
        assert!(
            !value
                .pull
                .reviewers
                .iter()
                .any(|reviewer| reviewer.reviewer.display_name() == "monalisa")
        );
    }

    #[test]
    fn dismissing_a_review_sends_the_reason_and_shows_only_that_review_dismissed() {
        let mut value = conversation();
        let states = |value: &Conversation| -> Vec<(String, ReviewState)> {
            value
                .timeline
                .iter()
                .filter_map(|item| match item {
                    TimelineItem::Review(review) => Some((review.id.clone(), review.state)),
                    _ => None,
                })
                .collect()
        };
        let before = states(&value);
        let (approval, _) = before
            .iter()
            .find(|(_, state)| *state == ReviewState::Approved)
            .cloned()
            .unwrap();
        let change = PullChange::DismissReview {
            review: ReviewNodeId::new(approval.as_str()),
            message: "Approved before the API change".to_owned(),
        };
        match change.request(&repo(), &value.pull) {
            WriteRequest::GraphQl {
                operation,
                variables,
                ..
            } => {
                assert_eq!(operation, "DismissPullRequestReview");
                assert_eq!(
                    variables,
                    serde_json::json!({
                        "reviewId": approval,
                        "message": "Approved before the API change",
                    })
                );
            }
            WriteRequest::Rest { .. } => panic!("dismissing is a GraphQL write"),
        }
        assert_eq!(change.label(1347), "Dismiss a review on #1347");

        apply_twice(&mut value, &change);
        let expected: Vec<(String, ReviewState)> = before
            .into_iter()
            .map(|(id, state)| {
                let state = if id == approval {
                    ReviewState::Dismissed
                } else {
                    state
                };
                (id, state)
            })
            .collect();
        assert_eq!(states(&value), expected);
    }

    #[test]
    fn re_requesting_a_review_puts_the_reviewer_back_to_awaiting_review() {
        let mut value = conversation();
        let reviewed = Actor {
            login: "mkovac".to_owned(),
            avatar_url: String::new(),
            is_bot: false,
        };
        value.pull.reviewers.retain(|known| {
            !same_reviewer(&known.reviewer, &RequestedReviewer::User(reviewed.clone()))
        });
        value.pull.reviewers.push(Reviewer {
            reviewer: RequestedReviewer::User(reviewed.clone()),
            state: ReviewerState::ChangesRequested,
            association: Some(AuthorAssociation::Collaborator),
            bot: false,
            code_owner: false,
        });
        value.pull.viewer.update = true;
        assert!(
            value
                .pull
                .reviewers
                .last()
                .unwrap()
                .can_re_request(&value.pull)
        );
        let change = PullChange::ReRequestReview(reviewed.clone());
        assert_eq!(
            rest(&change.request(&repo(), &value.pull)),
            (
                "POST".to_owned(),
                "repos/octocat/Hello-World/pulls/1347/requested_reviewers/rerequest".to_owned(),
                Some(serde_json::json!({ "reviewers": ["mkovac"] }))
            )
        );
        assert_eq!(change.label(1347), "Re-request a review on #1347");

        let before = value.pull.reviewers.len();
        apply_twice(&mut value, &change);
        let entries: Vec<&Reviewer> = value
            .pull
            .reviewers
            .iter()
            .filter(|known| known.reviewer.display_name() == "mkovac")
            .collect();
        assert_eq!(entries.len(), 1, "the same entry, not a second one");
        assert_eq!(entries[0].state, ReviewerState::Requested);
        assert!(!entries[0].can_re_request(&value.pull));
        assert_eq!(value.pull.reviewers.len(), before);
    }

    #[test]
    fn reactions_toggle_idempotently() {
        let mut reactions = vec![Reaction {
            content: ReactionContent::Heart,
            count: 2,
            viewer_reacted: false,
        }];
        set_reaction(&mut reactions, ReactionContent::Heart, true);
        set_reaction(&mut reactions, ReactionContent::Heart, true);
        assert_eq!((reactions[0].count, reactions[0].viewer_reacted), (3, true));
        set_reaction(&mut reactions, ReactionContent::Rocket, true);
        assert_eq!(reactions.len(), 2);
        set_reaction(&mut reactions, ReactionContent::Rocket, false);
        set_reaction(&mut reactions, ReactionContent::Rocket, false);
        assert_eq!(reactions.len(), 1, "a reaction nobody has left is removed");
        set_reaction(&mut reactions, ReactionContent::Eyes, false);
        assert_eq!(
            reactions.len(),
            1,
            "removing what is not there changes nothing"
        );
    }
}
