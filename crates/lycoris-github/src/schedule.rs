//! [`Scheduler`]: paces every request to a GitHub host the way GitHub's rate-limit pages ask,
//! and holds a host back while it is rate-limiting us.
//!
//! The scheduler is a [`Transport`] that wraps the real one, so every [`Client`](crate::Client)
//! built over it is paced without knowing it. It keeps one lane per API host
//! (`api.github.com`, `ghe.example.com`), and in each lane:
//!
//! - at most [`MAX_READS_IN_FLIGHT`] reads run at once; requests the user started go before
//!   background ones;
//! - writes run one at a time, in the order they were sent, and each starts at least
//!   [`WRITE_SPACING`] after the previous one finished ("wait at least one second between each
//!   request" and "make requests serially", GitHub's REST best-practices page);
//! - uploads ([`Transport::upload`]) are writes too, one at a time, but in a lane of their own:
//!   a large file takes minutes to send, and a comment must not wait for it. They still wait
//!   while the host itself is held;
//! - after a response, rate-limit headers are recorded per budget ([`RateResource`]) and a
//!   refusal holds requests back. Budgets are read only from answers to requests that carried
//!   the token ([`Request::carries_token`]): an anonymous request to the same host (an image a
//!   comment links on the API host) draws on the address's budget of 60 an hour, which says
//!   nothing about the account's. A `retry-after` or secondary refusal holds the host either
//!   way, since it is the host asking for quiet:
//!   - `retry-after` on a 403 or 429: the whole host waits that long;
//!   - `x-ratelimit-remaining: 0`: that budget waits for `x-ratelimit-reset` (a REST 403 or
//!     429, or a GraphQL 200: the GraphQL primary limit answers 200 with an error). Budgets
//!     belong to an account, so each token has its own: one account's spent budget does not
//!     hold back the host's other accounts;
//!   - otherwise a 403 or 429 about a secondary limit, or a GraphQL 200 whose error names one:
//!     the host waits [`SECONDARY_FIRST_WAIT`],
//!     doubling with each refusal in a row up to [`SECONDARY_MAX_WAIT`]; any answer that is
//!     not a refusal resets the doubling. Answers that arrive while the host is held came
//!     from requests already on their way when the hold began: a refusal among them neither
//!     doubles the wait nor a success resets it.
//! - background requests also wait while less than a tenth of their budget is left, so the
//!   user's own actions still have requests to spend.
//!
//! A held-back request is never sent and never queued for later: it fails at once with
//! [`TransportError::Throttled`], which the client reports as
//! [`ApiError::RateLimited`](crate::ApiError::RateLimited) with the time requests may resume.
//! Callers decide when to ask again; nothing is retried here.
//!
//! GitHub names a reset by its own clock. When its `Date` and this computer's clock are more
//! than a minute apart, the times in the answer's headers are moved to the local clock first,
//! so a wrong clock neither skips a wait nor stretches it.
//!
//! Time comes from a [`Clock`]: [`HttpTransport::clock`](crate::HttpTransport::clock) in the
//! app, [`ManualClock`] in tests, so waits are tested without real time passing.
//!
//! ```
//! use std::sync::Arc;
//! use lycoris_github::{Client, Host, ManualClock, ReplayTransport, Scheduler, Secret};
//!
//! let replay = Arc::new(ReplayTransport::new(Vec::new()));
//! let clock = ManualClock::starting_at(chrono::Utc::now());
//! let scheduler = Arc::new(Scheduler::new(replay, clock));
//! let host = Host::new("github.com")?;
//! // Every request of this client, and of its background clone, is paced per host.
//! let client = Client::new(host, Secret::new("token".to_owned()), scheduler.clone());
//! let polling = client.background();
//! assert_eq!(scheduler.held_until("api.github.com"), None);
//! # Ok::<(), lycoris_github::InvalidHost>(())
//! ```
//!
//! # Threading
//!
//! `Send + Sync`; the lane state sits behind one short-held lock that is never held across an
//! `.await`. Dropping a request's future gives its place in the queue (or its slot) back.

