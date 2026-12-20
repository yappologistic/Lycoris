//! The scheduler over a clock that only moves when the test says so: concurrency per host,
//! write spacing, and the holds GitHub's rate-limit answers call for.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use futures::FutureExt as _;
use futures::channel::oneshot;
use futures::executor::LocalPool;
use futures::future::BoxFuture;
use futures::task::LocalSpawnExt as _;
use http::{HeaderMap, StatusCode};
use lycoris_github::{
    ApiError, Client, Host, MAX_READS_IN_FLIGHT, ManualClock, ReplayTransport, Request, Response,
    Scheduler, Secret, Transport, TransportError, WRITE_SPACING, WriteRequest,
};
use parking_lot::Mutex;

use crate::support::{TOKEN, assert_finished, run};

/// The `Date` of the fixtures' first answers.
fn start() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-12-04T06:30:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

/// The fixtures' `x-ratelimit-reset` (07:27:28 UTC).
fn reset() -> DateTime<Utc> {
    DateTime::from_timestamp(1_796_369_248, 0).unwrap()
}

fn client_over(transport: Arc<dyn Transport>) -> Client {
    Client::new(
        Host::new("github.com").unwrap(),
        Secret::new(TOKEN.to_owned()),
        transport,
    )
}

/// A scheduled client over a fixture, with the scheduler, the replay and the clock.
fn scheduled(
    fixture: &str,
) -> (
    Client,
    Arc<Scheduler>,
    Arc<ReplayTransport>,
    Arc<ManualClock>,
) {
    let replay = Arc::new(ReplayTransport::fixture(fixture).unwrap());
    let clock = ManualClock::starting_at(start());
    let scheduler = Arc::new(Scheduler::new(replay.clone(), clock.clone()));
    (client_over(scheduler.clone()), scheduler, replay, clock)
}

async fn get_repo(client: &Client) -> Result<(), ApiError> {
    client
        .probe(&["repos", "cli", "cli"], &[], None)
        .await
        .map(drop)
}

async fn viewer_login(client: &Client) -> Result<serde_json::Value, ApiError> {
    client
        .graphql_document(
            "ViewerLogin",
            "query ViewerLogin { viewer { login } }".to_owned(),
            serde_json::json!({}),
        )
        .await
}

/// A transport whose answers wait until the test releases them, counting requests in flight.
#[derive(Default, Clone)]
struct HeldTransport {
    state: Arc<Mutex<Held>>,
}

#[derive(Default)]
struct Held {
    in_flight: usize,
    most_in_flight: usize,
    sent: Vec<String>,
    waiting: VecDeque<oneshot::Sender<()>>,
}

impl HeldTransport {
    /// Answers the oldest held request.
    fn release_one(&self) {
        let next = self.state.lock().waiting.pop_front();
        if let Some(release) = next {
            let _ = release.send(());
        }
    }

    fn in_flight(&self) -> usize {
        self.state.lock().in_flight
    }

    fn most_in_flight(&self) -> usize {
        self.state.lock().most_in_flight
    }

    fn sent(&self) -> Vec<String> {
        self.state.lock().sent.clone()
    }
}

impl Transport for HeldTransport {
    fn send(&self, request: Request) -> BoxFuture<'static, Result<Response, TransportError>> {
        let (release, released) = oneshot::channel();
        {
            let mut state = self.state.lock();
            state.in_flight += 1;
            state.most_in_flight = state.most_in_flight.max(state.in_flight);
            state.sent.push(request.url().path().to_owned());
            state.waiting.push_back(release);
        }
        let state = self.state.clone();
        async move {
            let _ = released.await;
            state.lock().in_flight -= 1;
            Ok(Response {
                status: StatusCode::OK,
                headers: HeaderMap::new(),
                body: bytes::Bytes::new(),
            })
        }
        .boxed()
    }
}

fn held() -> (Client, HeldTransport, Arc<ManualClock>) {
    let held = HeldTransport::default();
    let clock = ManualClock::starting_at(start());
    let scheduler = Scheduler::new(Arc::new(held.clone()), clock.clone());
    (client_over(Arc::new(scheduler)), held, clock)
}

