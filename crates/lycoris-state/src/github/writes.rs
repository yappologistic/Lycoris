//! [`GitHubWrites`]: every write to GitHub, sent one at a time per account, never retried on
//! its own, and never lost silently.
//!
//! # Lifecycle of a write
//!
//! 1. A feature builds a [`NewWrite`]: the account, a label in plain words ("Comment on #42"),
//!    the [`WriteRequest`] (plain data built by the `lycoris-github` feature module) and the
//!    sync keys of the scopes it changes. It submits it with [`GitHubWrites::submit`], or with
//!    [`ScopeSync::write`](crate::ScopeSync::write), which also shows the change at once.
//! 2. The write is recorded in the app database (`DataDb` `pending_writes`) and queued behind
//!    the account's earlier writes. The transport's scheduler keeps writes to a host serial and
//!    at least a second apart.
//! 3. It is sent once. Success emits [`WriteEvent::Confirmed`] (scopes refresh); failure emits
//!    [`WriteEvent::Failed`] with a [`WriteError`] for the inline message where the change was
//!    made, and the optimistic change is rolled back. A failed write is reported, not retried,
//!    and its record is deleted, with one exception: when nobody shows the failure (a write left
//!    from a previous run and retried from the list, or one whose view closed) and it may go
//!    through later ([`WriteError::is_transient`]: offline, no answer, rate limited, GitHub
//!    unavailable, signed out, single sign-on), it goes back to the list as
//!    [`WriteState::NotSent`] with its record kept, so a typed comment never disappears because
//!    of an outage. Each answer is reported to the [`Session`] like a read's (online, offline,
//!    rate limited, signed out).
//! 4. A write still recorded when the app quit comes back on the next start
//!    ([`GitHubWrites::load`]) as [`WriteState::NotSent`], with [`GitHubWrites::retry`] and
//!    [`GitHubWrites::discard`]. It is never replayed by itself, because the user may no longer
//!    want it.
//!
//! # Writes that may have been sent
//!
//! Just before a write goes out, its record is marked as sending. A write that was still
//! queued at quit certainly was not sent; one that was on its way may have reached GitHub, and
//! comes back with [`WriteEntry::may_have_been_sent`]. Retrying it follows
//! [`Resend`](lycoris_github::Resend), so a second copy never duplicates a change unnoticed:
//!
//! - a write whose second copy changes nothing (`PATCH`, `PUT`, `DELETE`, reactions) is sent;
//! - a new comment is looked up first: when the viewer made an identical comment since the write
//!   was recorded, the write is confirmed with that comment and nothing is sent; when there were
//!   too many comments to tell, nothing is sent either: it stays [`WriteState::NotSent`] and
//!   from then on asks first like the writes below ([`WriteError::Unconfirmed`]);
//! - anything else (a new issue, a re-run) is not sent by [`GitHubWrites::retry`]; the user
//!   confirms ([`WriteEntry::retry_needs_confirmation`]) and the app calls
//!   [`GitHubWrites::retry_anyway`].
//!
//! ```no_run
//! # use gpui::{App, AppContext as _, Entity};
//! # use lycoris_state::{GitHubWrites, NewWrite};
//! # use lycoris_store::AccountKey;
//! # fn comment(writes: Entity<GitHubWrites>, account: AccountKey, cx: &mut App) {
//! use lycoris_github::WriteRequest;
//! let request = WriteRequest::post(
//!     &["repos", "octo", "hello", "issues", "42", "comments"],
//!     Some(serde_json::json!({ "body": "Looks good" })),
//! );
//! let write = NewWrite::new(account, "Comment on #42", request)
//!     .refreshes("https://api.github.com/issue:octo/hello#42");
//! let sent = writes.update(cx, |writes, cx| writes.submit(write, cx));
//! // Await `sent.result` in a task kept in a field: `Ok(body)` or the inline `WriteError`.
//! # }
//! ```
//!
//! # Races
//!
//! Writes that can race send what the user saw (`sha` on merge, `expectedHeadOid`, the issue
//! state on close); GitHub's refusal of a stale write (409 Conflict, 412 Precondition Failed)
//! becomes [`WriteError::Changed`]: "This changed on GitHub; refresh and try again".

use std::collections::HashMap;
use std::sync::Arc;

