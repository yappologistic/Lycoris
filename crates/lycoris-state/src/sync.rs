//! [`SyncService`]: the current branch's pull request and its checks, kept
//! fresh from GitHub without ever making a view wait.
//!
//! # Stale-while-revalidate
//!
//! When the branch changes ([`SyncService::set_target`]) the last state seen for it this run
//! is shown at once from memory. Otherwise the cached responses are read from
//! [`CacheDb`] in the background and shown as soon as they load. Only then does a conditional
//! request go out with the cached ETag: a 304 keeps what is shown and marks the cache entry
//! revalidated (it costs no rate limit); a 200 replaces it and the new body is cached.
//!
//! # Cadence
//!
//! - The pull request: on [`SyncService::focus`] and every [`PULL_INTERVAL`].
//! - The checks of its head commit: every [`CHECKS_VISIBLE_INTERVAL`] while the window is
//!   visible and some check is still running, every [`CHECKS_HIDDEN_INTERVAL`] otherwise, and
//!   not at all once every check has finished. A new head commit or a focus starts them again.
//! - Offline (a request could not connect): the pull request is probed after
//!   [`OFFLINE_FIRST_RETRY`], doubling up to [`OFFLINE_MAX_RETRY`], and the checks wait; the
//!   first answer brings everything back with one refresh.
//! - Rate limited: nothing is sent until GitHub's reset time. Background refreshes also wait
//!   for the reset when less than a tenth of the hourly budget is left, so the user's own
//!   actions still have requests to spend.
//! - Signed out (401): the session signs the account out (one banner) and polling stops until
//!   the account is active again.
//! - Another account speaks for the repository (it was chosen for it, or the one before signed
//!   out): requests still out are dropped with their answers, and everything is asked again as
//!   the new account, finished checks included. What an account saw that signed out is no
//!   longer shown.
//!
//! # Open pull requests
//!
//! [`SyncService::open_pulls`] lists the open pull requests of the repository set with
//! [`SyncService::set_repository`] (the active repository's GitHub repository, which need not
//! be where the followed branch is pushed) with their CI rollup (the branch switcher's Pull
//! requests tab, `#` in the palette). The cached list shows as soon as the repository is set; [`SyncService::refresh_open_pulls`] asks
//! GitHub (GraphQL, no ETags), at most once per [`OPEN_PULLS_MIN_AGE`].
//!
//! The list is read in small pages (25, then 50 each, at most [`MAX_OPEN_PULL_PAGES`]),
//! because GitHub answers a heavy page of a busy repository with a 502. Each page shows as it
//! arrives, ahead of what was listed before, which stays until the last page answers. When
//! GitHub fails on its side (a 5xx) the list stays, the state says
//! [`OpenPullsState::Retrying`] and the same page is asked for again after each of
//! [`UNAVAILABLE_RETRIES`]; one refresh retries that often in all, so it sends at most
//! [`MAX_OPEN_PULL_PAGES`] plus three requests. Only then does the state say
//! [`OpenPullsState::Failed`], and nothing more is sent until the list is asked for again.
//!
//! Cache keys are API URLs on the account's host (`https://api.github.com/repos/…`), so
//! signing out of the host clears them with everything else.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use bytes::Bytes;
use chrono::{DateTime, Utc};
use futures::future::BoxFuture;
use gpui::{AppContext as _, AsyncApp, Context, Entity, EventEmitter, Subscription, Task};
use lycoris_git::RemoteRepo;
use lycoris_github::{
    ApiError, CheckRollup, Client, Fetched, FromBody, OpenPulls, PullState, PullSummary,
    RateResource, RepoRef, RollupState, TransportError,
};
use lycoris_store::{AccountKey, CacheDb, CachedResponse};

use crate::github::UNAVAILABLE_RETRIES;
use crate::session::{Connectivity, Session, SessionEvent};

/// How often the current branch's pull request is refreshed.
pub const PULL_INTERVAL: Duration = Duration::from_mins(2);
/// How often running checks are refreshed while the window is visible.
pub const CHECKS_VISIBLE_INTERVAL: Duration = Duration::from_secs(10);
/// How often running checks are refreshed while the window is hidden.
pub const CHECKS_HIDDEN_INTERVAL: Duration = Duration::from_mins(1);
/// The first retry after a request could not connect.
pub const OFFLINE_FIRST_RETRY: Duration = Duration::from_secs(15);
/// The longest wait between retries while offline.
pub const OFFLINE_MAX_RETRY: Duration = Duration::from_mins(5);

/// The shortest time between two refreshes of the open pull request list; opening the
/// switcher again within it shows what was loaded.
pub const OPEN_PULLS_MIN_AGE: Duration = Duration::from_mins(1);

/// The most pages of open pull requests one refresh reads (25, then nine of 50: the 475 most
/// recently updated), so a repository with thousands of them costs ten GraphQL calls.
const MAX_OPEN_PULL_PAGES: usize = 10;

/// Branches whose last state is kept in memory, so switching back shows it at once.
const RECENT_BRANCHES: usize = 16;

/// `repo` on `host` as the session names repositories, for [`Session::client_for_repo`].
fn remote(host: &str, repo: &RepoRef) -> RemoteRepo {
    RemoteRepo {
        host: host.to_owned(),
        owner: repo.owner.clone(),
        name: repo.name.clone(),
    }
}

/// The branch the service follows: a GitHub repository and a branch in it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BranchTarget {
    /// The GitHub host (`github.com`).
    pub host: String,
    /// The repository on that host.
    pub repo: RepoRef,
    /// The branch name, as it is called on GitHub (the upstream's name).
    pub branch: String,
    /// The branch's last pushed commit, whose checks show when the branch has no open pull
    /// request. `None` when the branch was never pushed.
    pub pushed: Option<String>,
}

impl BranchTarget {
    /// The repository as the session names it: its requests use the account bound to it
    /// ([`Session::client_for_repo`]), not the host's default.
    pub fn remote(&self) -> RemoteRepo {
        remote(&self.host, &self.repo)
    }

    /// Whether `other` follows the same branch; only the pushed commit may differ. Answers
    /// and cache reads for the branch stay valid across a new push.
    fn is_same_branch(&self, other: &BranchTarget) -> bool {
        self.host == other.host && self.repo == other.repo && self.branch == other.branch
    }
}

