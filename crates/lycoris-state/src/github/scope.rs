//! [`ScopeSync`]: one piece of GitHub data a screen shows (a pull request list, an issue, the
//! runs of a repository), rendered from the cache at once and revalidated on GitHub's terms.
//!
//! A feature describes its data as a [`GitHubScope`]: where it is cached, how to fetch it, an
//! optional REST probe that gates a GraphQL refresh, and how often to poll. [`ScopeSync`] does
//! the rest, the same way for every screen:
//!
//! - **Cached first.** On creation the cached value is read in the background and shown; no
//!   request goes out until the scope is shown ([`ScopeSync::set_shown`]).
//! - **Revalidate.** When shown, on window focus, and every [`GitHubScope::next_poll`] while
//!   shown and the window is visible (or always, for [`GitHubScope::polls_while_hidden`]). A
//!   scope revalidated less than [`GitHubScope::fresh_for`] ago is left alone on show and focus.
//!   Probes and conditional fetches send the stored validators, so an unchanged scope costs a
//!   304, which is free against the primary rate limit, and changes nothing on screen. When the
//!   stored validators are gone ("Clear cache", signing out of the host), or there is no value
//!   for them to vouch for (a cache row evicted or unreadable while its sync state stayed), the
//!   next revalidation sends none and fetches in full, then caches the value again.
//! - **Pause.** Hidden scopes and hidden windows stop polling. Offline retries after
//!   [`OFFLINE_FIRST_RETRY`], doubling up to [`OFFLINE_MAX_RETRY`], and at once when the
//!   session is online again or the window is focused; rate limited waits until GitHub's reset
//!   time; signed out waits for the account; a 403 or 404 means this token cannot see the data
//!   ([`ScopeProblem::NoAccess`]): the screen hides the control and polling stops. An
//!   organization's single sign-on ([`ScopeProblem::SsoRequired`]) also stops polling, until the
//!   window is focused again (the user may be back from authorizing in the browser).
//! - **Back off.** GitHub failing on its side (a 5xx) is an outage that passes: the scope tries
//!   again after [`UNAVAILABLE_RETRIES`] (2 s, then 8 s) without showing a problem, so a single
//!   bad gateway never reaches the screen, which keeps loading (or keeps what it shows). The
//!   third failure in a row shows [`ScopeProblem::Unavailable`] and the scope keeps trying, after
//!   30 s and then doubling up to [`FAILED_MAX_RETRY`], whether or not the scope polls. Any
//!   other failure ([`ScopeProblem::Failed`]) retries at the scope's poll cadence, doubling with
//!   each failure in a row up to [`FAILED_MAX_RETRY`], so an answer this build cannot read
//!   costs a few requests, not one every poll.
//! - **User refresh.** [`ScopeSync::refresh`] (F5, opening an item) asks at once with user
//!   priority; polls use the client's background clone, which the scheduler holds back while the
//!   rate budget is nearly spent.
//! - **Optimistic writes.** [`ScopeSync::write`] submits a write through [`GitHubWrites`] and
//!   applies its edit to the shown value at once. The edit stays on top of every server value
//!   until the write is confirmed and the scope has refetched, and is dropped (rolling the change
//!   back) if the write fails. Edits must therefore be idempotent: applying one to a value that
//!   already contains the change must leave it unchanged. The refetch after a confirmed write
//!   skips the probe: the probe covers another resource than the value (a pull request's REST
//!   object for a GraphQL conversation), which a write need not change (a reaction, a
//!   subscription, a resolved thread), and its 304 would keep the edit on screen while the
//!   cache kept the old value, shown again after a restart. A fetch conditional on its own
//!   ETag still is: that ETag answers for the very resource read.
//!
//! # Speed
//!
//! - **Off the UI thread.** The probe and the fetch, with their decoding, run on the background
//!   executor; only applying the answer runs on the UI thread.
//! - **Shared values.** Values are kept behind an [`Arc`]: an answer is stored, cached and
//!   shown without being copied, and readers can hold it ([`ScopeSync::value_arc`]). Only
//!   pending optimistic edits copy the value, to apply themselves to the copy.
//! - **Quiet when nothing changed.** [`ScopeEvent::Changed`] is sent when the value, the
//!   partial value or the problem changed. A fetch starting, or GitHub answering that nothing
//!   changed (a 304, an unchanged probe), only notifies the entity, so views that read
//!   [`ScopeSync::is_fetching`] or [`ScopeSync::synced_at`] while drawing redraw, and feeds that
//!   rebuild on `Changed` do nothing. [`ScopeSync::generation`] counts changes of what is shown,
//!   so a feed can also skip work for a value it already has.
//! - **Cold probes do not wait.** A scope with a probe but no stored probe ETag (first open,
//!   after "Clear cache") cannot be answered "unchanged", so the probe and the fetch go out
//!   together; the probe still runs, for the ETag the next poll sends.
//! - **Partial values.** A scope whose data takes several round trips (a long conversation's
//!   timeline pages, a run's jobs, artifacts and annotations) implements
//!   [`GitHubScope::fetch_progressive`] and hands over what it has so far through a
//!   [`Partial`]. While no complete value is shown, the latest partial value is
//!   [`ScopeSync::partial`] (and [`ScopeSync::latest`]), with [`ScopeEvent::Changed`] sent for
//!   each. It is never cached and never replaces a complete value; the answer replaces it.
//!   [`ScopeSync::value`] stays the complete value only, so a screen opts in by drawing
//!   [`ScopeSync::latest`] and checking [`ScopeSync::is_partial`].
//! - **Concurrent, within GitHub's limits.** Requests that do not depend on each other go out
//!   together (the cold probe and the fetch above; a detail and its first timeline page; a
//!   run and its jobs; artifacts and check runs; each annotated job's annotations), never
//!   more than before. Every request still passes the client's per-host scheduler, which
//!   keeps at most 4 reads in flight and queues the rest: docs.github.com "Best practices for
//!   using the REST API" asks clients to queue rather than burst ("Avoid concurrent
//!   requests"), and "Rate limits for the REST API" allows "No more than 100 concurrent
//!   requests", shared by REST and GraphQL (read 2026-12-04). Pages that need the previous
//!   page's cursor stay serial.
//! - **Seeded and warmed.** [`ScopeSync::with_seed`] starts from the [`Seed`] of an earlier
//!   scope of the same data (a detail reopened from memory), so the first frame draws it; the
//!   seed brings the validators that vouch for it, and gives way to the cached value if the
//!   cache was synced since. [`warm_scope`] reads a scope's cache ahead of the screen's first
//!   visit, and the next [`ScopeSync::new`] of that scope starts with it instead of reading the
//!   cache again. Both still revalidate.
//! - **Consistent cache reads.** A value is cached before the sync state that vouches for it
//!   ([`ScopeSync`]'s store), and read after it: a read racing a store may pair a newer value
//!   with older validators (GitHub then answers in full), never an older value with newer
//!   validators (which would earn a 304 for data the screen does not have).
//!
//! ```no_run
//! # use std::time::Duration;
//! # use futures::future::BoxFuture;
//! # use lycoris_github::{ApiError, Client, RepoRef};
//! # use lycoris_state::{FetchContext, GitHubScope, ProbeRequest, ScopeAnswer};
//! # use lycoris_store::{CacheDb, StoreError};
//! /// The open issues of one repository.
//! #[derive(Clone)]
//! struct OpenIssues {
//!     host: String,
//!     repo: RepoRef,
//! }
//!
//! impl GitHubScope for OpenIssues {
//!     type Value = Vec<String>;
//!
//!     fn host(&self) -> &str {
//!         &self.host
//!     }
//!     fn key(&self) -> String {
//!         format!("repos/{}/{}/issues#open", self.repo.owner, self.repo.name)
//!     }
//!     fn read_cache(&self, _cache: &CacheDb) -> Result<Option<Vec<String>>, StoreError> {
//!         Ok(None) // read the `issues` table
//!     }
//!     fn write_cache(&self, _cache: &CacheDb, _value: &Vec<String>) -> Result<(), StoreError> {
//!         Ok(()) // upsert the `issues` table
//!     }
//!     fn probe(&self) -> Option<ProbeRequest> {
//!         Some(ProbeRequest::new(
//!             &["repos", &self.repo.owner, &self.repo.name, "issues"],
//!             &[("state", "all"), ("sort", "updated"), ("direction", "desc"), ("per_page", "1")],
//!         ))
//!     }
//!     fn fetch(
//!         &self,
//!         _client: Client,
//!         _context: FetchContext,
//!     ) -> BoxFuture<'static, Result<ScopeAnswer<Vec<String>>, ApiError>> {
//!         Box::pin(async { Ok(ScopeAnswer::fresh(Vec::new())) }) // the GraphQL list query
//!     }
//!     fn next_poll(&self, _value: Option<&Vec<String>>) -> Option<Duration> {
//!         Some(Duration::from_mins(2))
//!     }
//! }
//! ```
//!
//! # Capabilities
//!
//! Enterprise servers lag github.com, so a feature may be missing on a host. [`Capabilities`]
//! records the features a host answered 404 or a GraphQL schema error for
//! ([`ApiError::Unsupported`]); the feature's controls ask [`Capabilities::supports`] and hide
//! instead of showing a broken control. A scope that declares [`GitHubScope::capability`] marks
//! it automatically; other callers use [`Capabilities::note`] with the error they got.
//!
//! # Keys
//!
//! [`GitHubScope::key`] is relative to the host; [`ScopeSync::sync_key`] prefixes the host's API
//! root (`https://api.github.com/…`), like the HTTP cache's keys, so signing out of a host or
//! "Clear cache" drops the scope's validators together with its rows. Writes name the scopes
//! they change by sync key.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use chrono::{DateTime, Utc};
use futures::channel::{mpsc, oneshot};
use futures::future::{BoxFuture, Either};
use futures::{FutureExt as _, StreamExt as _};
use gpui::{AppContext as _, Context, Entity, EventEmitter, Subscription, Task};
use lycoris_git::RemoteRepo;
use lycoris_github::{ApiError, Client, Fetched, Probe, TransportError};
use lycoris_store::{AccountKey, CacheDb, StoreError, SyncState};