#[test]
fn never_more_than_four_reads_in_flight_per_host() {
    let (client, held, _) = held();
    let mut pool = LocalPool::new();
    for number in 0..10 {
        let client = client.clone();
        pool.spawner()
            .spawn_local(async move {
                let page = number.to_string();
                client
                    .probe(&["repos", "cli", "cli", "issues", &page], &[], None)
                    .await
                    .unwrap();
            })
            .unwrap();
    }
    pool.run_until_stalled();
    assert_eq!(held.in_flight(), MAX_READS_IN_FLIGHT);
    for _ in 0..10 {
        held.release_one();
        pool.run_until_stalled();
        assert!(held.in_flight() <= MAX_READS_IN_FLIGHT);
    }
    assert_eq!(held.sent().len(), 10);
    assert_eq!(held.in_flight(), 0);
    assert_eq!(held.most_in_flight(), MAX_READS_IN_FLIGHT);
}

#[test]
fn requests_the_user_started_go_before_background_ones() {
    let (client, held, _) = held();
    let mut pool = LocalPool::new();
    let spawn = |pool: &mut LocalPool, client: Client, path: &'static str| {
        pool.spawner()
            .spawn_local(async move {
                client.probe(&["repos", path], &[], None).await.unwrap();
            })
            .unwrap();
    };
    for _ in 0..MAX_READS_IN_FLIGHT {
        spawn(&mut pool, client.clone(), "busy");
    }
    pool.run_until_stalled();
    spawn(&mut pool, client.background(), "poll");
    spawn(&mut pool, client, "user");
    pool.run_until_stalled();
    held.release_one();
    pool.run_until_stalled();
    assert_eq!(held.sent().last().map(String::as_str), Some("/repos/user"));
    held.release_one();
    pool.run_until_stalled();
    assert_eq!(held.sent().last().map(String::as_str), Some("/repos/poll"));
}

#[test]
fn a_dropped_request_gives_its_place_back() {
    let (client, held, _) = held();
    let mut pool = LocalPool::new();
    for _ in 0..MAX_READS_IN_FLIGHT {
        let client = client.clone();
        pool.spawner()
            .spawn_local(async move {
                client.probe(&["repos", "busy"], &[], None).await.unwrap();
            })
            .unwrap();
    }
    pool.run_until_stalled();
    // A fifth request waits for a slot, then its caller loses interest.
    let mut waiting = Box::pin(client.probe(&["repos", "gone"], &[], None));
    assert!((&mut waiting).now_or_never().is_none());
    drop(waiting);
    let late = client.clone();
    pool.spawner()
        .spawn_local(async move {
            late.probe(&["repos", "late"], &[], None).await.unwrap();
        })
        .unwrap();
    held.release_one();
    pool.run_until_stalled();
    assert_eq!(held.sent().last().map(String::as_str), Some("/repos/late"));
    assert!(!held.sent().iter().any(|path| path == "/repos/gone"));
}