use std::collections::{HashMap, VecDeque};
use std::hash::{BuildHasher as _, RandomState};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use futures::FutureExt as _;
use futures::channel::oneshot;
use futures::future::BoxFuture;
use http::StatusCode;
use http::header::AUTHORIZATION;
use parking_lot::Mutex;

use crate::rate_limit::{self, RateLimit, RateResource, Refusal};
use crate::transport::{
    DownloadProgressFn, DownloadSink, Priority, Request, RequestClass, Response, Transport,
    TransportError, UploadProgressFn, UploadSource,
};

/// Reads one host runs at once.
pub const MAX_READS_IN_FLIGHT: usize = 4;
/// The shortest gap between the end of one write and the start of the next.
pub const WRITE_SPACING: Duration = Duration::from_secs(1);
/// The first wait after a secondary-limit refusal that gave no wait of its own.
pub const SECONDARY_FIRST_WAIT: Duration = Duration::from_mins(1);
/// The longest wait the doubling after repeated secondary-limit refusals reaches.
pub const SECONDARY_MAX_WAIT: Duration = Duration::from_mins(16);

/// Where the scheduler's time comes from.
pub trait Clock: Send + Sync + 'static {
    /// The current time.
    fn now(&self) -> DateTime<Utc>;
    /// A future that completes after `duration`. Dropping it cancels the wait.
    fn sleep(&self, duration: Duration) -> BoxFuture<'static, ()>;
}

/// Paces requests per host and holds hosts back while GitHub rate-limits them. See the module
/// docs for the rules.
pub struct Scheduler {
    shared: Arc<Shared>,
}

struct Shared {
    transport: Arc<dyn Transport>,
    clock: Arc<dyn Clock>,
    lanes: Mutex<HashMap<String, Lane>>,
    /// Keys the hashes in [`Budget::token`].
    token_hasher: RandomState,
}

impl std::fmt::Debug for Scheduler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let lanes = self.shared.lanes.lock();
        f.debug_struct("Scheduler")
            .field("hosts", &lanes.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

/// One host's queue, slots and holds.
#[derive(Default)]
struct Lane {
    reads_in_flight: usize,
    writing: bool,
    last_write_done: Option<DateTime<Utc>>,
    waiting: VecDeque<Waiter>,
    next_waiter: u64,
    /// The whole host is held (a `retry-after` or a secondary limit) until then.
    held_until: Option<DateTime<Utc>>,
    /// Secondary-limit holds in a row (refusals without a wait of their own). Refusals of
    /// requests already on their way when the hold began count once, with the hold.
    secondary_refusals: u32,
    /// Budgets spent until their reset.
    spent: HashMap<Budget, DateTime<Utc>>,
    /// The latest rate limit seen per budget.
    limits: HashMap<Budget, RateLimit>,
}

/// One token's allowance of one resource: every account of a host has its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Budget {
    /// A keyed hash of the token (the key is random per run), so no copy of it is kept here.
    token: u64,
    resource: RateResource,
}

struct Waiter {
    id: u64,
    class: RequestClass,
    priority: Priority,
    grant: oneshot::Sender<()>,
}

impl Scheduler {
    /// A scheduler sending through `transport`, timed by `clock`.
    pub fn new(transport: Arc<dyn Transport>, clock: Arc<dyn Clock>) -> Scheduler {
        Scheduler {
            shared: Arc::new(Shared {
                transport,
                clock,
                lanes: Mutex::new(HashMap::new()),
                token_hasher: RandomState::new(),
            }),
        }
    }

    /// Until when every request to `api_host` (such as `api.github.com`) is held back, if it
    /// is. Budget-specific holds (one spent budget) are not included.
    pub fn held_until(&self, api_host: &str) -> Option<DateTime<Utc>> {
        let now = self.shared.clock.now();
        self.shared
            .lanes
            .lock()
            .get(api_host)
            .and_then(|lane| lane.held_until)
            .filter(|until| *until > now)
    }
}