use crate::github::warm::{forget_warm, take_warm};
use crate::github::writes::{GitHubWrites, NewWrite, WriteError, WriteEvent, WriteId};
use crate::session::{Connectivity, Session, SessionEvent};
use crate::sync::{OFFLINE_FIRST_RETRY, OFFLINE_MAX_RETRY, api_root};

/// The longest a failing scope waits between attempts ([`ScopeProblem::Failed`],
/// [`ScopeProblem::Unavailable`]), unless its own poll cadence is longer.
pub const FAILED_MAX_RETRY: Duration = Duration::from_mins(5);

/// The waits after GitHub failed on its side (5xx) once, twice and three times in a row. The
/// first two retries are quiet: no problem is shown until the third failure, which shows
/// [`ScopeProblem::Unavailable`]. Later waits double from the last one up to
/// [`FAILED_MAX_RETRY`].
pub const UNAVAILABLE_RETRIES: [Duration; 3] = [
    Duration::from_secs(2),
    Duration::from_secs(8),
    Duration::from_secs(30),
];

/// The models every GitHub scope needs. Cheap to clone.
#[derive(Clone)]
pub struct GitHubContext {
    /// The accounts and their clients.
    pub session: Entity<Session>,
    /// Where scopes are cached.
    pub cache: Arc<CacheDb>,
    /// The write queue.
    pub writes: Entity<GitHubWrites>,
    /// Whether the window is visible and when it is focused.
    pub activity: Entity<WindowActivity>,
    /// The features each host lacks.
    pub capabilities: Entity<Capabilities>,
}

impl std::fmt::Debug for GitHubContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitHubContext").finish_non_exhaustive()
    }
}

/// Whether the main window is visible, and when it gains focus. The app reports both; scopes
/// poll only while the window is visible and revalidate when it is focused.
#[derive(Debug)]
pub struct WindowActivity {
    visible: bool,
}

/// What changed about the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivityEvent {
    /// The window gained focus.
    Focused,
    /// The window was shown (`true`) or hidden (minimized, on another workspace).
    VisibilityChanged(bool),
}

impl EventEmitter<ActivityEvent> for WindowActivity {}

impl Default for WindowActivity {
    fn default() -> Self {
        WindowActivity::new()
    }
}

impl WindowActivity {
    /// A visible window.
    pub fn new() -> WindowActivity {
        WindowActivity { visible: true }
    }

    /// Whether the window is visible.
    pub fn visible(&self) -> bool {
        self.visible
    }

    /// The window was shown or hidden.
    pub fn set_visible(&mut self, visible: bool, cx: &mut Context<'_, Self>) {
        if self.visible != visible {
            self.visible = visible;
            cx.emit(ActivityEvent::VisibilityChanged(visible));
        }
    }

    /// The window gained focus.
    #[expect(
        clippy::unused_self,
        reason = "an entity method, called as `activity.update(cx, WindowActivity::focused)`"
    )]
    pub fn focused(&mut self, cx: &mut Context<'_, Self>) {
        cx.emit(ActivityEvent::Focused);
    }
}

/// The features hosts lack, learned from their answers: a 404 from a
/// feature's endpoint, or a GraphQL schema error ([`ApiError::Unsupported`]), hides that
/// feature's controls for the host while the app runs. Each feature is logged once per host.
///
/// Features are named by the package that owns them (`"actions"`, `"discussions"`,
/// `"pull_request_templates"`). Only mark a feature on a 404 from an endpoint whose 404 means
/// the server lacks it (a host-wide endpoint, a GraphQL field): a repository-scoped 404 means
/// this token cannot see the repository, which is [`ScopeProblem::NoAccess`] instead.
///
/// ```no_run
/// # use gpui::{App, Entity};
/// # use lycoris_github::ApiError;
/// # use lycoris_state::Capabilities;
/// # fn example(capabilities: Entity<Capabilities>, error: ApiError, cx: &mut App) {
/// // After a call failed:
/// capabilities.update(cx, |capabilities, cx| {
///     capabilities.note("ghe.example.com", "pull_request_templates", &error, cx);
/// });
/// // While drawing:
/// let show = capabilities
///     .read(cx)
///     .supports("ghe.example.com", "pull_request_templates");
/// # }
/// ```
#[derive(Debug, Default)]
pub struct Capabilities {
    missing: HashSet<(String, &'static str)>,
}

impl Capabilities {
    /// No feature known to be missing.
    pub fn new() -> Capabilities {
        Capabilities::default()
    }

    /// Whether `host` may have `feature`: true until it answered that it does not.
    pub fn supports(&self, host: &str, feature: &'static str) -> bool {
        !self.missing.contains(&(host.to_owned(), feature))
    }

    /// Records that `host` lacks `feature`, logging the first time.
    pub fn mark_unsupported(
        &mut self,
        host: &str,
        feature: &'static str,
        cx: &mut Context<'_, Self>,
    ) {
        if self.missing.insert((host.to_owned(), feature)) {
            tracing::info!(
                host,
                feature,
                "this GitHub server lacks the feature; hiding it"
            );
            cx.notify();
        }
    }

    /// Marks `feature` missing on `host` when `error` says so (a 404 or a GraphQL schema
    /// error) and returns whether it did.
    pub fn note(
        &mut self,
        host: &str,
        feature: &'static str,
        error: &ApiError,
        cx: &mut Context<'_, Self>,
    ) -> bool {
        let missing = matches!(error, ApiError::NotFound | ApiError::Unsupported { .. });
        if missing {
            self.mark_unsupported(host, feature, cx);
        }
        missing
    }
}

/// A conditional REST `GET` that tells whether a scope changed (a one-item page sorted by
/// update time); only when it did does the scope's fetch run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeRequest {
    /// Path segments under the API root.
    pub path: Vec<String>,
    /// Query parameters.
    pub query: Vec<(String, String)>,
}

impl ProbeRequest {
    /// A probe of `path` with `query`.
    pub fn new(path: &[&str], query: &[(&str, &str)]) -> ProbeRequest {
        ProbeRequest {
            path: path.iter().map(|segment| (*segment).to_owned()).collect(),
            query: query
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                .collect(),
        }
    }
}

/// What a scope's fetch gets from the stored sync state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FetchContext {
    /// The ETag the last fetch returned (not the probe's): send it as `If-None-Match`.
    pub etag: Option<String>,
    /// The `Last-Modified` the last fetch returned.
    pub last_modified: Option<String>,
    /// Any short text the last fetch asked to keep (a cursor, a poll interval).
    pub cursor: Option<String>,
}

/// A scope fetch's answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScopeAnswer<T> {
    /// A new value, with the validators and text to keep for the next fetch.
    Fresh {
        /// The value.
        value: T,
        /// Kept as [`FetchContext::etag`].
        etag: Option<String>,
        /// Kept as [`FetchContext::last_modified`].
        last_modified: Option<String>,
        /// Kept as [`FetchContext::cursor`].
        cursor: Option<String>,
    },
    /// Nothing changed (a 304).
    NotModified,
}

