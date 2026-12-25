//! `ScopeSync` and `GitHubWrites` over the replay transport: cached rows show with no request,
//! an unchanged scope costs one conditional probe and changes nothing, hidden scopes and
//! windows stop polling, offline pauses until focus, optimistic edits show at once and roll
//! back on failure, a write left at quit comes back as "Not sent", and nothing is retried on
//! its own.
//!
//! The scope probes `GET /repos/{owner}/{repo}/issues?per_page=1` and fetches through GraphQL,
//! as list scopes do. Exchanges are hand-written from docs.github.com "Best practices for using
//! the REST API" and "Using pagination / conditional requests" (an authorised 304 does not count
//! against the primary rate limit; `If-None-Match` carries the stored ETag), read 2026-12-04.
//! Repositories, people and titles are fictional.

use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use gpui::{AppContext as _, Entity, TestAppContext};
use lycoris_github::{
    ApiError, Client, Host, ReplayTransport, Request, Response, Secret, Transport, TransportError,
    WriteRequest,
};
use lycoris_state::{
    Capabilities, FetchContext, GitHubContext, GitHubScope, GitHubWrites, NewWrite, ProbeRequest,
    ScopeAnswer, ScopeEvent, ScopeProblem, ScopeSync, WindowActivity, WriteError, WriteState,
};
use lycoris_store::{
    AccountKey, CacheDb, CachedDetail, DataDb, MemoryStore, StoreError, SyncState,
};
use parking_lot::Mutex;
use serde_json::{Value, json};

use crate::support::{
    FakeGh, advance, record_events, replay, session, temp_paths, viewer_exchange,
};

const TOKEN: &str = "ghp_FAKEscopetoken";
const PROBE: &str = "https://api.github.com/repos/octo/widgets/issues?per_page=1";
const SYNC_KEY: &str = "https://api.github.com/repos/octo/widgets/issues/7";
const POLL: Duration = Duration::from_secs(60);

/// The title of issue 7 on `octo/widgets`, cached as a detail row.
#[derive(Clone)]
struct IssueTitle;

impl GitHubScope for IssueTitle {
    type Value = String;

    fn host(&self) -> &'static str {
        "github.com"
    }

    fn key(&self) -> String {
        "repos/octo/widgets/issues/7".to_owned()
    }

    fn read_cache(&self, cache: &CacheDb) -> Result<Option<String>, StoreError> {
        Ok(cache
            .detail(SYNC_KEY)?
            .map(|detail| String::from_utf8_lossy(&detail.body).into_owned()))
    }

    fn write_cache(&self, cache: &CacheDb, value: &String) -> Result<(), StoreError> {
        cache.put_detail(&detail(value))
    }

    fn probe(&self) -> Option<ProbeRequest> {
        Some(ProbeRequest::new(
            &["repos", "octo", "widgets", "issues"],
            &[("per_page", "1")],
        ))
    }

    fn fetch(
        &self,
        client: Client,
        _context: FetchContext,
    ) -> BoxFuture<'static, Result<ScopeAnswer<String>, ApiError>> {
        Box::pin(async move {
            let data: Value = client
                .graphql_document(
                    "IssueTitle",
                    "query IssueTitle { repository(owner: \"octo\", name: \"widgets\") \
                     { issue(number: 7) { title } } }"
                        .to_owned(),
                    json!({}),
                )
                .await?;
            let title = data["repository"]["issue"]["title"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            Ok(ScopeAnswer::fresh(title))
        })
    }

    fn next_poll(&self, _value: Option<&String>) -> Option<Duration> {
        Some(POLL)
    }
}

fn detail(title: &str) -> CachedDetail {
    let now = chrono::Utc::now();
    CachedDetail {
        scope: SYNC_KEY.to_owned(),
        host: "github.com".to_owned(),
        closed: false,
        updated_at: now,
        synced_at: now,
        body: title.as_bytes().to_vec(),
    }
}

