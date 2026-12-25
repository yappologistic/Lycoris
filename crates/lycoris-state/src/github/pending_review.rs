//! [`PendingReview`]: the viewer's review of one pull request while it is being written,
//! shared by the Files tab (comments on lines), review threads (replies inside the
//! review) and the submit control.
//!
//! The comments live on GitHub in a pending review (`lycoris-github`'s `reviews` module), so
//! they survive a restart. [`PendingReviewScope`] reads it through [`ScopeSync`]: from the cache
//! at once, then on show and focus when older than [`DETAIL_POLL`]; it never polls on a timer,
//! because only the viewer changes it.
//!
//! # Writes
//!
//! Every write goes through [`GitHubWrites`](crate::GitHubWrites) (serial, recorded, rolled back
//! on failure) and shows at once:
//!
//! - [`PendingReview::add_comment`] starts the review with the comment when none exists, else
//!   adds a thread to it. Comments added while the review is being started wait for its id and
//!   show meanwhile.
//! - [`PendingReview::reply`] replies to an existing thread inside the review.
//! - [`PendingReview::comment_now`] posts a comment on lines at once, outside the review
//!   ("Add single comment"); nothing is shown until GitHub answers, then
//!   [`PendingReviewEvent::Commented`] tells the page to read the threads again.
//! - A comment or reply made before the review was ever read (its panel never opened, nothing
//!   cached) waits while it is read once, then goes into the review GitHub has, or starts one:
//!   the viewer can have only one pending review per pull request, so it is never started
//!   blind.
//! - [`PendingReview::submit`] sends the review as one ([`ReviewEvent`] and summary): the
//!   pending review when there is one, else a review without comments in one call. It is marked
//!   submitting in the same frame ([`PendingReview::submitting`]).
//! - [`PendingReview::discard`] deletes the pending review with its comments.
//!
//! [`PendingReviewEvent`] tells the composers what happened, so a sent summary's draft is
//! cleared and a failure is shown where the user acted. A reply that could not be sent comes
//! back with its text ([`PendingReviewEvent::ReplyFailed`]), and so does a comment on lines
//! ([`PendingReviewEvent::CommentFailed`], also one that waited for a review that never
//! started), so neither is ever lost. A comment GitHub gave no clear answer to (time-out,
//! dropped connection, server error) may be on GitHub: it comes as
//! [`PendingReviewEvent::CommentUnsure`] for the composer to look before handing it back, and
//! a reply as [`PendingReviewEvent::ReplyUnsure`].
//! A review that could not be started is also reported as [`PendingReviewEvent::Failed`],
//! whatever its first write was.
//!
//! The review's id follows the scope while nothing is on its way, also to "none": a review
//! submitted or discarded on github.com is not written to again. A discard while the review is
//! still being started deletes it once GitHub has made it.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use bytes::Bytes;
use chrono::Utc;
use futures::future::BoxFuture;
use gpui::{AppContext as _, Context, Entity, EventEmitter, Subscription};
use lycoris_git::RemoteRepo;
use lycoris_github::{
    ApiError, Client, Fetched, FromBody, NewReviewThread, PendingComment, PendingReviewData,
    PendingReviewState, PullNodeId, RepoRef, ReviewEvent, ReviewNodeId, ReviewWriteAnswer,
    ThreadNodeId, WriteRequest,
};
use lycoris_store::{AccountKey, CacheDb, CachedDetail, StoreError};

use super::pull_detail::DETAIL_POLL;
use super::scope::{
    FetchContext, GitHubContext, GitHubScope, ScopeAnswer, ScopeProblem, ScopeSync,
};
use super::writes::{NewWrite, WriteError};

/// The prefix of the ids of comments shown before GitHub confirmed them.
const LOCAL_PREFIX: &str = "local:";

/// Numbers the comments added this run, so each optimistic one has its own id.
static NEXT_LOCAL: AtomicU64 = AtomicU64::new(1);