impl<T> ScopeAnswer<T> {
    /// A new value with nothing to keep.
    pub fn fresh(value: T) -> ScopeAnswer<T> {
        ScopeAnswer::Fresh {
            value,
            etag: None,
            last_modified: None,
            cursor: None,
        }
    }
}

impl<T> From<Fetched<T>> for ScopeAnswer<T> {
    fn from(fetched: Fetched<T>) -> ScopeAnswer<T> {
        match fetched {
            Fetched::Fresh { value, etag, .. } => ScopeAnswer::Fresh {
                value,
                etag,
                last_modified: None,
                cursor: None,
            },
            Fetched::NotModified => ScopeAnswer::NotModified,
        }
    }
}

/// Where a progressive fetch ([`GitHubScope::fetch_progressive`]) hands over what it has read
/// so far: a conversation's header and first timeline page while later pages load, a run and
/// its jobs while artifacts and annotations load. [`ScopeSync`] shows the latest value sent as
/// [`ScopeSync::partial`] until the fetch answers.
///
/// Sending never blocks and never fails: a value sent after the [`ScopeSync`] stopped listening
/// (the fetch was superseded) is dropped. Cheap to clone and `Send`, so a fetch running on the
/// background executor sends from wherever it is.
pub struct Partial<T> {
    sender: Option<mpsc::UnboundedSender<T>>,
}

impl<T> Clone for Partial<T> {
    fn clone(&self) -> Self {
        Partial {
            sender: self.sender.clone(),
        }
    }
}

impl<T> std::fmt::Debug for Partial<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Partial")
            .field("listening", &self.is_listening())
            .finish()
    }
}

impl<T> Partial<T> {
    /// A sink that drops every value, for calling a progressive fetch outside a [`ScopeSync`].
    pub fn discard() -> Partial<T> {
        Partial { sender: None }
    }

    /// A sink and the stream of the values sent to it; the stream ends once every clone of
    /// the sink is dropped.
    pub fn channel() -> (Partial<T>, mpsc::UnboundedReceiver<T>) {
        let (sender, receiver) = mpsc::unbounded();
        (
            Partial {
                sender: Some(sender),
            },
            receiver,
        )
    }

    /// Hands over `value`, the most complete value read so far.
    pub fn send(&self, value: T) {
        if let Some(sender) = &self.sender {
            // A closed channel means nobody shows partial values of this fetch any more.
            let _ = sender.unbounded_send(value);
        }
    }

    /// Whether anyone still listens: a fetch may skip building a partial value nobody shows.
    pub fn is_listening(&self) -> bool {
        self.sender
            .as_ref()
            .is_some_and(|sender| !sender.is_closed())
    }
}

/// The GitHub repository a scope's data belongs to, read from its key: every repository
/// scope's key begins `repos/{owner}/{name}` followed by `/`, `#`, `?` or nothing (the REST
/// path it mirrors). `None` for scopes of a host or account (notifications, search).
fn scope_repository<S: GitHubScope>(scope: &S) -> Option<RemoteRepo> {
    let key = scope.key();
    let rest = key.strip_prefix("repos/")?;
    let (owner, rest) = rest.split_once('/')?;
    let name = rest
        .split(['/', '#', '?'])
        .next()
        .filter(|name| !name.is_empty())?;
    (!owner.is_empty()).then(|| RemoteRepo {
        host: scope.host().to_owned(),
        owner: owner.to_owned(),
        name: name.to_owned(),
    })
}

/// Whether two GitHub repositories are the same (owner and name compare case-insensitively).
fn same_repository(a: &RemoteRepo, b: &RemoteRepo) -> bool {
    a.host.eq_ignore_ascii_case(&b.host)
        && a.owner.to_lowercase() == b.owner.to_lowercase()
        && a.name.to_lowercase() == b.name.to_lowercase()
}

/// The account a scope's requests use: its repository's ([`Session::account_for_repo`]),
/// or the host's default for scopes outside a repository.
fn scope_account<S: GitHubScope>(session: &Session, scope: &S) -> Option<AccountKey> {
    let account = match scope_repository(scope) {
        Some(repo) => session.account_for_repo(&repo),
        None => session.account_for_host(scope.host()),
    };
    account.map(|account| account.key.clone())
}

/// The client a scope's requests use: [`scope_account`]'s, while it is active.
fn scope_client<S: GitHubScope>(session: &Session, scope: &S) -> Option<Client> {
    match scope_repository(scope) {
        Some(repo) => session.client_for_repo(&repo),
        None => session.client_for(scope.host()),
    }
}

/// One piece of GitHub data: where it is cached, how it is fetched, how often it is polled.
/// Implemented by each feature in `lycoris-state/src/github/<feature>.rs`.
///
/// The cache methods block on SQLite and run on the background executor.
pub trait GitHubScope: Clone + Send + Sync + 'static {
    /// What the screen renders. `Sync` because it is shared ([`Arc`]) with the background
    /// thread that caches it and with readers of [`ScopeSync::value_arc`].
    type Value: Clone + Send + Sync + 'static;

    /// The host the data lives on (`github.com`).
    fn host(&self) -> &str;

    /// A key unique among this host's scopes, such as `repos/octo/hello/pulls#open`.
    fn key(&self) -> String;

    /// The cached value, if any. Blocking.
    fn read_cache(&self, cache: &CacheDb) -> Result<Option<Self::Value>, StoreError>;

    /// Stores a fetched value. Blocking.
    fn write_cache(&self, cache: &CacheDb, value: &Self::Value) -> Result<(), StoreError>;

    /// The REST probe that gates [`GitHubScope::fetch`], for data fetched through GraphQL
    /// (which has no ETags). `None`: fetch every time (with [`FetchContext`] validators).
    fn probe(&self) -> Option<ProbeRequest> {
        None
    }

    /// Whether an unchanged probe vouches for all of `value`. `false` for a value that also
    /// holds things of other resources (the layers of a stack below a pull request): it is
    /// then read every time, as after a write.
    fn probe_covers(&self, _value: &Self::Value) -> bool {
        true
    }

    /// Fetches the value with `client` (the background clone for polls).
    fn fetch(
        &self,
        client: Client,
        context: FetchContext,
    ) -> BoxFuture<'static, Result<ScopeAnswer<Self::Value>, ApiError>>;

    /// [`GitHubScope::fetch`], handing over partial values on the way through `partial` (see
    /// [`Partial`]): what [`ScopeSync`] calls. Override it when the value takes several round
    /// trips, so the screen can draw the first of them; the default fetches without partial
    /// values. A partial value is shown only while there is no complete one, is never cached,
    /// and is replaced by the answer.
    fn fetch_progressive(
        &self,
        client: Client,
        context: FetchContext,
        _partial: Partial<Self::Value>,
    ) -> BoxFuture<'static, Result<ScopeAnswer<Self::Value>, ApiError>> {
        self.fetch(client, context)
    }

    /// How long after a revalidation to poll again, given the value shown (so running jobs
    /// poll faster than finished ones). `None`: only on show, focus and refresh.
    fn next_poll(&self, value: Option<&Self::Value>) -> Option<Duration>;

    /// Whether to keep polling while the scope is not shown and the window is hidden
    /// (notifications, for desktop notifications).
    fn polls_while_hidden(&self) -> bool {
        false
    }

    /// How long a revalidation stays good enough on show and focus. Zero (the default) for
    /// scopes behind a free probe; detail views use a minute.
    fn fresh_for(&self) -> Duration {
        Duration::ZERO
    }

    /// The host feature this scope's endpoint belongs to, when its 404 means the server lacks
    /// the feature (see [`Capabilities`]); a 404 or a schema error then marks the feature
    /// unsupported for the host. `None` (the default) for repository-scoped endpoints.
    fn capability(&self) -> Option<&'static str> {
        None
    }
}