use bytes::Bytes;
use chrono::{DateTime, Utc};
use futures::channel::oneshot;
use gpui::{AppContext as _, AsyncApp, Context, Entity, EventEmitter, Task, WeakEntity};
use lycoris_github::{ApiError, Delivery, Resend, TransportError, WriteRequest};
use lycoris_store::{AccountKey, DataDb, NewPendingWrite, PendingWriteId, RepoId};
use serde::{Deserialize, Serialize};

use crate::session::Session;

/// The `kind` column of every write this queue records.
const WRITE_KIND: &str = "github";

/// A write to submit.
#[derive(Debug, Clone)]
pub struct NewWrite {
    /// The account whose token sends it.
    pub account: AccountKey,
    /// The local repository it concerns, if any (kept with the record).
    pub repo: Option<RepoId>,
    /// What it does, in plain words, for lists of pending writes: "Comment on #42".
    pub label: String,
    /// What goes on the wire.
    pub request: WriteRequest,
    /// The sync keys ([`ScopeSync::sync_key`](crate::ScopeSync::sync_key)) of the scopes the
    /// write changes; they revalidate when it is confirmed.
    pub scopes: Vec<String>,
}

impl NewWrite {
    /// A write by `account` with no scopes to refresh.
    pub fn new(account: AccountKey, label: impl Into<String>, request: WriteRequest) -> NewWrite {
        NewWrite {
            account,
            repo: None,
            label: label.into(),
            request,
            scopes: Vec::new(),
        }
    }

    /// Adds a scope to refresh once the write is confirmed.
    #[must_use]
    pub fn refreshes(mut self, sync_key: impl Into<String>) -> NewWrite {
        self.scopes.push(sync_key.into());
        self
    }

    /// Records the local repository it concerns.
    #[must_use]
    pub fn in_repository(mut self, repo: RepoId) -> NewWrite {
        self.repo = Some(repo);
        self
    }
}

/// A write's id for this run of the app.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct WriteId(u64);

/// Where a write stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteState {
    /// Waiting behind earlier writes of the same account.
    Queued,
    /// On its way to GitHub.
    Sending,
    /// Left over from a previous run of the app: shown with Retry and Discard.
    NotSent,
}

/// A write that has not finished, as lists show it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteEntry {
    /// Its id.
    pub id: WriteId,
    /// The account that sends it.
    pub account: AccountKey,
    /// What it does, in plain words.
    pub label: String,
    /// When the user made the change.
    pub created_at: DateTime<Utc>,
    /// Where it stands.
    pub state: WriteState,
    /// Whether [`GitHubWrites::retry`] can send it (false for a record this build cannot read).
    pub can_retry: bool,
    /// Left over from a previous run while it was on its way: GitHub may have received it.
    /// Only ever true for [`WriteState::NotSent`].
    pub may_have_been_sent: bool,
    /// What sending it a second time would do (see the module docs).
    pub resend: Resend,
}

impl WriteEntry {
    /// Whether the user must confirm before it is sent again: it may have reached GitHub, and
    /// a second copy could make the change twice without a way to check first. Retry with
    /// [`GitHubWrites::retry_anyway`] once confirmed.
    pub fn retry_needs_confirmation(&self) -> bool {
        self.may_have_been_sent && self.resend == Resend::Ask
    }
}

/// Why a write did not go through, in the words the inline error shows.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WriteError {
    /// Nobody is signed in with the write's account (it signed out meanwhile).
    #[error("Sign in to {host} to send this.")]
    SignedOut {
        /// The account's host.
        host: String,
    },
    /// GitHub refused a stale write: what the user saw changed on GitHub.
    #[error("This changed on GitHub; refresh and try again.")]
    Changed,
    /// No connection.
    #[error("Couldn't reach GitHub. Nothing was sent.")]
    Offline,
    /// GitHub did not answer in time, or the connection dropped before its answer: the change
    /// may or may not have been made.
    #[error("GitHub didn't answer; the change may have been sent. Refresh before trying again.")]
    TimedOut,
    /// GitHub failed with a server error (5xx): an outage on its side, not a refusal.
    #[error("GitHub is having trouble right now; try again in a moment.")]
    Unavailable,
    /// GitHub is rate-limiting requests.
    #[error("GitHub is rate-limiting Lycoris. Nothing was sent; try again later.")]
    RateLimited {
        /// When requests may go again.
        until: DateTime<Utc>,
    },
    /// The token may not do this here (403 or 404).
    #[error("You don't have permission to do this on GitHub.")]
    NoAccess,
    /// An organization enforces SAML single sign-on and this token is not authorized for it.
    #[error("Single sign-on is required for this organization. Authorize Lycoris, then try again.")]
    SsoRequired {
        /// GitHub's page that authorizes the token (it expires after about an hour).
        url: String,
    },
    /// 410 Gone: what the write changes was deleted, or the feature is turned off for the
    /// repository (creating an issue where issues are off).
    #[error("GitHub says this is gone: it was deleted or turned off.")]
    Gone,
    /// GitHub refused it; its own words.
    #[error("GitHub refused this: {0}")]
    Refused(String),
    /// The write was discarded before it was sent.
    #[error("The change was discarded.")]
    Discarded,
    /// A comment that may already be on GitHub could not be looked up: more comments were made
    /// since than the lookup reads. Nothing was sent; the write stays, and sending it again
    /// asks first ([`WriteEntry::retry_needs_confirmation`]).
    #[error("Couldn't tell whether this comment was already posted. Check on GitHub first.")]
    Unconfirmed,
    /// GitHub accepted the write (2xx) but its answer lacked what the next step needs (a
    /// started review's id): the change may be on GitHub, and what waited for it was not sent.
    #[error(
        "GitHub's answer was incomplete; the change may have been sent. Refresh before trying again."
    )]
    Incomplete,
}