impl Transport for Scheduler {
    fn send(&self, request: Request) -> BoxFuture<'static, Result<Response, TransportError>> {
        let shared = self.shared.clone();
        async move { shared.send(request, Payload::Plain).await }.boxed()
    }

    /// A download waits for its turn and is observed like any request, then streams through
    /// the wrapped transport's own `download`; it holds its read slot until the body ended.
    fn download(
        &self,
        request: Request,
        sink: Box<dyn DownloadSink>,
        progress: DownloadProgressFn,
    ) -> BoxFuture<'static, Result<Response, TransportError>> {
        let shared = self.shared.clone();
        async move {
            shared
                .send(request, Payload::Download(sink, progress))
                .await
        }
        .boxed()
    }

    /// An upload waits behind the uploads before it, then streams through the wrapped
    /// transport's own `upload`.
    fn upload(
        &self,
        request: Request,
        source: Box<dyn UploadSource>,
        length: u64,
        progress: UploadProgressFn,
    ) -> BoxFuture<'static, Result<Response, TransportError>> {
        let shared = self.shared.clone();
        async move {
            shared
                .send(request, Payload::Upload(source, length, progress))
                .await
        }
        .boxed()
    }
}

/// How a request goes through the wrapped transport.
enum Payload {
    /// [`Transport::send`].
    Plain,
    /// [`Transport::download`] into this sink.
    Download(Box<dyn DownloadSink>, DownloadProgressFn),
    /// [`Transport::upload`] of this many bytes from this source.
    Upload(Box<dyn UploadSource>, u64, UploadProgressFn),
}

impl Shared {
    /// Sends `request` in its turn, the way `payload` says.
    async fn send(
        self: Arc<Self>,
        request: Request,
        payload: Payload,
    ) -> Result<Response, TransportError> {
        let host = request.url().host_str().unwrap_or_default().to_owned();
        let lane = match payload {
            Payload::Upload(..) => format!("{host} uploads"),
            Payload::Plain | Payload::Download(..) => host.clone(),
        };
        let resource = resource_of(&request);
        let class = request.request_class();
        let priority = request.request_priority();
        let budget = self.budget_of(&request, resource);

        self.check_held(&host, resource, budget, priority)?;
        self.check_held(&lane, resource, budget, priority)?;
        let mut permit = self.clone().acquire(lane.clone(), class, priority).await;
        // A refusal may have arrived while this request waited for its turn.
        self.check_held(&host, resource, budget, priority)?;
        self.check_held(&lane, resource, budget, priority)?;
        if class == RequestClass::Write
            && let Some(wait) = self.write_wait(&lane)
        {
            self.clock.sleep(wait).await;
        }
        permit.sent = true;
        let streamed = matches!(payload, Payload::Download(..));
        let response = match payload {
            Payload::Plain => self.transport.send(request).await,
            Payload::Download(sink, progress) => {
                self.transport.download(request, sink, progress).await
            }
            Payload::Upload(source, length, progress) => {
                self.transport
                    .upload(request, source, length, progress)
                    .await
            }
        };
        let response = response.map(|mut response| {
            // A download's answer is as old as its body is long, so its `Date` says nothing.
            if !streamed {
                rate_limit::to_local_clock(&mut response.headers, self.clock.now());
            }
            self.observe(&lane, resource, budget, &response);
            response
        });
        drop(permit);
        response
    }

    /// Fails with [`TransportError::Throttled`] when the host, the request's budget, or (for a
    /// background request) a nearly spent budget holds it back. A request without a token has
    /// no budget here and waits for any account's of its `resource`.
    fn check_held(
        &self,
        lane: &str,
        resource: RateResource,
        budget: Option<Budget>,
        priority: Priority,
    ) -> Result<(), TransportError> {
        let now = self.clock.now();
        let lanes = self.shared_lanes();
        let Some(lane) = lanes.get(lane) else {
            return Ok(());
        };
        let concerns =
            |of: &Budget| of.resource == resource && budget.is_none_or(|budget| budget == *of);
        let spent = lane.spent.iter().filter(|(of, _)| concerns(of));
        let held = spent
            .map(|(_, until)| *until)
            .chain(lane.held_until)
            .filter(|until| *until > now)
            .max();
        let saving = lane
            .limits
            .iter()
            .filter(|(of, limit)| {
                priority == Priority::Background
                    && concerns(of)
                    && limit.reset_at > now
                    && u64::from(limit.remaining) * 10 < u64::from(limit.limit)
            })
            .map(|(_, limit)| limit.reset_at)
            .max();
        match held.max(saving) {
            Some(until) => Err(TransportError::Throttled { until }),
            None => Ok(()),
        }
    }