/// What is known about the target branch on GitHub.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BranchState {
    /// The open pull request from the branch, or else the most recent merged or closed one.
    /// `None` when there is none, or nothing is known yet.
    pub pull: Option<PullSummary>,
    /// The checks of [`BranchState::checks_commit`], once known.
    pub checks: Option<CheckRollup>,
    /// The commit the checks belong to.
    pub checks_commit: Option<String>,
    /// When GitHub last confirmed the pull request ("Last updated …" while offline). `None`
    /// while only cached data has been shown.
    pub synced_at: Option<DateTime<Utc>>,
    pull_etag: Option<String>,
    checks_etag: Option<String>,
    /// Another account saw the checks: finished or not, they are read once more.
    checks_as_before: bool,
}

impl BranchState {
    /// The commit whose checks the indicator shows: the open pull request's head, else the
    /// branch's pushed commit.
    fn wanted_checks_commit(&self, target: &BranchTarget) -> Option<String> {
        match &self.pull {
            Some(pull) if pull.state == PullState::Open => Some(pull.head.sha.clone()),
            _ => target.pushed.clone(),
        }
    }

    /// Shows what the cache holds wherever nothing newer is known: the pull request until
    /// GitHub answered, the checks while none were fetched for the commit they belong to.
    fn fill_from_cache(&mut self, cached: BranchState) {
        if self.synced_at.is_none() {
            self.pull = cached.pull;
            self.pull_etag = cached.pull_etag;
        }
        let same_commit =
            self.checks_commit.is_none() || self.checks_commit == cached.checks_commit;
        if self.checks.is_none() && same_commit {
            self.checks = cached.checks;
            self.checks_etag = cached.checks_etag;
            self.checks_commit = cached.checks_commit;
        }
    }

    /// Whether every check has finished (a commit without checks has nothing to wait for
    /// until the next pull-request refresh looks again).
    fn checks_settled(&self) -> bool {
        !self.checks_as_before
            && matches!(
                self.checks.as_ref().and_then(CheckRollup::state),
                Some(RollupState::Success | RollupState::Failure)
            )
    }
}

/// Why the service is or is not syncing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncStatus {
    /// No GitHub branch to follow.
    Idle,
    /// Following the branch.
    Syncing,
    /// Nobody is signed in to the target's host.
    NoAccount,
    /// The account was signed out; cached data stays visible, read-only.
    SignedOut,
    /// GitHub cannot be reached; cached data stays visible.
    Offline,
    /// GitHub is rate-limiting requests until this time.
    RateLimited {
        /// When requests resume.
        until: DateTime<Utc>,
    },
}

/// What changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[expect(
    clippy::enum_variant_names,
    reason = "subscribers across the app match on these names; each says which part changed"
)]
pub enum SyncEvent {
    /// [`SyncService::branch`] changed.
    BranchChanged,
    /// [`SyncService::status`] changed.
    StatusChanged,
    /// [`SyncService::open_pulls`] changed.
    OpenPullsChanged,
}

/// The followed repository's open pull requests.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OpenPullList {
    /// Most recently updated first: the cached list until a refresh answers.
    pub pulls: Vec<PullSummary>,
    /// More are open than GitHub was asked for: a branch without one in `pulls` may still
    /// have one, so say "not among the most recent" rather than "none".
    pub truncated: bool,
    /// Where the list stands.
    pub state: OpenPullsState,
}

/// Where an [`OpenPullList`] stands.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum OpenPullsState {
    /// Showing what is cached (possibly nothing); no refresh has answered.
    #[default]
    Cached,
    /// A refresh is running; the list is the pages read so far, then what was there before.
    Loading,
    /// GitHub failed on its side (a 5xx) and is asked again shortly, without a word of error;
    /// the list is as it was when it failed.
    Retrying,
    /// GitHub listed them at this time.
    Loaded(DateTime<Utc>),
    /// The last refresh failed (GitHub failing on its side only after the quiet retries); the
    /// list is as it was when it failed. Plain words for the switcher.
    Failed(String),
}

/// The two things the service polls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scope {
    Pull,
    Checks,
}

/// Keeps the current branch's pull request and checks up to date.
pub struct SyncService {
    session: Entity<Session>,
    cache: Arc<CacheDb>,
    target: Option<BranchTarget>,
    current: BranchState,
    /// What the branches left before showed, each with the account that read it.
    recent: HashMap<BranchTarget, (Option<AccountKey>, BranchState)>,
    visible: bool,
    status: SyncStatus,
    offline_delay: Duration,
    load: Option<Task<()>>,
    pull_loop: Option<Task<()>>,
    checks_loop: Option<Task<()>>,
    /// The account the polls ask as, and [`SyncService::branch`] belongs to.
    polled_as: Option<AccountKey>,
    /// The pull request shown is what the account before `polled_as` saw.
    pull_as_before: bool,
    open_pulls: OpenPullList,
    open_pulls_for: Option<(String, RepoRef)>,
    open_pulls_task: Option<Task<()>>,
    /// The account the open pull requests belong to.
    open_pulls_as: Option<AccountKey>,
    _session_events: Subscription,
}

impl EventEmitter<SyncEvent> for SyncService {}

impl std::fmt::Debug for SyncService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SyncService")
            .field("target", &self.target)
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

impl SyncService {
    /// A service following nothing yet. The window starts visible.
    pub fn new(
        session: Entity<Session>,
        cache: Arc<CacheDb>,
        cx: &mut Context<'_, Self>,
    ) -> SyncService {
        let subscription = cx.subscribe(&session, |sync, _, event, cx| {
            sync.on_session_event(event, cx);
        });
        SyncService {
            session,
            cache,
            target: None,
            current: BranchState::default(),
            recent: HashMap::new(),
            visible: true,
            status: SyncStatus::Idle,
            offline_delay: OFFLINE_FIRST_RETRY,
            load: None,
            pull_loop: None,
            checks_loop: None,
            polled_as: None,
            pull_as_before: false,
            open_pulls: OpenPullList::default(),
            open_pulls_for: None,
            open_pulls_task: None,
            open_pulls_as: None,
            _session_events: subscription,
        }
    }

    /// The branch being followed.
    pub fn target(&self) -> Option<&BranchTarget> {
        self.target.as_ref()
    }