/// The probe, conditional on `etag` when given, answered `status` with `new_etag`.
fn probe(etag: Option<&str>, status: u16, new_etag: &str) -> Value {
    let mut request = json!({ "method": "GET", "url": PROBE });
    if let Some(etag) = etag {
        request["headers"] = json!({ "if-none-match": etag });
    }
    let body = if status == 304 {
        Value::Null
    } else {
        json!([{ "number": 7 }])
    };
    json!({
        "request": request,
        "response": {
            "status": status,
            "headers": { "etag": new_etag, "x-ratelimit-remaining": "4990" },
            "body": body
        }
    })
}

/// The GraphQL fetch answered with `title`.
fn fetch(title: &str) -> Value {
    json!({
        "request": {
            "method": "POST",
            "url": "https://api.github.com/graphql",
            "body": { "operationName": "IssueTitle" }
        },
        "response": {
            "status": 200,
            "body": { "data": { "repository": { "issue": { "title": title } } } }
        }
    })
}

/// `PATCH /repos/octo/widgets/issues/7` answered `status` with `body`.
fn rename(title: &str, status: u16, body: Value) -> Value {
    let mut exchange = json!({
        "request": {
            "method": "PATCH",
            "url": "https://api.github.com/repos/octo/widgets/issues/7",
            "body": { "title": title }
        },
        "response": { "status": status }
    });
    exchange["response"]["body"] = body;
    exchange
}

fn rename_write(title: &str) -> NewWrite {
    NewWrite::new(
        AccountKey::new("github.com", "octocat"),
        format!("Rename issue 7 to “{title}”"),
        WriteRequest::patch(
            &["repos", "octo", "widgets", "issues", "7"],
            json!({ "title": title }),
        ),
    )
}

/// What the line does with the next requests.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Answer from the replay scenario.
    Serve,
    /// Fail every request as unreachable.
    Offline,
    /// Never answer writes (the app quits while they are in flight); answer reads.
    StallWrites,
    /// Answer REST writes; fail every read as unreachable (the line drops after a write).
    WritesOnly,
}

/// The replay transport behind a switch.
#[derive(Clone)]
struct Line {
    replay: Arc<ReplayTransport>,
    mode: Arc<Mutex<Mode>>,
}

impl Transport for Line {
    fn send(&self, request: Request) -> BoxFuture<'static, Result<Response, TransportError>> {
        match *self.mode.lock() {
            Mode::Offline => {
                Box::pin(async { Err(TransportError::Connect("network is unreachable".into())) })
            }
            Mode::StallWrites if request.method().as_str() != "GET" => {
                Box::pin(futures::future::pending())
            }
            Mode::WritesOnly if request.method().as_str() != "PATCH" => {
                Box::pin(async { Err(TransportError::Connect("network is unreachable".into())) })
            }
            Mode::WritesOnly | Mode::Serve | Mode::StallWrites => self.replay.send(request),
        }
    }
}

struct Fixture {
    context: GitHubContext,
    data: Arc<DataDb>,
    replay: Arc<ReplayTransport>,
    mode: Arc<Mutex<Mode>>,
    _root: tempfile::TempDir,
}

impl Fixture {
    /// Requests sent after the sign-in, as `METHOD url`.
    fn requests(&self) -> Vec<String> {
        self.replay
            .requests()
            .iter()
            .skip(1)
            .map(|request| format!("{} {}", request.method(), request.url()))
            .collect()
    }

    fn set_mode(&self, mode: Mode) {
        *self.mode.lock() = mode;
    }

    fn scope(&self, cx: &mut TestAppContext) -> Entity<ScopeSync<IssueTitle>> {
        let context = self.context.clone();
        let scope = cx.new(|cx| ScopeSync::new(IssueTitle, context, cx));
        cx.run_until_parked();
        scope
    }

    fn assert_finished(&self) {
        assert_eq!(self.replay.unmatched(), Vec::<String>::new());
        assert_eq!(self.replay.unused(), Vec::<String>::new());
    }
}

