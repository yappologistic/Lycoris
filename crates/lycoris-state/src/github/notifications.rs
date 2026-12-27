//! The notifications inbox: the notification threads of each host's default
//! account, kept fresh by polling, filtered locally, and changed through optimistic writes.
//!
//! # The listing
//!
//! Each host's default signed-in account (the first signed in there) has one
//! [`NotificationsScope`] in a [`ScopeSync`]: GitHub's
//! `all=true&is_done=false` listing (read and unread threads, not those marked done). One
//! conditional poll serves the Unread, All, Participating and Saved views, which are filters
//! over it ([`InboxFilter`]). The scope polls every `X-Poll-Interval` ([`poll_delay`]) while
//! the app runs, window visible or not, so desktop notifications arrive, and focusing the
//! window inside that interval does not poll sooner; [`ScopeSync`] pauses it offline and
//! while rate limited.
//!
//! A poll that finds the listing changed reads pages until it reaches a thread no newer than
//! the newest one already known ([`wants_next_page`]), at most [`MAX_PAGES`], and merges them
//! ([`merge_listing`]). Threads inside the window those pages cover replace what was there,
//! so a thread marked done or read on github.com leaves or changes as soon as its window is
//! read again; older threads keep their rows.
//!
//! # Local state on top of the listing
//!
//! - **Saved for later** is local, kept in the app database: GitHub has no such
//!   flag. Marking a thread done also unsaves it: done means finished with.
//! - **Subject state** (open, draft, merged, closed, completed, not planned) comes from one
//!   GraphQL query for the rows on screen that need it ([`Inbox::show`],
//!   [`InboxThread::needs_status`]), and is asked again after new activity. It is kept for the
//!   run, not on disk: a restart costs one query for the first screenful. A read that fails is
//!   not repeated at once: its rows wait 30 s, doubling up to 10 minutes, and nothing is asked
//!   while the session is offline; the shown rows are asked again when the connection is back.
//!   One subject GitHub refuses (deleted, or behind single sign-on) costs only its own state
//!   ([`Client::notification_subjects`]).
//! - **Writes** (mark read, done, mark all read) are [`ScopeSync::write`] edits: they show at
//!   once and roll back with [`InboxEvent::WriteFailed`] if GitHub refuses. Subscribing and
//!   unsubscribing change nothing in the listing and go straight to
//!   [`GitHubWrites`](crate::GitHubWrites).
//! - **Done with undo**: GitHub cannot undo "done", so the screen holds a thread back
//!   ([`Inbox::hold_done`]) while its Undo toast shows and only then sends the write. A held
//!   thread is hidden and never announced; Undo ([`Inbox::release_done`]) shows it again.
//!   Quitting ends the Undo, it does not cancel the done: each held thread is recorded in the
//!   app database while it is held (`pending_writes`, kind `notification-done`, which the
//!   write queue leaves alone), and the next start marks the threads still recorded done once
//!   their account's listing is in. Undo and the sent write delete the record.
//!   A record names the instance holding it (a [`Lease`] on the app database): another
//!   instance started meanwhile (a second window, or accounts reloaded) leaves it alone while
//!   that instance runs and looks again every [`LEASE_RECHECK`], so an Undo in the first
//!   instance is never overtaken by a done from the second, and the done of a holder that quit
//!   or crashed is still sent. An instance never takes over its own records from the
//!   database: it knows their state in memory, and a record read just before its Undo deletes
//!   it must not send the done.
//!   A hold that ends while its account is signed out (or its listing is not in yet) keeps
//!   its record and waits like a thread restored at start: the done goes out once the
//!   account's listing is in again, or at the next start. An Undo while signed out still
//!   deletes the record, under the account the thread was held for.
//! - **Mark all as read with undo**: GitHub cannot mark a thread unread either, so
//!   [`Inbox::hold_all_read`] only draws the threads read while its Undo toast shows and
//!   sends the one write per account when that time is up; Undo
//!   ([`Inbox::release_all_read`]) shows them unread again and nothing was ever sent. The
//!   hold lives in memory only: quitting inside the window drops it, the threads are still
//!   unread at the next start, and nothing is lost.
//!
//! # Arrivals
//!
//! After an account's first listing (from the cache, or the first poll when nothing was
//! cached), every later listing is compared with what was seen ([`arrivals`]): unread threads
//! that are new or have newer activity are announced with [`InboxEvent::Arrived`] once their
//! subject state is known, so desktop notifications can say "merged" or "approved".
//!
//! # Tokens
//!
//! The notifications API accepts only classic tokens. An account whose token has no classic
//! scopes (a fine-grained token) gets no listing at all, and [`Inbox::problem`] says
//! [`InboxProblem::ClassicTokenNeeded`] instead of polling into a 403.

use std::collections::{HashMap, HashSet};
use std::hash::BuildHasher;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use futures::future::BoxFuture;
use gpui::{App, AppContext as _, Context, Entity, EventEmitter, Subscription, Task};
use lycoris_github::{
    ApiError, Client, FromBody, NotificationPoll, NotificationThread, PollValidators, Reason,
    RepoRef, SubjectKind, SubjectRef, SubjectStatus, SubjectTarget, ThreadId, WriteRequest,
};
use lycoris_store::{
    AccountKey, CacheDb, CachedNotification, DataDb, Lease, NewPendingWrite, PendingWrite,
    StoreError,
};
use parking_lot::Mutex;

use crate::accounts::Account;
use crate::github::scope::{
    FetchContext, GitHubContext, GitHubScope, ScopeAnswer, ScopeEvent, ScopeProblem, ScopeSync,
};
use crate::github::writes::{NewWrite, WriteError};
use crate::session::{Connectivity, SessionEvent};

/// The most pages one poll reads (50 threads each): the first sync of an account stops here,
/// and older threads stay unlisted.
pub const MAX_PAGES: usize = 10;

/// The shortest wait between two polls of one account, whatever `X-Poll-Interval` says.
pub const MIN_POLL_INTERVAL: Duration = Duration::from_secs(60);

/// Subjects whose state one [`Inbox::show`] asks for: one GraphQL query.
const STATUSES_PER_QUERY: usize = 50;

/// How long a subject whose state read failed waits before it is asked again; the wait
/// doubles with each failure in a row, up to [`STATUS_RETRY_MAX`].
const STATUS_RETRY_FIRST: Duration = Duration::from_secs(30);

/// The longest wait before a failed subject state is asked again.
const STATUS_RETRY_MAX: Duration = Duration::from_secs(600);

/// The `pending_writes` kind of a held thread's record in the app database (the write queue
/// reads only its own kind).
const HELD_DONE_KIND: &str = "notification-done";

/// The record of a held thread: the thread's id on the account's host, and the [`Lease`] of
/// the instance holding it (absent in records from before leases, or when no lease could be
/// taken: anyone's).
#[derive(serde::Serialize, serde::Deserialize)]
struct HeldDone {
    thread: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    holder: Option<String>,
}

/// How often the held records of another running instance are looked at again (module docs,
/// "Done with undo").
const LEASE_RECHECK: Duration = Duration::from_secs(10);

/// The wait before the next poll: GitHub's `X-Poll-Interval`, never below
/// [`MIN_POLL_INTERVAL`], and the minimum when GitHub sent none.
pub fn poll_delay(poll_interval: Option<Duration>) -> Duration {
    poll_interval.map_or(MIN_POLL_INTERVAL, |interval| {
        interval.max(MIN_POLL_INTERVAL)
    })
}

/// A thread across accounts: its host and its id there.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ThreadKey {
    /// The account's host (`github.com`).
    pub host: String,
    /// The thread's id on that host.
    pub id: ThreadId,
}

/// A thread as the inbox shows it: GitHub's listing plus what Lycoris adds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboxThread {
    /// The host the thread came from.
    pub host: String,
    /// The thread as GitHub listed it, with pending writes applied.
    pub thread: NotificationThread,
    /// The subject's state, once read; stays `None` when the subject is gone.
    pub status: Option<SubjectStatus>,
    /// The thread activity time [`InboxThread::status`] was read for; a newer `updated_at`
    /// means the state may have changed.
    pub status_for: Option<DateTime<Utc>>,
    /// When the user saved the thread for later; `None` when not saved.
    pub saved_at: Option<DateTime<Utc>>,
}

impl InboxThread {
    /// A thread straight from the listing, with nothing local known yet.
    pub fn new(host: impl Into<String>, thread: NotificationThread) -> InboxThread {
        InboxThread {
            host: host.into(),
            thread,
            status: None,
            status_for: None,
            saved_at: None,
        }
    }

    /// The key that names the thread across accounts.
    pub fn key(&self) -> ThreadKey {
        ThreadKey {
            host: self.host.clone(),
            id: self.thread.id.clone(),
        }
    }

    /// The pull request or issue whose state the row shows, if the subject is one.
    pub fn subject_ref(&self) -> Option<SubjectRef> {
        let (SubjectTarget::PullRequest { number } | SubjectTarget::Issue { number }) =
            self.thread.subject.target()
        else {
            return None;
        };
        Some(SubjectRef {
            repository: self.thread.repository.clone(),
            number,
        })
    }