impl WriteError {
    /// Sorts a failed send into what the user is told. A 401 is [`WriteError::SignedOut`]
    /// only where the host is known ([`GitHubWrites`] maps it); here it reads as a refusal.
    pub fn from_api(error: &ApiError) -> WriteError {
        match error {
            ApiError::Http { status, .. } if status.is_server_error() => WriteError::Unavailable,
            ApiError::Http { status, .. } if matches!(status.as_u16(), 409 | 412) => {
                WriteError::Changed
            }
            ApiError::Http { status, .. } if status.as_u16() == 403 => WriteError::NoAccess,
            ApiError::Http { status, .. } if status.as_u16() == 410 => WriteError::Gone,
            ApiError::SsoRequired { url } => WriteError::SsoRequired { url: url.clone() },
            ApiError::NotFound => WriteError::NoAccess,
            ApiError::RateLimited { reset_at } => WriteError::RateLimited { until: *reset_at },
            ApiError::Transport(TransportError::Connect(_)) => WriteError::Offline,
            ApiError::Transport(TransportError::Throttled { until }) => {
                WriteError::RateLimited { until: *until }
            }
            ApiError::Transport(TransportError::Timeout(_) | TransportError::Other(_)) => {
                WriteError::TimedOut
            }
            ApiError::Validation { messages } | ApiError::GraphQl { messages } => {
                WriteError::Refused(messages.join("; "))
            }
            other => WriteError::Refused(other.to_string()),
        }
    }

    /// Whether the same write may go through later without changing it: offline, no answer,
    /// rate limited, GitHub unavailable, signed out, or single sign-on to authorize. The rest
    /// are GitHub's answers about the write itself (refused, changed, gone, no access).
    pub fn is_transient(&self) -> bool {
        matches!(
            self,
            WriteError::Offline
                | WriteError::TimedOut
                | WriteError::Unavailable
                | WriteError::RateLimited { .. }
                | WriteError::SignedOut { .. }
                | WriteError::SsoRequired { .. }
        )
    }

    /// Whether GitHub certainly did not receive the write: it was never sent, or refused
    /// before it was read (no connection, rate limited, signed out, single sign-on to
    /// authorize: GitHub answers that 403 before it runs the write).
    fn certainly_unsent(&self) -> bool {
        matches!(
            self,
            WriteError::Offline
                | WriteError::RateLimited { .. }
                | WriteError::SignedOut { .. }
                | WriteError::SsoRequired { .. }
        )
    }
}

/// What happened to a write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteEvent {
    /// The write is queued; [`GitHubWrites::entries`] changed.
    Queued(WriteId),
    /// GitHub accepted it; `scopes` should revalidate.
    Confirmed {
        /// The write.
        id: WriteId,
        /// The sync keys it changed.
        scopes: Vec<String>,
    },
    /// It failed (or was discarded); roll its optimistic change back and show `error`.
    Failed {
        /// The write.
        id: WriteId,
        /// Why, in plain words.
        error: WriteError,
    },
    /// The list of unfinished writes changed (a write was loaded, retried or discarded).
    EntriesChanged,
}