/// A session signed in to github.com as `octocat`, a cache holding `cached` (with the probe's
/// ETag `cached_etag`), and the GitHub context over them; `exchanges` answer what follows.
fn fixture(
    cx: &mut TestAppContext,
    cached: Option<(&str, &str)>,
    exchanges: Vec<Value>,
) -> Fixture {
    let mut all = vec![viewer_exchange(TOKEN, "octocat")];
    all.extend(exchanges);
    let replay = replay(Value::Array(all));
    let mode = Arc::new(Mutex::new(Mode::Serve));
    let line = Line {
        replay: replay.clone(),
        mode: mode.clone(),
    };
    let (_, session) = session(
        cx,
        Arc::new(MemoryStore::new()),
        Arc::new(line),
        Arc::new(FakeGh::default()),
    );
    let task = session.update(cx, |session, cx| {
        session.sign_in_with_token(
            Host::new("github.com").unwrap(),
            Secret::new(TOKEN.to_owned()),
            cx,
        )
    });
    cx.run_until_parked();
    cx.foreground_executor().block_test(task).unwrap();

    let (root, paths) = temp_paths();
    let cache = Arc::new(CacheDb::open(&paths).unwrap());
    let data = Arc::new(DataDb::open(&paths).unwrap());
    if let Some((title, etag)) = cached {
        cache.put_detail(&detail(title)).unwrap();
        let validators = SyncState {
            etag: Some(etag.to_owned()),
            synced_at: chrono::Utc::now(),
            ..SyncState::default()
        };
        cache.set_sync_state(SYNC_KEY, &validators).unwrap();
    }
    let writes = cx.new(|_| GitHubWrites::new(session.clone(), data.clone()));
    let context = GitHubContext {
        session,
        cache,
        writes,
        activity: cx.new(|_| WindowActivity::new()),
        capabilities: cx.new(|_| Capabilities::new()),
    };
    Fixture {
        context,
        data,
        replay,
        mode,
        _root: root,
    }
}

fn value(scope: &Entity<ScopeSync<IssueTitle>>, cx: &mut TestAppContext) -> Option<String> {
    scope.read_with(cx, |scope, _| scope.value().cloned())
}

fn show(scope: &Entity<ScopeSync<IssueTitle>>, shown: bool, cx: &mut TestAppContext) {
    scope.update(cx, |scope, cx| scope.set_shown(shown, cx));
    cx.run_until_parked();
}

#[gpui::test]
fn cached_rows_show_with_no_request(cx: &mut TestAppContext) {
    let fixture = fixture(cx, Some(("Spin the widget", "W/\"1\"")), Vec::new());

    let scope = fixture.scope(cx);

    assert_eq!(value(&scope, cx).as_deref(), Some("Spin the widget"));
    assert!(!scope.read_with(cx, |scope, _| scope.is_loading()));
    advance(cx, 10 * 60 * 1000);
    assert_eq!(
        fixture.requests(),
        Vec::<String>::new(),
        "nothing until shown"
    );
}

#[gpui::test]
fn an_unchanged_scope_costs_one_conditional_probe_and_changes_nothing(cx: &mut TestAppContext) {
    let fixture = fixture(
        cx,
        Some(("Spin the widget", "W/\"1\"")),
        vec![probe(Some("W/\"1\""), 304, "W/\"1\"")],
    );
    let scope = fixture.scope(cx);
    let events = record_events::<_, ScopeEvent>(&scope, cx);

    show(&scope, true, cx);

    // Only the probe went out, carrying the stored ETag (a 304 to it is free against the
    // primary limit), and no GraphQL fetch followed.
    assert_eq!(fixture.requests(), [format!("GET {PROBE}")]);
    assert_eq!(value(&scope, cx).as_deref(), Some("Spin the widget"));
    assert_eq!(
        scope.read_with(cx, |scope, _| scope.problem().cloned()),
        None
    );
    assert!(
        events
            .lock()
            .iter()
            .all(|event| *event == ScopeEvent::Changed),
        "no write events"
    );
    fixture.assert_finished();
}