    /// Whether the subject's state should be read: it is a pull request or issue, and its
    /// state was never read or was read before the latest activity.
    pub fn needs_status(&self) -> bool {
        self.subject_ref().is_some() && self.status_for != Some(self.thread.updated_at)
    }

    /// Whether the thread is about the user's own pull request (they opened it), for the "my
    /// pull requests" desktop notifications.
    pub fn is_my_pull_request(&self) -> bool {
        self.thread.reason == Reason::Author && self.thread.subject.kind == SubjectKind::PullRequest
    }
}

/// The views of the inbox's filter column.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum InboxView {
    /// Threads with unread activity (the default).
    #[default]
    Unread,
    /// Every thread not marked done.
    All,
    /// Threads the user takes part in ([`Reason::is_participating`]).
    Participating,
    /// Threads saved for later.
    Saved,
}

impl InboxView {
    /// Every view, in the order the filter column lists them.
    pub const ALL: [InboxView; 4] = [
        InboxView::Unread,
        InboxView::All,
        InboxView::Participating,
        InboxView::Saved,
    ];
}

/// The reason chips: the reasons a user filters by, each covering one or two wire reasons.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReasonGroup {
    /// `review_requested`.
    ReviewRequested,
    /// `mention` and `team_mention`.
    Mentioned,
    /// `assign`.
    Assigned,
    /// `ci_activity`.
    Ci,
    /// `comment`.
    Commented,
    /// `state_change`.
    StateChanged,
}

impl ReasonGroup {
    /// Every chip, in the order the filter column lists them.
    pub const ALL: [ReasonGroup; 6] = [
        ReasonGroup::ReviewRequested,
        ReasonGroup::Mentioned,
        ReasonGroup::Assigned,
        ReasonGroup::Ci,
        ReasonGroup::Commented,
        ReasonGroup::StateChanged,
    ];

    /// The chip a reason belongs to; `None` for reasons without one (watching, authored,
    /// subscribed manually, security alerts, …).
    pub fn of(reason: &Reason) -> Option<ReasonGroup> {
        match reason {
            Reason::ReviewRequested => Some(ReasonGroup::ReviewRequested),
            Reason::Mention | Reason::TeamMention => Some(ReasonGroup::Mentioned),
            Reason::Assign => Some(ReasonGroup::Assigned),
            Reason::CiActivity => Some(ReasonGroup::Ci),
            Reason::Comment => Some(ReasonGroup::Commented),
            Reason::StateChange => Some(ReasonGroup::StateChanged),
            _ => None,
        }
    }
}

/// A repository across hosts, for the repository filter.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RepoKey {
    /// The host.
    pub host: String,
    /// The repository there.
    pub repo: RepoRef,
}

/// What the list shows: a view, narrowed by at most one reason and one repository.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InboxFilter {
    /// Unread, all, participating or saved.
    pub view: InboxView,
    /// Only threads with this reason chip.
    pub reason: Option<ReasonGroup>,
    /// Only threads of this repository.
    pub repository: Option<RepoKey>,
}

impl InboxFilter {
    /// Whether `thread` is in the view and passes the narrowing filters.
    pub fn matches(&self, thread: &InboxThread) -> bool {
        self.in_view(thread) && self.passes_narrowing(thread)
    }

    /// Whether `thread` is in the view, before reason and repository narrowing. Counts in the
    /// filter column use it, so they say how many each narrowing would show.
    pub fn in_view(&self, thread: &InboxThread) -> bool {
        match self.view {
            InboxView::Unread => thread.thread.unread,
            InboxView::All => true,
            InboxView::Participating => thread.thread.reason.is_participating(),
            InboxView::Saved => thread.saved_at.is_some(),
        }
    }

    fn passes_narrowing(&self, thread: &InboxThread) -> bool {
        let reason_ok = self
            .reason
            .is_none_or(|group| ReasonGroup::of(&thread.thread.reason) == Some(group));
        let repo_ok = self
            .repository
            .as_ref()
            .is_none_or(|repo| repo.host == thread.host && repo.repo == thread.thread.repository);
        reason_ok && repo_ok
    }
}

/// Merges pages GitHub just returned (newest first) into an account's known threads.
///
/// `complete` says the pages reached the end of the listing: the result is then exactly the
/// fetched threads. Otherwise the pages cover the window from their oldest `updated_at` to
/// now; known threads inside it that GitHub no longer lists are dropped (done elsewhere), and
/// older ones stay. A known thread updated in the very second of the oldest fetched one stays
/// too: GitHub's times are whole seconds, so it may be the first row of the page that was not
/// read, and a thread wrongly kept is less harm than a notification that vanishes. The result
/// is newest first, ties by id, without duplicates.
pub fn merge_listing(
    known: &[NotificationThread],
    fetched: Vec<NotificationThread>,
    complete: bool,
) -> Vec<NotificationThread> {
    let window_start = fetched.iter().map(|thread| thread.updated_at).min();
    let mut merged = fetched;
    if !complete && let Some(window_start) = window_start {
        let fetched_ids: HashSet<ThreadId> =
            merged.iter().map(|thread| thread.id.clone()).collect();
        merged.extend(
            known
                .iter()
                .filter(|old| !fetched_ids.contains(&old.id) && old.updated_at <= window_start)
                .cloned(),
        );
    }
    sort_threads(&mut merged);
    merged.dedup_by(|a, b| a.id == b.id);
    merged
}

/// Newest first, ties by id, so the order is stable across polls.
fn sort_threads(threads: &mut [NotificationThread]) {
    threads.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then_with(|| a.id.cmp(&b.id))
    });
}

/// Whether a poll should read the page after one whose oldest thread is `page_oldest`:
/// GitHub linked a next page, the cap is not reached, and the page is still newer than every
/// thread known before the poll (`newest_known`; `None` on a first sync, which reads up to the
/// cap).
pub fn wants_next_page(
    has_next: bool,
    pages_read: usize,
    page_oldest: Option<DateTime<Utc>>,
    newest_known: Option<DateTime<Utc>>,
) -> bool {
    if !has_next || pages_read >= MAX_PAGES {
        return false;
    }
    match (page_oldest, newest_known) {
        (Some(oldest), Some(newest)) => oldest > newest,
        _ => true,
    }
}

/// The threads in `after` with activity the user has not seen yet: unread, and either new
/// or updated since `seen` (each thread's latest `updated_at` seen before). These are what
/// desktop notifications announce.
pub fn arrivals<S: BuildHasher>(
    seen: &HashMap<ThreadKey, DateTime<Utc>, S>,
    after: &[InboxThread],
) -> Vec<ThreadKey> {
    after
        .iter()
        .filter(|thread| thread.thread.unread)
        .filter(|thread| {
            seen.get(&thread.key())
                .is_none_or(|at| thread.thread.updated_at > *at)
        })
        .map(InboxThread::key)
        .collect()
}

/// One account's notifications listing, for [`ScopeSync`].
///
/// Clones share `known`: the threads of the last server listing and the last poll interval.
/// [`GitHubScope::fetch`] does not get the shown value, and a poll merges into what is known,
/// so the cache read and every fetch record their listing there.
#[derive(Debug, Clone)]
pub struct NotificationsScope {
    host: String,
    known: Arc<Mutex<Known>>,
    /// Leave the cache unread: it holds the listing of the account this one takes over from.
    skip_cache: bool,
}

#[derive(Debug, Default)]
struct Known {
    threads: Vec<NotificationThread>,
    poll_interval: Option<Duration>,
}

impl NotificationsScope {
    /// The listing of the account on `host`.
    pub fn new(host: impl Into<String>) -> NotificationsScope {
        NotificationsScope {
            host: host.into(),
            known: Arc::new(Mutex::new(Known::default())),
            skip_cache: false,
        }
    }

    /// The listing of the account that takes `host` over from one that signed out. The cache
    /// keeps one listing per host and is cleared in the background: what it still holds is
    /// the other account's, so the listing is read afresh.
    fn taking_over(host: impl Into<String>) -> NotificationsScope {
        NotificationsScope {
            skip_cache: true,
            ..NotificationsScope::new(host)
        }
    }
}

impl GitHubScope for NotificationsScope {
    type Value = Vec<NotificationThread>;

    fn host(&self) -> &str {
        &self.host
    }

    fn key(&self) -> String {
        "notifications".to_owned()
    }

    fn read_cache(&self, cache: &CacheDb) -> Result<Option<Self::Value>, StoreError> {
        if self.skip_cache {
            return Ok(None);
        }
        let rows = cache.notifications(&self.host)?;
        if rows.is_empty() {
            return Ok(None);
        }
        let mut threads: Vec<NotificationThread> = rows
            .iter()
            .filter_map(|row| NotificationThread::from_body(row.json.as_bytes()).ok())
            .collect();
        sort_threads(&mut threads);
        self.known.lock().threads.clone_from(&threads);
        Ok(Some(threads))
    }

