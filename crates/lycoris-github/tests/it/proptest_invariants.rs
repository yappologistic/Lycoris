//! Property tests for `lycoris-github` request-budget and rate-limit invariants:
//!
//! 1. Across arbitrary sequences of user/background/anonymous requests, clock advances, and
//!    GitHub rate-limit responses (`200`, `403`, `429`, `retry-after`, `x-ratelimit-remaining`,
//!    secondary refusals), [`Scheduler`] matches its exact hold/backoff/10%-reserve contract:
//!    - `held_until` is monotonic (never shortened by a shorter `retry-after`);
//!    - secondary backoff doubles (`1m -> 2m -> 4m -> 8m -> 16m`, capped at
//!      [`SECONDARY_MAX_WAIT`]) and resets after any non-refusal response once unheld;
//!    - background requests throttle when `< 10%` of their resource budget remains while user
//!      requests continue until `remaining == 0`;
//!    - exhausted budgets throttle only their own resource;
//!    - anonymous requests (without token) never pollute authenticated budgets, yet still
//!      honor host-wide holds and `retry-after`/secondary refusals;
//!    - throttled requests never touch the underlying transport.
//! 2. [`RateLimit::from_headers`] round-trips all valid header combinations losslessly and
//!    never panics on arbitrary malformed or overflowing header strings.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use chrono::{DateTime, TimeDelta, Utc};
use futures::executor::block_on;
use futures::future::BoxFuture;
use http::{HeaderMap, HeaderValue, Method, StatusCode};
use lycoris_github::{
    Clock as _, ManualClock, Priority, RateLimit, RateResource, Request, RequestClass, Response,
    SECONDARY_FIRST_WAIT, SECONDARY_MAX_WAIT, Scheduler, Secret, Transport, TransportError,
};
use parking_lot::Mutex;
use proptest::prelude::*;
use proptest::test_runner::Config;
use url::Url;

#[expect(
    clippy::disallowed_methods,
    reason = "`PROPTEST_CASES` is proptest's own knob for a longer run, read by its tests"
)]
fn config(default: u32) -> Config {
    let cases = std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default);
    Config {
        cases,
        failure_persistence: None,
        ..Config::default()
    }
}

/// Scripted transport that hands back the next queued response and counts forwarded requests.
struct ScriptTransport {
    next: Mutex<Option<Response>>,
    forwarded: Mutex<usize>,
}

impl ScriptTransport {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            next: Mutex::new(None),
            forwarded: Mutex::new(0),
        })
    }

    fn set_next(&self, response: Response) {
        *self.next.lock() = Some(response);
    }

    fn forwarded(&self) -> usize {
        *self.forwarded.lock()
    }
}

impl Transport for ScriptTransport {
    fn send(&self, _request: Request) -> BoxFuture<'static, Result<Response, TransportError>> {
        *self.forwarded.lock() += 1;
        let response = self
            .next
            .lock()
            .take()
            .expect("scripted transport must only be called when unthrottled");
        Box::pin(async move { Ok(response) })
    }
}

#[derive(Clone, Copy, Debug)]
enum Endpoint {
    Core,
    Graphql,
    Search,
    Image,
}

impl Endpoint {
    fn request(self, priority: Priority) -> Request {
        let (method, url, route) = match self {
            Endpoint::Core => (Method::GET, "https://api.github.com/repos/o/r", "GET core"),
            Endpoint::Graphql => (
                Method::POST,
                "https://api.github.com/graphql",
                "POST graphql",
            ),
            Endpoint::Search => (
                Method::GET,
                "https://api.github.com/search/issues?q=is:open",
                "GET search",
            ),
            Endpoint::Image => (
                Method::GET,
                "https://api.github.com/assets/1.png",
                "GET img",
            ),
        };
        let mut req = Request::new(method, Url::parse(url).unwrap(), route).priority(priority);
        if matches!(self, Endpoint::Graphql) {
            // GraphQL queries are POST requests classified as reads by `Client::graphql_query`.
            req = req.class(RequestClass::Read);
        }
        if matches!(self, Endpoint::Image) {
            req = req.image();
        } else {
            req = req
                .bearer(&Secret::new("ghp_FAKEtoken".to_owned()))
                .unwrap();
        }
        req
    }