/// Whether `comment` was added this run and GitHub has not confirmed it yet.
pub fn is_unconfirmed_comment(comment: &PendingComment) -> bool {
    comment.id.starts_with(LOCAL_PREFIX)
}

/// The viewer's pending review of pull request `number` in `repo`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PendingReviewScope {
    /// The repository: host, owner and name.
    pub repo: RemoteRepo,
    /// The pull request's number.
    pub number: u64,
}

impl PendingReviewScope {
    /// `owner/name` for the client.
    fn repo_ref(&self) -> RepoRef {
        RepoRef::new(&self.repo.owner, &self.repo.name)
    }

    /// The row key in the `details` table: `pending-review:<host>/<owner>/<name>#<number>`.
    fn detail_key(&self) -> String {
        format!(
            "pending-review:{}/{}/{}#{}",
            self.repo.host, self.repo.owner, self.repo.name, self.number
        )
    }
}

/// The pending review with the raw answer it was decoded from (kept for the cache).
#[derive(Debug, Clone)]
pub struct PendingReviewValue {
    /// The decoded state; optimistic edits change this.
    pub state: PendingReviewState,
    body: Bytes,
}

impl GitHubScope for PendingReviewScope {
    type Value = PendingReviewValue;

    fn host(&self) -> &str {
        &self.repo.host
    }

    fn key(&self) -> String {
        format!(
            "repos/{}/{}/pulls/{}#pending-review",
            self.repo.owner, self.repo.name, self.number
        )
    }

    fn read_cache(&self, cache: &CacheDb) -> Result<Option<PendingReviewValue>, StoreError> {
        let Some(row) = cache.detail(&self.detail_key())? else {
            return Ok(None);
        };
        match PendingReviewState::from_body(&row.body) {
            Ok(state) => Ok(Some(PendingReviewValue {
                state,
                body: row.body.into(),
            })),
            Err(error) => {
                tracing::warn!(%error, "ignoring a cached pending review this build cannot read");
                Ok(None)
            }
        }
    }

    fn write_cache(&self, cache: &CacheDb, value: &PendingReviewValue) -> Result<(), StoreError> {
        let now = Utc::now();
        cache.put_detail(&CachedDetail {
            scope: self.detail_key(),
            host: self.repo.host.clone(),
            // As for the review's threads: ages out once not fetched for long.
            closed: true,
            updated_at: now,
            synced_at: now,
            body: value.body.to_vec(),
        })
    }

    fn fetch(
        &self,
        client: Client,
        _context: FetchContext,
    ) -> BoxFuture<'static, Result<ScopeAnswer<PendingReviewValue>, ApiError>> {
        let repo = self.repo_ref();
        let number = self.number;
        Box::pin(async move {
            match client.pending_review(&repo, number).await? {
                Fetched::Fresh { value, body, .. } => Ok(ScopeAnswer::fresh(PendingReviewValue {
                    state: value,
                    body,
                })),
                Fetched::NotModified => Ok(ScopeAnswer::NotModified),
            }
        })
    }

    /// Never on a timer: only the viewer changes a pending review.
    fn next_poll(&self, _value: Option<&PendingReviewValue>) -> Option<Duration> {
        None
    }

    fn fresh_for(&self) -> Duration {
        DETAIL_POLL
    }
}