    fn write_cache(&self, cache: &CacheDb, value: &Self::Value) -> Result<(), StoreError> {
        let rows: Vec<CachedNotification> = value
            .iter()
            .map(|thread| CachedNotification {
                host: self.host.clone(),
                id: thread.id.to_string(),
                repo: thread.repository.to_string(),
                subject_type: thread.subject.kind.as_str().to_owned(),
                subject_url: thread.subject.url.clone(),
                reason: thread.reason.as_str().to_owned(),
                unread: thread.unread,
                updated_at: thread.updated_at,
                json: String::from_utf8_lossy(&thread.to_body()).into_owned(),
            })
            .collect();
        cache.upsert_notifications(&rows)?;
        let listed: HashSet<&str> = value.iter().map(|thread| thread.id.as_str()).collect();
        let cached = cache.notifications(&self.host)?;
        let gone: Vec<&str> = cached
            .iter()
            .filter(|row| !listed.contains(row.id.as_str()))
            .map(|row| row.id.as_str())
            .collect();
        cache.delete_notifications(&self.host, &gone)?;
        Ok(())
    }

    fn fetch(
        &self,
        client: Client,
        context: FetchContext,
    ) -> BoxFuture<'static, Result<ScopeAnswer<Self::Value>, ApiError>> {
        let known = self.known.clone();
        Box::pin(async move {
            let validators = PollValidators {
                etag: context.etag,
                last_modified: context.last_modified,
            };
            // No validators: nothing is cached (first run, "Clear cache", a new sign-in), so
            // what was known before is not merged into; the listing is read afresh.
            let fresh_start = validators.etag.is_none() && validators.last_modified.is_none();
            let poll = client.poll_notifications(&validators).await?;
            let (page, validators, interval) = match poll {
                NotificationPoll::NotModified { poll_interval } => {
                    known.lock().poll_interval = poll_interval;
                    return Ok(ScopeAnswer::NotModified);
                }
                NotificationPoll::Changed {
                    page,
                    validators,
                    poll_interval,
                } => (page, validators, poll_interval),
            };
            let newest_known = if fresh_start {
                None
            } else {
                known.lock().threads.first().map(|thread| thread.updated_at)
            };
            let mut oldest = page.items.last().map(|thread| thread.updated_at);
            let mut fetched = page.items;
            let mut next = page.next;
            let mut pages_read = 1;
            while let Some(cursor) = next.take() {
                if !wants_next_page(true, pages_read, oldest, newest_known) {
                    next = Some(cursor);
                    break;
                }
                let page = client.notification_page(cursor).await?;
                pages_read += 1;
                oldest = page.items.last().map(|thread| thread.updated_at).or(oldest);
                fetched.extend(page.items);
                next = page.next;
            }
            let complete = next.is_none();
            let mut known = known.lock();
            let base = if fresh_start {
                &[][..]
            } else {
                known.threads.as_slice()
            };
            let merged = merge_listing(base, fetched, complete);
            known.threads.clone_from(&merged);
            known.poll_interval = interval;
            Ok(ScopeAnswer::Fresh {
                value: merged,
                etag: validators.etag,
                last_modified: validators.last_modified,
                cursor: None,
            })
        })
    }

    fn next_poll(&self, _value: Option<&Self::Value>) -> Option<Duration> {
        Some(poll_delay(self.known.lock().poll_interval))
    }

    /// GitHub asks clients to obey `X-Poll-Interval`, so focusing or showing the window does
    /// not poll sooner either.
    fn fresh_for(&self) -> Duration {
        poll_delay(self.known.lock().poll_interval)
    }

    fn polls_while_hidden(&self) -> bool {
        true
    }
}

/// Why the inbox cannot show fresh threads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InboxProblem {
    /// Nobody is signed in.
    NoAccount,
    /// Every signed-in account uses a token the notifications API refuses (a fine-grained
    /// token); `host` is the first such account's host.
    ClassicTokenNeeded {
        /// The account's host.
        host: String,
    },
    /// An account's listing is not up to date; its cached threads stay visible.
    Scope(ScopeProblem),
}

/// A thread with new unread activity, for desktop notifications.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Arrival {
    /// The thread, with its subject state read after the activity when it has one.
    pub thread: InboxThread,
    /// The subject state known before the activity (to tell "approved" from "commented").
    pub previous_status: Option<SubjectStatus>,
}

/// What changed in the [`Inbox`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InboxEvent {
    /// Threads, states or problems changed.
    Changed,
    /// Threads with new unread activity, in listing order.
    Arrived(Vec<Arrival>),
    /// A write failed and its change was rolled back; `error` is the inline message.
    WriteFailed(WriteError),
}

/// Subject states read for some threads: each key with its state (or `None` when the subject
/// is gone) and the activity time it was read for.
type ReadStatuses = Vec<(ThreadKey, Option<SubjectStatus>, DateTime<Utc>)>;

/// A "Mark all as read" held while its Undo shows ([`Inbox::hold_all_read`]).
struct HeldRead {
    id: u64,
    /// Per account, the time of the listing the user saw: threads updated up to it are drawn
    /// read, and that time is what GitHub is sent when the hold ends.
    cutoffs: Vec<(AccountKey, DateTime<Utc>)>,
}

impl HeldRead {
    /// Whether the hold covers a thread on `host` last updated at `updated_at`.
    fn covers(&self, host: &str, updated_at: DateTime<Utc>) -> bool {
        self.cutoffs
            .iter()
            .any(|(account, cutoff)| account.host == host && updated_at <= *cutoff)
    }
}

/// The handle of a held "Mark all as read": what its Undo gives back to
/// [`Inbox::release_all_read`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReadHold {
    id: u64,
    /// How many unread threads the hold drew read.
    pub marked: usize,
}

/// One account's listing in the inbox.
struct AccountInbox {
    account: AccountKey,
    scope: Entity<ScopeSync<NotificationsScope>>,
    /// The first listing was taken as the baseline for arrivals.
    baselined: bool,
    _subscription: Subscription,
}

/// The inbox of every signed-in account: a GPUI entity, one per app, created at startup so
/// the badge and desktop notifications work before the Inbox screen opens.
pub struct Inbox {
    context: GitHubContext,
    data: Arc<DataDb>,
    accounts: Vec<AccountInbox>,
    /// Hosts whose account has a token the notifications API refuses.
    classic_needed: Vec<String>,
    saved: HashMap<ThreadKey, DateTime<Utc>>,
    /// Subject states read, with the activity time each was read for; `None` when the
    /// subject is gone (deleted, or its repository is), so it is not asked for again until
    /// new activity.
    statuses: HashMap<ThreadKey, (Option<SubjectStatus>, DateTime<Utc>)>,
    seen: HashMap<ThreadKey, DateTime<Utc>>,
    /// Every account's threads, newest first, with local state applied.
    threads: Vec<InboxThread>,
    /// Subject states being read, so a key is asked for once at a time.
    asking: HashSet<ThreadKey>,
    /// Subjects whose state read failed: when each may be asked again (on the executor's
    /// clock) and the wait that set it, which doubles on the next failure.
    status_retry: HashMap<ThreadKey, (Instant, Duration)>,
    /// The rows last on screen ([`Inbox::show`]), asked again when a wait ends or the
    /// connection comes back.
    shown: Vec<ThreadKey>,
    /// The timer that asks for the shown rows when the first wait in `status_retry` ends.
    retry_task: Option<Task<()>>,
    /// Subject-state reads for rows on screen; finished ones are dropped on the next.
    status_tasks: Vec<Task<()>>,
    /// Arrivals waiting for their subject states.
    arrival_tasks: Vec<Task<()>>,
    load_saved: Option<Task<()>>,
    /// Threads hidden while their "done" waits for its Undo toast to expire.
    held_done: HashSet<ThreadKey>,
    /// The account each held thread's record was written for, kept until the record is
    /// deleted: an Undo after signing out still finds the record to delete.
    held_accounts: HashMap<ThreadKey, AccountKey>,
    /// The timers that send held threads' "done".
    hold_tasks: Vec<Task<()>>,
    /// "Mark all as read" waiting for its Undo: its threads are drawn read meanwhile.
    held_read: Option<HeldRead>,
    /// Sends the held "Mark all as read" when its time is up; dropped by Undo.
    read_hold_timer: Option<Task<()>>,
    /// The id the next held "Mark all as read" takes.
    next_read_hold: u64,
    _session: Subscription,
    /// Writes held threads' records to the app database in order: each store waits for the
    /// one before, so an Undo never races the hold it undoes.
    held_store: Option<Task<()>>,
    /// Threads held when Lycoris last quit (read from the app database at start), and
    /// threads whose hold ended while their account had no listing: marked done once their
    /// account's listing is in.
    restored_done: HashSet<ThreadKey>,
    /// Reads the held records again while another running instance holds some.
    lease_check: Option<Task<()>>,
    /// This instance's claim on the threads it holds, taken by the first hold (off the UI
    /// thread); `None` inside when it could not be taken.
    lease: Arc<OnceLock<Option<Lease>>>,
}

impl EventEmitter<InboxEvent> for Inbox {}

impl std::fmt::Debug for Inbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Inbox")
            .field("accounts", &self.accounts.len())
            .field("threads", &self.threads.len())
            .finish_non_exhaustive()
    }
}

