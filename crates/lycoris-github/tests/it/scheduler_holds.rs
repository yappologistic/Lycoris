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
    ApiError, Client, Host, MAX_READS_IN_FLIGHT, ManualClock, ReplayTransport, RepoRef, Request,
    Response, Scheduler, Secret, Transport, TransportError,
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

// Answers and clocks that do not look like the documented happy path.

/// The headers of an answer sent at `date` that spent the budget until `reset`.
fn spent(date: &str, reset: DateTime<Utc>) -> Vec<(&'static str, String)> {
    vec![
        ("date", date.to_owned()),
        ("x-ratelimit-limit", "5000".to_owned()),
        ("x-ratelimit-remaining", "0".to_owned()),
        ("x-ratelimit-reset", reset.timestamp().to_string()),
        ("x-ratelimit-resource", "core".to_owned()),
    ]
}

/// Answers one request of `client` with a 403 that has `headers` and returns the error.
fn refused_with(
    client: &Client,
    scripted: &Scripted,
    headers: &[(&'static str, String)],
) -> ApiError {
    refused_later(client, scripted, headers, || {})
}

/// [`refused_with`], after `meanwhile` ran between the request and its answer.
fn refused_later(
    client: &Client,
    scripted: &Scripted,
    headers: &[(&'static str, String)],
    meanwhile: impl FnOnce(),
) -> ApiError {
    let mut pool = LocalPool::new();
    let result = Arc::new(Mutex::new(None));
    let (client, sink) = (client.clone(), result.clone());
    pool.spawner()
        .spawn_local(async move {
            *sink.lock() = get(&client, "a").await.err();
        })
        .unwrap();
    pool.run_until_stalled();
    meanwhile();
    let headers: Vec<(&'static str, &str)> = headers
        .iter()
        .map(|(name, value)| (*name, value.as_str()))
        .collect();
    scripted.answer_next(response(403, &headers, "{}"));
    pool.run_until_stalled();
    result.lock().take().unwrap()
}

/// GitHub gives the reset as a time of day on its own clock. On a computer whose clock is two
/// hours ahead that reset looks long gone: nothing would be held and every poll refused.
#[test]
fn a_clock_ahead_of_github_still_waits_for_the_reset() {
    let (client, _, scripted, _) = scripted();
    let server_now = start() - TimeDelta::hours(2);
    let headers = spent(
        "Fri, 04 Dec 2026 04:30:00 GMT",
        server_now + TimeDelta::minutes(30),
    );
    let expected = start() + TimeDelta::minutes(30);

    let refused = refused_with(&client, &scripted, &headers);
    assert!(
        matches!(refused, ApiError::RateLimited { reset_at } if reset_at == expected),
        "{refused:?}"
    );
    let again = run(async { get(&client, "b").now_or_never() });
    assert!(
        matches!(again, Some(Err(ApiError::RateLimited { reset_at })) if reset_at == expected),
        "{again:?}"
    );
    assert_eq!(scripted.sent().len(), 1, "nothing is sent until the reset");
}

/// The other way round: a clock two hours behind would hold everything two hours too long.
#[test]
fn a_clock_behind_github_does_not_wait_longer_than_the_reset() {
    let (client, _, scripted, clock) = scripted();
    let server_now = start() + TimeDelta::hours(2);
    let headers = spent(
        "Fri, 04 Dec 2026 08:30:00 GMT",
        server_now + TimeDelta::minutes(30),
    );
    refused_with(&client, &scripted, &headers);

    clock.advance(Duration::from_mins(31));
    assert!(
        run(async { get(&client, "b").now_or_never() }).is_none(),
        "sent, and waiting for its answer"
    );
    assert_eq!(scripted.sent().len(), 2);
}

/// Every account has a budget of its own: one account's spent budget must not hold back the
/// other account of the host, nor its healthy budget end the first one's wait.
#[test]
fn two_accounts_of_a_host_do_not_share_a_budget() {
    let (first, scheduler, replay, _) = scheduled(&[
        exchange(403, 0, r#"{"message": "API rate limit exceeded"}"#),
        exchange(200, 4999, OK),
    ]);
    let second = Client::new(
        Host::new("github.com").unwrap(),
        Secret::new("gho_TESTothertoken".to_owned()),
        scheduler,
    );
    assert!(matches!(
        run(get(&first, "cli")),
        Err(ApiError::RateLimited { .. })
    ));
    run(get(&second.background(), "cli")).unwrap();
    assert!(
        matches!(run(get(&first, "cli")), Err(ApiError::RateLimited { .. })),
        "the first account still waits"
    );
    assert_eq!(replay.requests().len(), 2);
    assert_finished(&replay);
}

/// An answer that was long on its way (a slow line, a computer that slept meanwhile) carries an
/// old `Date`. That is no wrong clock, and its reset must not move by the time it took; on a
/// clock that is wrong too it moves by the difference alone.
#[test]
fn a_slow_answer_does_not_move_the_reset() {
    for (ahead, date) in [
        (TimeDelta::zero(), "Fri, 04 Dec 2026 06:30:00 GMT"),
        (TimeDelta::hours(2), "Fri, 04 Dec 2026 04:30:00 GMT"),
    ] {
        let (client, scheduler, scripted, clock) = scripted();
        let expected = start() + TimeDelta::minutes(30);
        let refused = refused_later(&client, &scripted, &spent(date, expected - ahead), || {
            clock.advance(Duration::from_mins(5));
        });
        assert!(
            matches!(refused, ApiError::RateLimited { reset_at } if reset_at == expected),
            "{ahead}: {refused:?}"
        );
        assert_eq!(scheduler.held_until(HOST), None, "one budget, not the host");
    }
}

/// A refused download is as short as any refusal, so its reset is read like any other.
#[test]
fn a_refused_download_waits_for_the_reset_on_a_clock_ahead_of_github() {
    let (client, _, scripted, _) = scripted();
    let expected = start() + TimeDelta::minutes(30);
    let headers = spent(
        "Fri, 04 Dec 2026 04:30:00 GMT",
        expected - TimeDelta::hours(2),
    );
    let mut pool = LocalPool::new();
    let refused = pool
        .spawner()
        .spawn_local_with_handle(async move {
            let sink = Box::new(|_: &[u8]| Ok(()));
            client
                .download_artifact(&RepoRef::new("cli", "cli"), 7, sink, Box::new(|_| {}))
                .await
        })
        .unwrap();
    pool.run_until_stalled();
    let headers: Vec<(&'static str, &str)> = headers
        .iter()
        .map(|(name, value)| (*name, value.as_str()))
        .collect();
    scripted.answer_next(response(403, &headers, "{}"));
    let refused = pool.run_until(refused);
    assert!(
        matches!(refused, Err(ApiError::RateLimited { reset_at }) if reset_at == expected),
        "{refused:?}"
    );
}

/// A proxy may repeat a `retry-after` whose date has passed, or say "0", with every refusal.
/// Taken at its word nothing would be held, and a screen would ask again every second.
#[test]
fn a_retry_after_of_no_time_holds_the_host_like_one_not_given() {
    for past in ["Fri, 04 Dec 2026 05:30:00 GMT", "0"] {
        let (client, scheduler, scripted, clock) = scripted();
        let headers = [
            ("date", "Fri, 04 Dec 2026 06:30:00 GMT".to_owned()),
            ("retry-after", past.to_owned()),
        ];
        let minute_later = start() + TimeDelta::minutes(1);
        let refused = refused_with(&client, &scripted, &headers);
        assert!(
            matches!(refused, ApiError::RateLimited { reset_at } if reset_at == minute_later),
            "{past}: {refused:?}"
        );
        assert_eq!(scheduler.held_until(HOST), Some(minute_later), "{past}");
        clock.advance(Duration::from_mins(1));
        refused_with(&client, &scripted, &headers);
        assert_eq!(
            scheduler.held_until(HOST),
            Some(minute_later + TimeDelta::minutes(2)),
            "{past}: longer while refusals continue"
        );
    }
}

/// A GraphQL answer refused by a rate limit comes with status 200 (docs.github.com, "Rate
/// limits and query limits for the GraphQL API": a secondary limit answers 200 or 403 with an
/// error message that names it, and maybe `retry-after`).
fn graphql_exchange(headers: &str, error: &str) -> String {
    format!(
        r#"{{"request": {{"method": "POST", "url": "https://api.github.com/graphql",
              "body": {{"operationName": "Viewer"}}}},
            "response": {{"status": 200, "headers": {headers},
              "body": {{"errors": [{error}]}}}}}}"#
    )
}

async fn graphql(client: &Client) -> Result<serde_json::Value, ApiError> {
    let query = "query Viewer { viewer { login } }".to_owned();
    client
        .graphql_document("Viewer", query, serde_json::json!({}))
        .await
}

#[test]
fn a_secondary_limit_in_a_graphql_200_holds_the_host() {
    let error = r#"{"message": "You have exceeded a secondary rate limit. Please wait a few minutes before you try again."}"#;
    for (headers, wait) in [("{}", 60), (r#"{"retry-after": "90"}"#, 90)] {
        let (client, scheduler, replay, _) = scheduled(&[graphql_exchange(headers, error)]);
        let refused = run(graphql(&client));
        assert!(
            matches!(refused, Err(ApiError::RateLimited { .. })),
            "{refused:?}"
        );
        assert_eq!(
            scheduler.held_until(HOST),
            Some(start() + TimeDelta::seconds(wait))
        );
        assert_finished(&replay);
    }
}

/// The primary limit's error has been seen with either type.
#[test]
fn both_names_of_the_graphql_primary_limit_are_a_rate_limit() {
    for kind in ["RATE_LIMITED", "RATE_LIMIT"] {
        let error = format!(
            r#"{{"type": "{kind}", "message": "API rate limit already exceeded for user ID 1."}}"#
        );
        let (client, _, _, _) = scheduled(&[graphql_exchange("{}", &error)]);
        let refused = run(graphql(&client));
        assert!(
            matches!(refused, Err(ApiError::RateLimited { .. })),
            "{kind}: {refused:?}"
        );
    }
}

/// An error of another type is told as GitHub words it, and nothing waits, although its message
/// quotes a check named after rate limits.
#[test]
fn a_typed_graphql_error_that_mentions_a_rate_limit_is_not_one() {
    let message = "Required status check \"rate limit tests\" is expected.";
    let error = serde_json::json!({ "type": "UNPROCESSABLE", "message": message }).to_string();
    let (client, scheduler, replay, _) = scheduled(&[graphql_exchange("{}", &error)]);
    let refused = run(graphql(&client));
    assert_eq!(scheduler.held_until(HOST), None, "{refused:?}");
    assert!(
        matches!(&refused, Err(ApiError::GraphQl { messages }) if messages == &[message]),
        "{refused:?}"
    );
    assert_finished(&replay);
}

/// Only the answer's errors count: a result that mentions rate limits is an answer.
#[test]
fn a_graphql_answer_about_rate_limits_is_not_a_refusal() {
    let (client, scheduler, _, _) = scheduled(&[r#"{"request": {"method": "POST",
          "url": "https://api.github.com/graphql", "body": {"operationName": "Viewer"}},
        "response": {"status": 200,
          "body": {"data": {"title": "You have exceeded a secondary rate limit"}}}}"#
        .to_owned()]);
    run(graphql(&client)).unwrap();
    assert_eq!(scheduler.held_until(HOST), None);
}