    fn resource(self) -> RateResource {
        match self {
            Endpoint::Core | Endpoint::Image => RateResource::Core,
            Endpoint::Graphql => RateResource::Graphql,
            Endpoint::Search => RateResource::Search,
        }
    }

    fn carries_token(self) -> bool {
        !matches!(self, Endpoint::Image)
    }

    fn header_name(self) -> &'static str {
        match self {
            Endpoint::Core | Endpoint::Image => "core",
            Endpoint::Graphql => "graphql",
            Endpoint::Search => "search",
        }
    }
}

#[derive(Clone, Debug)]
enum Outcome {
    Ok {
        limit: u32,
        remaining: u32,
        reset_in_secs: u32,
    },
    RetryAfter {
        status_429: bool,
        secs: u32,
    },
    Secondary {
        status_429: bool,
    },
    PlainForbidden,
    Exhausted403 {
        reset_in_secs: u32,
    },
}

#[derive(Clone, Debug)]
enum Step {
    Advance(u32),
    Send {
        endpoint: Endpoint,
        background: bool,
        outcome: Outcome,
    },
}

fn outcome_strategy() -> impl Strategy<Value = Outcome> {
    prop_oneof![
        (10u32..=5000, 0u32..=5000, 10u32..=3600).prop_map(|(limit, raw_rem, reset_in_secs)| {
            let remaining = raw_rem.min(limit);
            Outcome::Ok {
                limit,
                remaining,
                reset_in_secs,
            }
        }),
        (any::<bool>(), 1u32..=600)
            .prop_map(|(status_429, secs)| Outcome::RetryAfter { status_429, secs }),
        any::<bool>().prop_map(|status_429| Outcome::Secondary { status_429 }),
        Just(Outcome::PlainForbidden),
        (10u32..=3600).prop_map(|reset_in_secs| Outcome::Exhausted403 { reset_in_secs }),
    ]
}

fn step_strategy() -> impl Strategy<Value = Step> {
    let endpoint = prop_oneof![
        Just(Endpoint::Core),
        Just(Endpoint::Graphql),
        Just(Endpoint::Search),
        Just(Endpoint::Image),
    ];
    prop_oneof![
        (1u32..=1200).prop_map(Step::Advance),
        (endpoint, any::<bool>(), outcome_strategy()).prop_map(
            |(endpoint, background, outcome)| Step::Send {
                endpoint,
                background,
                outcome,
            }
        ),
    ]
}

/// Reference state machine implementing the documented [`Scheduler`] contract.
#[derive(Default)]
struct Model {
    held_until: Option<DateTime<Utc>>,
    secondary_refusals: u32,
    spent: HashMap<RateResource, DateTime<Utc>>,
    limits: HashMap<RateResource, RateLimit>,
}

impl Model {
    fn expected_throttle(
        &self,
        now: DateTime<Utc>,
        resource: RateResource,
        priority: Priority,
    ) -> Option<DateTime<Utc>> {
        let held = [self.held_until, self.spent.get(&resource).copied()]
            .into_iter()
            .flatten()
            .filter(|until| *until > now)
            .max();
        let saving = (priority == Priority::Background)
            .then(|| self.limits.get(&resource))
            .flatten()
            .filter(|limit| {
                limit.reset_at > now && u64::from(limit.remaining) * 10 < u64::from(limit.limit)
            })
            .map(|limit| limit.reset_at);
        held.max(saving)
    }