/// A submitted write: its id, and its outcome once GitHub answers.
pub struct SubmittedWrite {
    /// The write's id (optimistic changes and events refer to it).
    pub id: WriteId,
    /// Resolves with the response body (the REST body, or the GraphQL `data` object) or the
    /// error the inline message shows.
    pub result: Task<Result<Bytes, WriteError>>,
}

impl std::fmt::Debug for SubmittedWrite {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SubmittedWrite")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

/// What the database keeps of a write, so it can be shown and retried after a restart.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Record {
    label: String,
    request: WriteRequest,
    #[serde(default)]
    scopes: Vec<String>,
    /// When it last started on its way to GitHub; set just before sending.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sending_since: Option<DateTime<Utc>>,
}

/// One unfinished write.
struct Item {
    entry: WriteEntry,
    record: Option<Record>,
    /// The database row, once recorded (`None` while recording, or if recording failed).
    row: Option<PendingWriteId>,
    /// Recording the row, or updating its record after a failure; the sender and `forget`
    /// wait for it, so the row exists while the write is sent and no older record lands
    /// after a newer one.
    recording: Option<Task<Option<PendingWriteId>>>,
    reply: Option<oneshot::Sender<Result<Bytes, WriteError>>>,
    /// Look on GitHub for the write before sending it (a retried comment that may have been
    /// sent).
    check_first: bool,
}

/// The serial write queue of every account. A GPUI entity; one per app.
pub struct GitHubWrites {
    session: Entity<Session>,
    data: Arc<DataDb>,
    items: Vec<Item>,
    next_id: u64,
    /// The sender of each account with writes queued (latest wins; one per account).
    senders: HashMap<AccountKey, Task<()>>,
    load: Option<Task<()>>,
}

impl EventEmitter<WriteEvent> for GitHubWrites {}

impl std::fmt::Debug for GitHubWrites {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitHubWrites")
            .field("entries", &self.entries())
            .finish_non_exhaustive()
    }
}

impl GitHubWrites {
    /// An empty queue sending with `session`'s clients and recording in `data`. Call
    /// [`GitHubWrites::load`] once at start to bring back writes a previous run left.
    pub fn new(session: Entity<Session>, data: Arc<DataDb>) -> GitHubWrites {
        GitHubWrites {
            session,
            data,
            items: Vec::new(),
            next_id: 0,
            senders: HashMap::new(),
            load: None,
        }
    }

    /// Reads the writes a previous run left recorded and lists them as
    /// [`WriteState::NotSent`]. Nothing is sent.
    pub fn load(&mut self, cx: &mut Context<'_, Self>) {
        let data = self.data.clone();
        let read = cx.background_spawn(async move { data.pending_writes() });
        self.load = Some(cx.spawn(async move |this, cx| {
            let rows = match read.await {
                Ok(rows) => rows,
                Err(error) => {
                    tracing::warn!(%error, "could not read the GitHub writes left unsent");
                    return;
                }
            };
            let _ = this.update(cx, |writes, cx| {
                writes.load = None;
                for row in rows.into_iter().filter(|row| row.kind == WRITE_KIND) {
                    let record = serde_json::from_slice::<Record>(&row.record).ok();
                    let label = record.as_ref().map_or_else(
                        || "A change from an older version".to_owned(),
                        |record| record.label.clone(),
                    );
                    let id = writes.allocate();
                    writes.items.push(Item {
                        entry: WriteEntry {
                            id,
                            account: row.account,
                            label,
                            created_at: row.created_at,
                            state: WriteState::NotSent,
                            can_retry: record.is_some(),
                            may_have_been_sent: record
                                .as_ref()
                                .is_some_and(|record| record.sending_since.is_some()),
                            resend: record
                                .as_ref()
                                .map_or(Resend::Ask, |record| record.request.resend()),
                        },
                        record,
                        row: Some(row.id),
                        recording: None,
                        reply: None,
                        check_first: false,
                    });
                }
                cx.emit(WriteEvent::EntriesChanged);
                cx.notify();
            });
        }));
    }

    /// Every unfinished write, oldest first.
    pub fn entries(&self) -> Vec<WriteEntry> {
        self.items.iter().map(|item| item.entry.clone()).collect()
    }

    /// Whether a write is unfinished (queued, sending or not sent).
    pub fn is_pending(&self, id: WriteId) -> bool {
        self.items.iter().any(|item| item.entry.id == id)
    }