impl Inbox {
    /// The inbox over `context`, with a listing for every signed-in account (added and
    /// dropped as accounts change) and the saved threads read from `data`.
    pub fn new(context: GitHubContext, data: Arc<DataDb>, cx: &mut Context<'_, Self>) -> Inbox {
        let session = cx.subscribe(&context.session, |inbox, _, event, cx| match event {
            SessionEvent::AccountsChanged => inbox.sync_accounts(cx),
            SessionEvent::ConnectivityChanged(Connectivity::Online) => {
                // The failures were the connection's: ask for the shown rows again now.
                inbox.status_retry.clear();
                inbox.ask_shown(cx);
            }
            _ => {}
        });
        let mut inbox = Inbox {
            context,
            data,
            accounts: Vec::new(),
            classic_needed: Vec::new(),
            saved: HashMap::new(),
            statuses: HashMap::new(),
            seen: HashMap::new(),
            threads: Vec::new(),
            asking: HashSet::new(),
            status_retry: HashMap::new(),
            shown: Vec::new(),
            retry_task: None,
            status_tasks: Vec::new(),
            arrival_tasks: Vec::new(),
            load_saved: None,
            held_done: HashSet::new(),
            held_accounts: HashMap::new(),
            held_read: None,
            read_hold_timer: None,
            next_read_hold: 0,
            hold_tasks: Vec::new(),
            _session: session,
            held_store: None,
            restored_done: HashSet::new(),
            lease_check: None,
            lease: Arc::new(OnceLock::new()),
        };
        inbox.sync_accounts(cx);
        inbox
    }

    /// Every account's threads, newest first, with pending writes, saved state and subject
    /// states applied.
    pub fn threads(&self) -> &[InboxThread] {
        &self.threads
    }

    /// The thread with this key, if listed.
    pub fn thread(&self, key: &ThreadKey) -> Option<&InboxThread> {
        self.threads
            .iter()
            .find(|thread| thread.thread.id == key.id && thread.host == key.host)
    }