    fn observe(&mut self, now: DateTime<Utc>, endpoint: Endpoint, outcome: &Outcome) -> Response {
        let mut headers = HeaderMap::new();
        let (status, body) = match *outcome {
            Outcome::Ok {
                limit,
                remaining,
                reset_in_secs,
            } => {
                let reset_at = now + TimeDelta::seconds(i64::from(reset_in_secs));
                headers.insert("x-ratelimit-limit", limit.to_string().parse().unwrap());
                headers.insert(
                    "x-ratelimit-remaining",
                    remaining.to_string().parse().unwrap(),
                );
                headers.insert(
                    "x-ratelimit-reset",
                    reset_at.timestamp().to_string().parse().unwrap(),
                );
                headers.insert(
                    "x-ratelimit-resource",
                    endpoint.header_name().parse().unwrap(),
                );
                if endpoint.carries_token() {
                    let parsed = RateLimit {
                        resource: endpoint.resource(),
                        limit,
                        remaining,
                        reset_at,
                    };
                    self.limits.insert(parsed.resource, parsed);
                    if remaining == 0 {
                        self.spent.insert(parsed.resource, reset_at);
                    }
                }
                if remaining != 0 && !self.is_held(now) {
                    self.secondary_refusals = 0;
                }
                (StatusCode::OK, Bytes::from_static(b"{}"))
            }
            Outcome::RetryAfter { status_429, secs } => {
                headers.insert("retry-after", secs.to_string().parse().unwrap());
                let until = now + TimeDelta::seconds(i64::from(secs));
                self.held_until = Some(self.held_until.map_or(until, |h| h.max(until)));
                let status = if status_429 {
                    StatusCode::TOO_MANY_REQUESTS
                } else {
                    StatusCode::FORBIDDEN
                };
                (status, Bytes::from_static(b"{\"message\":\"slow down\"}"))
            }
            Outcome::Secondary { status_429 } => {
                if !self.is_held(now) {
                    let doublings = self.secondary_refusals.min(4);
                    let wait = SECONDARY_FIRST_WAIT
                        .saturating_mul(1 << doublings)
                        .min(SECONDARY_MAX_WAIT);
                    self.secondary_refusals += 1;
                    let until = now + TimeDelta::from_std(wait).unwrap();
                    self.held_until = Some(self.held_until.map_or(until, |h| h.max(until)));
                }
                let status = if status_429 {
                    StatusCode::TOO_MANY_REQUESTS
                } else {
                    StatusCode::FORBIDDEN
                };
                (
                    status,
                    Bytes::from_static(
                        b"{\"message\":\"You have exceeded a secondary rate limit\"}",
                    ),
                )
            }
            Outcome::PlainForbidden => {
                if !self.is_held(now) {
                    self.secondary_refusals = 0;
                }
                (
                    StatusCode::FORBIDDEN,
                    Bytes::from_static(b"{\"message\":\"Resource not accessible\"}"),
                )
            }
            Outcome::Exhausted403 { reset_in_secs } => {
                let reset_at = now + TimeDelta::seconds(i64::from(reset_in_secs));
                headers.insert("x-ratelimit-remaining", HeaderValue::from_static("0"));
                headers.insert(
                    "x-ratelimit-reset",
                    reset_at.timestamp().to_string().parse().unwrap(),
                );
                headers.insert(
                    "x-ratelimit-resource",
                    endpoint.header_name().parse().unwrap(),
                );
                if endpoint.carries_token() {
                    self.spent.insert(endpoint.resource(), reset_at);
                }
                (
                    StatusCode::FORBIDDEN,
                    Bytes::from_static(b"{\"message\":\"API rate limit exceeded\"}"),
                )
            }
        };
        Response {
            status,
            headers,
            body,
        }
    }

    fn is_held(&self, now: DateTime<Utc>) -> bool {
        self.held_until.is_some_and(|until| until > now)
    }
}