    /// Queues `write` behind the account's earlier writes and records it, so it survives a quit.
    pub fn submit(&mut self, write: NewWrite, cx: &mut Context<'_, Self>) -> SubmittedWrite {
        let id = self.allocate();
        let resend = write.request.resend();
        let record = Record {
            label: write.label.clone(),
            request: write.request,
            scopes: write.scopes,
            sending_since: None,
        };
        let created_at = Utc::now();
        let recording = self.record(&write.account, write.repo, &record, created_at, cx);
        let (reply, result) = oneshot::channel();
        self.items.push(Item {
            entry: WriteEntry {
                id,
                account: write.account.clone(),
                label: write.label,
                created_at,
                state: WriteState::Queued,
                can_retry: true,
                may_have_been_sent: false,
                resend,
            },
            record: Some(record),
            row: None,
            recording: Some(recording),
            reply: Some(reply),
            check_first: false,
        });
        cx.emit(WriteEvent::Queued(id));
        cx.notify();
        self.ensure_sender(write.account, cx);
        SubmittedWrite {
            id,
            result: cx.background_spawn(async move {
                result.await.unwrap_or(Err(WriteError::Discarded))
            }),
        }
    }

    /// Sends a write a previous run left, behind the account's queued writes, and returns
    /// whether it was queued. Does nothing unless it is [`WriteState::NotSent`] and readable.
    /// A write that may have been sent is looked up on GitHub first when it can be, and is not
    /// queued when the user must confirm it ([`WriteEntry::retry_needs_confirmation`]).
    pub fn retry(&mut self, id: WriteId, cx: &mut Context<'_, Self>) -> bool {
        let needs_confirmation = self
            .items
            .iter()
            .find(|item| item.entry.id == id)
            .is_some_and(|item| item.entry.retry_needs_confirmation());
        !needs_confirmation && self.requeue(id, cx)
    }

    /// Sends a write a previous run left even though it may have reached GitHub already: the
    /// user confirmed. Returns whether it was queued (see [`GitHubWrites::retry`]).
    pub fn retry_anyway(&mut self, id: WriteId, cx: &mut Context<'_, Self>) -> bool {
        self.requeue(id, cx)
    }

    /// Queues a write left from a previous run again; a comment that may have been sent is
    /// looked up first.
    fn requeue(&mut self, id: WriteId, cx: &mut Context<'_, Self>) -> bool {
        let Some(item) = self.items.iter_mut().find(|item| item.entry.id == id) else {
            return false;
        };
        if item.entry.state != WriteState::NotSent || item.record.is_none() {
            return false;
        }
        item.check_first = item.entry.may_have_been_sent && item.entry.resend == Resend::Check;
        // Moved to the back: it is sent after the writes queued before the user retried it.
        item.entry.state = WriteState::Queued;
        let account = item.entry.account.clone();
        if let Some(index) = self.items.iter().position(|item| item.entry.id == id) {
            let item = self.items.remove(index);
            self.items.push(item);
        }
        cx.emit(WriteEvent::EntriesChanged);
        cx.notify();
        self.ensure_sender(account, cx);
        true
    }

    /// Drops a write that has not been sent (not sent from a previous run, or still queued),
    /// deleting its record. A write being sent cannot be called back.
    pub fn discard(&mut self, id: WriteId, cx: &mut Context<'_, Self>) {
        let Some(index) = self.items.iter().position(|item| {
            item.entry.id == id
                && matches!(item.entry.state, WriteState::NotSent | WriteState::Queued)
        }) else {
            return;
        };
        let item = self.items.remove(index);
        self.forget(item.row, item.recording, cx);
        if let Some(reply) = item.reply {
            let _ = reply.send(Err(WriteError::Discarded));
        }
        if item.entry.state == WriteState::Queued {
            cx.emit(WriteEvent::Failed {
                id,
                error: WriteError::Discarded,
            });
        }
        cx.emit(WriteEvent::EntriesChanged);
        cx.notify();
    }

    fn allocate(&mut self) -> WriteId {
        self.next_id += 1;
        WriteId(self.next_id)
    }

    /// Records a write in the background; the task yields its row.
    fn record(
        &self,
        account: &AccountKey,
        repo: Option<RepoId>,
        record: &Record,
        created_at: DateTime<Utc>,
        cx: &mut Context<'_, Self>,
    ) -> Task<Option<PendingWriteId>> {
        let data = self.data.clone();
        let account = account.clone();
        let encoded = serde_json::to_vec(record);
        cx.background_spawn(async move {
            let encoded = match encoded {
                Ok(encoded) => encoded,
                Err(error) => {
                    tracing::warn!(%error, "could not encode a GitHub write");
                    return None;
                }
            };
            let row = NewPendingWrite {
                account: &account,
                repo,
                kind: WRITE_KIND,
                created_at,
                record: &encoded,
            };
            data.queue_write(&row)
                .inspect_err(|error| {
                    // It is still sent; it only would not come back after a quit.
                    tracing::warn!(%error, "could not record a GitHub write");
                })
                .ok()
        })
    }

