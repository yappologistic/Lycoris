//! A pull request's review threads as a GitHub scope ([`ReviewThreadsScope`]), and every
//! change the app makes to them ([`ThreadChange`]: resolve, unresolve, hide, unhide, delete,
//! react), shown at once and sent through [`GitHubWrites`](crate::GitHubWrites).
//!
//! # Revalidation
//!
//! The threads are read with GraphQL (`Client::review_threads`) and never on their own: the
//! scope has no probe and does not poll. The pull request's conversation scope already
//! probes `GET /repos/{owner}/{repo}/pulls/{number}` (whose ETag changes with the review
//! comment count); the page refreshes the threads after a conversation read that shows
//! inline review comments (`ReviewThreads::follow_conversation` in the app), so an unchanged
//! pull request costs no request for its threads, and one without inline comments none at
//! all. A read after a confirmed write goes out as for every scope.
//!
//! # Cache
//!
//! Cached in the `details` table under [`ReviewThreadsScope::detail_key`] as GraphQL's raw
//! pages; a body this build cannot read is ignored.
//!
//! # Writes
//!
//! [`submit`] turns a [`ThreadChange`] into its request ([`ThreadChange::request`]) and an
//! idempotent edit ([`ThreadChange::apply`]) of the shown threads, rolled back if GitHub
//! refuses (a deleted comment comes back; a resolve springs open again).

use std::time::Duration;

use bytes::Bytes;
use chrono::Utc;
use futures::future::BoxFuture;
use gpui::{Context, Task};
use lycoris_git::RemoteRepo;
use lycoris_github::{
    ApiError, Client, CommentNodeId, Fetched, FromBody, HideReason, ReactionContent, RepoRef,
    ReviewThreads, ThreadNodeId, WriteRequest,
};
use lycoris_store::{AccountKey, CacheDb, CachedDetail, StoreError};

use crate::github::pull_detail::{DETAIL_POLL, set_reaction};
use crate::github::scope::{FetchContext, GitHubScope, ProbeRequest, ScopeAnswer, ScopeSync};
use crate::github::writes::{NewWrite, WriteError};

/// A pull request's review threads with the raw answer they were decoded from (kept for the
/// cache).
#[derive(Debug, Clone, Default)]
pub struct ReviewThreadsValue {
    /// The decoded threads; optimistic edits change this.
    pub threads: ReviewThreads,
    body: Bytes,
}

impl ReviewThreadsValue {
    /// A value holding `threads` and no cache body (tests, measurements).
    pub fn new(threads: ReviewThreads) -> ReviewThreadsValue {
        ReviewThreadsValue {
            threads,
            body: Bytes::new(),
        }
    }
}

/// The review threads of pull request `number` in `repo`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ReviewThreadsScope {
    /// The repository: host, owner and name.
    pub repo: RemoteRepo,
    /// The pull request's number.
    pub number: u64,
}

impl ReviewThreadsScope {
    /// The threads of pull request `number` of `repo`.
    pub fn new(repo: RemoteRepo, number: u64) -> ReviewThreadsScope {
        ReviewThreadsScope { repo, number }
    }

    /// `owner/name` for the client.
    pub fn repo_ref(&self) -> RepoRef {
        RepoRef::new(&self.repo.owner, &self.repo.name)
    }

    /// The row key in the `details` table: `threads:<host>/<owner>/<name>#<number>`.
    pub fn detail_key(&self) -> String {
        format!(
            "threads:{}/{}/{}#{}",
            self.repo.host, self.repo.owner, self.repo.name, self.number
        )
    }
}

impl GitHubScope for ReviewThreadsScope {
    type Value = ReviewThreadsValue;

    fn host(&self) -> &str {
        &self.repo.host
    }

    fn key(&self) -> String {
        format!(
            "repos/{}/{}/pulls/{}#threads",
            self.repo.owner, self.repo.name, self.number
        )
    }

    fn read_cache(&self, cache: &CacheDb) -> Result<Option<ReviewThreadsValue>, StoreError> {
        let Some(row) = cache.detail(&self.detail_key())? else {
            return Ok(None);
        };
        match ReviewThreads::from_body(&row.body) {
            Ok(threads) => Ok(Some(ReviewThreadsValue {
                threads,
                body: row.body.into(),
            })),
            Err(error) => {
                tracing::warn!(%error, "ignoring cached review threads this build cannot read");
                Ok(None)
            }
        }
    }

    fn write_cache(&self, cache: &CacheDb, value: &ReviewThreadsValue) -> Result<(), StoreError> {
        let now = Utc::now();
        cache.put_detail(&CachedDetail {
            scope: self.detail_key(),
            host: self.repo.host.clone(),
            // The threads do not know the pull request's state: kept as a closed item's are,
            // they age out once they have not been fetched for long.
            closed: true,
            updated_at: now,
            synced_at: now,
            body: value.body.to_vec(),
        })
    }

    /// None: the conversation's probe gates the threads (module docs, "Revalidation").
    fn probe(&self) -> Option<ProbeRequest> {
        None
    }