    /// The host and repository whose open pull requests [`SyncService::open_pulls`] lists
    /// (set with [`SyncService::set_repository`]; not necessarily the followed branch's).
    pub fn open_pulls_repository(&self) -> Option<(&str, &RepoRef)> {
        self.open_pulls_for
            .as_ref()
            .map(|(host, repo)| (host.as_str(), repo))
    }

    /// What is known about it, available at once (from memory, then the cache, then GitHub).
    pub fn branch(&self) -> &BranchState {
        &self.current
    }

    /// Why the service is or is not syncing.
    pub fn status(&self) -> SyncStatus {
        self.status
    }

    /// Follows `target` (`None` when the repository is not on GitHub, or the branch is
    /// detached). Following the same branch again changes nothing, but a new pushed commit
    /// moves the checks to it.
    pub fn set_target(&mut self, target: Option<BranchTarget>, cx: &mut Context<'_, Self>) {
        if self.target == target {
            return;
        }
        let same_branch = matches!(
            (&self.target, &target),
            (Some(old), Some(new)) if old.is_same_branch(new)
        );
        if same_branch {
            self.target = target;
            self.ensure_checks(cx);
            return;
        }
        self.load = None;
        self.pull_loop = None;
        self.checks_loop = None;
        let read_as = self.polled_as.take();
        let as_before = std::mem::take(&mut self.pull_as_before);
        if let Some(old) = self.target.take() {
            let state = std::mem::take(&mut self.current);
            if self.recent.len() >= RECENT_BRANCHES {
                self.recent.clear();
            }
            if !as_before {
                self.recent.insert(old, (read_as, state));
            }
        }
        self.target = target;
        let Some(target) = self.target.clone() else {
            self.current = BranchState::default();
            self.set_status(SyncStatus::Idle, cx);
            Self::changed(cx);
            return;
        };
        self.polled_as = self.account_for(&target.remote(), cx);
        if let Some((_, state)) = self.recent.remove(&target) {
            self.current = state;
            Self::changed(cx);
            self.start(cx);
        } else {
            self.current = BranchState::default();
            Self::changed(cx);
            self.load_cached(target, cx);
        }
    }

    /// The window was focused: refresh the pull request now, and the checks if they still run.
    pub fn focus(&mut self, cx: &mut Context<'_, Self>) {
        if self.target.is_some() && self.load.is_none() {
            self.start(cx);
        }
    }

    /// The window became visible or hidden; running checks are polled faster while visible.
    pub fn set_visible(&mut self, visible: bool, cx: &mut Context<'_, Self>) {
        if self.visible == visible {
            return;
        }
        self.visible = visible;
        if visible && self.checks_loop.is_some() {
            self.start_checks(cx);
        }
    }

    /// The followed repository's open pull requests (cached first; see
    /// [`SyncService::refresh_open_pulls`]).
    pub fn open_pulls(&self) -> &OpenPullList {
        &self.open_pulls
    }

    /// Asks GitHub for the followed repository's open pull requests, unless a refresh runs
    /// (or waits for its quiet retry) or one answered less than [`OPEN_PULLS_MIN_AGE`] ago.
    /// Without an account, or while rate limited, the list stays as it is and says why.
    /// After [`OpenPullsState::Failed`] this is "Try again": it asks at once.
    ///
    /// The pages, the quiet retries and their bound are described in the module docs.
    pub fn refresh_open_pulls(&mut self, cx: &mut Context<'_, Self>) {
        let Some((host, repo)) = self.open_pulls_for.clone() else {
            return;
        };
        match &self.open_pulls.state {
            OpenPullsState::Loading | OpenPullsState::Retrying => return,
            // A clock that stepped back (or a load time ahead of now) counts as old enough,
            // never as fresh until the clock catches up.
            OpenPullsState::Loaded(at)
                if (Utc::now() - *at).to_std().unwrap_or(OPEN_PULLS_MIN_AGE)
                    < OPEN_PULLS_MIN_AGE =>
            {
                return;
            }
            _ => {}
        }
        let Some(client) = self.session.read(cx).client_for_repo(&remote(&host, &repo)) else {
            self.set_open_pulls_state(
                OpenPullsState::Failed(format!("Sign in to {host} to see pull requests.")),
                cx,
            );
            return;
        };
        self.open_pulls_as = self.account_for(&remote(&host, &repo), cx);
        // The status is about the followed branch, which another account may poll.
        if let SyncStatus::RateLimited { until: reset_at } = self.status
            && reset_at > Utc::now()
            && self.open_pulls_as == self.polled_as
        {
            self.set_open_pulls_state(OpenPullsState::Failed(rate_limit_text(reset_at)), cx);
            return;
        }
        self.set_open_pulls_state(OpenPullsState::Loading, cx);
        let cache = self.cache.clone();
        let key = open_pulls_key(&host, &repo);
        self.open_pulls_task = Some(cx.spawn(async move |this, cx| {
            let followed = (host, repo);
            let mut pages: Vec<serde_json::Value> = Vec::new();
            let mut read: Vec<PullSummary> = Vec::new();
            let mut after: Option<String> = None;
            // Shared by every page of this refresh, so its requests stay bounded.
            let mut retries = UNAVAILABLE_RETRIES.iter().copied();
            loop {
                let asking = {
                    let (client, repo, after) = (client.clone(), followed.1.clone(), after.clone());
                    async move { client.open_pulls_page(&repo, after.as_deref()).await }
                };
                let page = match off_ui_thread(asking, cx).await {
                    Ok(page) => page,
                    Err(error) => {
                        let retry = is_unavailable(&error).then(|| retries.next()).flatten();
                        let waiting = this.update(cx, |sync, cx| {
                            sync.open_pulls_failed(&followed, &error, retry.is_some(), cx)
                        });
                        match (retry, waiting) {
                            (Some(delay), Ok(true)) => {
                                cx.background_executor().timer(delay).await;
                                continue;
                            }
                            _ => return,
                        }
                    }
                };
                pages.push(page.raw);
                // GitHub orders by last update: one updated between two pages moves to the
                // top and pushes the others down, so the next page can repeat what this one
                // ended with. The first listing wins.
                for pull in page.pulls {
                    if !read.iter().any(|listed| listed.number == pull.number) {
                        read.push(pull);
                    }
                }
                let more = page.next.is_some();
                after = page.next.filter(|_| pages.len() < MAX_OPEN_PULL_PAGES);
                let last = after.is_none();
                if last {
                    let (cache, key) = (cache.clone(), key.clone());
                    let pages = std::mem::take(&mut pages);
                    cx.background_spawn(async move {
                        match OpenPulls::cache_body(&pages) {
                            Ok(body) => put_response(&cache, &key, None, body),
                            Err(error) => {
                                tracing::warn!(%error, "could not cache the open pull requests");
                            }
                        }
                    })
                    .await;
                }
                let wanted = this.update(cx, |sync, cx| {
                    sync.show_open_pulls(&followed, &read, last.then_some(more), cx)
                });
                if last || !matches!(wanted, Ok(true)) {
                    return;
                }
            }
        }));
    }