    /// Deletes a write's record (waiting for it to be recorded first, if need be).
    fn forget(
        &self,
        row: Option<PendingWriteId>,
        recording: Option<Task<Option<PendingWriteId>>>,
        cx: &mut Context<'_, Self>,
    ) {
        let data = self.data.clone();
        cx.background_spawn(async move {
            let row = match recording {
                Some(recording) => recording.await,
                None => row,
            };
            if let Some(row) = row
                && let Err(error) = data.delete_write(row)
            {
                tracing::warn!(%error, "could not delete a finished GitHub write");
            }
        })
        .detach();
    }

    /// Starts the account's sender unless one runs.
    fn ensure_sender(&mut self, account: AccountKey, cx: &mut Context<'_, Self>) {
        if self.senders.contains_key(&account) {
            return;
        }
        let key = account.clone();
        let task = cx.spawn(async move |this, cx| send_queued(this, key, cx).await);
        self.senders.insert(account, task);
    }

    /// Takes the account's oldest queued write and marks it sending.
    fn next_for(&mut self, account: &AccountKey) -> Option<Outgoing> {
        let item = self.items.iter_mut().find(|item| {
            &item.entry.account == account && item.entry.state == WriteState::Queued
        })?;
        item.entry.state = WriteState::Sending;
        let check = item
            .check_first
            .then(|| (item.entry.account.login.clone(), item.entry.created_at));
        Some(Outgoing {
            id: item.entry.id,
            record: item.record.clone()?,
            recording: item.recording.take(),
            row: item.row,
            check,
        })
    }

    /// Finishes a write: removes it, deletes its record, answers its submitter and tells
    /// subscribers. A transient failure nobody would see (module docs, step 3) keeps the write
    /// as [`WriteState::NotSent`] with its record instead.
    fn finish(
        &mut self,
        id: WriteId,
        row: Option<PendingWriteId>,
        result: Result<Bytes, WriteError>,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(index) = self.items.iter().position(|item| item.entry.id == id) else {
            return;
        };
        let unseen = self
            .items
            .get(index)
            .is_some_and(|item| item.reply.as_ref().is_none_or(oneshot::Sender::is_canceled));
        if let Err(error) = &result
            && (*error == WriteError::Unconfirmed || error.is_transient() && unseen)
        {
            self.keep_unsent(index, row, error, cx);
            return;
        }
        let item = self.items.remove(index);
        self.forget(row.or(item.row), None, cx);
        let scopes = item.record.map_or_else(Vec::new, |record| record.scopes);
        let event = match &result {
            Ok(_) => WriteEvent::Confirmed { id, scopes },
            Err(error) => {
                tracing::warn!(label = item.entry.label, %error, "a GitHub write failed");
                WriteEvent::Failed {
                    id,
                    error: error.clone(),
                }
            }
        };
        if let Some(reply) = item.reply {
            let _ = reply.send(result);
        }
        cx.emit(event);
        cx.emit(WriteEvent::EntriesChanged);
        cx.notify();
    }
}