    fn fetch(
        &self,
        client: Client,
        _context: FetchContext,
    ) -> BoxFuture<'static, Result<ScopeAnswer<ReviewThreadsValue>, ApiError>> {
        let repo = self.repo_ref();
        let number = self.number;
        Box::pin(async move {
            match client.review_threads(&repo, number).await? {
                Fetched::Fresh { value, body, .. } => Ok(ScopeAnswer::fresh(ReviewThreadsValue {
                    threads: value,
                    body,
                })),
                Fetched::NotModified => Ok(ScopeAnswer::NotModified),
            }
        })
    }

    /// Never: the threads follow the conversation's reads (module docs, "Revalidation").
    fn next_poll(&self, _value: Option<&ReviewThreadsValue>) -> Option<Duration> {
        None
    }

    fn fresh_for(&self) -> Duration {
        DETAIL_POLL
    }
}

/// One change to a pull request's review threads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThreadChange {
    /// Resolve the thread with this node id.
    Resolve(ThreadNodeId),
    /// Unresolve the thread with this node id.
    Unresolve(ThreadNodeId),
    /// Hide the comment with this node id, as `reason`.
    Hide {
        /// The comment's node id.
        comment: CommentNodeId,
        /// Why.
        reason: HideReason,
    },
    /// Show the hidden comment with this node id again.
    Unhide(CommentNodeId),
    /// Delete the viewer's comment with this node id.
    Delete(CommentNodeId),
    /// Add (`add`) or remove the viewer's reaction on the comment with this node id.
    React {
        /// The comment's node id.
        comment: String,
        /// Which reaction.
        content: ReactionContent,
        /// Add or remove.
        add: bool,
    },
}

impl ThreadChange {
    /// The documented request for the change.
    pub fn request(&self) -> WriteRequest {
        match self {
            ThreadChange::Resolve(thread) => WriteRequest::resolve_thread(thread),
            ThreadChange::Unresolve(thread) => WriteRequest::unresolve_thread(thread),
            ThreadChange::Hide { comment, reason } => WriteRequest::hide_comment(comment, *reason),
            ThreadChange::Unhide(comment) => WriteRequest::unhide_comment(comment),
            ThreadChange::Delete(comment) => WriteRequest::delete_review_comment(comment),
            ThreadChange::React {
                comment,
                content,
                add: true,
            } => WriteRequest::add_reaction(comment, *content),
            ThreadChange::React {
                comment,
                content,
                add: false,
            } => WriteRequest::remove_reaction(comment, *content),
        }
    }

    /// What the change does, in plain words, for the list of pending writes.
    pub fn label(&self, number: u64) -> String {
        match self {
            ThreadChange::Resolve(_) => format!("Resolve a conversation on #{number}"),
            ThreadChange::Unresolve(_) => format!("Unresolve a conversation on #{number}"),
            ThreadChange::Hide { .. } => format!("Hide a comment on #{number}"),
            ThreadChange::Unhide(_) => format!("Unhide a comment on #{number}"),
            ThreadChange::Delete(_) => format!("Delete a comment on #{number}"),
            ThreadChange::React { add: true, .. } => format!("React on #{number}"),
            ThreadChange::React { add: false, .. } => format!("Remove a reaction on #{number}"),
        }
    }

    /// Applies the change to `threads`. Idempotent, as optimistic edits must be: applying it
    /// to threads that already show it changes nothing.
    pub fn apply(&self, threads: &mut ReviewThreads) {
        match self {
            ThreadChange::Resolve(id) | ThreadChange::Unresolve(id) => {
                let resolve = matches!(self, ThreadChange::Resolve(_));
                if let Some(thread) = threads.get_mut(id.as_str()) {
                    thread.resolved = resolve;
                    thread.viewer_can_resolve = !resolve;
                    thread.viewer_can_unresolve = resolve;
                }
            }
            ThreadChange::Hide { comment, reason } => {
                if let Some(comment) = threads.comment_mut(comment.as_str()) {
                    comment.minimized = Some(reason.reported().to_owned());
                    comment.viewer_can_unminimize = true;
                }
            }
            ThreadChange::Unhide(comment) => {
                if let Some(comment) = threads.comment_mut(comment.as_str()) {
                    comment.minimized = None;
                }
            }
            ThreadChange::Delete(id) => {
                for thread in &mut threads.threads {
                    let before = thread.comments.len();
                    thread.comments.retain(|comment| comment.id != id.as_str());
                    if thread.comments.len() < before {
                        thread.comment_count = thread.comment_count.saturating_sub(1);
                    }
                }
                // A thread goes with its last comment, as on GitHub.
                let before = threads.threads.len();
                threads.threads.retain(|thread| !thread.comments.is_empty());
                let gone = before - threads.threads.len();
                threads.total = threads
                    .total
                    .saturating_sub(u64::try_from(gone).unwrap_or(0));
            }
            ThreadChange::React {
                comment,
                content,
                add,
            } => {
                if let Some(comment) = threads.comment_mut(comment) {
                    set_reaction(&mut comment.reactions, *content, *add);
                }
            }
        }
    }
}

/// Sends `change` by `account` and shows it on `sync`'s threads at once. Returns `None` when
/// the threads are not loaded yet (nothing to change). The task ends with GitHub's answer or
/// the [`WriteError`] for the inline message; a failure has already rolled the change back.
pub fn submit(
    sync: &mut ScopeSync<ReviewThreadsScope>,
    account: AccountKey,
    change: ThreadChange,
    cx: &mut Context<'_, ScopeSync<ReviewThreadsScope>>,
) -> Option<Task<Result<Bytes, WriteError>>> {
    sync.value()?;
    let write = NewWrite::new(account, change.label(sync.scope().number), change.request());
    Some(sync.write(
        write,
        move |value: &mut ReviewThreadsValue| change.apply(&mut value.threads),
        cx,
    ))
}