    /// The budget `request` draws on, or `None` without a token (module docs).
    fn budget_of(&self, request: &Request, resource: RateResource) -> Option<Budget> {
        let token = request.headers().get(AUTHORIZATION)?;
        Some(Budget {
            token: self.token_hasher.hash_one(token.as_bytes()),
            resource,
        })
    }

    fn shared_lanes(&self) -> parking_lot::MutexGuard<'_, HashMap<String, Lane>> {
        self.lanes.lock()
    }

    /// Waits for a read slot or the write slot of `lane`.
    async fn acquire(
        self: Arc<Self>,
        lane: String,
        class: RequestClass,
        priority: Priority,
    ) -> Permit {
        let (id, granted) = {
            let mut lanes = self.lanes.lock();
            let state = lanes.entry(lane.clone()).or_default();
            let id = state.next_waiter;
            state.next_waiter += 1;
            let (grant, granted) = oneshot::channel();
            state.waiting.push_back(Waiter {
                id,
                class,
                priority,
                grant,
            });
            state.grant_slots();
            (id, granted)
        };
        let mut waiting = Waiting {
            shared: self,
            lane,
            id,
            class,
            done: false,
        };
        // The sender is only ever dropped after sending, so this always succeeds.
        let sent = granted.await;
        debug_assert!(sent.is_ok(), "a waiter's grant was dropped unsent");
        waiting.done = true;
        Permit {
            shared: waiting.shared.clone(),
            lane: std::mem::take(&mut waiting.lane),
            class,
            sent: false,
        }
    }

    /// How long a write that holds the write slot must still wait after the previous write.
    fn write_wait(&self, lane: &str) -> Option<Duration> {
        let now = self.clock.now();
        let lanes = self.lanes.lock();
        let done = lanes.get(lane)?.last_write_done?;
        let ready = done + TimeDelta::from_std(WRITE_SPACING).unwrap_or(TimeDelta::MAX);
        (ready > now).then(|| (ready - now).to_std().unwrap_or_default())
    }

    /// Records the response's rate limit and any hold it calls for. `budget` is `None` when the
    /// request carried no token: the answer's rate-limit headers then describe no account's
    /// budget (module docs).
    fn observe(
        &self,
        lane: &str,
        resource: RateResource,
        budget: Option<Budget>,
        response: &Response,
    ) {
        let now = self.clock.now();
        let mut lanes = self.lanes.lock();
        let state = lanes.entry(lane.to_owned()).or_default();
        // A renewed token starts new entries; those of the old one go once their window ended.
        state.spent.retain(|_, until| *until > now);
        state.limits.retain(|_, limit| limit.reset_at > now);
        if let Some(budget) = budget
            && let Some(limit) = RateLimit::from_headers(&response.headers)
        {
            let resource = limit.resource;
            state.limits.insert(Budget { resource, ..budget }, limit);
        }
        // GraphQL refuses with a 200 whose error names the limit.
        let status = if resource == RateResource::Graphql
            && response.status == StatusCode::OK
            && rate_limit::graphql_refused(&response.body)
        {
            StatusCode::TOO_MANY_REQUESTS
        } else {
            response.status
        };
        match rate_limit::refusal(status, &response.headers, &response.body, now) {
            Some(Refusal::RetryAfter(until)) => {
                state.hold(until);
            }
            Some(Refusal::Exhausted {
                resource: named,
                reset_at,
            }) => {
                if let Some(budget) = budget {
                    let resource = named.unwrap_or(resource);
                    state.spent.insert(Budget { resource, ..budget }, reset_at);
                }
            }
            // Answers within a hold come from requests already on their way when it began: a
            // refusal among them is the same burst, already waited for, and a success predates
            // the hold. Neither moves the doubling; only answers after the hold do.
            Some(Refusal::Secondary) | None if state.is_held(now) => {}
            Some(Refusal::Secondary) => {
                let doublings = state.secondary_refusals.min(4);
                let wait = SECONDARY_FIRST_WAIT
                    .saturating_mul(1 << doublings)
                    .min(SECONDARY_MAX_WAIT);
                state.secondary_refusals += 1;
                state.hold(now + TimeDelta::from_std(wait).unwrap_or(TimeDelta::MAX));
                tracing::warn!(
                    host = lane,
                    wait_seconds = wait.as_secs(),
                    "GitHub's secondary rate limit; holding requests back"
                );
            }
            None => state.secondary_refusals = 0,
        }
    }

    /// Frees `lane`'s slot of `class`. A write slot freed by a write that `sent` starts the
    /// spacing before the next write; one held back unsent does not.
    fn release(&self, lane: &str, class: RequestClass, sent: bool) {
        let now = self.clock.now();
        let mut lanes = self.lanes.lock();
        let Some(state) = lanes.get_mut(lane) else {
            debug_assert!(false, "a slot was released on a lane that does not exist");
            return;
        };
        match class {
            RequestClass::Read => state.reads_in_flight = state.reads_in_flight.saturating_sub(1),
            RequestClass::Write => {
                state.writing = false;
                if sent {
                    state.last_write_done = Some(now);
                }
            }
        }
        state.grant_slots();
    }
}