/// Why a scope is not up to date. The cached value stays visible in every case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScopeProblem {
    /// Nobody is signed in to the scope's host.
    NoAccount,
    /// The host's account was signed out.
    SignedOut,
    /// GitHub cannot be reached.
    Offline,
    /// GitHub is rate-limiting requests, or the budget is being saved for the user's own
    /// actions, until `until`.
    RateLimited {
        /// When requests resume.
        until: DateTime<Utc>,
    },
    /// The token cannot see this (403 or 404), or the server lacks the feature (a GraphQL
    /// schema error): the control is hidden, polling stops.
    NoAccess,
    /// The data belongs to an organization that enforces SAML single sign-on, and this token
    /// has not been authorized for it (`X-GitHub-SSO: required`). Not the same as
    /// [`ScopeProblem::NoAccess`]: the account can see the data once the user follows `url`.
    /// Polling stops until the window is focused again or the user refreshes.
    SsoRequired {
        /// GitHub's page that authorizes the token for the organization, from the latest
        /// refusal (GitHub's URL expires after about an hour, so it is never cached).
        url: String,
    },
    /// GitHub failed on its side (a 5xx, such as 502 Bad Gateway) several times in a row
    /// ([`UNAVAILABLE_RETRIES`]): an outage, not a refusal. The scope keeps trying with
    /// growing waits; what was shown stays.
    Unavailable,
    /// Another failure, in plain words; the next poll tries again.
    Failed(String),
}

/// What changed in a [`ScopeSync`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScopeEvent {
    /// The value, the partial value or the problem changed, or the cache was read. Not sent
    /// when a fetch starts or when GitHub answered that nothing changed: those only notify the
    /// entity (module docs, "Quiet when nothing changed").
    Changed,
    /// A write made through [`ScopeSync::write`] failed; its change was rolled back.
    WriteFailed {
        /// The write.
        id: WriteId,
        /// Why, for the inline message.
        error: WriteError,
    },
}

/// An optimistic change waiting for its write.
struct Edit<T> {
    id: WriteId,
    apply: Box<dyn Fn(&mut T)>,
    /// The write was confirmed; the edit goes once the next fetch lands.
    confirmed: bool,
}

/// Who asked for a revalidation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Asked {
    /// A poll, a show or a focus.
    Background,
    /// The user: a refresh, opening an item, or a write of theirs that was confirmed.
    User,
}

/// What a fetch produced, ready to apply.
enum Outcome<T> {
    Fresh { value: T, state: SyncState },
    NotModified { state: SyncState },
}

/// The validators kept between fetches.
#[derive(Debug, Clone, Default)]
struct Validators {
    probe_etag: Option<String>,
    fetch: FetchContext,
}

impl Validators {
    /// Packs both ETags into one [`SyncState`]: the probe's in `etag`, the fetch's in `cursor`
    /// beside the fetch's own text, so one row holds the scope's progress.
    fn to_state(&self, synced_at: DateTime<Utc>) -> SyncState {
        let stored = StoredCursor {
            fetch_etag: self.fetch.etag.clone(),
            cursor: self.fetch.cursor.clone(),
        };
        SyncState {
            cursor: serde_json::to_string(&stored).ok(),
            etag: self.probe_etag.clone(),
            last_modified: self.fetch.last_modified.clone(),
            synced_at,
        }
    }

    fn from_state(state: &SyncState) -> Validators {
        let stored: StoredCursor = state
            .cursor
            .as_deref()
            .and_then(|text| serde_json::from_str(text).ok())
            .unwrap_or_default();
        Validators {
            probe_etag: state.etag.clone(),
            fetch: FetchContext {
                etag: stored.fetch_etag,
                last_modified: state.last_modified.clone(),
                cursor: stored.cursor,
            },
        }
    }
}

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
struct StoredCursor {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fetch_etag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cursor: Option<String>,
}

/// A scope's last complete value together with the validators that vouch for it and when
/// GitHub confirmed it: what [`ScopeSync::seed`] keeps so a later [`ScopeSync::with_seed`] of
/// the same scope draws it from the first frame and revalidates it honestly. Pending optimistic
/// edits are not part of it (their writes still refresh the new scope once confirmed).
///
/// Cheap to clone: the value is shared.
pub struct Seed<V> {
    /// The sync key of the scope it came from.
    sync_key: String,
    value: Arc<V>,
    validators: Validators,
    synced_at: Option<DateTime<Utc>>,
}

impl<V> Clone for Seed<V> {
    fn clone(&self) -> Self {
        Seed {
            sync_key: self.sync_key.clone(),
            value: Arc::clone(&self.value),
            validators: self.validators.clone(),
            synced_at: self.synced_at,
        }
    }
}

impl<V> std::fmt::Debug for Seed<V> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Seed")
            .field("sync_key", &self.sync_key)
            .field("synced_at", &self.synced_at)
            .finish_non_exhaustive()
    }
}

impl<V> Seed<V> {
    /// The value.
    pub fn value(&self) -> &Arc<V> {
        &self.value
    }

    /// When GitHub last confirmed it, if it ever did.
    pub fn synced_at(&self) -> Option<DateTime<Utc>> {
        self.synced_at
    }
}

/// What [`ScopeSync::read_cache`] reads.
#[derive(Debug, Clone, Copy)]
enum CacheRead {
    /// The cached value and its sync state (a new scope).
    Everything,
    /// The cached value only when its sync state is newer than a seed confirmed at this time
    /// (`None`: never confirmed), so a seed gives way to a value cached since.
    NewerThan(Option<DateTime<Utc>>),
}

/// One scope, cached and revalidated. A GPUI entity created by the feature's state.
pub struct ScopeSync<S: GitHubScope> {
    scope: S,
    context: GitHubContext,
    sync_key: String,
    /// The last value from the cache or GitHub.
    server: Option<Arc<S::Value>>,
    /// `server` with the pending edits applied: what the screen shows. The same allocation as
    /// `server` while no edit is pending.
    shown_value: Option<Arc<S::Value>>,
    /// The latest partial value of a fetch, while there is no `server` value.
    partial_server: Option<Arc<S::Value>>,
    /// `partial_server` with the pending edits applied.
    partial: Option<Arc<S::Value>>,
    /// Counts changes of `shown_value` and `partial` ([`ScopeSync::generation`]).
    generation: u64,
    edits: Vec<Edit<S::Value>>,
    validators: Validators,
    cache_loaded: bool,
    /// When GitHub last answered (fresh or 304), on the executor's clock.
    checked_at: Option<Instant>,
    synced_at: Option<DateTime<Utc>>,
    problem: Option<ScopeProblem>,
    /// Revalidations that failed in a row (offline, unavailable or [`ScopeProblem::Failed`]);
    /// each lengthens the wait before the next attempt. Reset by any answer from GitHub.
    failures: u32,
    /// A quiet retry after an outage is due ([`UNAVAILABLE_RETRIES`]): still loading.
    retrying_quietly: bool,
    shown: bool,
    /// Reading the cache (once, at creation).
    load: Option<Task<()>>,
    /// The running revalidation (latest wins).
    fetch: Option<Task<()>>,
    /// The next poll.
    timer: Option<Task<()>>,
    /// The account whose client asked last: when another one takes over the scope, what is
    /// shown is that account's no more.
    asked_as: Option<AccountKey>,
    _subscriptions: [Subscription; 3],
}

impl<S: GitHubScope> EventEmitter<ScopeEvent> for ScopeSync<S> {}

impl<S: GitHubScope> std::fmt::Debug for ScopeSync<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScopeSync")
            .field("key", &self.sync_key)
            .field("problem", &self.problem)
            .field("shown", &self.shown)
            .finish_non_exhaustive()
    }
}

impl<S: GitHubScope> ScopeSync<S> {
    /// A scope over `context`, reading its cached value in the background. It sends nothing
    /// until shown. When [`warm_scope`](crate::github::warm_scope) read this scope's cache ahead of time, that value is
    /// shown from the start instead, with no second read.
    pub fn new(scope: S, context: GitHubContext, cx: &mut Context<'_, Self>) -> ScopeSync<S> {
        let sync_key = sync_key_of(&scope);
        if let Some((value, state)) = take_warm::<S::Value>(&sync_key, cx) {
            let mut sync = ScopeSync::empty(scope, context, sync_key, cx);
            sync.cache_loaded = true;
            if let Some(state) = &state {
                sync.validators = Validators::from_state(state);
                sync.synced_at = Some(state.synced_at);
            }
            sync.server = Some(value);
            sync.recompute();
            return sync;
        }
        let mut sync = ScopeSync::empty(scope, context, sync_key, cx);
        sync.load = Some(sync.read_cache(CacheRead::Everything, cx));
        sync
    }