    /// Shows the open pull requests of `followed` read so far; returns whether its list is
    /// still the one wanted. On the last page (`last` says whether more are open than were
    /// read) they are the list and the refresh is over. Before it they lead and what was
    /// listed before follows, so the list fills in place instead of shrinking to one page.
    fn show_open_pulls(
        &mut self,
        followed: &(String, RepoRef),
        read: &[PullSummary],
        last: Option<bool>,
        cx: &mut Context<'_, Self>,
    ) -> bool {
        if self.open_pulls_for.as_ref() != Some(followed) {
            return false;
        }
        self.session.update(cx, Session::report_success);
        if let Some(truncated) = last {
            self.open_pulls_task = None;
            self.open_pulls.pulls = read.to_vec();
            self.open_pulls.truncated = truncated;
            self.set_open_pulls_state(OpenPullsState::Loaded(Utc::now()), cx);
        } else {
            let fresh: HashSet<u64> = read.iter().map(|pull| pull.number).collect();
            let before = std::mem::take(&mut self.open_pulls.pulls);
            let stale = before
                .into_iter()
                .filter(|pull| !fresh.contains(&pull.number));
            self.open_pulls.pulls = read.iter().cloned().chain(stale).collect();
            self.set_open_pulls_state(OpenPullsState::Loading, cx);
        }
        true
    }

    /// A page of `followed`'s open pull requests could not be read; returns whether the
    /// refresh goes on. `retrying` means GitHub failed on its side and a quiet retry is left:
    /// the list stays and the state says [`OpenPullsState::Retrying`]. Otherwise the refresh
    /// is over and the state says what went wrong.
    fn open_pulls_failed(
        &mut self,
        followed: &(String, RepoRef),
        error: &ApiError,
        retrying: bool,
        cx: &mut Context<'_, Self>,
    ) -> bool {
        if self.open_pulls_for.as_ref() != Some(followed) {
            return false;
        }
        let (host, repo) = followed;
        self.report(self.open_pulls_as.clone(), error, cx);
        if retrying {
            tracing::debug!(%repo, %error, "GitHub failed listing open pull requests; retrying");
            self.set_open_pulls_state(OpenPullsState::Retrying, cx);
        } else {
            tracing::warn!(%repo, %error, "listing open pull requests failed");
            self.open_pulls_task = None;
            // Nothing retries from here on, so the status bar must not say it does.
            self.session.update(cx, Session::report_gave_up);
            let text = open_pulls_failure(host, error);
            self.set_open_pulls_state(OpenPullsState::Failed(text), cx);
        }
        retrying
    }

    /// A pull request was just created from the followed branch: shows it at once (with its
    /// checks) instead of waiting for the next poll, and lists it first among the open ones.
    /// A pull request from another branch is only listed.
    pub fn pull_created(&mut self, pull: PullSummary, cx: &mut Context<'_, Self>) {
        if self.open_pulls_for.is_some()
            && !self
                .open_pulls
                .pulls
                .iter()
                .any(|open| open.number == pull.number)
        {
            self.open_pulls.pulls.insert(0, pull.clone());
            cx.emit(SyncEvent::OpenPullsChanged);
        }
        let from_target = self
            .target
            .as_ref()
            .is_some_and(|target| target.branch == pull.head.branch);
        if from_target {
            self.current.pull = Some(pull);
            // The cached list no longer matches; the next poll asks unconditionally.
            self.current.pull_etag = None;
            self.current.synced_at = Some(Utc::now());
            Self::changed(cx);
            self.ensure_checks(cx);
        }
        cx.notify();
    }

    /// Polls the checks again even though they had all finished: failed jobs were just
    /// re-run, so they are queued again on GitHub.
    pub fn refresh_checks(&mut self, cx: &mut Context<'_, Self>) {
        let Some(target) = &self.target else {
            return;
        };
        let has_client = self
            .session
            .read(cx)
            .client_for_repo(&target.remote())
            .is_some();
        if has_client && self.current.checks_commit.is_some() {
            self.start_checks(cx);
        }
    }

    /// Sets the repository whose open pull requests [`SyncService::open_pulls`] lists, as
    /// `(host, owner/name)`, showing its cached list at once; `None` drops the list.
    pub fn set_repository(
        &mut self,
        repository: Option<(String, RepoRef)>,
        cx: &mut Context<'_, Self>,
    ) {
        let wanted = repository;
        if wanted == self.open_pulls_for {
            return;
        }
        self.open_pulls_for.clone_from(&wanted);
        self.open_pulls = OpenPullList::default();
        self.open_pulls_task = None;
        self.open_pulls_as = None;
        cx.emit(SyncEvent::OpenPullsChanged);
        let Some((host, repo)) = wanted else {
            return;
        };
        self.open_pulls_as = self.account_for(&remote(&host, &repo), cx);
        let opened_as = self.open_pulls_as.clone();
        let cache = self.cache.clone();
        let key = open_pulls_key(&host, &repo);
        let read = cx.background_spawn(async move { read_response::<OpenPulls>(&cache, &key) });
        self.open_pulls_task = Some(cx.spawn(async move |this, cx| {
            let cached = read.await;
            let _ = this.update(cx, |sync, cx| {
                sync.open_pulls_task = None;
                let same = sync.open_pulls_for.as_ref() == Some(&(host, repo));
                if same
                    && sync.open_pulls.state == OpenPullsState::Cached
                    && let Some((cached, _)) = cached
                {
                    sync.open_pulls.pulls = cached.pulls;
                    sync.open_pulls.truncated = cached.truncated;
                    cx.emit(SyncEvent::OpenPullsChanged);
                    cx.notify();
                    let replaced = opened_as.is_some() && sync.open_pulls_as != opened_as;
                    if replaced && !sync.open_pulls.pulls.is_empty() {
                        // Read by the account before, as in `follow_accounts`.
                        sync.refresh_open_pulls(cx);
                    }
                }
            });
        }));
    }