#[gpui::test]
fn a_changed_probe_fetches_and_keeps_the_new_etag(cx: &mut TestAppContext) {
    let fixture = fixture(
        cx,
        Some(("Spin the widget", "W/\"1\"")),
        vec![
            probe(Some("W/\"1\""), 200, "W/\"2\""),
            fetch("Spin the widget faster"),
            probe(Some("W/\"2\""), 304, "W/\"2\""),
        ],
    );
    let scope = fixture.scope(cx);

    show(&scope, true, cx);
    assert_eq!(value(&scope, cx).as_deref(), Some("Spin the widget faster"));

    // The next poll sends the ETag the changed probe returned.
    advance(cx, POLL.as_millis().try_into().unwrap());
    assert_eq!(fixture.requests().len(), 3);
    fixture.assert_finished();

    // The value and the validators were cached: a new scope starts from them.
    let reopened = fixture.scope(cx);
    assert_eq!(
        value(&reopened, cx).as_deref(),
        Some("Spin the widget faster")
    );
    let state = fixture.context.cache.sync_state(SYNC_KEY).unwrap().unwrap();
    assert_eq!(state.etag.as_deref(), Some("W/\"2\""));
}

#[gpui::test]
fn hidden_scopes_and_windows_stop_polling_and_resume_on_show(cx: &mut TestAppContext) {
    let fixture = fixture(
        cx,
        Some(("Spin the widget", "W/\"1\"")),
        vec![
            probe(Some("W/\"1\""), 304, "W/\"1\""),
            probe(Some("W/\"1\""), 304, "W/\"1\""),
            probe(Some("W/\"1\""), 304, "W/\"1\""),
            probe(Some("W/\"1\""), 304, "W/\"1\""),
        ],
    );
    let scope = fixture.scope(cx);
    show(&scope, true, cx);
    advance(cx, POLL.as_millis().try_into().unwrap());
    assert_eq!(fixture.requests().len(), 2, "shown: polls every minute");

    show(&scope, false, cx);
    advance(cx, 10 * 60 * 1000);
    assert_eq!(fixture.requests().len(), 2, "hidden scope: no polls");

    show(&scope, true, cx);
    assert_eq!(fixture.requests().len(), 3, "showing revalidates at once");

    let activity = fixture.context.activity.clone();
    activity.update(cx, |activity, cx| activity.set_visible(false, cx));
    advance(cx, 10 * 60 * 1000);
    assert_eq!(fixture.requests().len(), 3, "hidden window: no polls");

    activity.update(cx, |activity, cx| activity.set_visible(true, cx));
    cx.run_until_parked();
    assert_eq!(fixture.requests().len(), 4, "the window came back");
    fixture.assert_finished();
}

#[gpui::test]
fn offline_waits_for_its_retry_or_a_focus(cx: &mut TestAppContext) {
    let fixture = fixture(
        cx,
        Some(("Spin the widget", "W/\"1\"")),
        vec![probe(Some("W/\"1\""), 304, "W/\"1\"")],
    );
    let scope = fixture.scope(cx);
    fixture.set_mode(Mode::Offline);

    show(&scope, true, cx);
    assert_eq!(
        scope.read_with(cx, |scope, _| scope.problem().cloned()),
        Some(ScopeProblem::Offline)
    );
    assert_eq!(
        value(&scope, cx).as_deref(),
        Some("Spin the widget"),
        "cache stays"
    );
    let attempts = fixture.replay.requests().len();
    fixture.set_mode(Mode::Serve);
    // The first retry is 15 s out (`scope_retries` follows the backoff itself).
    advance(cx, 10 * 1000);
    assert_eq!(
        fixture.replay.requests().len(),
        attempts,
        "offline: no polls before the retry"
    );

    let activity = fixture.context.activity.clone();
    activity.update(cx, WindowActivity::focused);
    cx.run_until_parked();

    assert_eq!(
        scope.read_with(cx, |scope, _| scope.problem().cloned()),
        None
    );
    assert_eq!(fixture.requests(), [format!("GET {PROBE}")]);
    fixture.assert_finished();
}