/// What [`PendingReview`] tells the composers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendingReviewEvent {
    /// The review was submitted as this event.
    Submitted(ReviewEvent),
    /// The pending review was discarded.
    Discarded,
    /// A write failed; the change was rolled back. The message is for where the user acted.
    Failed(WriteError),
    /// A comment on lines was not added (to the review, or as a single comment): the comment,
    /// to put back under its lines, and why.
    CommentFailed {
        /// The comment as it was sent.
        thread: NewReviewThread,
        /// Why it was not added.
        error: WriteError,
    },
    /// A comment on lines got no clear answer (GitHub timed out, the connection dropped, or a
    /// server error): it may be on GitHub. Look before handing it back, so it is not posted
    /// twice.
    CommentUnsure {
        /// The comment as it was sent.
        thread: NewReviewThread,
        /// What happened.
        error: WriteError,
    },
    /// A single comment ([`PendingReview::comment_now`]) was posted.
    Commented(NewReviewThread),
    /// A reply got no clear answer (GitHub timed out, the connection dropped, or a server
    /// error): it may be on GitHub. Look before handing it back, so it is not posted twice.
    ReplyUnsure {
        /// The thread's node id.
        thread_id: String,
        /// What the viewer wrote.
        body: String,
        /// When it was sent ([`wall_clock`](crate::wall_clock)): a copy GitHub shows made
        /// well before then is an earlier reply, not this one.
        sent: chrono::DateTime<Utc>,
        /// What happened.
        error: WriteError,
    },
    /// A reply was not sent: its text, to put back under its thread, and why.
    ReplyFailed {
        /// The thread's node id.
        thread_id: String,
        /// What the viewer wrote.
        body: String,
        /// Why it was not sent.
        error: WriteError,
    },
}

/// A write waiting for the pending review's id (the review is being started).
#[derive(Debug, Clone)]
enum Waiting {
    Thread(NewReviewThread, PendingComment),
    Reply {
        thread_id: String,
        body: String,
        shown: PendingComment,
    },
    Submit {
        event: ReviewEvent,
        body: String,
    },
}

/// The review being written on one pull request (module docs).
pub struct PendingReview {
    sync: Entity<ScopeSync<PendingReviewScope>>,
    context: GitHubContext,
    /// The review's node id once known (from the scope or the answer that started it).
    review_id: Option<ReviewNodeId>,
    /// A write that starts the review is on its way.
    starting: bool,
    /// The review is being read because a write came before any value (module docs).
    reading: bool,
    /// Discard was asked while the review was being started: delete it once it exists.
    discard_after_start: bool,
    waiting: Vec<Waiting>,
    submitting: Option<ReviewEvent>,
    _sync: Subscription,
}

impl EventEmitter<PendingReviewEvent> for PendingReview {}

impl std::fmt::Debug for PendingReview {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PendingReview")
            .field("review_id", &self.review_id)
            .field("starting", &self.starting)
            .field("waiting", &self.waiting.len())
            .field("submitting", &self.submitting)
            .finish_non_exhaustive()
    }
}

impl PendingReview {
    /// The review of pull request `number` in `repo`, shown from the cache at once. Call
    /// [`PendingReview::set_shown`] while a view shows it, so it revalidates.
    pub fn new(
        repo: RemoteRepo,
        number: u64,
        context: GitHubContext,
        cx: &mut Context<'_, Self>,
    ) -> PendingReview {
        let scope = PendingReviewScope { repo, number };
        let sync_context = context.clone();
        let sync = cx.new(|cx| ScopeSync::new(scope, sync_context, cx));
        let observe = cx.observe(&sync, |this, sync, cx| {
            this.follow_scope(&sync, cx);
            cx.notify();
        });
        PendingReview {
            sync,
            context,
            review_id: None,
            starting: false,
            reading: false,
            discard_after_start: false,
            waiting: Vec::new(),
            submitting: None,
            _sync: observe,
        }
    }

    /// The scope behind it (for its problem and loading state).
    pub fn sync(&self) -> &Entity<ScopeSync<PendingReviewScope>> {
        &self.sync
    }

    /// A view started or stopped showing the review.
    pub fn set_shown(&mut self, shown: bool, cx: &mut Context<'_, Self>) {
        self.sync.update(cx, |sync, cx| sync.set_shown(shown, cx));
    }

    /// Whether the pull request's node id and head are known, which every write needs.
    pub fn is_ready(&self, cx: &gpui::App) -> bool {
        self.sync.read(cx).value().is_some()
    }