    fn set_open_pulls_state(&mut self, state: OpenPullsState, cx: &mut Context<'_, Self>) {
        self.open_pulls.state = state;
        cx.emit(SyncEvent::OpenPullsChanged);
        cx.notify();
    }

    /// Tells the session about a failed request of `asker` (a 401 signs it out).
    fn report(&self, asker: Option<AccountKey>, error: &ApiError, cx: &mut Context<'_, Self>) {
        if let Some(key) = asker {
            self.session
                .update(cx, |session, cx| session.report_error(&key, error, cx));
        }
    }

    /// The account requests for `repo` use.
    fn account_for(&self, repo: &RemoteRepo, cx: &Context<'_, Self>) -> Option<AccountKey> {
        let account = self.session.read(cx).account_for_repo(repo)?;
        Some(account.key.clone())
    }

    /// Reads the cached pull request and checks in the background, shows them, then starts
    /// polling (with their ETags).
    fn load_cached(&mut self, target: BranchTarget, cx: &mut Context<'_, Self>) {
        let cache = self.cache.clone();
        let for_read = target.clone();
        let read = cx.background_spawn(async move { read_cached(&cache, &for_read) });
        self.load = Some(cx.spawn(async move |this, cx| {
            let cached = read.await;
            let _ = this.update(cx, |sync, cx| {
                sync.load = None;
                if !sync.follows(&target) {
                    return;
                }
                sync.current.fill_from_cache(cached);
                SyncService::changed(cx);
                sync.start(cx);
            });
        }));
    }

    /// Starts (or restarts) both polls with an immediate request.
    fn start(&mut self, cx: &mut Context<'_, Self>) {
        let Some(target) = &self.target else {
            return;
        };
        let session = self.session.read(cx);
        let remote = target.remote();
        if session.client_for_repo(&remote).is_none() {
            let status = if session.account_for_repo(&remote).is_some() {
                SyncStatus::SignedOut
            } else {
                SyncStatus::NoAccount
            };
            self.pull_loop = None;
            self.checks_loop = None;
            self.set_status(status, cx);
            return;
        }
        self.polled_as = self.account_for(&remote, cx);
        if !matches!(self.status, SyncStatus::RateLimited { .. }) {
            self.set_status(SyncStatus::Syncing, cx);
        }
        self.start_pull(cx);
        self.ensure_checks(cx);
    }

    fn start_pull(&mut self, cx: &mut Context<'_, Self>) {
        self.pull_loop = Some(cx.spawn(async move |this, cx| {
            poll(this, Scope::Pull, cx).await;
        }));
    }

    fn start_checks(&mut self, cx: &mut Context<'_, Self>) {
        self.checks_loop = Some(cx.spawn(async move |this, cx| {
            poll(this, Scope::Checks, cx).await;
        }));
    }

    /// Starts the checks poll when the commit to watch changed or its checks have not all
    /// finished, unless it is already running.
    fn ensure_checks(&mut self, cx: &mut Context<'_, Self>) {
        let Some(target) = &self.target else {
            return;
        };
        let wanted = self.current.wanted_checks_commit(target);
        if wanted != self.current.checks_commit {
            self.current.checks = None;
            self.current.checks_etag = None;
            self.current.checks_commit.clone_from(&wanted);
            self.checks_loop = None;
            Self::changed(cx);
            if let Some(commit) = wanted.clone() {
                self.load_cached_checks(commit, cx);
                return;
            }
        }
        if wanted.is_none() {
            self.checks_loop = None;
            return;
        }
        if self.checks_loop.is_none() && !self.current.checks_settled() {
            self.start_checks(cx);
        }
    }

    /// Shows the cached checks of a newly watched commit, then polls them.
    fn load_cached_checks(&mut self, commit: String, cx: &mut Context<'_, Self>) {
        let Some(target) = self.target.clone() else {
            return;
        };
        let cache = self.cache.clone();
        let key = checks_key(&target, &commit);
        let read = cx.background_spawn(async move { read_response::<CheckRollup>(&cache, &key) });
        self.checks_loop = Some(cx.spawn(async move |this, cx| {
            let cached = read.await;
            let alive = this.update(cx, |sync, cx| {
                if !sync.follows(&target)
                    || sync.current.checks_commit.as_deref() != Some(commit.as_str())
                {
                    return false;
                }
                if let Some((rollup, etag)) = cached {
                    sync.current.checks = Some(rollup);
                    sync.current.checks_etag = etag;
                    SyncService::changed(cx);
                }
                true
            });
            if matches!(alive, Ok(true)) {
                poll(this, Scope::Checks, cx).await;
            }
        }));
    }

    /// The request one poll step sends, or `None` when there is nothing to poll (no
    /// target, no client).
    fn request(&mut self, scope: Scope, cx: &Context<'_, Self>) -> Option<PendingRequest> {
        let target = self.target.clone()?;
        let client = self.session.read(cx).client_for_repo(&target.remote())?;
        self.polled_as = self.account_for(&target.remote(), cx);
        if let SyncStatus::RateLimited { until: reset_at } = self.status
            && reset_at > Utc::now()
        {
            return Some(PendingRequest::Wait(until(reset_at)));
        }
        if let Some(wait) = budget_wait(&client) {
            return Some(PendingRequest::Wait(wait));
        }
        match scope {
            Scope::Pull => {
                let etag = self.current.pull_etag.clone();
                let request_target = target.clone();
                Some(PendingRequest::Pull {
                    target,
                    request: Box::pin(async move {
                        client
                            .pulls_for_branch(
                                &request_target.repo,
                                &request_target.branch,
                                etag.as_deref(),
                            )
                            .await
                    }),
                })
            }
            Scope::Checks => {
                let commit = self.current.checks_commit.clone()?;
                let etag = self.current.checks_etag.clone();
                let repo = target.repo.clone();
                let request_commit = commit.clone();
                Some(PendingRequest::Checks {
                    target,
                    commit,
                    request: Box::pin(async move {
                        client
                            .check_rollup(&repo, &request_commit, etag.as_deref())
                            .await
                    }),
                })
            }
        }
    }