impl GitHubWrites {
    /// Puts the write at `index`, which failed with transient `error` and has nobody to show
    /// it, back in the list as [`WriteState::NotSent`], keeping its record for the next start.
    /// Whether it may have reached GitHub follows its record: marked as sending unless `error`
    /// says this attempt was certainly not received, in which case the mark this attempt put on
    /// is taken off again. A mark an earlier attempt left (a write that may have been sent
    /// before the last quit) stays: this attempt failing says nothing about that one.
    fn keep_unsent(
        &mut self,
        index: usize,
        row: Option<PendingWriteId>,
        error: &WriteError,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(item) = self.items.get_mut(index) else {
            return;
        };
        tracing::warn!(label = item.entry.label, %error, "a GitHub write failed; kept to retry");
        item.row = row.or(item.row);
        item.reply = None;
        item.check_first = false;
        item.entry.state = WriteState::NotSent;
        if *error == WriteError::Unconfirmed {
            // The lookup cannot settle it: the user decides, as for a write it cannot check.
            item.entry.resend = Resend::Ask;
        }
        let sent = item
            .record
            .as_ref()
            .is_some_and(|record| record.sending_since.is_some());
        if error.certainly_unsent() {
            if !item.entry.may_have_been_sent
                && let (Some(record), Some(row)) = (item.record.as_mut(), item.row)
                && record.sending_since.take().is_some()
            {
                let data = self.data.clone();
                let encoded = serde_json::to_vec(record);
                // Kept as the item's `recording`: a retry marks the record as sending only
                // after this update lands, so a crash then still reads "may have been sent".
                item.recording = Some(cx.background_spawn(async move {
                    match encoded.map(|encoded| data.update_write_record(row, &encoded)) {
                        Ok(Ok(_)) => {}
                        Ok(Err(error)) => {
                            tracing::warn!(%error, "could not update a GitHub write's record");
                        }
                        Err(error) => tracing::warn!(%error, "could not encode a GitHub write"),
                    }
                    Some(row)
                }));
            }
        } else {
            item.entry.may_have_been_sent |= sent;
        }
        let id = item.entry.id;
        cx.emit(WriteEvent::Failed {
            id,
            error: error.clone(),
        });
        cx.emit(WriteEvent::EntriesChanged);
        cx.notify();
    }
}

/// A write on its way out.
struct Outgoing {
    id: WriteId,
    record: Record,
    recording: Option<Task<Option<PendingWriteId>>>,
    row: Option<PendingWriteId>,
    /// The viewer's login and when the write was recorded, to look for it on GitHub before
    /// sending it again.
    check: Option<(String, DateTime<Utc>)>,
}

/// Sends the account's queued writes one by one until none is left, then ends.
async fn send_queued(this: WeakEntity<GitHubWrites>, account: AccountKey, cx: &mut AsyncApp) {
    loop {
        let next = this.update(cx, |writes, cx| {
            let next = writes.next_for(&account);
            if next.is_none() {
                writes.senders.remove(&account);
            }
            let client = writes.session.read(cx).client_for_account(&account);
            next.map(|next| (next, client, writes.data.clone()))
        });
        let Ok(Some((outgoing, client, data))) = next else {
            return;
        };
        // The record exists before the write goes out, so a quit mid-send brings it back.
        let row = match outgoing.recording {
            Some(recording) => recording.await,
            None => outgoing.row,
        };
        let mut record = outgoing.record;
        let answer = match client {
            Some(client) => Some(
                deliver(
                    &client,
                    &mut record,
                    outgoing.check.as_ref(),
                    row,
                    &data,
                    cx,
                )
                .await,
            ),
            None => None,
        };
        let alive = this.update(cx, |writes, cx| {
            // The record now says whether it was marked as sending.
            if let Some(item) = writes
                .items
                .iter_mut()
                .find(|item| item.entry.id == outgoing.id)
            {
                item.record = Some(record);
            }
            let session = writes.session.clone();
            let result = match answer {
                Some(Ok(body)) => {
                    session.update(cx, Session::report_success);
                    Ok(body)
                }
                Some(Err(Undelivered::Unconfirmed)) => Err(WriteError::Unconfirmed),
                Some(Err(Undelivered::Api(error))) => {
                    session.update(cx, |session, cx| session.report_error(&account, &error, cx));
                    Err(match error {
                        ApiError::Unauthorized => WriteError::SignedOut {
                            host: account.host.clone(),
                        },
                        other => WriteError::from_api(&other),
                    })
                }
                None => Err(WriteError::SignedOut {
                    host: account.host.clone(),
                }),
            };
            writes.finish(outgoing.id, row, result, cx);
        });
        if alive.is_err() {
            return;
        }
    }
}

/// Why [`deliver`] did not get an answer for a write.
enum Undelivered {
    /// GitHub's error, as it came, for the caller to sort and report.
    Api(ApiError),
    /// The lookup could not tell whether the write had already reached GitHub; nothing was
    /// sent ([`WriteError::Unconfirmed`]).
    Unconfirmed,
}

impl From<ApiError> for Undelivered {
    fn from(error: ApiError) -> Undelivered {
        Undelivered::Api(error)
    }
}