#[gpui::test]
fn an_optimistic_edit_shows_at_once_and_a_refusal_rolls_it_back(cx: &mut TestAppContext) {
    let fixture = fixture(
        cx,
        Some(("Spin the widget", "W/\"1\"")),
        vec![rename(
            "",
            422,
            json!({
                "message": "Validation Failed",
                "errors": [{ "resource": "Issue", "field": "title", "code": "missing_field" }]
            }),
        )],
    );
    let scope = fixture.scope(cx);
    let events = record_events::<_, ScopeEvent>(&scope, cx);

    let result = scope.update(cx, |scope, cx| {
        scope.write(rename_write(""), String::clear, cx)
    });
    assert_eq!(
        value(&scope, cx).as_deref(),
        Some(""),
        "shown before GitHub answers"
    );

    cx.run_until_parked();
    let error = cx.foreground_executor().block_test(result).unwrap_err();
    assert!(matches!(error, WriteError::Refused(_)), "{error:?}");
    assert_eq!(
        value(&scope, cx).as_deref(),
        Some("Spin the widget"),
        "rolled back"
    );
    assert!(
        events.lock().iter().any(|event| matches!(
            event,
            ScopeEvent::WriteFailed {
                error: WriteError::Refused(_),
                ..
            }
        )),
        "the inline error"
    );
    assert_eq!(
        fixture
            .context
            .writes
            .read_with(cx, |writes, _| writes.entries().len()),
        0
    );
    assert_eq!(
        fixture.data.pending_writes().unwrap().len(),
        0,
        "record deleted"
    );
    fixture.assert_finished();
}

#[gpui::test]
fn a_confirmed_edit_stays_until_the_scope_refetches(cx: &mut TestAppContext) {
    let fixture = fixture(
        cx,
        Some(("Spin the widget", "W/\"1\"")),
        vec![
            rename("Spin it", 200, json!({ "number": 7, "title": "Spin it" })),
            // The refetch after a write skips the probe (`a_confirmed_write_reaches_the_cache…`).
            probe(None, 200, "W/\"2\""),
            fetch("Spin it"),
        ],
    );
    let scope = fixture.scope(cx);

    let result = scope.update(cx, |scope, cx| {
        scope.write(
            rename_write("Spin it"),
            |title| *title = "Spin it".to_owned(),
            cx,
        )
    });
    cx.run_until_parked();

    cx.foreground_executor().block_test(result).unwrap();
    assert_eq!(value(&scope, cx).as_deref(), Some("Spin it"));
    assert_eq!(
        fixture.requests()[1..],
        [
            format!("GET {PROBE}"),
            "POST https://api.github.com/graphql".to_owned()
        ],
        "the write refreshed the scope it changed"
    );
    fixture.assert_finished();
}

/// 3.3: a write need not change what the probe covers (a reaction or a
/// subscription leaves the issue's REST object as it was), so a conditional probe after it
/// could answer 304: the edit would stay on screen while the cache kept the old title, shown
/// again after a restart. The refetch after a confirmed write skips the probe.
#[gpui::test]
fn a_confirmed_write_reaches_the_cache_even_when_the_probe_would_say_unchanged(
    cx: &mut TestAppContext,
) {
    let fixture = fixture(
        cx,
        Some(("Spin the widget", "W/\"1\"")),
        vec![
            rename("Spin it", 200, json!({ "number": 7, "title": "Spin it" })),
            // No `If-None-Match`, so no 304 can come back. The probe ETag is the one it had,
            // as when the write left the probed resource alone.
            probe(None, 200, "W/\"1\""),
            fetch("Spin it"),
        ],
    );
    let scope = fixture.scope(cx);
    let result = scope.update(cx, |scope, cx| {
        scope.write(
            rename_write("Spin it"),
            |title| *title = "Spin it".to_owned(),
            cx,
        )
    });
    cx.run_until_parked();
    cx.foreground_executor().block_test(result).unwrap();
    fixture.assert_finished();

    let cached = fixture.context.cache.detail(SYNC_KEY).unwrap().unwrap();
    assert_eq!(
        cached.body, b"Spin it",
        "the cache holds the title as written"
    );
    drop(scope);
    let reopened = fixture.scope(cx);
    assert_eq!(
        value(&reopened, cx).as_deref(),
        Some("Spin it"),
        "a restart shows the title as written"
    );
}