impl Lane {
    /// Whether the whole host is held at `now`.
    fn is_held(&self, now: DateTime<Utc>) -> bool {
        self.held_until.is_some_and(|until| until > now)
    }

    /// Holds the whole host until `until`, keeping a later hold already in place.
    fn hold(&mut self, until: DateTime<Utc>) {
        self.held_until = Some(self.held_until.map_or(until, |held| held.max(until)));
    }

    /// Hands free slots to waiters: the first waiting user request that fits, else the first
    /// background one. Writes keep their order because the write slot fits only one.
    fn grant_slots(&mut self) {
        loop {
            let fits = |waiter: &Waiter| match waiter.class {
                RequestClass::Read => self.reads_in_flight < MAX_READS_IN_FLIGHT,
                RequestClass::Write => !self.writing,
            };
            let next = self
                .waiting
                .iter()
                .position(|waiter| waiter.priority == Priority::User && fits(waiter))
                .or_else(|| self.waiting.iter().position(fits));
            let Some(waiter) = next.and_then(|index| self.waiting.remove(index)) else {
                return;
            };
            match waiter.class {
                RequestClass::Read => self.reads_in_flight += 1,
                RequestClass::Write => self.writing = true,
            }
            if waiter.grant.send(()).is_err() {
                // Its future is gone (it removes itself first, so this is only a safeguard).
                match waiter.class {
                    RequestClass::Read => self.reads_in_flight -= 1,
                    RequestClass::Write => self.writing = false,
                }
            }
        }
    }
}

/// A request waiting for its slot. Dropped before the slot arrives, it leaves the queue; dropped
/// after the slot was granted but before it was seen, it gives the slot back.
struct Waiting {
    shared: Arc<Shared>,
    lane: String,
    id: u64,
    class: RequestClass,
    done: bool,
}

impl Drop for Waiting {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        let queued = {
            let mut lanes = self.shared.lanes.lock();
            lanes.get_mut(&self.lane).is_some_and(|state| {
                let position = state.waiting.iter().position(|w| w.id == self.id);
                position
                    .and_then(|index| state.waiting.remove(index))
                    .is_some()
            })
        };
        if !queued {
            self.shared.release(&self.lane, self.class, false);
        }
    }
}

/// A granted slot; dropping it frees the slot for the next waiter.
struct Permit {
    shared: Arc<Shared>,
    lane: String,
    class: RequestClass,
    /// The request went out (it may have reached GitHub).
    sent: bool,
}

impl Drop for Permit {
    fn drop(&mut self) {
        self.shared.release(&self.lane, self.class, self.sent);
    }
}

