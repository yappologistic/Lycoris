//! Scheduler holds: background polls keep going while the budget is healthy; a success ends
//! a run of secondary-limit refusals; a shorter hold never cuts a longer one short; and a
//! request that waited for its slot while a refusal arrived is held back instead of sent.
//!
//! Policy source: GitHub's "Rate limits for the REST API" page
//! (docs.github.com/en/rest/using-the-rest-api/rate-limits-for-the-rest-api, read 2026-12-04):
//! honour `retry-after`; otherwise wait at least a minute, then exponentially longer while the
//! refusals continue.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use futures::FutureExt as _;
use futures::channel::oneshot;
use futures::executor::LocalPool;
use futures::future::BoxFuture;
use futures::task::LocalSpawnExt as _;
use http::{HeaderMap, HeaderValue, StatusCode};
use lycoris_github::{
    ApiError, Client, Host, MAX_READS_IN_FLIGHT, ManualClock, ReplayTransport, Request, Response,
    Scheduler, Secret, Transport, TransportError,
};
use parking_lot::Mutex;

use crate::support::{TOKEN, assert_finished, run};

const HOST: &str = "api.github.com";

fn start() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-12-04T06:30:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

fn client_over(transport: Arc<dyn Transport>) -> Client {
    Client::new(
        Host::new("github.com").unwrap(),
        Secret::new(TOKEN.to_owned()),
        transport,
    )
}

async fn get(client: &Client, path: &str) -> Result<(), ApiError> {
    client
        .probe(&["repos", "cli", path], &[], None)
        .await
        .map(drop)
}

/// An exchange for `GET /repos/cli/cli` answering `status` with `remaining` of 5000 left.
fn exchange(status: u16, remaining: u32, body: &str) -> String {
    format!(
        r#"{{"request": {{"method": "GET", "url": "https://api.github.com/repos/cli/cli"}},
            "response": {{"status": {status}, "headers": {{
                "x-ratelimit-limit": "5000", "x-ratelimit-remaining": "{remaining}",
                "x-ratelimit-reset": "1796369248", "x-ratelimit-resource": "core"}},
              "body": {body}}}}}"#
    )
}

const SECONDARY: &str = r#"{"message": "You have exceeded a secondary rate limit. Please wait a few minutes before you try again."}"#;
const OK: &str = r#"{"full_name": "cli/cli"}"#;

fn scheduled(
    exchanges: &[String],
) -> (
    Client,
    Arc<Scheduler>,
    Arc<ReplayTransport>,
    Arc<ManualClock>,
) {
    let json = format!(r#"{{"exchanges": [{}]}}"#, exchanges.join(","));
    let replay = Arc::new(ReplayTransport::from_json(&json).unwrap());
    let clock = ManualClock::starting_at(start());
    let scheduler = Arc::new(Scheduler::new(replay.clone(), clock.clone()));
    (client_over(scheduler.clone()), scheduler, replay, clock)
}

#[test]
fn background_polls_keep_going_while_most_of_the_budget_is_left() {
    // 4000 of 5000 left is far above the reserved tenth: the next poll is sent.
    let (client, _, replay, _) = scheduled(&[exchange(200, 4000, OK), exchange(200, 3999, OK)]);
    run(get(&client.background(), "cli")).unwrap();
    run(get(&client.background(), "cli")).unwrap();
    assert_eq!(replay.requests().len(), 2);
    assert_finished(&replay);
}

#[test]
fn a_success_ends_the_run_of_secondary_refusals() {
    let (client, scheduler, replay, clock) = scheduled(&[
        exchange(403, 4800, SECONDARY),
        exchange(200, 4799, OK),
        exchange(403, 4798, SECONDARY),
    ]);
    assert!(matches!(
        run(get(&client, "cli")),
        Err(ApiError::RateLimited { .. })
    ));
    clock.advance(Duration::from_secs(60));
    run(get(&client, "cli")).unwrap();
    // Hours later a new refusal is the first of a new run: one minute, not two.
    clock.advance(Duration::from_hours(3));
    let refused_at = start() + TimeDelta::seconds(60 + 3 * 3600);
    assert!(matches!(
        run(get(&client, "cli")),
        Err(ApiError::RateLimited { .. })
    ));
    assert_eq!(
        scheduler.held_until(HOST),
        Some(refused_at + TimeDelta::seconds(60))
    );
    assert_finished(&replay);
}

/// A transport that answers each request only when the test hands it a response.
#[derive(Default, Clone)]
struct Scripted {
    state: Arc<Mutex<ScriptedState>>,
}

#[derive(Default)]
struct ScriptedState {
    sent: Vec<String>,
    waiting: VecDeque<oneshot::Sender<Response>>,
}

impl Scripted {
    fn answer_next(&self, response: Response) {
        let next = self.state.lock().waiting.pop_front();
        if let Some(answer) = next {
            let _ = answer.send(response);
        }
    }

    fn sent(&self) -> Vec<String> {
        self.state.lock().sent.clone()
    }
}

impl Transport for Scripted {
    fn send(&self, request: Request) -> BoxFuture<'static, Result<Response, TransportError>> {
        let (answer, answered) = oneshot::channel();
        {
            let mut state = self.state.lock();
            state.sent.push(request.url().path().to_owned());
            state.waiting.push_back(answer);
        }
        async move {
            answered
                .await
                .map_err(|_| TransportError::Timeout("dropped".into()))
        }
        .boxed()
    }
}