/// Shows a scope of issue 7, renames the issue, and loses the connection before the read that
/// follows the confirmed write.
fn renamed_with_the_line_lost(
    fixture: &Fixture,
    cx: &mut TestAppContext,
) -> Entity<ScopeSync<IssueTitle>> {
    let scope = fixture.scope(cx);
    show(&scope, true, cx);
    fixture.set_mode(Mode::WritesOnly);
    let result = scope.update(cx, |scope, cx| {
        scope.write(
            rename_write("Spin it"),
            |title| *title = "Spin it".to_owned(),
            cx,
        )
    });
    cx.run_until_parked();
    cx.foreground_executor().block_test(result).unwrap();
    assert_eq!(
        scope.read_with(cx, |scope, _| scope.problem().cloned()),
        Some(ScopeProblem::Offline)
    );
    fixture.set_mode(Mode::Serve);
    scope
}

/// The read after a confirmed write can fail too; the retry must not fall back to the probe
/// ETag from before the write, whose 304 would leave the old title in the cache.
#[gpui::test]
fn a_failed_read_after_a_confirmed_write_is_retried_in_full(cx: &mut TestAppContext) {
    let fixture = fixture(
        cx,
        Some(("Spin the widget", "W/\"1\"")),
        vec![
            probe(Some("W/\"1\""), 304, "W/\"1\""),
            rename("Spin it", 200, json!({ "number": 7, "title": "Spin it" })),
            probe(None, 200, "W/\"1\""),
            fetch("Spin it"),
        ],
    );
    let scope = renamed_with_the_line_lost(&fixture, cx);

    // The offline retry is 15 s out.
    advance(cx, 15 * 1000);

    assert_eq!(value(&scope, cx).as_deref(), Some("Spin it"));
    let cached = fixture.context.cache.detail(SYNC_KEY).unwrap().unwrap();
    assert_eq!(cached.body, b"Spin it", "the cache holds the new title");
    fixture.assert_finished();
}

/// The same when the screen closed (or the app quit) before the read could be retried: the
/// next one starts from the cache, whose stored ETag is as old as its title.
#[gpui::test]
fn a_scope_reopened_after_an_unread_write_is_read_in_full(cx: &mut TestAppContext) {
    let fixture = fixture(
        cx,
        Some(("Spin the widget", "W/\"1\"")),
        vec![
            probe(Some("W/\"1\""), 304, "W/\"1\""),
            rename("Spin it", 200, json!({ "number": 7, "title": "Spin it" })),
            probe(None, 200, "W/\"1\""),
            fetch("Spin it"),
        ],
    );
    drop(renamed_with_the_line_lost(&fixture, cx));

    let reopened = fixture.scope(cx);
    show(&reopened, true, cx);

    assert_eq!(value(&reopened, cx).as_deref(), Some("Spin it"));
    fixture.assert_finished();
}

/// Whether the cache still has an ETag for issue 7, whose sync state must be there.
fn keeps_an_etag(fixture: &Fixture) -> bool {
    let state = fixture.context.cache.sync_state(SYNC_KEY).unwrap();
    state.expect("the sync state stays").etag.is_some()
}

/// The screen may close with the write: the read that follows is dropped before it began, and
/// the stored ETag, as old as the title, must be forgotten all the same.
#[gpui::test]
fn a_scope_closed_right_after_a_write_forgets_the_stored_etag(cx: &mut TestAppContext) {
    let fixture = fixture(cx, Some(("Spin the widget", "W/\"1\"")), Vec::new());
    let scope = fixture.scope(cx);
    assert!(keeps_an_etag(&fixture));

    scope.update(cx, ScopeSync::refresh_after_write);
    cx.update(|_| drop(scope));
    cx.run_until_parked();

    assert_eq!(fixture.requests(), Vec::<String>::new());
    assert!(!keeps_an_etag(&fixture));
}

/// Without a client nothing is read after the write either.
#[gpui::test]
fn a_write_read_back_by_nobody_forgets_the_stored_etag(cx: &mut TestAppContext) {
    let fixture = fixture(cx, Some(("Spin the widget", "W/\"1\"")), Vec::new());
    let scope = fixture.scope(cx);
    let key = AccountKey::new("github.com", "octocat");
    let signed_out = fixture
        .context
        .session
        .update(cx, |session, cx| session.sign_out(&key, None, cx));
    cx.run_until_parked();
    cx.foreground_executor().block_test(signed_out);
    assert!(keeps_an_etag(&fixture));

    scope.update(cx, ScopeSync::refresh_after_write);
    cx.run_until_parked();

    assert!(!keeps_an_etag(&fixture));
}