    /// The listed threads among `keys`, in the order of `keys`, each found by one lookup.
    fn listed<'a>(&'a self, keys: &'a [ThreadKey]) -> Vec<(&'a ThreadKey, &'a InboxThread)> {
        let by_key: HashMap<(&str, &ThreadId), &InboxThread> = self
            .threads
            .iter()
            .rev()
            .map(|thread| ((thread.host.as_str(), &thread.thread.id), thread))
            .collect();
        keys.iter()
            .filter_map(|key| Some((key, *by_key.get(&(key.host.as_str(), &key.id))?)))
            .collect()
    }

    /// Unread threads, for the sidebar badge.
    pub fn unread_count(&self) -> usize {
        self.threads
            .iter()
            .filter(|thread| thread.thread.unread)
            .count()
    }

    /// Whether nothing is listed yet but a listing is on its way (the loading state).
    pub fn is_loading(&self, cx: &App) -> bool {
        self.threads.is_empty()
            && self
                .accounts
                .iter()
                .any(|account| account.scope.read(cx).is_loading())
    }

    /// When GitHub last confirmed the listing, the oldest across accounts ("Showing data
    /// from 14:02" while offline).
    pub fn synced_at(&self, cx: &App) -> Option<DateTime<Utc>> {
        self.accounts
            .iter()
            .filter_map(|account| account.scope.read(cx).synced_at())
            .min()
    }

    /// Why the listing may be missing or out of date, if it is.
    pub fn problem(&self, cx: &App) -> Option<InboxProblem> {
        if self.accounts.is_empty() {
            return Some(match self.classic_needed.first() {
                Some(host) => InboxProblem::ClassicTokenNeeded { host: host.clone() },
                None => InboxProblem::NoAccount,
            });
        }
        self.accounts
            .iter()
            .find_map(|account| account.scope.read(cx).problem().cloned())
            .map(InboxProblem::Scope)
    }

    /// Asks every account's listing again now (F5), with user priority.
    pub fn refresh(&mut self, cx: &mut Context<'_, Self>) {
        for account in &self.accounts {
            account.scope.update(cx, ScopeSync::refresh);
        }
    }

    /// The rows now on screen: reads the subject state of those that need it (one GraphQL
    /// query per account, at most `STATUSES_PER_QUERY` (50) subjects). Nothing is asked while
    /// the session is offline, nor for a subject whose last read failed until its wait
    /// (`STATUS_RETRY_FIRST`, 30 s, doubling up to 10 minutes) ends; the rows are asked again
    /// then, and when the connection comes back.
    pub fn show(&mut self, keys: &[ThreadKey], cx: &mut Context<'_, Self>) {
        self.shown = keys.to_vec();
        self.ask_shown(cx);
    }

    /// Reads the states [`Inbox::show`] would for the rows last shown.
    fn ask_shown(&mut self, cx: &mut Context<'_, Self>) {
        if matches!(
            self.context.session.read(cx).connectivity(),
            Connectivity::Offline { .. }
        ) {
            return;
        }
        let now = cx.background_executor().now();
        let wanted: Vec<InboxThread> = self
            .shown
            .iter()
            .filter(|key| !self.asking.contains(key))
            .filter(|key| {
                self.status_retry
                    .get(key)
                    .is_none_or(|(retry_at, _)| *retry_at <= now)
            })
            .filter_map(|key| self.thread(key))
            .filter(|thread| thread.needs_status())
            .take(STATUSES_PER_QUERY)
            .cloned()
            .collect();
        if wanted.is_empty() {
            return;
        }
        self.status_tasks.retain(|task| !task.is_ready());
        let read = self.read_statuses(wanted, cx);
        self.status_tasks.push(cx.spawn(async move |this, cx| {
            let read = read.await;
            let _ = this.update(cx, |inbox, cx| {
                // Nothing read (the query failed) changes nothing on screen.
                if !read.is_empty() {
                    inbox.store_statuses(read);
                    inbox.rebuild(cx);
                }
            });
        }));
    }

    /// Records that reading the states of `keys` failed: each waits twice as long as after
    /// its previous failure ([`STATUS_RETRY_FIRST`] the first time, at most
    /// [`STATUS_RETRY_MAX`]), and a timer asks for the shown rows when the first wait ends.
    fn status_failed(&mut self, keys: &[ThreadKey], cx: &mut Context<'_, Self>) {
        let now = cx.background_executor().now();
        for key in keys {
            self.asking.remove(key);
            let wait = self
                .status_retry
                .get(key)
                .map_or(STATUS_RETRY_FIRST, |(_, wait)| {
                    (*wait * 2).min(STATUS_RETRY_MAX)
                });
            self.status_retry.insert(key.clone(), (now + wait, wait));
        }
        let Some(first) = self.status_retry.values().map(|(at, _)| *at).min() else {
            return;
        };
        let timer = cx
            .background_executor()
            .timer(first.saturating_duration_since(now));
        self.retry_task = Some(cx.spawn(async move |this, cx| {
            timer.await;
            let _ = this.update(cx, |inbox, cx| {
                inbox.retry_task = None;
                inbox.ask_shown(cx);
            });
        }));
    }

    /// Marks threads read.
    pub fn mark_read(&mut self, keys: &[ThreadKey], cx: &mut Context<'_, Self>) {
        self.write(
            keys,
            "Mark as read",
            WriteRequest::mark_thread_read,
            |threads, id| {
                if let Some(thread) = threads.iter_mut().find(|thread| thread.id == *id) {
                    thread.unread = false;
                }
            },
            cx,
        );
    }

    /// Marks threads done: they leave the inbox (and Saved) until new activity.
    pub fn mark_done(&mut self, keys: &[ThreadKey], cx: &mut Context<'_, Self>) {
        let saved: Vec<ThreadKey> = keys
            .iter()
            .filter(|key| self.saved.contains_key(key))
            .cloned()
            .collect();
        self.set_saved(&saved, false, cx);
        self.write(
            keys,
            "Mark as done",
            WriteRequest::mark_thread_done,
            |threads, id| threads.retain(|thread| thread.id != *id),
            cx,
        );
    }

    /// Hides threads now and marks them done after `delay`, unless [`Inbox::release_done`]
    /// takes them back first (the Undo of "Marked 3 as done").
    pub fn hold_done(&mut self, keys: &[ThreadKey], delay: Duration, cx: &mut Context<'_, Self>) {
        let keys: Vec<ThreadKey> = self
            .listed(keys)
            .into_iter()
            .map(|(key, _)| key.clone())
            .collect();
        if keys.is_empty() {
            return;
        }
        self.held_done.extend(keys.iter().cloned());
        self.store_held(&keys, true, cx);
        self.rebuild(cx);
        self.hold_tasks.retain(|task| !task.is_ready());
        let timer = cx.background_executor().timer(delay);
        self.hold_tasks.push(cx.spawn(async move |this, cx| {
            timer.await;
            let _ = this.update(cx, |inbox, cx| {
                let due: Vec<ThreadKey> = keys
                    .into_iter()
                    .filter(|key| inbox.held_done.remove(key))
                    .collect();
                // Signed out (or signed in again with the listing not in yet): nothing to send
                // the done with, so its record stays and it goes out once the listing is in.
                let (due, waiting): (Vec<ThreadKey>, Vec<ThreadKey>) = due
                    .into_iter()
                    .partition(|key| inbox.listing_in(&key.host, cx));
                inbox.restored_done.extend(waiting);
                if !due.is_empty() {
                    // Shown again for the moment it takes `mark_done` to remove them, all
                    // within this update, so no frame draws them.
                    inbox.rebuild(cx);
                    inbox.mark_done(&due, cx);
                    // The write queue keeps the write from here on.
                    inbox.store_held(&due, false, cx);
                }
            });
        }));
    }

    /// Shows held threads again without marking them done (Undo).
    pub fn release_done(&mut self, keys: &[ThreadKey], cx: &mut Context<'_, Self>) {
        let released: Vec<ThreadKey> = keys
            .iter()
            .filter(|key| self.held_done.remove(key))
            .cloned()
            .collect();
        if !released.is_empty() {
            self.store_held(&released, false, cx);
            self.rebuild(cx);
        }
    }

    /// Records held threads in the app database under this instance's lease (`held`), or
    /// deletes their records, after every store asked for before. A record is deleted under
    /// the account it was written for, signed in or not.
    fn store_held(&mut self, keys: &[ThreadKey], held: bool, cx: &mut Context<'_, Self>) {
        let records: Vec<(AccountKey, String)> = keys
            .iter()
            .filter_map(|key| {
                let account = if held {
                    let account = self.account_key(&key.host)?;
                    self.held_accounts.insert(key.clone(), account.clone());
                    account
                } else {
                    self.held_accounts
                        .remove(key)
                        .or_else(|| self.account_key(&key.host))?
                };
                Some((account, key.id.to_string()))
            })
            .collect();
        if records.is_empty() {
            return;
        }
        let data = self.data.clone();
        let lease = self.lease.clone();
        let previous = self.held_store.take();
        self.held_store = Some(cx.background_spawn(async move {
            if let Some(previous) = previous {
                previous.await;
            }
            let stored = if held {
                let lease = lease.get_or_init(|| {
                    data.take_lease()
                        .inspect_err(|error| tracing::warn!(%error, "could not take a lease"))
                        .ok()
                });
                record_held(&data, &records, lease.as_ref().map(Lease::id))
            } else {
                forget_held(&data, &records)
            };
            if let Err(error) = stored {
                tracing::warn!(%error, "could not record a held notification");
            }
        }));
    }

    /// Marks done the threads held when Lycoris last quit, for accounts whose listing is in;
    /// a thread no longer listed (done elsewhere meanwhile) only loses its record.
    fn send_restored(&mut self, cx: &mut Context<'_, Self>) {
        let ready: Vec<ThreadKey> = self
            .restored_done
            .iter()
            .filter(|key| self.listing_in(&key.host, cx))
            .cloned()
            .collect();
        if ready.is_empty() {
            return;
        }
        for key in &ready {
            self.restored_done.remove(key);
        }
        let listed: Vec<ThreadKey> = self
            .listed(&ready)
            .into_iter()
            .map(|(key, _)| key.clone())
            .collect();
        self.mark_done(&listed, cx);
        self.store_held(&ready, false, cx);
    }

    /// Draws every account's threads read up to the listing the user sees ("Mark all as
    /// read") and tells GitHub after `delay`, unless [`Inbox::release_all_read`] takes it back
    /// first (the Undo of "Marked 12 as read"). GitHub cannot mark a thread unread again, so
    /// nothing is sent while the Undo can still be pressed. Threads that arrive meanwhile stay
    /// unread. `None` when no thread is unread. An earlier hold still waiting is sent now: the
    /// new offer replaced its Undo.
    pub fn hold_all_read(
        &mut self,
        delay: Duration,
        cx: &mut Context<'_, Self>,
    ) -> Option<ReadHold> {
        let cutoffs: Vec<(AccountKey, DateTime<Utc>)> = self
            .accounts
            .iter()
            .map(|entry| {
                let seen = entry
                    .scope
                    .read(cx)
                    .synced_at()
                    .unwrap_or_else(crate::wall_clock::now);
                (entry.account.clone(), seen)
            })
            .collect();
        let held = HeldRead {
            id: self.next_read_hold,
            cutoffs,
        };
        let marked = self
            .threads
            .iter()
            .filter(|thread| {
                thread.thread.unread && held.covers(&thread.host, thread.thread.updated_at)
            })
            .count();
        if marked == 0 {
            return None;
        }
        if let Some(earlier) = self.held_read.take() {
            self.send_all_read(&earlier, cx);
        }
        let id = held.id;
        self.next_read_hold += 1;
        self.held_read = Some(held);
        self.rebuild(cx);
        let timer = cx.background_executor().timer(delay);
        self.read_hold_timer = Some(cx.spawn(async move |this, cx| {
            timer.await;
            let _ = this.update(cx, |inbox, cx| {
                if let Some(held) = inbox.held_read.take_if(|held| held.id == id) {
                    inbox.send_all_read(&held, cx);
                    inbox.rebuild(cx);
                }
            });
        }));
        Some(ReadHold { id, marked })
    }

    /// Takes a held "Mark all as read" back (Undo): its threads are unread again and GitHub
    /// is never told. Does nothing once the hold was sent or replaced.
    pub fn release_all_read(&mut self, hold: ReadHold, cx: &mut Context<'_, Self>) {
        if self.held_read.take_if(|held| held.id == hold.id).is_some() {
            self.read_hold_timer = None;
            self.rebuild(cx);
        }
    }

    /// Sends a held "Mark all as read" for the accounts still signed in, each with the time
    /// of the listing the user saw.
    fn send_all_read(&self, held: &HeldRead, cx: &mut Context<'_, Self>) {
        for (account, last_read_at) in &held.cutoffs {
            let Some(entry) = self.accounts.iter().find(|entry| entry.account == *account) else {
                continue;
            };
            let last_read_at = *last_read_at;
            let write = NewWrite::new(
                entry.account.clone(),
                "Mark all as read",
                WriteRequest::mark_all_notifications_read(last_read_at),
            );
            let edit = move |threads: &mut Vec<NotificationThread>| {
                for thread in threads.iter_mut() {
                    if thread.updated_at <= last_read_at {
                        thread.unread = false;
                    }
                }
            };
            // Failures come back as `ScopeEvent::WriteFailed`; the result needs no waiting.
            entry
                .scope
                .update(cx, |scope, cx| scope.write(write, edit, cx))
                .detach();
        }
    }

    /// Subscribes to threads again, or unsubscribes from them (their notifications stop until
    /// the user comments or is mentioned).
    pub fn set_subscribed(
        &mut self,
        keys: &[ThreadKey],
        subscribed: bool,
        cx: &mut Context<'_, Self>,
    ) {
        for key in keys {
            let (Some(title), Some(account)) = (self.title(key), self.account_key(&key.host))
            else {
                continue;
            };
            let label = if subscribed {
                format!("Subscribe: {title}")
            } else {
                format!("Unsubscribe: {title}")
            };
            let request = WriteRequest::set_thread_subscription(&key.id, !subscribed);
            let submitted = self.context.writes.update(cx, |writes, cx| {
                writes.submit(NewWrite::new(account, label, request), cx)
            });
            cx.spawn(async move |this, cx| {
                if let Err(error) = submitted.result.await {
                    let _ = this.update(cx, |_, cx| cx.emit(InboxEvent::WriteFailed(error)));
                }
            })
            .detach();
        }
    }

    /// Saves threads for later or unsaves them. Local only; kept in the app database.
    pub fn set_saved(&mut self, keys: &[ThreadKey], saved: bool, cx: &mut Context<'_, Self>) {
        let now = Utc::now();
        let mut changes = Vec::new();
        for key in keys {
            let Some(account) = self.account_key(&key.host) else {
                continue;
            };
            if saved {
                self.saved.insert(key.clone(), now);
            } else {
                self.saved.remove(key);
            }
            changes.push((account, key.id.to_string()));
        }
        if changes.is_empty() {
            return;
        }
        let data = self.data.clone();
        cx.background_spawn(async move {
            for (account, id) in changes {
                let result = if saved {
                    data.save_notification(&account, &id, now)
                } else {
                    data.unsave_notification(&account, &id).map(drop)
                };
                if let Err(error) = result {
                    tracing::warn!(%error, "could not record a saved notification");
                }
            }
        })
        .detach();
        self.rebuild(cx);
    }

    /// The thread's title, for write labels; `None` when it is not listed.
    fn title(&self, key: &ThreadKey) -> Option<String> {
        self.thread(key)
            .map(|thread| thread.thread.subject.title.clone())
    }

    /// Whether the account on `host` is signed in and its listing is in: a done can be sent.
    fn listing_in(&self, host: &str, cx: &App) -> bool {
        self.accounts
            .iter()
            .any(|account| account.account.host == host && account.scope.read(cx).value().is_some())
    }

    fn account_key(&self, host: &str) -> Option<AccountKey> {
        self.accounts
            .iter()
            .find(|account| account.account.host == host)
            .map(|account| account.account.clone())
    }

    /// Sends one listing write per listed thread among `keys`, in their order, through its
    /// host's scope: `label` names it before the thread's title, `request` is what is sent and
    /// `edit` what it does to the listing. The edits show at once, all together: the listing
    /// is rebuilt once per account, however many threads there are. Failures come back as
    /// [`ScopeEvent::WriteFailed`], one per write, so the results need no waiting.
    fn write(
        &self,
        keys: &[ThreadKey],
        label: &str,
        request: fn(&ThreadId) -> WriteRequest,
        edit: fn(&mut Vec<NotificationThread>, &ThreadId),
        cx: &mut Context<'_, Self>,
    ) {
        let mut edited: Vec<&Entity<ScopeSync<NotificationsScope>>> = Vec::new();
        for (key, thread) in self.listed(keys) {
            let Some(entry) = self
                .accounts
                .iter()
                .find(|account| account.account.host == key.host)
            else {
                continue;
            };
            let title = &thread.thread.subject.title;
            let write = NewWrite::new(
                entry.account.clone(),
                format!("{label}: {title}"),
                request(&key.id),
            );
            let id = key.id.clone();
            entry
                .scope
                .update(cx, |scope, cx| {
                    scope.queue(write, move |threads| edit(threads, &id), cx)
                })
                .detach();
            if !edited.contains(&&entry.scope) {
                edited.push(&entry.scope);
            }
        }
        for scope in edited {
            scope.update(cx, ScopeSync::show_queued);
        }
    }

    /// Adds a listing for each host's default account with a usable token, and drops
    /// listings of accounts that are gone or whose token turned out to be fine-grained (no
    /// classic scopes).
    ///
    /// One listing per host: notifications belong to the host's default account
    /// ([`Session::client_for`](crate::Session::client_for), which every listing's poll
    /// uses, and the cache keeps one listing per host). A second account on the same host
    /// once got a listing of its own that polled with the default's token, so the same
    /// threads were read twice.
    fn sync_accounts(&mut self, cx: &mut Context<'_, Self>) {
        let mut hosts = HashSet::new();
        let accounts: Vec<Account> = self
            .context
            .session
            .read(cx)
            .accounts()
            .into_iter()
            .filter(|account| hosts.insert(account.key.host.clone()))
            .cloned()
            .collect();
        let fine_grained = |account: &Account| {
            account
                .viewer
                .as_ref()
                .is_some_and(|viewer| viewer.scopes.is_none())
        };
        self.classic_needed = accounts
            .iter()
            .filter(|account| fine_grained(account))
            .map(|account| account.key.host.clone())
            .collect();
        let wanted: Vec<&Account> = accounts
            .iter()
            .filter(|account| !fine_grained(account))
            .collect();
        let before: Vec<AccountKey> = self.accounts.iter().map(|a| a.account.clone()).collect();
        self.accounts
            .retain(|entry| wanted.iter().any(|account| account.key == entry.account));
        for account in wanted {
            if self
                .accounts
                .iter()
                .any(|entry| entry.account == account.key)
            {
                continue;
            }
            let host = account.key.host.clone();
            let scope = if before.iter().any(|gone| gone.host == host) {
                NotificationsScope::taking_over(host)
            } else {
                NotificationsScope::new(host)
            };
            let context = self.context.clone();
            let entity = cx.new(|cx| ScopeSync::new(scope, context, cx));
            let host = account.key.host.clone();
            let subscription = cx.subscribe(&entity, move |inbox, _, event, cx| match event {
                ScopeEvent::Changed => inbox.listing_changed(&host, cx),
                ScopeEvent::WriteFailed { error, .. } => {
                    cx.emit(InboxEvent::WriteFailed(error.clone()));
                }
            });
            self.accounts.push(AccountInbox {
                account: account.key.clone(),
                scope: entity,
                baselined: false,
                _subscription: subscription,
            });
        }
        let after: Vec<AccountKey> = self.accounts.iter().map(|a| a.account.clone()).collect();
        if after != before {
            self.load_saved(cx);
        }
        self.rebuild(cx);
    }

    /// Reads the saved threads of every account from the app database, and the threads still
    /// held when Lycoris last quit.
    fn load_saved(&mut self, cx: &mut Context<'_, Self>) {
        let data = self.data.clone();
        let lease = self.lease.clone();
        let accounts: Vec<AccountKey> = self.accounts.iter().map(|a| a.account.clone()).collect();
        let read = cx.background_spawn(async move {
            let mut saved = HashMap::new();
            for account in &accounts {
                match data.saved_notifications(account) {
                    Ok(rows) => {
                        for (id, at) in rows {
                            let key = ThreadKey {
                                host: account.host.clone(),
                                id: ThreadId::new(id),
                            };
                            saved.insert(key, at);
                        }
                    }
                    Err(error) => tracing::warn!(%error, "could not read saved notifications"),
                }
            }
            let held = held_records(&data, &accounts, &lease).unwrap_or_else(|error| {
                tracing::warn!(%error, "could not read held notifications");
                Vec::new()
            });
            (saved, held)
        });
        self.load_saved = Some(cx.spawn(async move |this, cx| {
            let (saved, held) = read.await;
            let _ = this.update(cx, |inbox, cx| {
                inbox.saved = saved;
                inbox.load_saved = None;
                inbox.take_held(held, cx);
                inbox.rebuild(cx);
                inbox.send_restored(cx);
            });
        }));
    }

    /// Takes over the held records nobody holds any more: not this run's (`held_records`
    /// leaves those out; this instance knows them in memory) and not another running
    /// instance's (`held` by a live lease). While
    /// another instance holds some, reads the records again every [`LEASE_RECHECK`]: by then
    /// their holder sent or undid them, or it is gone and they are ours.
    fn take_held(&mut self, held: Vec<(ThreadKey, bool)>, cx: &mut Context<'_, Self>) {
        let mut others = false;
        for (key, held_elsewhere) in held {
            if self.held_done.contains(&key) {
                continue;
            }
            if held_elsewhere {
                others = true;
            } else {
                self.restored_done.insert(key);
            }
        }
        if !others {
            self.lease_check = None;
            return;
        }
        let wait = LEASE_RECHECK;
        let data = self.data.clone();
        let lease = self.lease.clone();
        let accounts: Vec<AccountKey> = self.accounts.iter().map(|a| a.account.clone()).collect();
        let timer = cx.background_executor().timer(wait);
        self.lease_check = Some(cx.spawn(async move |this, cx| {
            timer.await;
            let read = cx.background_spawn(async move {
                held_records(&data, &accounts, &lease).unwrap_or_else(|error| {
                    tracing::warn!(%error, "could not read held notifications");
                    Vec::new()
                })
            });
            let held = read.await;
            let _ = this.update(cx, |inbox, cx| {
                inbox.take_held(held, cx);
                inbox.send_restored(cx);
            });
        }));
    }

    /// A listing changed: rebuild, then announce what arrived since the last one.
    fn listing_changed(&mut self, host: &str, cx: &mut Context<'_, Self>) {
        self.rebuild(cx);
        self.send_restored(cx);
        let Some(account) = self
            .accounts
            .iter_mut()
            .find(|account| account.account.host == host)
        else {
            return;
        };
        if account.scope.read(cx).value().is_none() {
            return;
        }
        // The first listing of an account is the baseline: nothing in it is announced.
        let baselined = std::mem::replace(&mut account.baselined, true);
        let listed: Vec<InboxThread> = self
            .threads
            .iter()
            .filter(|thread| thread.host == host)
            .cloned()
            .collect();
        let arrived = if baselined {
            arrivals(&self.seen, &listed)
        } else {
            Vec::new()
        };
        for thread in &listed {
            let seen = self
                .seen
                .entry(thread.key())
                .or_insert(thread.thread.updated_at);
            *seen = (*seen).max(thread.thread.updated_at);
        }
        self.prune_memory();
        if !arrived.is_empty() {
            self.announce(&arrived, cx);
        }
    }

    /// Keeps `statuses`, `seen` and `status_retry` bounded over long uptime while always
    /// retaining every currently listed, saved, asking or held thread.
    fn prune_memory(&mut self) {
        const INBOX_MEMORY_CAPACITY: usize = 2_048;
        let active: HashSet<ThreadKey> = self
            .threads
            .iter()
            .map(InboxThread::key)
            .chain(self.saved.keys().cloned())
            .chain(self.asking.iter().cloned())
            .chain(self.held_done.iter().cloned())
            .chain(self.restored_done.iter().cloned())
            .collect();
        self.status_retry.retain(|key, _| active.contains(key));
        if self.statuses.len() > INBOX_MEMORY_CAPACITY {
            let excess = self.statuses.len() - INBOX_MEMORY_CAPACITY;
            let mut cold: Vec<(DateTime<Utc>, ThreadKey)> = self
                .statuses
                .iter()
                .filter(|(key, _)| !active.contains(*key))
                .map(|(key, (_, at))| (*at, key.clone()))
                .collect();
            cold.sort_unstable_by_key(|a| a.0);
            for (_, key) in cold.into_iter().take(excess) {
                self.statuses.remove(&key);
            }
        }
        if self.seen.len() > INBOX_MEMORY_CAPACITY {
            let excess = self.seen.len() - INBOX_MEMORY_CAPACITY;
            let mut cold: Vec<(DateTime<Utc>, ThreadKey)> = self
                .seen
                .iter()
                .filter(|(key, _)| !active.contains(*key))
                .map(|(key, at)| (*at, key.clone()))
                .collect();
            cold.sort_unstable_by_key(|a| a.0);
            for (_, key) in cold.into_iter().take(excess) {
                self.seen.remove(&key);
            }
        }
    }

    /// Reads the subject states of `keys` (again: new activity may have changed them), then
    /// emits [`InboxEvent::Arrived`].
    fn announce(&mut self, keys: &[ThreadKey], cx: &mut Context<'_, Self>) {
        let threads: Vec<InboxThread> = self
            .listed(keys)
            .into_iter()
            .map(|(_, thread)| thread.clone())
            .collect();
        let previous: Vec<Option<SubjectStatus>> = threads
            .iter()
            .map(|thread| {
                self.statuses
                    .get(&thread.key())
                    .and_then(|(status, _)| *status)
            })
            .collect();
        let wanted: Vec<InboxThread> = threads
            .iter()
            .filter(|thread| thread.subject_ref().is_some())
            .cloned()
            .collect();
        let read = self.read_statuses(wanted, cx);
        self.arrival_tasks.retain(|task| !task.is_ready());
        self.arrival_tasks.push(cx.spawn(async move |this, cx| {
            let read = read.await;
            let _ = this.update(cx, |inbox, cx| {
                inbox.store_statuses(read);
                inbox.rebuild(cx);
                let arrived: Vec<Arrival> = threads
                    .iter()
                    .zip(previous)
                    .filter_map(|(thread, previous_status)| {
                        // A thread marked done before its state arrived is not announced.
                        inbox.thread(&thread.key()).map(|current| Arrival {
                            thread: current.clone(),
                            previous_status,
                        })
                    })
                    .collect();
                if !arrived.is_empty() {
                    cx.emit(InboxEvent::Arrived(arrived));
                }
            });
        }));
    }

    /// Starts reading the subject states of `threads`, one query batch per host, with each
    /// host's background client. A failed query leaves its keys out, to be asked again later.
    fn read_statuses(
        &mut self,
        threads: Vec<InboxThread>,
        cx: &mut Context<'_, Self>,
    ) -> Task<ReadStatuses> {
        let mut by_host: HashMap<String, Vec<InboxThread>> = HashMap::new();
        for thread in threads {
            self.asking.insert(thread.key());
            by_host.entry(thread.host.clone()).or_default().push(thread);
        }
        let session = self.context.session.read(cx);
        let mut jobs: Vec<(AccountKey, Client, Vec<InboxThread>)> = Vec::new();
        let mut unreadable = Vec::new();
        for (host, threads) in by_host {
            match (session.account_for_host(&host), session.client_for(&host)) {
                (Some(account), Some(client)) => {
                    jobs.push((account.key.clone(), client.background(), threads));
                }
                _ => unreadable.extend(threads.iter().map(InboxThread::key)),
            }
        }
        if !unreadable.is_empty() {
            self.status_failed(&unreadable, cx);
        }
        cx.spawn(async move |this, cx| {
            let mut read = Vec::new();
            let mut failed = Vec::new();
            let mut errors = Vec::new();
            let mut answered = false;
            for (account, client, threads) in jobs {
                let subjects: Vec<SubjectRef> = threads
                    .iter()
                    .filter_map(InboxThread::subject_ref)
                    .collect();
                match client.notification_subjects(&subjects).await {
                    Ok(states) => {
                        answered = true;
                        read.extend(threads.iter().zip(states).map(|(thread, state)| {
                            (thread.key(), state, thread.thread.updated_at)
                        }));
                    }
                    Err(error) => {
                        tracing::warn!(%error, "could not read notification subjects");
                        failed.extend(threads.iter().map(InboxThread::key));
                        errors.push((account, error));
                    }
                }
            }
            let _ = this.update(cx, |inbox, cx| {
                // The session hears how it went, so a connection failure turns it offline
                // (and stops further asking) and an answer turns it back online.
                let session = inbox.context.session.clone();
                session.update(cx, |session, cx| {
                    if answered {
                        session.report_success(cx);
                    }
                    for (account, error) in &errors {
                        session.report_error(account, error, cx);
                    }
                });
                if !failed.is_empty() {
                    inbox.status_failed(&failed, cx);
                }
            });
            read
        })
    }

    fn store_statuses(&mut self, read: ReadStatuses) {
        for (key, status, at) in read {
            self.asking.remove(&key);
            self.status_retry.remove(&key);
            self.statuses.insert(key, (status, at));
        }
    }

    /// Rebuilds [`Inbox::threads`] from every listing and the local state.
    fn rebuild(&mut self, cx: &mut Context<'_, Self>) {
        let mut threads: Vec<InboxThread> = Vec::new();
        for account in &self.accounts {
            let Some(listing) = account.scope.read(cx).value() else {
                continue;
            };
            let host = &account.account.host;
            let held = |thread: &&NotificationThread| {
                !self.held_done.contains(&ThreadKey {
                    host: host.clone(),
                    id: thread.id.clone(),
                })
            };
            threads.extend(listing.iter().filter(held).map(|thread| {
                let mut row = InboxThread::new(account.account.host.clone(), thread.clone());
                let key = row.key();
                if let Some((status, at)) = self.statuses.get(&key) {
                    row.status = *status;
                    row.status_for = Some(*at);
                }
                row.saved_at = self.saved.get(&key).copied();
                // A held "Mark all as read" draws its threads read before GitHub hears of it.
                if self
                    .held_read
                    .as_ref()
                    .is_some_and(|held| held.covers(&row.host, row.thread.updated_at))
                {
                    row.thread.unread = false;
                }
                row
            }));
        }
        threads.sort_by(|a, b| {
            b.thread
                .updated_at
                .cmp(&a.thread.updated_at)
                .then_with(|| a.key().cmp(&b.key()))
        });
        self.threads = threads;
        cx.emit(InboxEvent::Changed);
        cx.notify();
    }
}