fn response(status: u16, headers: &[(&'static str, &str)], body: &str) -> Response {
    let mut map = HeaderMap::new();
    for (name, value) in headers {
        map.insert(*name, HeaderValue::from_str(value).unwrap());
    }
    Response {
        status: StatusCode::from_u16(status).unwrap(),
        headers: map,
        body: bytes::Bytes::from(body.to_owned()),
    }
}

fn scripted() -> (Client, Arc<Scheduler>, Scripted, Arc<ManualClock>) {
    let scripted = Scripted::default();
    let clock = ManualClock::starting_at(start());
    let scheduler = Arc::new(Scheduler::new(Arc::new(scripted.clone()), clock.clone()));
    (client_over(scheduler.clone()), scheduler, scripted, clock)
}

fn spawn_get(
    pool: &LocalPool,
    client: &Client,
    path: &'static str,
    results: &Arc<Mutex<Vec<(String, bool)>>>,
) {
    let (client, results) = (client.clone(), results.clone());
    pool.spawner()
        .spawn_local(async move {
            let limited = matches!(get(&client, path).await, Err(ApiError::RateLimited { .. }));
            results.lock().push((path.to_owned(), limited));
        })
        .unwrap();
}

#[test]
fn a_shorter_retry_after_never_cuts_a_longer_hold_short() {
    let (client, scheduler, scripted, _) = scripted();
    let mut pool = LocalPool::new();
    let results = Arc::new(Mutex::new(Vec::new()));
    spawn_get(&pool, &client, "a", &results);
    spawn_get(&pool, &client, "b", &results);
    pool.run_until_stalled();
    assert_eq!(scripted.sent().len(), 2, "both in flight together");
    // The first answer holds the host for a minute; the second, already on its way, asks for 5 s.
    scripted.answer_next(response(403, &[], SECONDARY));
    pool.run_until_stalled();
    scripted.answer_next(response(429, &[("retry-after", "5")], "{}"));
    pool.run_until_stalled();
    assert_eq!(
        scheduler.held_until(HOST),
        Some(start() + TimeDelta::seconds(60)),
        "the later, shorter hold keeps the minute"
    );
}

#[test]
fn a_request_waiting_for_its_slot_is_held_back_by_a_refusal_that_arrived_meanwhile() {
    let (client, _, scripted, _) = scripted();
    let mut pool = LocalPool::new();
    let results = Arc::new(Mutex::new(Vec::new()));
    for path in ["busy0", "busy1", "busy2", "busy3"] {
        spawn_get(&pool, &client, path, &results);
    }
    pool.run_until_stalled();
    assert_eq!(scripted.sent().len(), MAX_READS_IN_FLIGHT);
    spawn_get(&pool, &client, "queued", &results);
    pool.run_until_stalled();
    // A secondary refusal frees a slot; the queued request must not go out under the hold.
    scripted.answer_next(response(403, &[], SECONDARY));
    pool.run_until_stalled();
    assert!(
        !scripted.sent().iter().any(|path| path.ends_with("/queued")),
        "sent during a secondary limit: {:?}",
        scripted.sent()
    );
    assert!(
        results.lock().contains(&("queued".to_owned(), true)),
        "the queued request fails fast as rate limited: {:?}",
        results.lock()
    );
}

// A burst of refusals is one refusal, and a write held back unsent does not
// count as a write.

#[test]
fn refusals_of_one_burst_wait_one_minute_not_eight() {
    let (client, scheduler, scripted, _) = scripted();
    let mut pool = LocalPool::new();
    let results = Arc::new(Mutex::new(Vec::new()));
    for path in ["a", "b", "c", "d"] {
        spawn_get(&pool, &client, path, &results);
    }
    pool.run_until_stalled();
    assert_eq!(scripted.sent().len(), MAX_READS_IN_FLIGHT);
    for _ in 0..MAX_READS_IN_FLIGHT {
        scripted.answer_next(response(403, &[], SECONDARY));
        pool.run_until_stalled();
    }
    assert_eq!(
        scheduler.held_until(HOST),
        Some(start() + TimeDelta::seconds(60)),
        "four requests refused together are one refusal"
    );
}

#[test]
fn a_success_sent_before_the_hold_does_not_end_the_run_of_refusals() {
    let (client, scheduler, scripted, clock) = scripted();
    let mut pool = LocalPool::new();
    let results = Arc::new(Mutex::new(Vec::new()));
    spawn_get(&pool, &client, "a", &results);
    spawn_get(&pool, &client, "b", &results);
    pool.run_until_stalled();
    scripted.answer_next(response(403, &[], SECONDARY));
    pool.run_until_stalled();
    // `b` left before the refusal; its success says nothing about after the hold.
    scripted.answer_next(response(200, &[], OK));
    pool.run_until_stalled();

    clock.advance(Duration::from_secs(60));
    spawn_get(&pool, &client, "c", &results);
    pool.run_until_stalled();
    scripted.answer_next(response(403, &[], SECONDARY));
    pool.run_until_stalled();
    assert_eq!(
        scheduler.held_until(HOST),
        Some(start() + TimeDelta::seconds(60 + 120)),
        "the second refusal in a row waits twice as long"
    );
}

#[test]
fn a_write_dropped_before_it_went_out_does_not_push_the_next_one_back() {
    let (client, _, scripted, clock) = scripted();
    let mut pool = LocalPool::new();
    let write = || {
        lycoris_github::WriteRequest::post(
            &["repos", "o", "r", "issues", "1", "comments"],
            Some(serde_json::json!({ "body": "hi" })),
        )
    };
    let spawn_write = |pool: &LocalPool| {
        let client = client.clone();
        let (task, handle) = futures::future::abortable(async move {
            let _ = client.write(&write()).await;
        });
        pool.spawner()
            .spawn_local(async move {
                let _ = task.await;
            })
            .unwrap();
        handle
    };

    // The first write goes and is answered at 0 s.
    spawn_write(&pool);
    pool.run_until_stalled();
    scripted.answer_next(response(201, &[], "{}"));
    pool.run_until_stalled();
    // The second waits its second, and is given up half way, unsent.
    let second = spawn_write(&pool);
    pool.run_until_stalled();
    clock.advance(Duration::from_millis(500));
    pool.run_until_stalled();
    second.abort();
    pool.run_until_stalled();
    assert_eq!(scripted.sent().len(), 1, "the second never went out");

    // A third, a second after the first: due now, not half a second later.
    clock.advance(Duration::from_millis(500));
    spawn_write(&pool);
    pool.run_until_stalled();
    assert_eq!(
        scripted.sent().len(),
        2,
        "spaced from the write that was sent"
    );
}