#[gpui::test]
fn a_write_left_at_quit_comes_back_not_sent_and_is_never_retried_on_its_own(
    cx: &mut TestAppContext,
) {
    let fixture = fixture(
        cx,
        None,
        vec![rename(
            "Spin it",
            200,
            json!({ "number": 7, "title": "Spin it" }),
        )],
    );
    fixture.set_mode(Mode::StallWrites);
    let submitted = fixture
        .context
        .writes
        .update(cx, |writes, cx| writes.submit(rename_write("Spin it"), cx));
    cx.run_until_parked();
    assert!(
        fixture
            .context
            .writes
            .read_with(cx, |writes, _| writes.is_pending(submitted.id)),
        "in flight when the app quits"
    );

    // The next start reads the record back.
    fixture.set_mode(Mode::Serve);
    let session = fixture.context.session.clone();
    let data = fixture.data.clone();
    let next_run = cx.new(|cx| {
        let mut writes = GitHubWrites::new(session, data);
        writes.load(cx);
        writes
    });
    cx.run_until_parked();
    let entries = next_run.read_with(cx, |writes, _| writes.entries());
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].state, WriteState::NotSent);
    assert!(entries[0].can_retry);
    assert_eq!(entries[0].label, "Rename issue 7 to “Spin it”");

    advance(cx, 60 * 60 * 1000);
    assert_eq!(
        fixture.requests(),
        Vec::<String>::new(),
        "the stalled send never reached GitHub, and nothing was retried on its own"
    );

    // Retry sends it, once.
    let id = entries[0].id;
    next_run.update(cx, |writes, cx| writes.retry(id, cx));
    cx.run_until_parked();
    assert_eq!(
        next_run.read_with(cx, |writes, _| writes.entries().len()),
        0
    );
    fixture.assert_finished();
}

#[gpui::test]
fn discarding_a_write_left_at_quit_deletes_it_unsent(cx: &mut TestAppContext) {
    let fixture = fixture(cx, None, Vec::new());
    fixture.set_mode(Mode::StallWrites);
    fixture
        .context
        .writes
        .update(cx, |writes, cx| writes.submit(rename_write("Spin it"), cx));
    cx.run_until_parked();

    let session = fixture.context.session.clone();
    let data = fixture.data.clone();
    let next_run = cx.new(|cx| {
        let mut writes = GitHubWrites::new(session, data);
        writes.load(cx);
        writes
    });
    cx.run_until_parked();
    let id = next_run.read_with(cx, |writes, _| writes.entries()[0].id);

    next_run.update(cx, |writes, cx| writes.discard(id, cx));
    cx.run_until_parked();

    assert_eq!(
        next_run.read_with(cx, |writes, _| writes.entries().len()),
        0
    );
    assert_eq!(fixture.data.pending_writes().unwrap().len(), 0);
}

#[gpui::test]
fn after_clearing_the_cache_the_next_revalidation_fetches_in_full(cx: &mut TestAppContext) {
    let fixture = fixture(
        cx,
        Some(("Spin the widget", "W/\"1\"")),
        vec![
            probe(Some("W/\"1\""), 304, "W/\"1\""),
            probe(None, 200, "W/\"2\""),
            fetch("Spin the widget"),
        ],
    );
    let scope = fixture.scope(cx);
    show(&scope, true, cx);

    fixture.context.cache.clear().unwrap();
    advance(cx, POLL.as_millis().try_into().unwrap());

    // The probe went without If-None-Match (the replay fixture insists), and the value was
    // cached again.
    assert_eq!(fixture.requests().len(), 3);
    fixture.assert_finished();
    assert_eq!(
        IssueTitle
            .read_cache(&fixture.context.cache)
            .unwrap()
            .as_deref(),
        Some("Spin the widget")
    );
}