/// Records held threads (`(account, thread id)`) in the app database. Blocking.
fn record_held(
    data: &DataDb,
    records: &[(AccountKey, String)],
    holder: Option<&str>,
) -> Result<(), StoreError> {
    for (account, thread) in records {
        let record = serde_json::to_vec(&HeldDone {
            thread: thread.clone(),
            holder: holder.map(str::to_owned),
        })
        .unwrap_or_default();
        data.queue_write(&NewPendingWrite {
            account,
            repo: None,
            kind: HELD_DONE_KIND,
            created_at: Utc::now(),
            record: &record,
        })?;
    }
    Ok(())
}

/// Deletes the records of held threads (`(account, thread id)`). Blocking.
fn forget_held(data: &DataDb, records: &[(AccountKey, String)]) -> Result<(), StoreError> {
    for row in data.pending_writes()? {
        let Some(held) = decode_held(&row) else {
            continue;
        };
        if records
            .iter()
            .any(|(account, thread)| *account == row.account && *thread == held.thread)
        {
            data.delete_write(row.id)?;
        }
    }
    Ok(())
}

/// The held threads recorded for `accounts` by anyone but this instance (`lease`, its own
/// claim), each with whether another running instance holds it. This instance's own records
/// are left out: its memory says whether each still waits for its Undo, waits for its
/// account, or is being deleted, and `lease_held` would call its own lease alive. Blocking.
fn held_records(
    data: &DataDb,
    accounts: &[AccountKey],
    lease: &OnceLock<Option<Lease>>,
) -> Result<Vec<(ThreadKey, bool)>, StoreError> {
    let rows = data.pending_writes()?;
    // Read after the rows: a record written under the lease implies the lease is set by now.
    let own = lease.get().and_then(Option::as_ref).map(Lease::id);
    Ok(rows
        .into_iter()
        .filter(|row| accounts.contains(&row.account))
        .filter_map(|row| {
            let held = decode_held(&row)?;
            if own.is_some() && held.holder.as_deref() == own {
                return None;
            }
            let key = ThreadKey {
                host: row.account.host,
                id: ThreadId::new(held.thread),
            };
            let held_elsewhere = held
                .holder
                .as_deref()
                .is_some_and(|holder| data.lease_held(holder));
            Some((key, held_elsewhere))
        })
        .collect())
}