    /// Applies a pull-request answer; returns when to ask again (`None`: stop).
    fn apply_pull(
        &mut self,
        target: &BranchTarget,
        result: Result<Fetched<Vec<PullSummary>>, ApiError>,
        cx: &mut Context<'_, Self>,
    ) -> Option<Duration> {
        if !self.follows(target) {
            return None;
        }
        let key = pulls_key(target);
        match result {
            Ok(fetched) => {
                self.answered(cx);
                self.pull_as_before = false;
                match fetched {
                    Fetched::Fresh { value, etag, body } => {
                        self.store(key, etag.clone(), body, cx);
                        self.current.pull = choose_pull(value);
                        self.current.pull_etag = etag;
                    }
                    Fetched::NotModified => self.revalidated(key, cx),
                }
                self.current.synced_at = Some(Utc::now());
                Self::changed(cx);
                self.ensure_checks(cx);
                Some(PULL_INTERVAL)
            }
            Err(ApiError::NotFound) => {
                // The repository is gone or the token cannot see it: no pull request to show.
                self.answered(cx);
                self.pull_as_before = false;
                self.current.pull = None;
                self.current.pull_etag = None;
                self.current.synced_at = Some(Utc::now());
                Self::changed(cx);
                self.ensure_checks(cx);
                Some(PULL_INTERVAL)
            }
            Err(error) => self.failed(target, Scope::Pull, &error, cx),
        }
    }

    /// Applies a checks answer; returns when to ask again (`None`: stop).
    fn apply_checks(
        &mut self,
        target: &BranchTarget,
        commit: &str,
        result: Result<Fetched<CheckRollup>, ApiError>,
        cx: &mut Context<'_, Self>,
    ) -> Option<Duration> {
        if !self.follows(target) || self.current.checks_commit.as_deref() != Some(commit) {
            return None;
        }
        let key = checks_key(target, commit);
        match result {
            Ok(fetched) => {
                self.answered(cx);
                self.current.checks_as_before = false;
                match fetched {
                    Fetched::Fresh { value, etag, body } => {
                        self.store(key, etag.clone(), body, cx);
                        self.current.checks = Some(value);
                        self.current.checks_etag = etag;
                        Self::changed(cx);
                    }
                    Fetched::NotModified => self.revalidated(key, cx),
                }
                (!self.current.checks_settled()).then(|| self.checks_interval())
            }
            Err(ApiError::NotFound) => {
                // GitHub does not know the commit yet (not pushed): nothing to show until the
                // next pull-request refresh looks again.
                self.answered(cx);
                self.current.checks_as_before = false;
                self.current.checks = None;
                self.current.checks_etag = None;
                Self::changed(cx);
                None
            }
            Err(error) => self.failed(target, Scope::Checks, &error, cx),
        }
    }

    /// Whether the service still follows `target`'s branch.
    fn follows(&self, target: &BranchTarget) -> bool {
        self.target
            .as_ref()
            .is_some_and(|current| current.is_same_branch(target))
    }

    /// Forgets the poll of `scope` that just ended, so a later start runs a new one.
    fn poll_ended(&mut self, scope: Scope) {
        match scope {
            Scope::Pull => self.pull_loop = None,
            Scope::Checks => self.checks_loop = None,
        }
    }

    fn checks_interval(&self) -> Duration {
        if self.visible {
            CHECKS_VISIBLE_INTERVAL
        } else {
            CHECKS_HIDDEN_INTERVAL
        }
    }

    /// A request got an answer: GitHub is reachable and not limiting us.
    fn answered(&mut self, cx: &mut Context<'_, Self>) {
        self.offline_delay = OFFLINE_FIRST_RETRY;
        self.session.update(cx, Session::report_success);
        self.set_status(SyncStatus::Syncing, cx);
    }

    /// Handles a failed request; returns when to ask again (`None`: stop).
    fn failed(
        &mut self,
        target: &BranchTarget,
        scope: Scope,
        error: &ApiError,
        cx: &mut Context<'_, Self>,
    ) -> Option<Duration> {
        self.report(self.polled_as.clone(), error, cx);
        match error {
            ApiError::Unauthorized => {
                self.set_status(SyncStatus::SignedOut, cx);
                None
            }
            ApiError::Transport(TransportError::Connect(_) | TransportError::Timeout(_)) => {
                self.set_status(SyncStatus::Offline, cx);
                match scope {
                    // The pull request probes for the connection; the checks wait for it.
                    Scope::Pull => {
                        let delay = self.offline_delay;
                        self.offline_delay = (delay * 2).min(OFFLINE_MAX_RETRY);
                        Some(delay)
                    }
                    Scope::Checks => None,
                }
            }
            ApiError::RateLimited { reset_at } => {
                self.set_status(SyncStatus::RateLimited { until: *reset_at }, cx);
                Some(until(*reset_at))
            }
            other => {
                tracing::warn!(
                    repo = %target.repo,
                    branch = %target.branch,
                    error = %other,
                    "refreshing GitHub data failed; showing what is cached"
                );
                Some(match scope {
                    Scope::Pull => PULL_INTERVAL,
                    Scope::Checks => CHECKS_HIDDEN_INTERVAL,
                })
            }
        }
    }