    /// A scope that starts with `seed`, taken from an earlier scope of the same data with
    /// [`ScopeSync::seed`] (a detail reopened from memory), so the first frame draws it. The
    /// seed's own validators are sent when it revalidates, so a 304 means the seed itself is
    /// current. The stored sync state is still read in the background: when the cache was
    /// synced after the seed (another scope of the same key polled since), the cached value
    /// and its validators replace the seed. Revalidates once shown, like [`ScopeSync::new`].
    pub fn with_seed(
        scope: S,
        seed: Seed<S::Value>,
        context: GitHubContext,
        cx: &mut Context<'_, Self>,
    ) -> ScopeSync<S> {
        let sync_key = sync_key_of(&scope);
        if seed.sync_key != sync_key {
            debug_assert!(false, "a seed of {} used for {sync_key}", seed.sync_key);
            return ScopeSync::new(scope, context, cx);
        }
        let mut sync = ScopeSync::empty(scope, context, sync_key, cx);
        sync.server = Some(seed.value);
        sync.validators = seed.validators;
        sync.synced_at = seed.synced_at;
        sync.recompute();
        sync.load = Some(sync.read_cache(CacheRead::NewerThan(seed.synced_at), cx));
        sync
    }

    /// The complete value from the cache or GitHub (without pending edits) with the
    /// validators that vouch for it, for a later [`ScopeSync::with_seed`] of the same scope.
    /// `None` while there is no complete value.
    pub fn seed(&self) -> Option<Seed<S::Value>> {
        Some(Seed {
            sync_key: self.sync_key.clone(),
            value: Arc::clone(self.server.as_ref()?),
            validators: self.validators.clone(),
            synced_at: self.synced_at,
        })
    }

    /// A scope with nothing loaded, subscribed to the session, the writes and the window.
    fn empty(
        scope: S,
        context: GitHubContext,
        sync_key: String,
        cx: &mut Context<'_, Self>,
    ) -> ScopeSync<S> {
        let subscriptions = [
            cx.subscribe(&context.session, |this, _, event, cx| {
                this.on_session_event(event, cx);
            }),
            cx.subscribe(&context.writes, |this, _, event, cx| {
                this.on_write_event(event, cx);
            }),
            cx.subscribe(&context.activity, |this, _, event, cx| {
                this.on_activity(*event, cx);
            }),
        ];
        ScopeSync {
            scope,
            context,
            sync_key,
            server: None,
            shown_value: None,
            partial_server: None,
            partial: None,
            generation: 0,
            edits: Vec::new(),
            validators: Validators::default(),
            cache_loaded: false,
            checked_at: None,
            synced_at: None,
            problem: None,
            failures: 0,
            retrying_quietly: false,
            shown: false,
            load: None,
            fetch: None,
            timer: None,
            asked_as: None,
            _subscriptions: subscriptions,
        }
    }

    /// Reads the stored sync state and, as `read` says, the cached value, in the background,
    /// then revalidates if due. A fetch that answered first is newer than the cache and wins.
    fn read_cache(&self, read: CacheRead, cx: &mut Context<'_, Self>) -> Task<()> {
        let reader = self.scope.clone();
        let cache = self.context.cache.clone();
        let key = self.sync_key.clone();
        let loading = cx.background_spawn(async move {
            let wanted = |state: &Option<SyncState>| match read {
                CacheRead::Everything => true,
                CacheRead::NewerThan(seeded) => state
                    .as_ref()
                    .is_some_and(|state| seeded.is_none_or(|at| state.synced_at > at)),
            };
            read_cached(&reader, &cache, &key, wanted)
        });
        cx.spawn(async move |this, cx| {
            let (value, state) = loading.await;
            let _ = this.update(cx, |this, cx| {
                this.load = None;
                this.cache_loaded = true;
                let mut replaced = false;
                if this.checked_at.is_none() {
                    match (read, value) {
                        (_, Some(value)) => {
                            this.validators = state.as_ref().map_or_default(Validators::from_state);
                            this.synced_at = state.as_ref().map(|state| state.synced_at);
                            this.server = Some(Arc::new(value));
                            this.recompute();
                            replaced = true;
                        }
                        (CacheRead::Everything, None) => {
                            // Kept for `synced_at`; `revalidate` sends no validators without
                            // a value for them to vouch for.
                            if let Some(state) = &state {
                                this.validators = Validators::from_state(state);
                                this.synced_at = Some(state.synced_at);
                            }
                        }
                        // The seed and its own validators stay.
                        (CacheRead::NewerThan(_), None) => {}
                    }
                }
                if replaced || matches!(read, CacheRead::Everything) {
                    // The loading state ends here even when the cache had nothing.
                    Self::changed(cx);
                } else {
                    cx.notify();
                }
                this.revalidate_if_due(cx);
            });
        })
    }

    /// The scope description.
    pub fn scope(&self) -> &S {
        &self.scope
    }

    /// The key writes use to name this scope: the host's API root followed by
    /// [`GitHubScope::key`].
    pub fn sync_key(&self) -> &str {
        &self.sync_key
    }

    /// What the screen shows: the cached or fetched value with pending edits applied. `None`
    /// until the cache was read or GitHub answered, or when neither has it. Never a partial
    /// value (see [`ScopeSync::latest`]).
    pub fn value(&self) -> Option<&S::Value> {
        self.shown_value.as_deref()
    }

    /// The client this scope's requests use: its repository's bound account
    /// ([`Session::client_for_repo`]), else the host's default; for reads beside the poll,
    /// such as the next page of a list.
    pub fn client(&self, cx: &gpui::App) -> Option<Client> {
        scope_client(self.context.session.read(cx), &self.scope)
    }

    /// [`ScopeSync::value`], shared: hold it instead of cloning the value.
    pub fn value_arc(&self) -> Option<Arc<S::Value>> {
        self.shown_value.clone()
    }

    /// The latest partial value of the running (or last failed) fetch, with pending edits
    /// applied, while there is no complete value: what a progressive fetch has read so far
    /// ([`GitHubScope::fetch_progressive`]). `None` once a complete value is shown.
    pub fn partial(&self) -> Option<&S::Value> {
        self.partial.as_deref()
    }

    /// What to draw: the complete value, or else the partial value.
    pub fn latest(&self) -> Option<&S::Value> {
        self.value().or_else(|| self.partial())
    }

    /// [`ScopeSync::latest`], shared.
    pub fn latest_arc(&self) -> Option<Arc<S::Value>> {
        self.shown_value.clone().or_else(|| self.partial.clone())
    }

    /// Whether [`ScopeSync::latest`] is a partial value: more of it is on its way (or its
    /// fetch failed, see [`ScopeSync::problem`]).
    pub fn is_partial(&self) -> bool {
        self.shown_value.is_none() && self.partial.is_some()
    }

    /// A number that changes whenever [`ScopeSync::value`] or [`ScopeSync::partial`] changes
    /// (a new answer, an optimistic edit, a rollback, a partial value), and only then: a feed
    /// that remembers the generation it drew can skip an unchanged value without comparing it.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// When GitHub last confirmed the value (from the stored sync state until it answers this
    /// run).
    pub fn synced_at(&self) -> Option<DateTime<Utc>> {
        self.synced_at
    }

    /// Why the value may be out of date.
    pub fn problem(&self) -> Option<&ScopeProblem> {
        self.problem.as_ref()
    }

    /// Whether there is no complete value yet but something is on its way (the cache read or
    /// a fetch): the screen's loading state. A partial value may already be drawable
    /// ([`ScopeSync::latest`]).
    pub fn is_loading(&self) -> bool {
        self.shown_value.is_none()
            && (!self.cache_loaded || self.fetch.is_some() || self.retrying_quietly)
    }

    /// Whether a fetch is running (the screen may show a quiet progress hint).
    pub fn is_fetching(&self) -> bool {
        self.fetch.is_some()
    }

    /// Whether a read GitHub failed on its side is about to be tried again without a word on
    /// screen ([`UNAVAILABLE_RETRIES`]): no fetch runs and no problem shows, yet the value is
    /// not the answer to the last read. Whoever waits for that answer keeps waiting.
    pub fn is_retrying_quietly(&self) -> bool {
        self.retrying_quietly
    }

    /// The screen started (`true`) or stopped showing this scope. Showing revalidates unless
    /// the value is fresh; hiding stops polling.
    pub fn set_shown(&mut self, shown: bool, cx: &mut Context<'_, Self>) {
        if self.shown == shown {
            return;
        }
        self.shown = shown;
        if shown {
            self.revalidate_if_due(cx);
        } else if !self.scope.polls_while_hidden() {
            self.timer = None;
        }
    }

    /// Asks GitHub now, with user priority (F5, opening an item). Also clears a problem that
    /// stopped polling (offline, no access, single sign-on) to try again.
    pub fn refresh(&mut self, cx: &mut Context<'_, Self>) {
        self.revalidate(Asked::User, cx);
    }