/// The held thread a `pending_writes` row records, if it is one.
fn decode_held(row: &PendingWrite) -> Option<HeldDone> {
    (row.kind == HELD_DONE_KIND)
        .then(|| serde_json::from_slice(&row.record).ok())
        .flatten()
}

#[cfg(test)]
mod tests {
    use lycoris_github::{Subject, SubjectState};

    use super::*;

    fn at(minute: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_796_000_000 + minute * 60, 0).unwrap()
    }

    fn thread(id: &str, minute: i64, reason: &str, unread: bool) -> NotificationThread {
        let body = serde_json::json!({
            "id": id,
            "repository": { "full_name": "octo/hello" },
            "subject": {
                "title": format!("Thread {id}"),
                "url": format!("https://api.github.com/repos/octo/hello/pulls/{id}"),
                "latest_comment_url": null,
                "type": "PullRequest",
            },
            "reason": reason,
            "unread": unread,
            "updated_at": at(minute),
            "last_read_at": null,
        });
        NotificationThread::from_body(body.to_string().as_bytes()).unwrap()
    }

    fn inbox(threads: Vec<NotificationThread>) -> Vec<InboxThread> {
        threads
            .into_iter()
            .map(|thread| InboxThread::new("github.com", thread))
            .collect()
    }

    fn ids(threads: &[NotificationThread]) -> Vec<&str> {
        threads.iter().map(|thread| thread.id.as_str()).collect()
    }

    #[test]
    fn a_partial_listing_replaces_its_window_and_keeps_older_rows() {
        let known = vec![
            thread("3", 45, "comment", true),
            thread("2", 20, "comment", true),
            thread("1", 10, "comment", false),
        ];
        // Thread 3 was marked done elsewhere: it is inside the fetched window (from minute 40)
        // but no longer listed. Thread 2 has new activity, 4 is new, 1 is older than the window.
        let fetched = vec![
            thread("4", 50, "mention", true),
            thread("2", 40, "comment", true),
        ];

        let merged = merge_listing(&known, fetched, false);

        assert_eq!(ids(&merged), ["4", "2", "1"]);
        assert_eq!(merged[1].updated_at, at(40));
    }

    #[test]
    fn a_partial_listing_keeps_a_known_thread_that_ties_with_its_oldest_row() {
        // Threads 2 and 5 were updated in the same second. The fetched page ends between
        // them: 5 is the first row of the next page, which the poll did not read.
        let known = vec![
            thread("3", 45, "comment", true),
            thread("2", 20, "comment", true),
            thread("5", 20, "mention", true),
            thread("1", 10, "comment", false),
        ];
        let fetched = vec![
            thread("4", 50, "mention", true),
            thread("3", 45, "comment", true),
            thread("2", 20, "comment", true),
        ];

        let merged = merge_listing(&known, fetched, false);

        assert_eq!(ids(&merged), ["4", "3", "2", "5", "1"]);
    }

    #[test]
    fn a_complete_listing_is_exactly_what_github_returned() {
        let known = vec![
            thread("2", 20, "comment", true),
            thread("1", 10, "comment", true),
        ];
        let merged = merge_listing(&known, vec![thread("2", 20, "comment", false)], true);
        assert_eq!(ids(&merged), ["2"]);
        assert!(!merged[0].unread, "read on github.com");
    }

    #[test]
    fn paging_stops_at_known_threads_or_the_cap() {
        assert!(wants_next_page(true, 1, Some(at(40)), Some(at(30))));
        assert!(!wants_next_page(true, 1, Some(at(30)), Some(at(30))));
        assert!(!wants_next_page(false, 1, Some(at(40)), Some(at(30))));
        assert!(wants_next_page(true, MAX_PAGES - 1, Some(at(40)), None));
        assert!(!wants_next_page(true, MAX_PAGES, Some(at(40)), None));
    }

    #[test]
    fn arrivals_are_new_or_updated_unread_threads() {
        let seen: HashMap<ThreadKey, DateTime<Utc>> = inbox(vec![
            thread("1", 10, "comment", true),
            thread("2", 20, "comment", true),
        ])
        .iter()
        .map(|thread| (thread.key(), thread.thread.updated_at))
        .collect();
        let after = inbox(vec![
            thread("4", 50, "mention", false),
            thread("3", 40, "review_requested", true),
            thread("2", 30, "comment", true),
            thread("1", 10, "comment", true),
        ]);
        let keys = arrivals(&seen, &after);
        let names: Vec<&str> = keys.iter().map(|key| key.id.as_str()).collect();
        assert_eq!(names, ["3", "2"]);
    }

    #[test]
    fn filters_combine_view_reason_and_repository() {
        let mut threads = inbox(vec![
            thread("1", 10, "review_requested", true),
            thread("2", 20, "subscribed", true),
            thread("3", 30, "mention", false),
            thread("4", 40, "team_mention", true),
        ]);
        threads[1].saved_at = Some(at(21));
        let shown = |filter: &InboxFilter| -> Vec<String> {
            threads
                .iter()
                .filter(|thread| filter.matches(thread))
                .map(|thread| thread.thread.id.to_string())
                .collect()
        };
        assert_eq!(shown(&InboxFilter::default()), ["1", "2", "4"]);
        let participating = InboxFilter {
            view: InboxView::Participating,
            ..InboxFilter::default()
        };
        assert_eq!(shown(&participating), ["1", "3", "4"]);
        let saved = InboxFilter {
            view: InboxView::Saved,
            ..InboxFilter::default()
        };
        assert_eq!(shown(&saved), ["2"]);
        let mentioned = InboxFilter {
            view: InboxView::All,
            reason: Some(ReasonGroup::Mentioned),
            repository: None,
        };
        assert_eq!(shown(&mentioned), ["3", "4"]);
        let elsewhere = InboxFilter {
            view: InboxView::All,
            reason: None,
            repository: Some(RepoKey {
                host: "github.com".to_owned(),
                repo: RepoRef::new("octo", "other"),
            }),
        };
        assert_eq!(shown(&elsewhere), Vec::<String>::new());
    }

    #[test]
    fn statuses_are_needed_for_pull_requests_and_issues_only() {
        let mut pull = InboxThread::new("github.com", thread("7", 10, "comment", true));
        assert!(pull.needs_status());
        assert_eq!(
            pull.subject_ref(),
            Some(SubjectRef {
                repository: RepoRef::new("octo", "hello"),
                number: 7
            })
        );
        pull.status = Some(SubjectStatus {
            state: SubjectState::Open,
            review_decision: None,
        });
        pull.status_for = Some(pull.thread.updated_at);
        assert!(!pull.needs_status());
        pull.thread.updated_at = at(11);
        assert!(pull.needs_status(), "new activity asks for the state again");

        let mut release = pull;
        release.thread.subject = Subject {
            title: "v1.0".to_owned(),
            kind: SubjectKind::Release,
            url: Some("https://api.github.com/repos/octo/hello/releases/1".to_owned()),
            latest_comment_url: None,
        };
        assert!(!release.needs_status());
    }

    #[test]
    fn the_poll_delay_obeys_github_but_never_drops_below_a_minute() {
        assert_eq!(poll_delay(None), MIN_POLL_INTERVAL);
        assert_eq!(poll_delay(Some(Duration::from_secs(5))), MIN_POLL_INTERVAL);
        assert_eq!(
            poll_delay(Some(Duration::from_secs(300))),
            Duration::from_secs(300)
        );
    }

    #[gpui::test]
    fn inbox_prune_memory_caps_cold_statuses_and_seen_while_keeping_active(
        cx: &mut gpui::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let paths = lycoris_store::Paths::under(dir.path());
        let cache = Arc::new(CacheDb::open(&paths).unwrap());
        let data = Arc::new(DataDb::open(&paths).unwrap());
        let notices = cx.new(|_| crate::NoticeCenter::new());
        let transport =
            Arc::new(lycoris_github::ReplayTransport::from_json(r#"{"exchanges":[]}"#).unwrap());
        let session = cx.new(|cx| {
            crate::Session::new(
                crate::SessionServices {
                    secrets: Arc::new(lycoris_store::MemoryStore::new()),
                    transport,
                    gh: Arc::new(crate::GhCliCommand),
                },
                notices,
                cx,
            )
        });
        let context = GitHubContext {
            session: session.clone(),
            cache,
            writes: cx.new(|_| crate::GitHubWrites::new(session, data.clone())),
            activity: cx.new(|_| crate::WindowActivity::new()),
            capabilities: cx.new(|_| crate::Capabilities::new()),
        };
        let inbox = cx.new(|cx| Inbox::new(context, data, cx));
        inbox.update(cx, |this, _| {
            let saved_key = ThreadKey {
                host: "github.com".to_owned(),
                id: ThreadId::new("saved-0"),
            };
            this.saved.insert(saved_key.clone(), at(1));
            this.statuses.insert(saved_key.clone(), (None, at(1)));
            this.seen.insert(saved_key.clone(), at(1));
            for idx in 0..2200i64 {
                let key = ThreadKey {
                    host: "github.com".to_owned(),
                    id: ThreadId::new(format!("t-{idx}")),
                };
                this.statuses.insert(key.clone(), (None, at(idx + 10)));
                this.seen.insert(key.clone(), at(idx + 10));
                this.status_retry
                    .insert(key, (Instant::now(), Duration::from_secs(10)));
            }
            this.prune_memory();
            assert_eq!(this.statuses.len(), 2048);
            assert_eq!(this.seen.len(), 2048);
            assert!(this.status_retry.is_empty(), "cold retry entries dropped");
            assert!(this.statuses.contains_key(&saved_key), "saved thread kept");
            assert!(this.seen.contains_key(&saved_key), "saved thread kept");
        });
    }
}