/// The budget a request draws on: GraphQL, search, or the REST core budget.
fn resource_of(request: &Request) -> RateResource {
    let path = request.url().path();
    if path.ends_with("/graphql") {
        RateResource::Graphql
    } else if path.contains("/search/") {
        RateResource::Search
    } else {
        RateResource::Core
    }
}

/// A clock that only moves when told to: [`ManualClock::advance`] wakes the sleeps it passes.
/// For tests (always compiled, like [`ReplayTransport`](crate::ReplayTransport); nothing in
/// the app uses it).
#[derive(Debug)]
pub struct ManualClock {
    state: Mutex<ManualState>,
}

#[derive(Debug)]
struct ManualState {
    now: DateTime<Utc>,
    sleepers: Vec<(DateTime<Utc>, oneshot::Sender<()>)>,
}

impl ManualClock {
    /// A clock reading `start` until advanced.
    pub fn starting_at(start: DateTime<Utc>) -> Arc<ManualClock> {
        Arc::new(ManualClock {
            state: Mutex::new(ManualState {
                now: start,
                sleepers: Vec::new(),
            }),
        })
    }

    /// Moves time forward and completes every sleep that has run out.
    pub fn advance(&self, by: Duration) {
        let mut state = self.state.lock();
        state.now += TimeDelta::from_std(by).unwrap_or(TimeDelta::MAX);
        let now = state.now;
        let (due, waiting) = std::mem::take(&mut state.sleepers)
            .into_iter()
            .partition(|(deadline, _)| *deadline <= now);
        state.sleepers = waiting;
        drop(state);
        for (_, wake) in due {
            // A sleep whose future was dropped has nobody to wake.
            let _ = wake.send(());
        }
    }

    /// How many sleeps are waiting for time to pass.
    pub fn sleeping(&self) -> usize {
        self.state
            .lock()
            .sleepers
            .iter()
            .filter(|(_, wake)| !wake.is_canceled())
            .count()
    }
}

impl Clock for ManualClock {
    fn now(&self) -> DateTime<Utc> {
        self.state.lock().now
    }

    fn sleep(&self, duration: Duration) -> BoxFuture<'static, ()> {
        let mut state = self.state.lock();
        let deadline = state.now + TimeDelta::from_std(duration).unwrap_or(TimeDelta::MAX);
        if deadline <= state.now {
            return futures::future::ready(()).boxed();
        }
        let (wake, woken) = oneshot::channel();
        state.sleepers.push((deadline, wake));
        woken.map(drop).boxed()
    }
}

#[cfg(test)]
mod tests {
    use http::Method;
    use url::Url;

    use super::*;

    fn request(url: &str) -> Request {
        Request::new(Method::POST, Url::parse(url).unwrap(), "test")
    }

    #[test]
    fn requests_draw_on_the_budget_of_their_api() {
        assert_eq!(
            resource_of(&request("https://api.github.com/graphql")),
            RateResource::Graphql
        );
        assert_eq!(
            resource_of(&request("https://ghe.example.com/api/graphql")),
            RateResource::Graphql
        );
        assert_eq!(
            resource_of(&request("https://api.github.com/search/issues?q=a")),
            RateResource::Search
        );
        assert_eq!(
            resource_of(&request("https://api.github.com/repos/o/r/pulls")),
            RateResource::Core
        );
    }

    #[test]
    fn the_manual_clock_wakes_only_sleeps_that_ran_out() {
        let clock = ManualClock::starting_at(DateTime::<Utc>::UNIX_EPOCH);
        let mut short = clock.sleep(Duration::from_secs(1));
        let mut long = clock.sleep(Duration::from_secs(5));
        assert_eq!(clock.sleeping(), 2);
        clock.advance(Duration::from_secs(2));
        assert!((&mut short).now_or_never().is_some());
        assert!((&mut long).now_or_never().is_none());
        assert_eq!(clock.sleeping(), 1);
        clock.advance(Duration::from_secs(3));
        assert!(long.now_or_never().is_some());
        assert!(clock.sleep(Duration::ZERO).now_or_never().is_some());
    }
}