proptest! {
    #![proptest_config(config(96))]

    #[test]
    fn scheduler_state_machine_respects_holds_backoff_and_budget_conservation(
        steps in prop::collection::vec(step_strategy(), 1..40),
    ) {
        let start = DateTime::from_timestamp(1_800_000_000, 0).unwrap();
        let clock = ManualClock::starting_at(start);
        let transport = ScriptTransport::new();
        let scheduler = Scheduler::new(transport.clone(), clock.clone());
        let mut model = Model::default();

        for step in steps {
            match step {
                Step::Advance(secs) => {
                    clock.advance(Duration::from_secs(u64::from(secs)));
                }
                Step::Send {
                    endpoint,
                    background,
                    outcome,
                } => {
                    let now = clock.now();
                    let priority = if background {
                        Priority::Background
                    } else {
                        Priority::User
                    };
                    let before_forwarded = transport.forwarded();
                    let expected_hold = model.expected_throttle(now, endpoint.resource(), priority);

                    if let Some(expected_until) = expected_hold {
                        let result = block_on(scheduler.send(endpoint.request(priority)));
                        prop_assert_eq!(
                            transport.forwarded(),
                            before_forwarded,
                            "throttled request must never touch underlying transport"
                        );
                        match result {
                            Err(TransportError::Throttled { until }) => {
                                prop_assert_eq!(until, expected_until);
                            }
                            other => prop_assert!(false, "expected Throttled({expected_until}), got {other:?}"),
                        }
                    } else {
                        let response = model.observe(now, endpoint, &outcome);
                        let expected_status = response.status;
                        transport.set_next(response);
                        let result = block_on(scheduler.send(endpoint.request(priority)));
                        prop_assert_eq!(transport.forwarded(), before_forwarded + 1);
                        let got = result.expect("unthrottled request must succeed");
                        prop_assert_eq!(got.status, expected_status);
                    }

                    // Public `held_until` matches the host-wide hold whenever active.
                    let expected_host_hold = model.held_until.filter(|until| *until > clock.now());
                    prop_assert_eq!(scheduler.held_until("api.github.com"), expected_host_hold);
                }
            }
        }
    }

    #[test]
    fn rate_limit_from_headers_round_trips_and_never_panics(
        limit in any::<u32>(),
        remaining in any::<u32>(),
        reset in 0i64..4_102_444_800i64,
        resource_idx in 0usize..4,
        garbage_limit in "[0-9a-zA-Z_-]{0,24}",
        garbage_reset in "[0-9a-zA-Z_-]{0,24}",
    ) {
        let resources = [
            ("core", RateResource::Core),
            ("graphql", RateResource::Graphql),
            ("search", RateResource::Search),
            ("something_new", RateResource::Unknown),
        ];
        let (res_name, res_enum) = resources[resource_idx];
        let mut map = HeaderMap::new();
        map.insert("x-ratelimit-limit", limit.to_string().parse().unwrap());
        map.insert(
            "x-ratelimit-remaining",
            remaining.to_string().parse().unwrap(),
        );
        map.insert("x-ratelimit-reset", reset.to_string().parse().unwrap());
        map.insert("x-ratelimit-resource", res_name.parse().unwrap());

        let parsed = RateLimit::from_headers(&map).expect("valid headers must parse");
        prop_assert_eq!(parsed.limit, limit);
        prop_assert_eq!(parsed.remaining, remaining);
        prop_assert_eq!(parsed.reset_at, DateTime::from_timestamp(reset, 0).unwrap());
        prop_assert_eq!(parsed.resource, res_enum);

        // Arbitrary non-panic fuzzing on malformed values.
        let mut bad = HeaderMap::new();
        if let Ok(v) = HeaderValue::from_str(&garbage_limit) {
            bad.insert("x-ratelimit-limit", v);
        }
        if let Ok(v) = HeaderValue::from_str(&garbage_reset) {
            bad.insert("x-ratelimit-reset", v);
        }
        bad.insert("x-ratelimit-remaining", HeaderValue::from_static("0"));
        bad.insert("x-ratelimit-resource", HeaderValue::from_static("core"));
        let _ = RateLimit::from_headers(&bad);
    }
}