    /// Reads the value again after a write of the caller's own that may have changed it (one
    /// that timed out, a review submitted elsewhere in the app), as a confirmed write that
    /// refreshes this scope does: a fetch already running may predate the write, so it is
    /// dropped and a new one starts, and the probe goes out without its ETag (a "304
    /// unchanged" from it cannot vouch for a value read before the write). Once
    /// [`is_fetching`](Self::is_fetching) is false again the value was read after the call.
    ///
    /// The ETag is forgotten, here and in the cache, not only left out once: when this read
    /// fails (offline, an outage) or is never made (signed out, the screen closed), the one
    /// that replaces it must not send it either. So the cache forgets it in a task of its own,
    /// which hands the read the stored state after that.
    pub fn refresh_after_write(&mut self, cx: &mut Context<'_, Self>) {
        self.fetch = None;
        self.validators.probe_etag = None;
        // A value read ahead has the old ETag too.
        forget_warm(&self.sync_key, cx);
        let (sender, stored) = oneshot::channel();
        let cache = self.context.cache.clone();
        let key = self.sync_key.clone();
        cx.background_spawn(async move {
            if let Err(error) = cache.forget_etag(&key) {
                tracing::warn!(%error, "could not forget a GitHub scope's ETag");
            }
            // No receiver: the read it was for was dropped, or could not be made.
            let _ = sender.send(has_sync_state(&cache, &key));
        })
        .detach();
        self.revalidate_with(Asked::User, Some(stored), cx);
    }

    /// Submits `write` and shows `edit` applied to the value at once. The edit is rolled back
    /// (with [`ScopeEvent::WriteFailed`]) if the write fails, and stays on top of fetched
    /// values until the write is confirmed and the scope has refetched. The scope is added to
    /// the scopes the write refreshes.
    pub fn write(
        &mut self,
        write: NewWrite,
        edit: impl Fn(&mut S::Value) + 'static,
        cx: &mut Context<'_, Self>,
    ) -> Task<Result<Bytes, WriteError>> {
        let result = self.queue(write, edit, cx);
        self.show_queued(cx);
        result
    }

    /// [`ScopeSync::write`] without showing the edit yet: a caller with many writes queues them
    /// all and then calls [`ScopeSync::show_queued`] once, in the same update. Showing copies
    /// the value and applies every pending edit, so doing it per write costs the square of the
    /// writes, times the length of the list.
    pub(crate) fn queue(
        &mut self,
        write: NewWrite,
        edit: impl Fn(&mut S::Value) + 'static,
        cx: &mut Context<'_, Self>,
    ) -> Task<Result<Bytes, WriteError>> {
        let write = if write.scopes.contains(&self.sync_key) {
            write
        } else {
            write.refreshes(self.sync_key.clone())
        };
        let submitted = self
            .context
            .writes
            .update(cx, |writes, cx| writes.submit(write, cx));
        self.edits.push(Edit {
            id: submitted.id,
            apply: Box::new(edit),
            confirmed: false,
        });
        submitted.result
    }

    /// Shows the edits of the writes queued since the value was last rebuilt.
    pub(crate) fn show_queued(&mut self, cx: &mut Context<'_, Self>) {
        self.recompute();
        Self::changed(cx);
    }

    /// Whether polling should run now.
    fn active(&self, cx: &Context<'_, Self>) -> bool {
        self.scope.polls_while_hidden() || (self.shown && self.context.activity.read(cx).visible())
    }

    /// Revalidates on show or focus unless the last answer is fresh enough or a problem
    /// says to wait.
    fn revalidate_if_due(&mut self, cx: &mut Context<'_, Self>) {
        if !self.cache_loaded || !self.active(cx) || self.fetch.is_some() {
            return;
        }
        let now = cx.background_executor().now();
        let age = self.checked_at.map(|at| now.saturating_duration_since(at));
        let fresh = age.is_some_and(|age| age < self.scope.fresh_for());
        let limited_for = match &self.problem {
            Some(ScopeProblem::RateLimited { until }) => (*until - Utc::now()).to_std().ok(),
            _ => None,
        };
        let refused = matches!(
            &self.problem,
            Some(ScopeProblem::NoAccess | ScopeProblem::SsoRequired { .. })
        );
        if fresh {
            // A poll already due later stays where it is: focus must not push it back. One
            // that hiding dropped comes back when it was due, not a whole interval from now,
            // which left a re-shown detail up to twice the poll old.
            if self.timer.is_none() {
                self.schedule_poll_after(age.unwrap_or_default(), cx);
            }
        } else if let Some(wait) = limited_for {
            // Hiding dropped the retry planned for the reset.
            if self.timer.is_none() {
                self.schedule_in(wait, cx);
            }
        } else if !refused {
            self.revalidate(Asked::Background, cx);
        }
    }

    fn revalidate(&mut self, asked: Asked, cx: &mut Context<'_, Self>) {
        self.revalidate_with(asked, None, cx);
    }

    /// [`Self::revalidate`], told by `stored` instead of a read of its own whether the cache
    /// still has this scope's sync state.
    fn revalidate_with(
        &mut self,
        asked: Asked,
        stored: Option<oneshot::Receiver<bool>>,
        cx: &mut Context<'_, Self>,
    ) {
        if self.fetch.is_some() {
            return;
        }
        self.timer = None;
        let session = self.context.session.read(cx);
        let Some(client) = scope_client(session, &self.scope) else {
            let problem = if scope_account(session, &self.scope).is_some() {
                ScopeProblem::SignedOut
            } else {
                ScopeProblem::NoAccount
            };
            self.set_problem(Some(problem), cx);
            return;
        };
        let client = match asked {
            Asked::User => client,
            Asked::Background => client.background(),
        };
        self.asked_as = scope_account(session, &self.scope);
        let scope = self.scope.clone();
        let validators = self.validators.clone();
        // Validators vouch for the value they came with: without that value, a 304 would leave
        // the screen blank at every poll (an evicted or unreadable cache row keeps its sync
        // state).
        let has_value = self.server.is_some();
        let covered = self
            .server
            .as_ref()
            .is_none_or(|value| self.scope.probe_covers(value));
        let stored = if let Some(stored) = stored {
            Either::Left(stored.map(|stored| stored.unwrap_or(true)))
        } else {
            let cache = self.context.cache.clone();
            let key = self.sync_key.clone();
            Either::Right(cx.background_spawn(async move { has_sync_state(&cache, &key) }))
        };
        self.fetch = Some(cx.spawn(async move |this, cx| {
            // "Clear cache" and signing out delete the stored validators together with the rows
            // they vouch for; sending them anyway would earn a 304 for data no longer cached.
            // All of them go, the cursor too: a scope may keep ETags there (a run's jobs).
            let validators = if stored.await && has_value {
                validators
            } else {
                Validators::default()
            };
            // A probe cannot vouch for a value it does not cover: without its ETag it goes out
            // beside the fetch, which reads the value anew (as after a write).
            let validators = if covered {
                validators
            } else {
                Validators {
                    probe_etag: None,
                    ..validators
                }
            };
            // Requests and decoding run on the background executor; partial values come back
            // here, latest first, while the fetch runs. Dropping this task (a newer
            // revalidation) drops the fetch and closes the channel.
            let (partial, mut partials) = Partial::channel();
            let fetching = cx.background_spawn(fetch(scope, client, validators, partial));
            while let Some(mut value) = partials.next().await {
                while let Ok(newer) = partials.try_recv() {
                    value = newer;
                }
                if this
                    .update(cx, |this, cx| this.show_partial(value, cx))
                    .is_err()
                {
                    return;
                }
            }
            let result = fetching.await;
            let _ = this.update(cx, |this, cx| {
                this.fetch = None;
                this.apply(result, cx);
            });
        }));
        // Readers of `is_fetching` redraw; feeds have nothing new to rebuild.
        cx.notify();
    }

    /// Shows `value` as the partial value, unless a complete value is shown.
    fn show_partial(&mut self, value: S::Value, cx: &mut Context<'_, Self>) {
        if self.server.is_some() {
            return;
        }
        self.partial_server = Some(Arc::new(value));
        self.recompute();
        Self::changed(cx);
    }