    /// The comments of the pending review, oldest first, including those still being sent
    /// ([`is_unconfirmed_comment`]).
    pub fn comments(&self, cx: &gpui::App) -> Vec<PendingComment> {
        let mut comments: Vec<PendingComment> = self
            .sync
            .read(cx)
            .value()
            .and_then(|value| value.state.review.as_ref())
            .map_or_else(Vec::new, |review| review.comments.clone());
        for waiting in &self.waiting {
            match waiting {
                Waiting::Thread(_, shown) | Waiting::Reply { shown, .. } => {
                    comments.push(shown.clone());
                }
                Waiting::Submit { .. } => {}
            }
        }
        comments
    }

    /// How many comments the pending review has, also beyond those read.
    pub fn comment_count(&self, cx: &gpui::App) -> usize {
        let value = self.sync.read(cx).value();
        let listed = value
            .and_then(|value| value.state.review.as_ref())
            .map_or(0, |review| review.comment_count.max(review.comments.len()));
        listed
            + self
                .waiting
                .iter()
                .filter(|waiting| !matches!(waiting, Waiting::Submit { .. }))
                .count()
    }

    /// Whether a pending review exists (or is being started).
    pub fn has_review(&self, cx: &gpui::App) -> bool {
        self.starting
            || self
                .sync
                .read(cx)
                .value()
                .is_some_and(|value| value.state.review.is_some())
    }

    /// The event being submitted, from the click until GitHub answers.
    pub fn submitting(&self) -> Option<ReviewEvent> {
        self.submitting
    }

    /// Adds a comment on lines to the review, starting it when there is none. Shown at once.
    pub fn add_comment(
        &mut self,
        thread: NewReviewThread,
        cx: &mut Context<'_, Self>,
    ) -> Result<(), WriteError> {
        let shown = local_comment(
            &thread.path,
            Some(thread.line),
            thread.start_line,
            &thread.body,
        );
        if let Some(review_id) = self.review_id.clone() {
            let request = WriteRequest::add_review_thread(&review_id, &thread);
            return self.send(
                request,
                "Comment on a line",
                Edit::Thread(Box::new(thread), shown),
                cx,
            );
        }
        if self.starting || self.read_first(cx) {
            self.waiting.push(Waiting::Thread(thread, shown));
            cx.notify();
            return Ok(());
        }
        let (pull_id, head) = self.pull(cx)?;
        let request = WriteRequest::start_review(&pull_id, &head, Some(&thread));
        self.start(request, Edit::Thread(Box::new(thread), shown), cx)
    }

    /// Posts `thread` at once as a single comment, outside the pending review (github.com's
    /// "Add single comment"). Needs the pull request read ([`PendingReview::is_ready`]); the
    /// answer comes as [`PendingReviewEvent::Commented`] or
    /// [`PendingReviewEvent::CommentFailed`].
    pub fn comment_now(
        &mut self,
        thread: NewReviewThread,
        cx: &mut Context<'_, Self>,
    ) -> Result<(), WriteError> {
        let (pull_id, head) = self.pull(cx)?;
        let request = WriteRequest::comment_now(&pull_id, &head, &thread);
        self.send(
            request,
            "Comment on a line",
            Edit::Single(Box::new(thread)),
            cx,
        )
    }

    /// Replies `body` to the thread with node id `thread_id` inside the review, starting the
    /// review when there is none. Shown at once.
    pub fn reply(
        &mut self,
        thread_id: &str,
        path: &str,
        body: &str,
        cx: &mut Context<'_, Self>,
    ) -> Result<(), WriteError> {
        let mut shown = local_comment(path, None, None, body);
        shown.reply_to = Some(thread_id.to_owned());
        if let Some(review_id) = self.review_id.clone() {
            let request =
                WriteRequest::add_review_reply(&review_id, &ThreadNodeId::new(thread_id), body);
            return self.send(request, "Reply in a review", Edit::Add(shown), cx);
        }
        let waiting = Waiting::Reply {
            thread_id: thread_id.to_owned(),
            body: body.to_owned(),
            shown,
        };
        if self.starting || self.read_first(cx) {
            self.waiting.push(waiting);
            cx.notify();
            return Ok(());
        }
        let (pull_id, head) = self.pull(cx)?;
        self.waiting.push(waiting);
        self.start(
            WriteRequest::start_review(&pull_id, &head, None),
            Edit::None,
            cx,
        )
    }