/// Sends one write: looks for it on GitHub first when `check` says so (confirming it with what
/// GitHub has, without sending it again, or sending nothing when the lookup cannot tell), else
/// marks its record as sending (in the database and in `record`) and sends it.
async fn deliver(
    client: &lycoris_github::Client,
    record: &mut Record,
    check: Option<&(String, DateTime<Utc>)>,
    row: Option<PendingWriteId>,
    data: &Arc<DataDb>,
    cx: &mut AsyncApp,
) -> Result<Bytes, Undelivered> {
    if let Some((viewer, recorded_at)) = check {
        match client
            .find_delivered(&record.request, viewer, *recorded_at)
            .await?
        {
            Delivery::Delivered(delivered) => {
                tracing::info!(
                    label = record.label,
                    "a write left at quit had reached GitHub"
                );
                return Ok(delivered);
            }
            Delivery::Unknown => return Err(Undelivered::Unconfirmed),
            Delivery::NotDelivered => {}
        }
    }
    if let Some(row) = row {
        record.sending_since = Some(Utc::now());
        mark_sending(record, row, data, cx).await;
    }
    Ok(client.write(&record.request).await?)
}

/// Stores `sending` (a record marked as on its way) before the write is sent, so that a quit
/// before GitHub answers brings it back as "may have been sent".
async fn mark_sending(sending: &Record, row: PendingWriteId, data: &Arc<DataDb>, cx: &AsyncApp) {
    let sending = sending.clone();
    let data = data.clone();
    cx.background_spawn(async move {
        let encoded = match serde_json::to_vec(&sending) {
            Ok(encoded) => encoded,
            Err(error) => {
                tracing::warn!(%error, "could not encode a GitHub write");
                return;
            }
        };
        if let Err(error) = data.update_write_record(row, &encoded) {
            // It is still sent; after a quit it would only read as "not sent".
            tracing::warn!(%error, "could not mark a GitHub write as sending");
        }
    })
    .await;
}

#[cfg(test)]
mod tests {
    use gpui::http_client::http::StatusCode;

    use super::*;

    #[test]
    fn failures_are_sorted_by_status_not_by_message() {
        let gone = ApiError::Http {
            status: StatusCode::GONE,
            message: Some("Issues are disabled for this repo".to_owned()),
        };
        assert_eq!(WriteError::from_api(&gone), WriteError::Gone);
        let sso = ApiError::SsoRequired {
            url: "https://github.com/orgs/acme/sso?authorization_request=FAKE".to_owned(),
        };
        assert_eq!(
            WriteError::from_api(&sso),
            WriteError::SsoRequired {
                url: "https://github.com/orgs/acme/sso?authorization_request=FAKE".to_owned()
            }
        );
        let forbidden = ApiError::Http {
            status: StatusCode::FORBIDDEN,
            message: None,
        };
        assert_eq!(WriteError::from_api(&forbidden), WriteError::NoAccess);
    }

    /// GitHub asks for single sign-on before it runs a write, so a write
    /// refused that way was not sent and does not read "may have been sent" on retry; a
    /// timeout may have been.
    #[test]
    fn a_write_refused_for_single_sign_on_was_certainly_not_sent() {
        let sso = WriteError::SsoRequired {
            url: "https://github.com/orgs/acme/sso?authorization_request=FAKE".to_owned(),
        };
        assert!(sso.certainly_unsent());
        assert!(!WriteError::TimedOut.certainly_unsent());
    }

    /// An outage is not a refusal. A 5xx reads "GitHub is having trouble",
    /// a timeout "may have been sent", and both may go through later; a refusal may not.
    #[test]
    fn an_outage_is_transient_and_never_reads_as_a_refusal() {
        let unavailable = ApiError::Http {
            status: StatusCode::SERVICE_UNAVAILABLE,
            message: Some("Service Unavailable".to_owned()),
        };
        let error = WriteError::from_api(&unavailable);
        assert_eq!(error, WriteError::Unavailable);
        assert!(!error.to_string().contains("refused"), "{error}");
        assert!(error.is_transient());
        let timeout = ApiError::Transport(TransportError::Timeout("read".into()));
        let error = WriteError::from_api(&timeout);
        assert_eq!(error, WriteError::TimedOut);
        assert!(error.is_transient() && !error.certainly_unsent());
        let offline = WriteError::from_api(&ApiError::Transport(TransportError::Connect(
            "refused".into(),
        )));
        assert!(offline.is_transient() && offline.certainly_unsent());
        let refused = WriteError::from_api(&ApiError::Validation {
            messages: vec!["body is too long".to_owned()],
        });
        assert!(!refused.is_transient());
        assert!(!WriteError::Changed.is_transient());
        assert!(!WriteError::NoAccess.is_transient());
    }
}