    fn apply(&mut self, result: Result<Outcome<S::Value>, ApiError>, cx: &mut Context<'_, Self>) {
        // The time the listing is stamped with; tests pin it (`wall_clock::pin`).
        let now = crate::wall_clock::now();
        match result {
            Ok(outcome) => {
                // A success for a repository also clears its organisation's single sign-on
                // banner for the account.
                let account = self.asked_as.clone();
                let repository = scope_repository(&self.scope);
                self.context
                    .session
                    .update(cx, |session, cx| match (account, repository) {
                        (Some(key), Some(repo)) => {
                            session.report_success_for(&key, &repo.owner, cx);
                        }
                        _ => session.report_success(cx),
                    });
                self.checked_at = Some(cx.background_executor().now());
                self.synced_at = Some(now);
                let had_problem = self.problem.take().is_some();
                self.failures = 0;
                self.retrying_quietly = false;
                let (fetched, state, changed) = match outcome {
                    Outcome::Fresh { value, state } => {
                        let value = Arc::new(value);
                        self.server = Some(Arc::clone(&value));
                        self.partial_server = None;
                        // Confirmed writes are in the fetched value now.
                        self.edits.retain(|edit| !edit.confirmed);
                        self.recompute();
                        (Some(value), state, true)
                    }
                    Outcome::NotModified { state } => {
                        let dropped_partial = self.partial_server.take().is_some();
                        if dropped_partial {
                            self.recompute();
                        }
                        (None, state, had_problem || dropped_partial)
                    }
                };
                self.validators = Validators::from_state(&state);
                self.store(
                    fetched,
                    SyncState {
                        synced_at: now,
                        ..state
                    },
                    cx,
                );
                if changed {
                    Self::changed(cx);
                } else {
                    // Only `synced_at` moved: views reading it redraw, feeds do nothing.
                    cx.notify();
                }
                self.schedule_poll(cx);
            }
            Err(error) => self.failed(&error, cx),
        }
    }

    fn failed(&mut self, error: &ApiError, cx: &mut Context<'_, Self>) {
        let host = self.scope.host().to_owned();
        if let Some(feature) = self.scope.capability() {
            self.context.capabilities.update(cx, |capabilities, cx| {
                capabilities.note(&host, feature, error, cx);
            });
        }
        // The account that asked: a refusal of it is not one of the account there now.
        if let Some(key) = self.asked_as.clone() {
            self.context
                .session
                .update(cx, |session, cx| session.report_error(&key, error, cx));
        }
        let problem = match error {
            ApiError::Unauthorized => ScopeProblem::SignedOut,
            ApiError::Transport(TransportError::Connect(_) | TransportError::Timeout(_)) => {
                ScopeProblem::Offline
            }
            ApiError::RateLimited { reset_at } => ScopeProblem::RateLimited { until: *reset_at },
            ApiError::SsoRequired { url } => ScopeProblem::SsoRequired { url: url.clone() },
            ApiError::NotFound | ApiError::Unsupported { .. } => ScopeProblem::NoAccess,
            ApiError::Http { status, .. } if status.as_u16() == 403 => ScopeProblem::NoAccess,
            ApiError::Http { status, .. } if status.is_server_error() => ScopeProblem::Unavailable,
            other => ScopeProblem::Failed(other.to_string()),
        };
        self.retrying_quietly = false;
        if problem == ScopeProblem::Unavailable {
            self.failures = self.failures.saturating_add(1);
            let delay = unavailable_retry(self.failures);
            if unavailable_is_quiet(self.failures) {
                tracing::debug!(scope = self.sync_key, %error, "GitHub failed; retrying quietly");
                self.retrying_quietly = true;
                // A loading screen stays a loading screen.
                cx.notify();
            } else {
                if self.problem.as_ref() != Some(&problem) {
                    tracing::warn!(scope = self.sync_key, %error, "GitHub keeps failing");
                }
                self.set_problem(Some(problem), cx);
            }
            self.schedule_in(delay, cx);
            return;
        }
        if self.problem.as_ref() != Some(&problem) {
            tracing::warn!(scope = self.sync_key, %error, "refreshing a GitHub scope failed");
        }
        let retry = match &problem {
            ScopeProblem::RateLimited { until } => Some(
                (*until - Utc::now())
                    .to_std()
                    .unwrap_or_default()
                    .max(Duration::from_secs(1)),
            ),
            ScopeProblem::Offline => {
                self.failures = self.failures.saturating_add(1);
                Some(backoff(
                    OFFLINE_FIRST_RETRY,
                    self.failures,
                    OFFLINE_MAX_RETRY,
                ))
            }
            ScopeProblem::Failed(_) => {
                self.failures = self.failures.saturating_add(1);
                self.scope
                    .next_poll(self.shown_value.as_deref())
                    .map(|cadence| backoff(cadence, self.failures, FAILED_MAX_RETRY.max(cadence)))
            }
            _ => None,
        };
        self.set_problem(Some(problem), cx);
        if let Some(delay) = retry {
            self.schedule_in(delay, cx);
        }
    }

    /// Polls again after [`GitHubScope::next_poll`], while active.
    fn schedule_poll(&mut self, cx: &mut Context<'_, Self>) {
        self.schedule_poll_after(Duration::ZERO, cx);
    }

    /// Polls again [`GitHubScope::next_poll`] after the last answer, `elapsed` of which has
    /// already passed, while active.
    fn schedule_poll_after(&mut self, elapsed: Duration, cx: &mut Context<'_, Self>) {
        if let Some(delay) = self.scope.next_poll(self.shown_value.as_deref()) {
            self.schedule_in(delay.saturating_sub(elapsed), cx);
        }
    }