    /// Submits the review as `event` with the summary `body`: the pending review when there is
    /// one, else a review without comments. Marked submitting at once; refused while another
    /// submit is on its way.
    pub fn submit(
        &mut self,
        event: ReviewEvent,
        body: &str,
        cx: &mut Context<'_, Self>,
    ) -> Result<(), WriteError> {
        if self.submitting.is_some() {
            return Ok(());
        }
        let body = body.trim_end().to_owned();
        if self.starting {
            self.submitting = Some(event);
            self.waiting.push(Waiting::Submit { event, body });
            cx.notify();
            return Ok(());
        }
        let request = if let Some(review_id) = &self.review_id {
            WriteRequest::submit_review(review_id, event, &body)
        } else {
            let (pull_id, head) = self.pull(cx)?;
            WriteRequest::review_now(&pull_id, &head, event, &body)
        };
        self.submitting = Some(event);
        cx.notify();
        self.send(request, event.label(), Edit::Submitted(event), cx)
    }

    /// Discards the pending review with its comments; nothing to do when there is none. While
    /// the review is being started, it is deleted once GitHub has made it.
    pub fn discard(&mut self, cx: &mut Context<'_, Self>) -> Result<(), WriteError> {
        let Some(review_id) = self.review_id.clone() else {
            self.waiting.clear();
            self.reading = false;
            if self.starting {
                self.discard_after_start = true;
            }
            cx.notify();
            return Ok(());
        };
        self.waiting.clear();
        let request = WriteRequest::discard_review(&review_id);
        self.send(request, "Discard the review", Edit::Discarded, cx)
    }

    /// Follows the scope's review id: adopts the first one read, and while nothing is on its
    /// way (no start, submit or waiting write) mirrors it, also to none, so a review submitted
    /// or discarded on github.com is not written to again. A review shown only by this run's
    /// own edits (no id yet) changes nothing. Then goes on with what waited for a read.
    fn follow_scope(
        &mut self,
        sync: &Entity<ScopeSync<PendingReviewScope>>,
        cx: &mut Context<'_, Self>,
    ) {
        let read = sync.read(cx);
        let Some(value) = read.value() else {
            let failed = (self.reading && !read.is_fetching())
                .then(|| read.problem())
                .flatten()
                .map(|problem| read_error(problem, &read.scope().repo.host));
            if let Some(error) = failed {
                self.reading = false;
                self.drop_waiting(&error, cx);
                cx.emit(PendingReviewEvent::Failed(error));
            }
            return;
        };
        let scope_id = value.state.review.as_ref().map(|review| review.id.clone());
        let settled = !self.starting && self.submitting.is_none() && self.waiting.is_empty();
        match scope_id {
            Some(id) if !id.is_empty() && (self.review_id.is_none() || settled) => {
                self.review_id = Some(ReviewNodeId::new(id));
            }
            None if settled => self.review_id = None,
            _ => {}
        }
        if self.reading {
            self.reading = false;
            self.after_read(cx);
        }
    }

    /// Whether a write must wait for the review to be read first: nothing was read or cached,
    /// so whether the viewer already has one is unknown. Starts that read.
    fn read_first(&mut self, cx: &mut Context<'_, Self>) -> bool {
        if self.sync.read(cx).value().is_some() {
            return false;
        }
        if !self.reading {
            self.reading = true;
            self.sync.update(cx, ScopeSync::refresh);
        }
        true
    }