    /// Drops the requests an account made that no longer speaks for its repository (it signed
    /// out, or the repository uses another one now): their answers must not reach the cache,
    /// which signing out clears. What it saw of other branches is forgotten.
    ///
    /// Another account in its place asks for everything again, finished checks included. What
    /// is shown stays until that answers when the old account is still signed in.
    ///
    /// `signed_out` names the host an account just signed out of. What is shown of that host
    /// goes at once and is asked for again, whoever asks now: the cache is kept per host, so
    /// that account may have read it.
    ///
    /// A list of open pull requests that only came from the cache is asked for again as well
    /// when it holds any: `#` completion and the command palette read it and never ask.
    fn follow_accounts(&mut self, signed_out: Option<&str>, cx: &mut Context<'_, Self>) {
        let mut recent = std::mem::take(&mut self.recent);
        recent.retain(|target, (read_as, _)| {
            signed_out != Some(target.host.as_str())
                && self.account_for(&target.remote(), cx) == *read_as
        });
        self.recent = recent;
        // The branch first: its status can hold the old account's rate limit.
        if let Some(target) = &self.target
            && let Some(before) = &self.polled_as
            && let account = self.account_for(&target.remote(), cx)
            && let gone = signed_out == Some(target.host.as_str())
            && (gone || account.as_ref() != Some(before))
        {
            let same = account.as_ref() == Some(before);
            self.pull_loop = None;
            self.checks_loop = None;
            if !gone && self.session.read(cx).account(before).is_some() {
                self.pull_as_before = true;
                self.current.pull_etag = None;
                self.current.checks_etag = None;
                self.current.checks_as_before = true;
            } else {
                self.load = None;
                self.pull_as_before = false;
                self.current = BranchState::default();
                Self::changed(cx);
            }
            self.polled_as = account;
            if !same && matches!(self.status, SyncStatus::RateLimited { .. }) {
                self.set_status(SyncStatus::Idle, cx);
            }
            if self.load.is_none() {
                self.start(cx);
            }
        }
        if let Some((host, repo)) = &self.open_pulls_for
            && let Some(before) = &self.open_pulls_as
            && let account = self.account_for(&remote(host, repo), cx)
            && let gone = signed_out == Some(host.as_str())
            && (gone || account.as_ref() != Some(before))
        {
            let gone = gone || self.session.read(cx).account(before).is_none();
            let cached = self.open_pulls.state == OpenPullsState::Cached;
            // A sign-out ends a read of the cache still under way, which may have found some.
            let reading = gone && self.open_pulls_task.is_some();
            let asked = !cached || reading || !self.open_pulls.pulls.is_empty();
            self.open_pulls_as = account;
            if cached && gone {
                // Its list may still be on its way from the cache.
                self.open_pulls_task = None;
            }
            if self.open_pulls.state == OpenPullsState::Retrying {
                // Nothing retries that request any more.
                self.session.update(cx, Session::report_gave_up);
            }
            if gone {
                self.open_pulls = OpenPullList::default();
            }
            if asked {
                self.open_pulls_task = None;
                self.set_open_pulls_state(OpenPullsState::Cached, cx);
                self.refresh_open_pulls(cx);
            }
        }
    }

    fn on_session_event(&mut self, event: &SessionEvent, cx: &mut Context<'_, Self>) {
        match event {
            SessionEvent::AccountRemoved(key) => self.follow_accounts(Some(&key.host), cx),
            SessionEvent::AccountsChanged | SessionEvent::BindingsChanged(_) => {
                self.follow_accounts(None, cx);
            }
            _ => {}
        }
        if matches!(event, SessionEvent::AccountsChanged)
            && self.open_pulls_as.is_none()
            && let Some((host, repo)) = &self.open_pulls_for
        {
            // The repository was opened before its account was known.
            self.open_pulls_as = self.account_for(&remote(host, repo), cx);
        }
        let Some(target) = &self.target else {
            return;
        };
        match event {
            // Only the account this repository's requests use: signing out another account
            // of the host leaves its polling alone.
            SessionEvent::SignedOut(key)
                if self
                    .session
                    .read(cx)
                    .account_for_repo(&target.remote())
                    .is_some_and(|account| account.key == *key) =>
            {
                self.pull_loop = None;
                self.checks_loop = None;
                self.set_status(SyncStatus::SignedOut, cx);
            }
            SessionEvent::AccountsChanged => {
                let has_client = self
                    .session
                    .read(cx)
                    .client_for_repo(&target.remote())
                    .is_some();
                // Restart when the account came back; `start` also stops polling (and says
                // why) when it went away.
                let came_back = has_client && self.pull_loop.is_none() && self.load.is_none();
                let went_away = !has_client && self.pull_loop.is_some();
                if came_back || went_away {
                    self.start(cx);
                }
            }
            SessionEvent::ConnectivityChanged(Connectivity::Online)
                if self.status == SyncStatus::Offline && self.load.is_none() =>
            {
                // Back online through another request: one refresh, then the usual cadence.
                self.offline_delay = OFFLINE_FIRST_RETRY;
                self.start(cx);
            }
            _ => {}
        }
    }

    fn store(&self, key: String, etag: Option<String>, body: Bytes, cx: &mut Context<'_, Self>) {
        let cache = self.cache.clone();
        cx.background_spawn(async move { put_response(&cache, &key, etag, body.to_vec()) })
            .detach();
    }

    fn revalidated(&self, key: String, cx: &mut Context<'_, Self>) {
        let cache = self.cache.clone();
        cx.background_spawn(async move {
            if let Err(error) = cache.mark_revalidated(&key, Utc::now()) {
                tracing::warn!(%error, "could not mark a cached GitHub response current");
            }
        })
        .detach();
    }

    fn set_status(&mut self, status: SyncStatus, cx: &mut Context<'_, Self>) {
        if self.status != status {
            self.status = status;
            cx.emit(SyncEvent::StatusChanged);
            cx.notify();
        }
    }

    fn changed(cx: &mut Context<'_, Self>) {
        cx.emit(SyncEvent::BranchChanged);
        cx.notify();
    }
}

/// Sends `request` now, as awaiting it here would, and waits for its answer on the background
/// executor, which so decodes it: the checks of a commit or a page of repositories can be a
/// megabyte or more, and some are asked for every few seconds.
pub(crate) async fn off_ui_thread<T: Send + 'static>(
    request: impl Future<Output = T> + Send + 'static,
    cx: &AsyncApp,
) -> T {
    let mut request = Box::pin(request);
    match futures::poll!(&mut request) {
        Poll::Ready(answer) => answer,
        Poll::Pending => cx.background_spawn(request).await,
    }
}

/// A request one poll step is about to await.
enum PendingRequest {
    /// The rate budget is nearly spent: wait this long first.
    Wait(Duration),
    Pull {
        target: BranchTarget,
        request: BoxFuture<'static, Result<Fetched<Vec<PullSummary>>, ApiError>>,
    },
    Checks {
        target: BranchTarget,
        commit: String,
        request: BoxFuture<'static, Result<Fetched<CheckRollup>, ApiError>>,
    },
}