    fn schedule_in(&mut self, delay: Duration, cx: &mut Context<'_, Self>) {
        if !self.active(cx) {
            self.timer = None;
            return;
        }
        self.timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |this, cx| {
                this.timer = None;
                if this.active(cx) {
                    this.revalidate(Asked::Background, cx);
                }
            });
        }));
    }

    /// The scope's repository now uses another account: drop a fetch made with the old
    /// account's client and revalidate with the new one in the background, keeping the value
    /// shown (no loading state, so no skeleton) until it answers.
    fn rebound(&mut self, cx: &mut Context<'_, Self>) {
        self.fetch = None;
        if matches!(
            self.problem,
            Some(ScopeProblem::SignedOut | ScopeProblem::NoAccount | ScopeProblem::NoAccess)
        ) {
            self.problem = None;
        }
        if self.shown {
            self.revalidate(Asked::Background, cx);
        } else {
            // Not shown: the next show revalidates (the old account's answer no longer counts).
            self.checked_at = None;
        }
    }

    /// The account that asked signed out and the host has no other: drop a fetch made with its
    /// client. Its answer would be shown, and written back to the cache signing out clears.
    fn account_gone(&mut self, cx: &mut Context<'_, Self>) {
        self.fetch = None;
        self.timer = None;
        self.asked_as = None;
        self.checked_at = None;
        if std::mem::take(&mut self.retrying_quietly) {
            // Nothing retries that request any more.
            self.context.session.update(cx, Session::report_gave_up);
        }
        self.set_problem(Some(ScopeProblem::NoAccount), cx);
    }

    fn on_session_event(&mut self, event: &SessionEvent, cx: &mut Context<'_, Self>) {
        match event {
            SessionEvent::SignedOut(key)
                if scope_account(self.context.session.read(cx), &self.scope).as_ref()
                    == Some(key) =>
            {
                self.timer = None;
                self.set_problem(Some(ScopeProblem::SignedOut), cx);
            }
            SessionEvent::AccountsChanged => {
                let account = scope_account(self.context.session.read(cx), &self.scope);
                if self.asked_as.is_some() && account != self.asked_as {
                    if account.is_some() {
                        // The account that asked signed out and the host has another one.
                        self.rebound(cx);
                    } else {
                        self.account_gone(cx);
                    }
                    return;
                }
                let waiting = matches!(
                    self.problem,
                    Some(ScopeProblem::SignedOut | ScopeProblem::NoAccount)
                );
                let has_client = scope_client(self.context.session.read(cx), &self.scope).is_some();
                if waiting && has_client {
                    self.problem = None;
                    self.revalidate_if_due(cx);
                }
            }
            SessionEvent::BindingsChanged(remotes) => {
                let mine = scope_repository(&self.scope).is_some_and(|repo| {
                    remotes.iter().any(|remote| same_repository(remote, &repo))
                });
                if mine {
                    self.rebound(cx);
                }
            }
            SessionEvent::ConnectivityChanged(Connectivity::Online)
                if self.problem == Some(ScopeProblem::Offline) =>
            {
                self.problem = None;
                self.revalidate_if_due(cx);
            }
            _ => {}
        }
    }

    fn on_write_event(&mut self, event: &WriteEvent, cx: &mut Context<'_, Self>) {
        match event {
            WriteEvent::Confirmed { id, scopes } => {
                if let Some(edit) = self.edits.iter_mut().find(|edit| edit.id == *id) {
                    edit.confirmed = true;
                }
                if scopes.contains(&self.sync_key) {
                    // A fetch already running may predate the write: ask again after it.
                    self.refresh_after_write(cx);
                }
            }
            WriteEvent::Failed { id, error } => {
                let before = self.edits.len();
                self.edits.retain(|edit| edit.id != *id);
                if self.edits.len() != before {
                    self.recompute();
                    cx.emit(ScopeEvent::WriteFailed {
                        id: *id,
                        error: error.clone(),
                    });
                    Self::changed(cx);
                }
            }
            WriteEvent::Queued(_) | WriteEvent::EntriesChanged => {}
        }
    }

    fn on_activity(&mut self, event: ActivityEvent, cx: &mut Context<'_, Self>) {
        match event {
            ActivityEvent::Focused | ActivityEvent::VisibilityChanged(true) => {
                if matches!(
                    self.problem,
                    Some(ScopeProblem::Offline | ScopeProblem::SsoRequired { .. })
                ) {
                    // Focus is a good moment to look again: the network may be back, or the
                    // user back from authorizing single sign-on in the browser.
                    self.problem = None;
                }
                self.revalidate_if_due(cx);
            }
            ActivityEvent::VisibilityChanged(false) => {
                if !self.scope.polls_while_hidden() {
                    self.timer = None;
                }
            }
        }
    }

    /// Rebuilds the shown and partial values from the server's and the pending edits, and
    /// counts a new generation. Without edits the shown value is the server's own allocation;
    /// only edits copy it.
    fn recompute(&mut self) {
        self.shown_value = self.server.as_ref().map(|value| self.edited(value));
        self.partial = match (&self.server, &self.partial_server) {
            (None, Some(partial)) => Some(self.edited(partial)),
            _ => None,
        };
        self.generation = self.generation.wrapping_add(1);
    }

    /// `value` with the pending edits applied.
    fn edited(&self, value: &Arc<S::Value>) -> Arc<S::Value> {
        if self.edits.is_empty() {
            return Arc::clone(value);
        }
        let mut edited = S::Value::clone(value);
        for edit in &self.edits {
            (edit.apply)(&mut edited);
        }
        Arc::new(edited)
    }

    /// Caches a fetched value (if any) and then the sync state that vouches for it, in one
    /// background task. The validators are stored only once the rows are: validators kept
    /// without their rows would earn a 304 next time for data that was never cached.
    ///
    /// A value read ahead by [`warm_scope`] for this key is forgotten, as the cache holds a
    /// newer one now.
    fn store(&self, value: Option<Arc<S::Value>>, state: SyncState, cx: &mut Context<'_, Self>) {
        if value.is_some() {
            forget_warm(&self.sync_key, cx);
        }
        let scope = self.scope.clone();
        let cache = self.context.cache.clone();
        let key = self.sync_key.clone();
        cx.background_spawn(async move {
            if let Some(value) = value
                && let Err(error) = scope.write_cache(&cache, &value)
            {
                tracing::warn!(%error, "could not cache a GitHub scope");
                return;
            }
            if let Err(error) = cache.set_sync_state(&key, &state) {
                tracing::warn!(%error, "could not store a GitHub scope's sync state");
            }
        })
        .detach();
    }

    fn set_problem(&mut self, problem: Option<ScopeProblem>, cx: &mut Context<'_, Self>) {
        if self.problem != problem {
            self.problem = problem;
            Self::changed(cx);
        }
    }

    fn changed(cx: &mut Context<'_, Self>) {
        cx.emit(ScopeEvent::Changed);
        cx.notify();
    }
}

/// Whether the cache still has a sync state for `key`; `true` when it cannot say. Blocking: call
/// on the background executor.
fn has_sync_state(cache: &CacheDb, key: &str) -> bool {
    !matches!(cache.sync_state(key), Ok(None))
}

/// Reads `key`'s stored sync state, then `scope`'s cached value when `wanted(&state)`.
/// Blocking: call on the background executor.
///
/// The order matters. [`ScopeSync`] caches a value before the sync state that vouches for it,
/// so reading the state first means a racing store can only pair a newer value with older
/// validators (GitHub answers those in full), never an older value with newer validators
/// (which would earn a 304 and keep the older value on screen).
pub(crate) fn read_cached<S: GitHubScope>(
    scope: &S,
    cache: &CacheDb,
    key: &str,
    wanted: impl FnOnce(&Option<SyncState>) -> bool,
) -> (Option<S::Value>, Option<SyncState>) {
    let state = cache.sync_state(key).unwrap_or_else(|error| {
        tracing::warn!(%error, "could not read a GitHub scope's sync state");
        None
    });
    let value = if wanted(&state) {
        scope.read_cache(cache).unwrap_or_else(|error| {
            tracing::warn!(%error, "could not read a cached GitHub scope");
            None
        })
    } else {
        None
    };
    (value, state)
}

/// The wait after `failures` outages (5xx) in a row: [`UNAVAILABLE_RETRIES`], then doubling
/// from its last entry up to [`FAILED_MAX_RETRY`].
fn unavailable_retry(failures: u32) -> Duration {
    let index = usize::try_from(failures.saturating_sub(1)).unwrap_or(usize::MAX);
    if let Some(delay) = UNAVAILABLE_RETRIES.get(index) {
        return *delay;
    }
    let last = UNAVAILABLE_RETRIES
        .last()
        .copied()
        .unwrap_or(FAILED_MAX_RETRY);
    let listed = u32::try_from(UNAVAILABLE_RETRIES.len()).unwrap_or(u32::MAX);
    backoff(last, failures.saturating_sub(listed - 1), FAILED_MAX_RETRY)
}

/// Whether the retry after `failures` outages in a row is quiet (no problem shown yet).
fn unavailable_is_quiet(failures: u32) -> bool {
    usize::try_from(failures).is_ok_and(|failures| failures < UNAVAILABLE_RETRIES.len())
}

/// The wait before the next attempt after `failures` failures in a row: `first` after the
/// first, doubling after each further one, never longer than `max`.
fn backoff(first: Duration, failures: u32, max: Duration) -> Duration {
    let doublings = failures.saturating_sub(1).min(16);
    first.saturating_mul(1 << doublings).min(max)
}

/// The key writes and the cache's sync state use for `scope`: the host's API root followed by
/// [`GitHubScope::key`].
pub(crate) fn sync_key_of<S: GitHubScope>(scope: &S) -> String {
    format!("{}{}", api_root(scope.host()), scope.key())
}

/// Probes (when the scope has a probe) and fetches, returning the new sync state with the
/// value. Without a stored probe ETag the probe cannot answer "unchanged", so it goes out
/// together with the fetch instead of before it.
async fn fetch<S: GitHubScope>(
    scope: S,
    client: Client,
    validators: Validators,
    partial: Partial<S::Value>,
) -> Result<Outcome<S::Value>, ApiError> {
    let mut validators = validators;
    if let Some(probe) = scope.probe() {
        let path: Vec<&str> = probe.path.iter().map(String::as_str).collect();
        let query: Vec<(&str, &str)> = probe
            .query
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
            .collect();
        if validators.probe_etag.is_none() {
            let fetch = scope.fetch_progressive(client.clone(), validators.fetch.clone(), partial);
            let (probed, answer) =
                futures::future::try_join(client.probe(&path, &query, None), fetch).await?;
            if let Probe::Changed { etag } = probed {
                validators.probe_etag = etag;
            }
            return Ok(outcome(validators, answer));
        }
        match client
            .probe(&path, &query, validators.probe_etag.as_deref())
            .await?
        {
            Probe::Unchanged => {
                return Ok(Outcome::NotModified {
                    state: validators.to_state(Utc::now()),
                });
            }
            // Kept only once the fetch it triggers succeeds (it is not stored otherwise).
            Probe::Changed { etag } => validators.probe_etag = etag,
        }
    }
    let answer = scope
        .fetch_progressive(client, validators.fetch.clone(), partial)
        .await?;
    Ok(outcome(validators, answer))
}

/// The outcome of `answer`, with the validators it brings.
fn outcome<T>(mut validators: Validators, answer: ScopeAnswer<T>) -> Outcome<T> {
    match answer {
        ScopeAnswer::Fresh {
            value,
            etag,
            last_modified,
            cursor,
        } => {
            validators.fetch = FetchContext {
                etag,
                last_modified,
                cursor,
            };
            Outcome::Fresh {
                value,
                state: validators.to_state(Utc::now()),
            }
        }
        ScopeAnswer::NotModified => Outcome::NotModified {
            state: validators.to_state(Utc::now()),
        },
    }
}