#[test]
fn writes_go_one_at_a_time_at_least_a_second_apart() {
    let scenario = r#"{"exchanges": [
        {"request": {"method": "POST", "url": "https://api.github.com/repos/o/r/issues/1/comments"}, "response": {"status": 201, "body": {"id": 1}}},
        {"request": {"method": "POST", "url": "https://api.github.com/repos/o/r/issues/1/comments"}, "response": {"status": 201, "body": {"id": 2}}},
        {"request": {"method": "POST", "url": "https://api.github.com/repos/o/r/issues/1/comments"}, "response": {"status": 201, "body": {"id": 3}}}
    ]}"#;
    let replay = Arc::new(ReplayTransport::from_json(scenario).unwrap());
    let clock = ManualClock::starting_at(start());
    let client = client_over(Arc::new(Scheduler::new(replay.clone(), clock.clone())));
    let mut pool = LocalPool::new();
    let answers = Arc::new(Mutex::new(Vec::new()));
    for _ in 0..3 {
        let (client, answers) = (client.clone(), answers.clone());
        pool.spawner()
            .spawn_local(async move {
                let write = WriteRequest::post(
                    &["repos", "o", "r", "issues", "1", "comments"],
                    Some(serde_json::json!({ "body": "hi" })),
                );
                let body = client.write(&write).await.unwrap();
                answers.lock().push(body);
            })
            .unwrap();
    }
    pool.run_until_stalled();
    assert_eq!(replay.requests().len(), 1, "the first write goes at once");
    clock.advance(WRITE_SPACING.saturating_sub(Duration::from_millis(1)));
    pool.run_until_stalled();
    assert_eq!(replay.requests().len(), 1, "the second waits a full second");
    clock.advance(Duration::from_millis(1));
    pool.run_until_stalled();
    assert_eq!(replay.requests().len(), 2);
    clock.advance(WRITE_SPACING);
    pool.run_until_stalled();
    assert_eq!(replay.requests().len(), 3);
    // In the order they were sent.
    let ids: Vec<String> = answers
        .lock()
        .iter()
        .map(|body| String::from_utf8_lossy(body).into_owned())
        .collect();
    assert_eq!(ids, [r#"{"id":1}"#, r#"{"id":2}"#, r#"{"id":3}"#]);
    assert_finished(&replay);
}

#[test]
fn retry_after_holds_the_host_and_nothing_is_sent_meanwhile() {
    let (client, scheduler, replay, clock) = scheduled("secondary_rate_limited");
    let first = run(get_repo(&client));
    let until = start() + TimeDelta::seconds(60);
    assert!(
        matches!(first, Err(ApiError::RateLimited { reset_at }) if reset_at == until),
        "{first:?}"
    );
    assert_eq!(scheduler.held_until("api.github.com"), Some(until));
    // Held back without reaching the transport, user request or not.
    let second = run(get_repo(&client));
    assert!(matches!(second, Err(ApiError::RateLimited { reset_at }) if reset_at == until));
    assert_eq!(replay.requests().len(), 1);
    clock.advance(Duration::from_secs(60));
    assert_eq!(scheduler.held_until("api.github.com"), None);
    assert_finished(&replay);
}

#[test]
fn a_spent_core_budget_waits_for_its_reset() {
    let (client, _, replay, _) = scheduled("rate_limited");
    let first = run(get_repo(&client));
    assert!(matches!(first, Err(ApiError::RateLimited { reset_at }) if reset_at == reset()));
    let second = run(get_repo(&client));
    assert!(matches!(second, Err(ApiError::RateLimited { reset_at }) if reset_at == reset()));
    assert_eq!(
        replay.requests().len(),
        1,
        "nothing is sent until the reset"
    );
    assert_finished(&replay);
}

#[test]
fn the_graphql_limit_answers_200_and_holds_only_graphql() {
    let (client, _, replay, clock) = scheduled("schedule_graphql_rate_limited");
    let refused = run(viewer_login(&client));
    assert!(
        matches!(refused, Err(ApiError::RateLimited { .. })),
        "{refused:?}"
    );
    // GraphQL waits for its reset without a request ...
    let held = run(viewer_login(&client));
    assert!(matches!(held, Err(ApiError::RateLimited { reset_at }) if reset_at == reset()));
    assert_eq!(replay.requests().len(), 1);
    // ... while the REST core budget is separate and still answers.
    run(get_repo(&client)).unwrap();
    assert_eq!(replay.requests().len(), 2);
    clock.advance((reset() - start()).to_std().unwrap() + Duration::from_secs(1));
    let after = run(viewer_login(&client)).unwrap();
    assert_eq!(after["viewer"]["login"], "octocat");
    assert_finished(&replay);
}

#[test]
fn secondary_limits_without_a_wait_back_off_a_minute_then_doubling() {
    let (client, scheduler, replay, clock) = scheduled("schedule_secondary_backoff");
    assert!(matches!(
        run(get_repo(&client)),
        Err(ApiError::RateLimited { .. })
    ));
    assert_eq!(
        scheduler.held_until("api.github.com"),
        Some(start() + TimeDelta::seconds(60))
    );
    clock.advance(Duration::from_secs(59));
    assert!(matches!(
        run(get_repo(&client)),
        Err(ApiError::RateLimited { .. })
    ));
    assert_eq!(replay.requests().len(), 1, "still held at 59 s");

    clock.advance(Duration::from_secs(1));
    assert!(matches!(
        run(get_repo(&client)),
        Err(ApiError::RateLimited { .. })
    ));
    assert_eq!(replay.requests().len(), 2);
    assert_eq!(
        scheduler.held_until("api.github.com"),
        Some(start() + TimeDelta::seconds(60 + 120)),
        "the second refusal in a row waits twice as long"
    );
    clock.advance(Duration::from_secs(120));
    run(get_repo(&client)).unwrap();
    assert_finished(&replay);
}

#[test]
fn background_requests_save_the_last_tenth_of_the_budget_for_the_user() {
    let (client, _, replay, _) = scheduled("schedule_low_budget");
    run(get_repo(&client.background())).unwrap();
    // 499 of 5000 left: a poll waits for the reset without a request ...
    let poll = run(get_repo(&client.background()));
    assert!(matches!(poll, Err(ApiError::RateLimited { reset_at }) if reset_at == reset()));
    assert_eq!(replay.requests().len(), 1);
    // ... and what the user asks for still goes.
    run(get_repo(&client)).unwrap();
    assert_finished(&replay);
}