/// One poll: request, apply, wait, again, until the service says stop or is dropped.
///
/// Whenever it stops, it clears its own field in the same update that decided to stop, so
/// [`SyncService::start`] and the session-event handler always see whether a poll runs.
async fn poll(this: gpui::WeakEntity<SyncService>, scope: Scope, cx: &mut AsyncApp) {
    loop {
        let pending = this.update(cx, |sync, cx| {
            let pending = sync.request(scope, cx);
            if pending.is_none() {
                sync.poll_ended(scope);
            }
            pending
        });
        let Ok(Some(pending)) = pending else {
            return;
        };
        let next = match pending {
            PendingRequest::Wait(wait) => Ok(Some(wait)),
            PendingRequest::Pull { target, request } => {
                let result = off_ui_thread(request, cx).await;
                this.update(cx, |sync, cx| {
                    let next = sync.apply_pull(&target, result, cx);
                    if next.is_none() {
                        sync.poll_ended(scope);
                    }
                    next
                })
            }
            PendingRequest::Checks {
                target,
                commit,
                request,
            } => {
                let result = off_ui_thread(request, cx).await;
                this.update(cx, |sync, cx| {
                    let next = sync.apply_checks(&target, &commit, result, cx);
                    if next.is_none() {
                        sync.poll_ended(scope);
                    }
                    next
                })
            }
        };
        let Ok(Some(delay)) = next else {
            return;
        };
        cx.background_executor().timer(delay).await;
    }
}

/// How long a background refresh should wait for the rate budget: until the reset when
/// less than a tenth of it is left, else not at all.
fn budget_wait(client: &Client) -> Option<Duration> {
    let limit = client.rate_limit(RateResource::Core)?;
    let reserve = limit.limit / 10;
    (limit.remaining < reserve).then(|| until(limit.reset_at))
}

/// The time from now until `at`, at least one second.
fn until(at: DateTime<Utc>) -> Duration {
    (at - Utc::now())
        .to_std()
        .unwrap_or_default()
        .max(Duration::from_secs(1))
}

/// The pull request the indicator shows: the open one, else the most recently updated.
fn choose_pull(pulls: Vec<PullSummary>) -> Option<PullSummary> {
    let open = pulls.iter().position(|pull| pull.state == PullState::Open);
    let mut pulls = pulls;
    match open {
        Some(index) => Some(pulls.swap_remove(index)),
        None => pulls.into_iter().next(),
    }
}

/// The API root of `host`, under which its responses are cached.
pub(crate) fn api_root(host: &str) -> String {
    if host == lycoris_github::GITHUB_COM {
        "https://api.github.com/".to_owned()
    } else {
        format!("https://{host}/api/v3/")
    }
}

/// Stores one response body with its ETag. Blocking.
pub(crate) fn put_response(cache: &CacheDb, key: &str, etag: Option<String>, body: Vec<u8>) {
    let response = CachedResponse {
        etag,
        last_modified: None,
        fetched_at: Utc::now(),
        status: 200,
        body: Some(body),
    };
    if let Err(error) = cache.put_response(key, &response) {
        tracing::warn!(%error, "could not cache a GitHub response");
    }
}

/// "GitHub is rate-limiting Lycoris until 15:20."
pub(crate) fn rate_limit_text(reset_at: DateTime<Utc>) -> String {
    format!(
        "GitHub is rate-limiting Lycoris until {}.",
        reset_at.with_timezone(&chrono::Local).format("%H:%M")
    )
}

/// Whether GitHub failed on its side (a 5xx): an outage or a query too heavy for it, worth
/// asking again shortly.
fn is_unavailable(error: &ApiError) -> bool {
    matches!(error, ApiError::Http { status, .. } if status.is_server_error())
}

/// Why the open pull requests could not be listed, in plain words.
fn open_pulls_failure(host: &str, error: &ApiError) -> String {
    match error {
        ApiError::Unauthorized => {
            format!("Signed out of {host}. Sign in again to see pull requests.")
        }
        ApiError::RateLimited { reset_at } => rate_limit_text(*reset_at),
        ApiError::Transport(_) => {
            "Couldn't reach GitHub. Showing the pull requests listed before.".to_owned()
        }
        _ if is_unavailable(error) => "GitHub isn't answering right now.".to_owned(),
        _ => "Couldn't list the pull requests.".to_owned(),
    }
}

/// The cache key of a repository's open pull requests (a GraphQL listing, keyed like the REST
/// list it stands for).
fn open_pulls_key(host: &str, repo: &RepoRef) -> String {
    format!(
        "{}repos/{}/{}/pulls?state=open",
        api_root(host),
        repo.owner,
        repo.name
    )
}

/// The cache key of a branch's pull requests.
fn pulls_key(target: &BranchTarget) -> String {
    format!(
        "{}repos/{}/{}/pulls?head={}:{}&state=all",
        api_root(&target.host),
        target.repo.owner,
        target.repo.name,
        target.repo.owner,
        target.branch
    )
}

/// The cache key of a commit's check rollup.
fn checks_key(target: &BranchTarget, commit: &str) -> String {
    format!(
        "{}repos/{}/{}/commits/{commit}/check-runs",
        api_root(&target.host),
        target.repo.owner,
        target.repo.name,
    )
}

/// Reads and decodes one cached response with its ETag. Blocking.
pub(crate) fn read_response<T: FromBody>(
    cache: &CacheDb,
    key: &str,
) -> Option<(T, Option<String>)> {
    let cached = match cache.get_response(key) {
        Ok(cached) => cached?,
        Err(error) => {
            tracing::warn!(%error, "could not read the GitHub cache");
            return None;
        }
    };
    let body = cached.body?;
    match T::from_body(&body) {
        Ok(value) => Some((value, cached.etag)),
        Err(error) => {
            // A body from an older model: refetch it unconditionally.
            tracing::debug!(%error, "ignoring a cached GitHub response that no longer decodes");
            None
        }
    }
}

/// The cached state of a branch: its pull request, then the checks of the commit it points
/// at. Blocking.
fn read_cached(cache: &CacheDb, target: &BranchTarget) -> BranchState {
    let mut state = BranchState::default();
    if let Some((pulls, etag)) = read_response::<Vec<PullSummary>>(cache, &pulls_key(target)) {
        state.pull = choose_pull(pulls);
        state.pull_etag = etag;
    }
    if let Some(commit) = state.wanted_checks_commit(target) {
        if let Some((rollup, etag)) =
            read_response::<CheckRollup>(cache, &checks_key(target, &commit))
        {
            state.checks = Some(rollup);
            state.checks_etag = etag;
        }
        state.checks_commit = Some(commit);
    }
    state
}