    /// The review was read for writes that waited: they go into it, or start one.
    fn after_read(&mut self, cx: &mut Context<'_, Self>) {
        if self.waiting.is_empty() {
            return;
        }
        if self.review_id.is_some() {
            self.send_waiting(cx);
            return;
        }
        let started = self.pull(cx).and_then(|(pull_id, head)| {
            self.start(
                WriteRequest::start_review(&pull_id, &head, None),
                Edit::None,
                cx,
            )
        });
        if let Err(error) = started {
            self.drop_waiting(&error, cx);
            cx.emit(PendingReviewEvent::Failed(error));
        }
    }

    /// Drops what waited for the review, handing back each reply and comment on lines.
    fn drop_waiting(&mut self, error: &WriteError, cx: &mut Context<'_, Self>) {
        for waiting in std::mem::take(&mut self.waiting) {
            match waiting {
                Waiting::Reply {
                    thread_id, body, ..
                } => cx.emit(PendingReviewEvent::ReplyFailed {
                    thread_id,
                    body,
                    error: error.clone(),
                }),
                Waiting::Submit { .. } => self.submitting = None,
                Waiting::Thread(thread, _) => cx.emit(PendingReviewEvent::CommentFailed {
                    thread,
                    error: error.clone(),
                }),
            }
        }
    }

    /// The pull request's node id and head, which starting a review needs.
    fn pull(&self, cx: &gpui::App) -> Result<(PullNodeId, String), WriteError> {
        self.sync
            .read(cx)
            .value()
            .map(|value| {
                (
                    PullNodeId::new(value.state.pull_id.clone()),
                    value.state.head.clone(),
                )
            })
            .ok_or(WriteError::Offline)
    }

    /// The account that sends this repository's writes: the one the repository is bound to
    /// ([`Session::account_for_repo`]), else the host's default.
    ///
    /// [`Session::account_for_repo`]: crate::Session::account_for_repo
    fn account(&self, cx: &gpui::App) -> Result<AccountKey, WriteError> {
        let repo = self.sync.read(cx).scope().repo.clone();
        self.context
            .session
            .read(cx)
            .account_for_repo(&repo)
            .map(|account| account.key.clone())
            .ok_or(WriteError::SignedOut { host: repo.host })
    }

    /// Sends a write that starts the review; writes made meanwhile wait for its id.
    fn start(
        &mut self,
        request: WriteRequest,
        edit: Edit,
        cx: &mut Context<'_, Self>,
    ) -> Result<(), WriteError> {
        self.starting = true;
        let result = self.send(request, "Start a review", edit, cx);
        if result.is_err() {
            self.starting = false;
        }
        result
    }

    /// Submits `request` with `edit` shown at once, and handles the answer.
    fn send(
        &mut self,
        request: WriteRequest,
        label: &str,
        edit: Edit,
        cx: &mut Context<'_, Self>,
    ) -> Result<(), WriteError> {
        let account = self.account(cx)?;
        let number = self.sync.read(cx).scope().number;
        let write = NewWrite::new(account, format!("{label} on #{number}"), request);
        let shown = edit.clone();
        let sent = self.sync.update(cx, |sync, cx| {
            sync.write(write, move |value| shown.apply(&mut value.state), cx)
        });
        // The write goes on in the queue even if this model is dropped; the answer is only
        // needed while it lives.
        cx.spawn(async move |this, cx| {
            let result = sent.await;
            this.update(cx, |this, cx| this.answered(&edit, result, cx))
                .ok();
        })
        .detach();
        cx.notify();
        Ok(())
    }

    /// Takes GitHub's answer to a write: the review id from a start, events for submit and
    /// discard, and the writes that waited for the id.
    fn answered(
        &mut self,
        edit: &Edit,
        result: Result<Bytes, WriteError>,
        cx: &mut Context<'_, Self>,
    ) {
        // Only a refused write was rolled back; a 2xx answer may have made its change.
        let refused = result.is_err();
        // A single comment is never the start, even while one is on its way.
        let started = self.starting && !matches!(edit, Edit::Single(_));
        // A 2xx answer that does not decode counts as an answer without ids: a start then
        // fails below rather than dropping what waited for it.
        let answer = result.map(|body| ReviewWriteAnswer::from_body(&body).unwrap_or_default());
        let answer = match answer {
            Ok(answer) if started && answer.review_id.is_none() => {
                tracing::warn!("starting a review answered no review id");
                Err(WriteError::Incomplete)
            }
            answer => answer,
        };
        match (edit, answer) {
            (Edit::Submitted(event), Ok(_)) => {
                self.submitting = None;
                self.review_id = None;
                cx.emit(PendingReviewEvent::Submitted(*event));
            }
            (Edit::Discarded, Ok(_)) => {
                self.review_id = None;
                cx.emit(PendingReviewEvent::Discarded);
            }
            (Edit::Single(thread), Ok(_)) => {
                cx.emit(PendingReviewEvent::Commented((**thread).clone()));
            }
            (_, Ok(answer)) => {
                if self.starting {
                    self.starting = false;
                    // Always an id here: a start without one is an error above.
                    self.review_id = answer.review_id.map(ReviewNodeId::new);
                    if std::mem::take(&mut self.discard_after_start) {
                        self.waiting.clear();
                        if let Err(error) = self.discard(cx) {
                            cx.emit(PendingReviewEvent::Failed(error));
                        }
                    } else {
                        self.send_waiting(cx);
                    }
                }
            }
            (_, Err(error)) => {
                if matches!(edit, Edit::Submitted(_)) {
                    self.submitting = None;
                }
                let discarded = started && std::mem::take(&mut self.discard_after_start);
                if started {
                    // Nothing that waited for the review can go now.
                    self.starting = false;
                    self.drop_waiting(&error, cx);
                }
                match edit {
                    // The review was never made, which is what the discard wanted.
                    _ if discarded => cx.emit(PendingReviewEvent::Discarded),
                    // A comment GitHub refused comes back under its lines; one answered
                    // without a review id may be on GitHub and stays shown as pending.
                    Edit::Thread(thread, _) | Edit::Single(thread) if refused => {
                        let thread = (**thread).clone();
                        // No answer or a server error says nothing of whether GitHub made it.
                        cx.emit(
                            if matches!(error, WriteError::TimedOut | WriteError::Unavailable) {
                                PendingReviewEvent::CommentUnsure {
                                    thread,
                                    error: error.clone(),
                                }
                            } else {
                                PendingReviewEvent::CommentFailed {
                                    thread,
                                    error: error.clone(),
                                }
                            },
                        );
                        // A start that failed is the review's failure too: a submit that
                        // waited for it learns why it never went.
                        if started {
                            cx.emit(PendingReviewEvent::Failed(error));
                        }
                    }
                    Edit::Add(shown) if shown.reply_to.is_some() => {
                        let thread_id = shown.reply_to.clone().unwrap_or_default();
                        let body = shown.body.clone();
                        let sent = shown.created_at;
                        // As for a comment on lines: no answer says nothing of whether
                        // GitHub made it.
                        cx.emit(
                            if matches!(error, WriteError::TimedOut | WriteError::Unavailable) {
                                PendingReviewEvent::ReplyUnsure {
                                    thread_id,
                                    body,
                                    sent,
                                    error,
                                }
                            } else {
                                PendingReviewEvent::ReplyFailed {
                                    thread_id,
                                    body,
                                    error,
                                }
                            },
                        );
                    }
                    _ => cx.emit(PendingReviewEvent::Failed(error)),
                }
            }
        }
        cx.notify();
    }

    /// Sends what waited for the review's id, in order.
    fn send_waiting(&mut self, cx: &mut Context<'_, Self>) {
        let Some(review_id) = self.review_id.clone() else {
            // Unreachable: `answered` turns a start without an id into an error. Should it
            // happen, what waited goes back to the composers rather than vanishing.
            debug_assert!(self.waiting.is_empty(), "a started review answered no id");
            self.drop_waiting(&WriteError::Incomplete, cx);
            cx.emit(PendingReviewEvent::Failed(WriteError::Incomplete));
            return;
        };
        for waiting in std::mem::take(&mut self.waiting) {
            let sent = match waiting {
                Waiting::Thread(thread, shown) => self.send(
                    WriteRequest::add_review_thread(&review_id, &thread),
                    "Comment on a line",
                    Edit::Thread(Box::new(thread), shown),
                    cx,
                ),
                Waiting::Reply {
                    thread_id,
                    body,
                    shown,
                } => self.send(
                    WriteRequest::add_review_reply(
                        &review_id,
                        &ThreadNodeId::new(thread_id),
                        &body,
                    ),
                    "Reply in a review",
                    Edit::Add(shown),
                    cx,
                ),
                Waiting::Submit { event, body } => self.send(
                    WriteRequest::submit_review(&review_id, event, &body),
                    event.label(),
                    Edit::Submitted(event),
                    cx,
                ),
            };
            if let Err(error) = sent {
                cx.emit(PendingReviewEvent::Failed(error));
            }
        }
    }
}

/// The write error for a review that could not be read before a write that waited for it.
fn read_error(problem: &ScopeProblem, host: &str) -> WriteError {
    match problem {
        ScopeProblem::NoAccount | ScopeProblem::SignedOut => WriteError::SignedOut {
            host: host.to_owned(),
        },
        ScopeProblem::RateLimited { until } => WriteError::RateLimited { until: *until },
        ScopeProblem::NoAccess => WriteError::NoAccess,
        ScopeProblem::SsoRequired { url } => WriteError::SsoRequired { url: url.clone() },
        ScopeProblem::Unavailable => WriteError::Unavailable,
        ScopeProblem::Offline | ScopeProblem::Failed(_) => WriteError::Offline,
    }
}

/// How a write changes the shown review until GitHub confirms it.
#[derive(Debug, Clone)]
enum Edit {
    None,
    /// A reply, shown at once.
    Add(PendingComment),
    /// A comment on lines added to the review, shown at once; the thread is kept so a failure
    /// hands it back.
    Thread(Box<NewReviewThread>, PendingComment),
    /// A single comment: shown once GitHub has it (the threads are read again).
    Single(Box<NewReviewThread>),
    Submitted(ReviewEvent),
    Discarded,
}

impl Edit {
    fn apply(&self, state: &mut PendingReviewState) {
        match self {
            Edit::None | Edit::Single(_) => {}
            Edit::Add(comment) | Edit::Thread(_, comment) => {
                let review = state.review.get_or_insert_with(|| PendingReviewData {
                    id: String::new(),
                    database_id: None,
                    body: String::new(),
                    created_at: comment.created_at,
                    commit: None,
                    comments: Vec::new(),
                    comment_count: 0,
                });
                if !review.comments.iter().any(|shown| shown.id == comment.id) {
                    review.comments.push(comment.clone());
                    review.comment_count += 1;
                }
            }
            Edit::Submitted(_) | Edit::Discarded => state.review = None,
        }
    }
}

/// A comment shown before GitHub confirmed it.
fn local_comment(
    path: &str,
    line: Option<u64>,
    start_line: Option<u64>,
    body: &str,
) -> PendingComment {
    PendingComment {
        id: format!(
            "{LOCAL_PREFIX}{}",
            NEXT_LOCAL.fetch_add(1, Ordering::Relaxed)
        ),
        database_id: None,
        body: body.to_owned(),
        path: path.to_owned(),
        line,
        start_line,
        original_line: line,
        original_start_line: start_line,
        outdated: false,
        created_at: crate::wall_clock::now(),
        reply_to: None,
    }
}
