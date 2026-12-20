//! `ScopeSync`'s speed contract: what reaches subscribers, what is
//! copied, which requests are in flight together, partial values, and values that are there
//! from the first frame (seeded with `with_seed`, or warmed with `warm_scope`).
//!
//! Requests go through a transport that can hold them until the test releases the batch, so a
//! test sees what was in flight at once. Exchanges follow docs.github.com ("Best practices for
//! using the REST API", conditional requests; workflow runs, jobs, artifacts and check runs
//! API, version 2026-03-10). Repositories, people and titles are fictional.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use futures::FutureExt as _;
use futures::channel::oneshot;
use futures::future::BoxFuture;
use gpui::{AppContext as _, Entity, TestAppContext};
use lycoris_git::RemoteRepo;
use lycoris_github::{
    ApiError, Client, Host, ReplayTransport, Request, Response, Secret, Transport, TransportError,
};
use lycoris_state::{
    Capabilities, FetchContext, GitHubContext, GitHubScope, GitHubWrites, Partial, ProbeRequest,
    RunDetailScope, ScopeAnswer, ScopeEvent, ScopeSync, Seed, WindowActivity, warm_scope,
};
use lycoris_store::{
    AccountKey, CacheDb, CachedDetail, DataDb, MemoryStore, StoreError, SyncState,
};
use parking_lot::Mutex;
use serde_json::{Value, json};

use crate::support::{FakeGh, record_events, replay, session, temp_paths, viewer_exchange};

const TOKEN: &str = "ghp_FAKEspeedtoken";
const PROBE: &str = "https://api.github.com/repos/octo/widgets/issues?per_page=1";
const SYNC_KEY: &str = "https://api.github.com/repos/octo/widgets/issues/7";

/// The title of issue 7 on `octo/widgets`, behind a probe like every GraphQL list scope. Each
/// title carries a counter of how often it was copied.
#[derive(Clone)]
struct IssueTitle {
    /// Whether the fetch hands over a partial value (`<title>…`) after its first query and
    /// asks a second query (`IssueBody`) before answering.
    progressive: bool,
}

/// A title that counts its copies, so a test can tell sharing from cloning.
#[derive(Debug)]
struct Counted {
    title: String,
    copies: Arc<AtomicUsize>,
}

impl Clone for Counted {
    fn clone(&self) -> Self {
        self.copies.fetch_add(1, Ordering::SeqCst);
        Counted {
            title: self.title.clone(),
            copies: self.copies.clone(),
        }
    }
}

/// Every copy of every title made in this test process's current test.
static COPIES: std::sync::LazyLock<Arc<AtomicUsize>> =
    std::sync::LazyLock::new(|| Arc::new(AtomicUsize::new(0)));

fn counted(title: &str, copies: &Arc<AtomicUsize>) -> Counted {
    Counted {
        title: title.to_owned(),
        copies: copies.clone(),
    }
}

impl GitHubScope for IssueTitle {
    type Value = Counted;

    fn host(&self) -> &'static str {
        "github.com"
    }

    fn key(&self) -> String {
        "repos/octo/widgets/issues/7".to_owned()
    }

    fn read_cache(&self, cache: &CacheDb) -> Result<Option<Counted>, StoreError> {
        Ok(cache.detail(SYNC_KEY)?.map(|detail| Counted {
            title: String::from_utf8_lossy(&detail.body).into_owned(),
            copies: COPIES.clone(),
        }))
    }

    fn write_cache(&self, cache: &CacheDb, value: &Counted) -> Result<(), StoreError> {
        cache.put_detail(&detail(&value.title))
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
        context: FetchContext,
    ) -> BoxFuture<'static, Result<ScopeAnswer<Counted>, ApiError>> {
        self.fetch_progressive(client, context, Partial::discard())
    }

    fn fetch_progressive(
        &self,
        client: Client,
        _context: FetchContext,
        partial: Partial<Counted>,
    ) -> BoxFuture<'static, Result<ScopeAnswer<Counted>, ApiError>> {
        let progressive = self.progressive;
        Box::pin(async move {
            let title = query(&client, "IssueTitle").await?;
            if !progressive {
                return Ok(ScopeAnswer::fresh(counted(&title, &COPIES)));
            }
            partial.send(counted(&format!("{title}…"), &COPIES));
            let body = query(&client, "IssueBody").await?;
            Ok(ScopeAnswer::fresh(counted(
                &format!("{title}: {body}"),
                &COPIES,
            )))
        })
    }

    fn next_poll(&self, _value: Option<&Counted>) -> Option<Duration> {
        Some(Duration::from_mins(1))
    }
}

/// The `text` field of GraphQL operation `name`.
async fn query(client: &Client, name: &'static str) -> Result<String, ApiError> {
    let data: Value = client
        .graphql_document(name, format!("query {name} {{ text }}"), json!({}))
        .await?;
    Ok(data["text"].as_str().unwrap_or_default().to_owned())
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
        "response": { "status": status, "headers": { "etag": new_etag }, "body": body }
    })
}

/// GraphQL operation `name` answered with `text`.
fn graphql(name: &str, text: &str) -> Value {
    json!({
        "request": {
            "method": "POST",
            "url": "https://api.github.com/graphql",
            "body": { "operationName": name }
        },
        "response": { "status": 200, "body": { "data": { "text": text } } }
    })
}

/// The replay scenario behind a switch: answering at once, or holding every request until
/// the test releases them all (one round trip).
struct Held {
    replay: Arc<ReplayTransport>,
    holding: Mutex<bool>,
    #[expect(
        clippy::type_complexity,
        reason = "a test transport's queue: each held request with its answer channel"
    )]
    pending: Mutex<Vec<(Request, oneshot::Sender<Result<Response, TransportError>>)>>,
}

impl Held {
    fn hold(&self) {
        *self.holding.lock() = true;
    }

    /// The held requests as `METHOD path` or the GraphQL operation's name, in the order sent.
    fn in_flight(&self) -> Vec<String> {
        self.pending
            .lock()
            .iter()
            .map(|(request, _)| line(request))
            .collect()
    }

    /// Answers every held request at once; returns what they were.
    fn release(&self, cx: &mut TestAppContext) -> Vec<String> {
        let batch = std::mem::take(&mut *self.pending.lock());
        let lines = batch.iter().map(|(request, _)| line(request)).collect();
        for (request, answer) in batch {
            let response =
                self.replay.send(request).now_or_never().unwrap_or_else(|| {
                    Err(TransportError::Other("the replay answers at once".into()))
                });
            let _ = answer.send(response);
        }
        cx.run_until_parked();
        lines
    }
}

fn line(request: &Request) -> String {
    serde_json::from_slice::<Value>(request.body_bytes())
        .ok()
        .and_then(|body| body["operationName"].as_str().map(str::to_owned))
        .unwrap_or_else(|| format!("{} {}", request.method(), request.url().path()))
}

impl Transport for Held {
    fn send(&self, request: Request) -> BoxFuture<'static, Result<Response, TransportError>> {
        if !*self.holding.lock() {
            return self.replay.send(request);
        }
        let (answer, answered) = oneshot::channel();
        self.pending.lock().push((request, answer));
        async move {
            answered
                .await
                .unwrap_or_else(|_| Err(TransportError::Other("dropped".into())))
        }
        .boxed()
    }
}

struct Fixture {
    context: GitHubContext,
    held: Arc<Held>,
    _data: Arc<DataDb>,
    _root: tempfile::TempDir,
}

/// Signed in to github.com as `octocat`, with `cached` (a title and its probe ETag) in the
/// cache; `exchanges` answer what follows.
fn fixture(
    cx: &mut TestAppContext,
    cached: Option<(&str, &str)>,
    exchanges: Vec<Value>,
) -> Fixture {
    let mut all = vec![viewer_exchange(TOKEN, "octocat")];
    all.extend(exchanges);
    let held = Arc::new(Held {
        replay: replay(Value::Array(all)),
        holding: Mutex::new(false),
        pending: Mutex::new(Vec::new()),
    });
    let (_, session) = session(
        cx,
        Arc::new(MemoryStore::new()),
        held.clone(),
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
        let state = SyncState {
            etag: Some(etag.to_owned()),
            synced_at: chrono::Utc::now(),
            ..SyncState::default()
        };
        cache.set_sync_state(SYNC_KEY, &state).unwrap();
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
        held,
        _data: data,
        _root: root,
    }
}

impl Fixture {
    fn scope(&self, progressive: bool, cx: &mut TestAppContext) -> Entity<ScopeSync<IssueTitle>> {
        let context = self.context.clone();
        let scope = cx.new(|cx| ScopeSync::new(IssueTitle { progressive }, context, cx));
        cx.run_until_parked();
        scope
    }

    fn assert_finished(&self) {
        assert_eq!(self.held.replay.unmatched(), Vec::<String>::new());
        assert_eq!(self.held.replay.unused(), Vec::<String>::new());
    }
}

fn title(scope: &Entity<ScopeSync<IssueTitle>>, cx: &mut TestAppContext) -> Option<String> {
    scope.read_with(cx, |scope, _| {
        scope.value().map(|value| value.title.clone())
    })
}

fn show(scope: &Entity<ScopeSync<IssueTitle>>, cx: &mut TestAppContext) {
    scope.update(cx, |scope, cx| scope.set_shown(true, cx));
    cx.run_until_parked();
}

/// How often `entity` notified.
fn count_notifies<T: 'static>(entity: &Entity<T>, cx: &mut TestAppContext) -> Arc<AtomicUsize> {
    let count = Arc::new(AtomicUsize::new(0));
    let counter = count.clone();
    cx.update(|cx| {
        cx.observe(entity, move |_, _| {
            counter.fetch_add(1, Ordering::SeqCst);
        })
        .detach();
    });
    count
}

#[gpui::test]
fn a_fetch_starting_and_a_304_send_no_changed_event(cx: &mut TestAppContext) {
    let fixture = fixture(
        cx,
        Some(("Spin the widget", "W/\"1\"")),
        vec![
            probe(Some("W/\"1\""), 304, "W/\"1\""),
            probe(Some("W/\"1\""), 200, "W/\"2\""),
            graphql("IssueTitle", "Spin the widget faster"),
        ],
    );
    let scope = fixture.scope(false, cx);
    let events = record_events::<_, ScopeEvent>(&scope, cx);
    let notifies = count_notifies(&scope, cx);
    let generation = scope.read_with(cx, |scope, _| scope.generation());

    fixture.held.hold();
    scope.update(cx, |scope, cx| scope.set_shown(true, cx));
    cx.run_until_parked();
    assert!(scope.read_with(cx, |scope, _| scope.is_fetching()));
    assert!(
        notifies.load(Ordering::SeqCst) > 0,
        "readers of is_fetching redraw"
    );
    assert_eq!(events.lock().len(), 0, "a fetch starting changes no value");
    assert_eq!(fixture.held.release(cx), ["GET /repos/octo/widgets/issues"]);
    assert_eq!(
        events.lock().len(),
        0,
        "a 304 changes nothing a feed rebuilds from"
    );
    assert_eq!(
        scope.read_with(cx, |scope, _| scope.generation()),
        generation
    );
    assert!(!scope.read_with(cx, |scope, _| scope.is_fetching()));

    // A real change is one event and one new generation.
    scope.update(cx, ScopeSync::refresh);
    cx.run_until_parked();
    fixture.held.release(cx);
    fixture.held.release(cx);
    assert_eq!(*events.lock(), [ScopeEvent::Changed]);
    assert_eq!(title(&scope, cx).as_deref(), Some("Spin the widget faster"));
    assert_ne!(
        scope.read_with(cx, |scope, _| scope.generation()),
        generation
    );
    fixture.assert_finished();
}

#[gpui::test]
fn answers_are_shared_not_copied(cx: &mut TestAppContext) {
    let fixture = fixture(
        cx,
        None,
        vec![
            probe(None, 200, "W/\"1\""),
            graphql("IssueTitle", "Spin the widget"),
        ],
    );
    let scope = fixture.scope(false, cx);
    let before = COPIES.load(Ordering::SeqCst);
    show(&scope, cx);
    assert_eq!(title(&scope, cx).as_deref(), Some("Spin the widget"));
    assert_eq!(
        COPIES.load(Ordering::SeqCst) - before,
        0,
        "a fresh answer is stored, cached and shown without a copy"
    );
    let shared = scope.read_with(cx, |scope, _| scope.value_arc()).unwrap();
    let again = scope.read_with(cx, |scope, _| scope.value_arc()).unwrap();
    assert!(Arc::ptr_eq(&shared, &again), "readers share one value");
    fixture.assert_finished();
}

#[gpui::test]
fn a_cold_probe_goes_out_with_the_fetch(cx: &mut TestAppContext) {
    let fixture = fixture(
        cx,
        None,
        vec![
            probe(None, 200, "W/\"1\""),
            graphql("IssueTitle", "Spin the widget"),
            probe(Some("W/\"1\""), 200, "W/\"2\""),
            graphql("IssueTitle", "Spin the widget faster"),
        ],
    );
    let scope = fixture.scope(false, cx);
    fixture.held.hold();
    show(&scope, cx);
    assert_eq!(
        fixture.held.in_flight(),
        ["GET /repos/octo/widgets/issues", "IssueTitle"],
        "without a stored ETag the probe cannot say unchanged: both go out at once"
    );
    fixture.held.release(cx);
    assert_eq!(title(&scope, cx).as_deref(), Some("Spin the widget"));

    // With the probe's ETag stored, the fetch waits for the probe again.
    scope.update(cx, ScopeSync::refresh);
    cx.run_until_parked();
    assert_eq!(fixture.held.release(cx), ["GET /repos/octo/widgets/issues"]);
    assert_eq!(fixture.held.release(cx), ["IssueTitle"]);
    assert_eq!(title(&scope, cx).as_deref(), Some("Spin the widget faster"));
    fixture.assert_finished();
}

#[gpui::test]
fn a_partial_value_shows_until_the_answer_replaces_it(cx: &mut TestAppContext) {
    let fixture = fixture(
        cx,
        None,
        vec![
            probe(None, 200, "W/\"1\""),
            graphql("IssueTitle", "Spin the widget"),
            graphql("IssueBody", "It squeaks"),
        ],
    );
    let scope = fixture.scope(true, cx);
    let events = record_events::<_, ScopeEvent>(&scope, cx);
    fixture.held.hold();
    show(&scope, cx);
    fixture.held.release(cx);
    scope.read_with(cx, |scope, _| {
        assert_eq!(
            scope.partial().map(|value| value.title.as_str()),
            Some("Spin the widget…")
        );
        assert!(scope.is_partial());
        assert!(scope.value().is_none(), "value() stays the complete value");
        assert!(scope.is_loading(), "the complete value is still loading");
        assert_eq!(
            scope.latest().map(|value| value.title.as_str()),
            Some("Spin the widget…")
        );
    });
    assert_eq!(*events.lock(), [ScopeEvent::Changed], "the partial value");
    assert_eq!(fixture.held.in_flight(), ["IssueBody"]);

    fixture.held.release(cx);
    scope.read_with(cx, |scope, _| {
        assert_eq!(
            scope.value().map(|value| value.title.as_str()),
            Some("Spin the widget: It squeaks")
        );
        assert!(scope.partial().is_none() && !scope.is_partial());
    });
    assert_eq!(events.lock().len(), 2, "then the answer");
    fixture.assert_finished();
}

#[gpui::test]
fn a_partial_value_never_replaces_a_complete_one(cx: &mut TestAppContext) {
    let fixture = fixture(
        cx,
        Some(("Spin the widget", "W/\"1\"")),
        vec![
            probe(Some("W/\"1\""), 200, "W/\"2\""),
            graphql("IssueTitle", "Spin the widget faster"),
            graphql("IssueBody", "It squeaks"),
        ],
    );
    let scope = fixture.scope(true, cx);
    let events = record_events::<_, ScopeEvent>(&scope, cx);
    fixture.held.hold();
    show(&scope, cx);
    fixture.held.release(cx);
    fixture.held.release(cx);
    assert_eq!(
        events.lock().len(),
        0,
        "a partial value behind a complete one is not news"
    );
    scope.read_with(cx, |scope, _| {
        assert!(scope.partial().is_none(), "the cached value stays");
        assert_eq!(
            scope.latest().map(|value| value.title.as_str()),
            Some("Spin the widget")
        );
    });
    fixture.held.release(cx);
    assert_eq!(
        title(&scope, cx).as_deref(),
        Some("Spin the widget faster: It squeaks")
    );
    fixture.assert_finished();
}

/// The seed of a scope loaded from the cache ("Spin the widget", probe ETag 1).
fn seed_of_cached_scope(fixture: &Fixture, cx: &mut TestAppContext) -> Seed<Counted> {
    let earlier = fixture.scope(false, cx);
    let seed = earlier.read_with(cx, |scope, _| scope.seed());
    seed.expect("a scope with a value has a seed")
}

#[gpui::test]
fn a_seeded_scope_draws_at_once_and_revalidates_with_its_own_etag(cx: &mut TestAppContext) {
    let fixture = fixture(
        cx,
        Some(("Spin the widget", "W/\"1\"")),
        vec![probe(Some("W/\"1\""), 304, "W/\"1\"")],
    );
    let seed = seed_of_cached_scope(&fixture, cx);
    let context = fixture.context.clone();
    let scope =
        cx.new(|cx| ScopeSync::with_seed(IssueTitle { progressive: false }, seed, context, cx));
    // Before anything ran: the first frame already has it.
    assert_eq!(title(&scope, cx).as_deref(), Some("Spin the widget"));
    assert!(!scope.read_with(cx, |scope, _| scope.is_loading()));
    cx.run_until_parked();
    show(&scope, cx);
    assert_eq!(
        title(&scope, cx).as_deref(),
        Some("Spin the widget"),
        "the seed's own ETag earned the 304, so the seed is current"
    );
    fixture.assert_finished();
}

/// A seed must never be paired with validators that vouch for
/// another value. Here another scope of the same issue cached a newer answer after the seed
/// was taken; its probe ETag would earn a 304 that kept the older seed on screen.
#[gpui::test]
fn a_seed_gives_way_to_a_value_cached_after_it(cx: &mut TestAppContext) {
    let fixture = fixture(
        cx,
        Some(("Spin the widget", "W/\"1\"")),
        vec![probe(Some("W/\"2\""), 304, "W/\"2\"")],
    );
    let seed = seed_of_cached_scope(&fixture, cx);
    // Meanwhile the issue was renamed, and a scope of it cached the answer with its ETag.
    let cache = fixture.context.cache.clone();
    cache.put_detail(&detail("Spin the widget faster")).unwrap();
    let newer = SyncState {
        etag: Some("W/\"2\"".to_owned()),
        synced_at: chrono::Utc::now() + chrono::TimeDelta::seconds(5),
        ..SyncState::default()
    };
    cache.set_sync_state(SYNC_KEY, &newer).unwrap();

    let context = fixture.context.clone();
    let scope =
        cx.new(|cx| ScopeSync::with_seed(IssueTitle { progressive: false }, seed, context, cx));
    assert_eq!(
        title(&scope, cx).as_deref(),
        Some("Spin the widget"),
        "the first frame draws the seed"
    );
    cx.run_until_parked();
    assert_eq!(title(&scope, cx).as_deref(), Some("Spin the widget faster"));
    show(&scope, cx);
    assert_eq!(
        title(&scope, cx).as_deref(),
        Some("Spin the widget faster"),
        "the 304 answered the cached value's ETag"
    );
    fixture.assert_finished();
}

/// A value read ahead is paired with the sync state read before
/// it. Here a store lands in the middle of the warm read: the old value was read, then the
/// newer answer and its ETag were cached. The warmed entry must not pair the old value with
/// the new ETag, or the probe answers "unchanged" and the old value stays.
#[gpui::test]
fn a_store_landing_mid_warm_read_never_pairs_an_old_value_with_new_validators(
    cx: &mut TestAppContext,
) {
    let fixture = fixture(
        cx,
        Some(("Spin the widget", "W/\"1\"")),
        vec![
            probe(Some("W/\"1\""), 200, "W/\"2\""),
            graphql("IssueTitle", "Spin the widget faster"),
        ],
    );
    let context = fixture.context.clone();
    cx.update(|cx| warm_scope(RacedTitle, &context, cx))
        .detach();
    cx.run_until_parked();
    let scope = cx.new(|cx| ScopeSync::new(RacedTitle, context.clone(), cx));
    assert_eq!(
        title_of(&scope, cx).as_deref(),
        Some("Spin the widget"),
        "the warmed value"
    );
    scope.update(cx, |scope, cx| scope.set_shown(true, cx));
    cx.run_until_parked();
    assert_eq!(fixture.held.replay.unmatched(), Vec::<String>::new());
    assert_eq!(
        title_of(&scope, cx).as_deref(),
        Some("Spin the widget faster")
    );
    fixture.assert_finished();
}

/// [`IssueTitle`] whose cache read is overtaken by a store: it reads the cached title, then
/// (as a scope storing a newer answer would, between the two reads) caches "Spin the widget
/// faster" with probe ETag 2, and returns the title it read.
#[derive(Clone)]
struct RacedTitle;

impl GitHubScope for RacedTitle {
    type Value = Counted;

    fn host(&self) -> &'static str {
        "github.com"
    }

    fn key(&self) -> String {
        IssueTitle { progressive: false }.key()
    }

    fn read_cache(&self, cache: &CacheDb) -> Result<Option<Counted>, StoreError> {
        let read = IssueTitle { progressive: false }.read_cache(cache)?;
        if read
            .as_ref()
            .is_some_and(|value| value.title == "Spin the widget")
        {
            cache.put_detail(&detail("Spin the widget faster"))?;
            let newer = SyncState {
                etag: Some("W/\"2\"".to_owned()),
                synced_at: chrono::Utc::now(),
                ..SyncState::default()
            };
            cache.set_sync_state(SYNC_KEY, &newer)?;
        }
        Ok(read)
    }

    fn write_cache(&self, cache: &CacheDb, value: &Counted) -> Result<(), StoreError> {
        IssueTitle { progressive: false }.write_cache(cache, value)
    }

    fn probe(&self) -> Option<ProbeRequest> {
        IssueTitle { progressive: false }.probe()
    }

    fn fetch(
        &self,
        client: Client,
        context: FetchContext,
    ) -> BoxFuture<'static, Result<ScopeAnswer<Counted>, ApiError>> {
        IssueTitle { progressive: false }.fetch(client, context)
    }

    fn next_poll(&self, _value: Option<&Counted>) -> Option<Duration> {
        None
    }
}

fn title_of(scope: &Entity<ScopeSync<RacedTitle>>, cx: &mut TestAppContext) -> Option<String> {
    scope.read_with(cx, |scope, _| {
        scope.value().map(|value| value.title.clone())
    })
}

/// Signing out forgets the scopes read ahead for the host, so the
/// signed-out account's data is not drawn by the next scope of the same key.
#[gpui::test]
fn signing_out_forgets_the_scopes_read_ahead(cx: &mut TestAppContext) {
    let fixture = fixture(cx, Some(("Spin the widget", "W/\"1\"")), vec![]);
    let context = fixture.context.clone();
    cx.update(|cx| warm_scope(IssueTitle { progressive: false }, &context, cx))
        .detach();
    cx.run_until_parked();
    // A read still running at sign-out is dropped too.
    cx.update(|cx| warm_scope(IssueTitle { progressive: false }, &context, cx))
        .detach();
    let task = context.session.update(cx, |session, cx| {
        session.sign_out(&AccountKey::new("github.com", "octocat"), None, cx)
    });
    cx.run_until_parked();
    cx.foreground_executor().block_test(task);
    let scope = cx.new(|cx| ScopeSync::new(IssueTitle { progressive: false }, context.clone(), cx));
    assert_eq!(
        title(&scope, cx),
        None,
        "nothing read ahead survives signing out"
    );
    fixture.assert_finished();
}

#[gpui::test]
fn a_warmed_scope_starts_loaded_and_a_newer_answer_drops_the_warmed_copy(cx: &mut TestAppContext) {
    let fixture = fixture(
        cx,
        Some(("Spin the widget", "W/\"1\"")),
        vec![
            probe(Some("W/\"1\""), 200, "W/\"2\""),
            graphql("IssueTitle", "Spin the widget faster"),
        ],
    );
    let context = fixture.context.clone();
    cx.update(|cx| warm_scope(IssueTitle { progressive: false }, &context, cx))
        .detach();
    cx.run_until_parked();
    let first = cx.new(|cx| ScopeSync::new(IssueTitle { progressive: false }, context.clone(), cx));
    assert_eq!(
        title(&first, cx).as_deref(),
        Some("Spin the widget"),
        "the first frame draws the warmed value"
    );
    assert!(!first.read_with(cx, |scope, _| scope.is_loading()));
    let second =
        cx.new(|cx| ScopeSync::new(IssueTitle { progressive: false }, context.clone(), cx));
    assert_eq!(title(&second, cx), None, "a warmed value is taken once");
    cx.run_until_parked();
    assert_eq!(title(&second, cx).as_deref(), Some("Spin the widget"));

    // Warmed again, then a newer answer is cached: the warmed copy must not come back.
    cx.update(|cx| warm_scope(IssueTitle { progressive: false }, &context, cx))
        .detach();
    cx.run_until_parked();
    show(&first, cx);
    assert_eq!(title(&first, cx).as_deref(), Some("Spin the widget faster"));
    let third = cx.new(|cx| ScopeSync::new(IssueTitle { progressive: false }, context.clone(), cx));
    assert_eq!(title(&third, cx), None, "no stale warmed copy");
    cx.run_until_parked();
    assert_eq!(title(&third, cx).as_deref(), Some("Spin the widget faster"));
    fixture.assert_finished();
}

// ---------------------------------------------------------------------------------------
// A finished run's detail: two round trips of concurrent requests, the job list first.

const RUNS: &str = "https://api.github.com/repos/octo/widgets";
const SHA: &str = "6dcb09b5b57875f334f61aebed695e2e4193db5e";

fn get(url: &str, body: Value) -> Value {
    let mut exchange = json!({
        "request": { "method": "GET", "url": url },
        "response": { "status": 200, "headers": { "etag": format!("W/\"{}\"", url.len()) } }
    });
    exchange["response"]["body"] = body;
    exchange
}

/// Run 30, failed, with its two jobs (40 failed with two annotations, 41 passed), no
/// artifacts.
fn failed_run() -> Vec<Value> {
    let run = json!({
        "id": 30, "workflow_id": 5, "name": "CI", "path": ".github/workflows/ci.yml",
        "display_title": "Add the widget", "run_number": 10, "run_attempt": 1, "event": "push",
        "status": "completed", "conclusion": "failure", "head_branch": "main", "head_sha": SHA,
        "actor": { "login": "ada" }, "created_at": "2026-12-03T14:20:00Z",
        "run_started_at": "2026-12-03T14:20:00Z", "updated_at": "2026-12-03T14:23:12Z",
        "html_url": "https://github.com/octo/widgets/actions/runs/30", "pull_requests": [],
        "head_repository": { "full_name": "octo/widgets" }
    });
    let job = |id: u64, conclusion: &str| {
        json!({
            "id": id, "run_id": 30, "run_attempt": 1, "name": format!("job {id}"),
            "status": "completed", "conclusion": conclusion,
            "started_at": "2026-12-03T14:20:10Z", "completed_at": "2026-12-03T14:21:00Z",
            "html_url": format!("https://github.com/octo/widgets/actions/runs/30/job/{id}"),
            "runner_name": "GitHub Actions 2", "steps": []
        })
    };
    let check = |id: u64, conclusion: &str, annotations: u32| {
        json!({
            "id": id, "name": format!("job {id}"), "status": "completed", "conclusion": conclusion,
            "started_at": "2026-12-03T14:20:10Z", "completed_at": "2026-12-03T14:21:00Z",
            "details_url": null, "html_url": null,
            "app": { "slug": "github-actions", "name": "GitHub Actions" },
            "output": { "title": null, "summary": null, "text": null, "annotations_count": annotations }
        })
    };
    vec![
        get(&format!("{RUNS}/actions/runs/30"), run),
        get(
            &format!("{RUNS}/actions/runs/30/jobs?filter=latest&per_page=100"),
            json!({ "total_count": 2, "jobs": [job(40, "failure"), job(41, "success")] }),
        ),
        get(
            &format!("{RUNS}/actions/runs/30/artifacts?per_page=100"),
            json!({ "total_count": 0, "artifacts": [] }),
        ),
        get(
            &format!("{RUNS}/commits/{SHA}/check-runs?filter=latest&per_page=100"),
            json!({ "total_count": 2, "check_runs": [check(40, "failure", 2), check(41, "success", 0)] }),
        ),
        get(
            &format!("{RUNS}/check-runs/40/annotations?per_page=100"),
            json!([
                { "path": "src/spin.rs", "start_line": 12, "end_line": 12,
                  "annotation_level": "failure", "title": "test spins",
                  "message": "assertion failed: spinning" },
                { "path": "src/lib.rs", "start_line": 3, "end_line": 3,
                  "annotation_level": "warning", "title": null, "message": "unused variable" }
            ]),
        ),
    ]
}

#[gpui::test]
fn a_finished_run_shows_its_jobs_after_one_round_trip(cx: &mut TestAppContext) {
    let fixture = fixture(cx, None, failed_run());
    let context = fixture.context.clone();
    let scope = cx.new(|cx| {
        ScopeSync::new(
            RunDetailScope {
                repo: RemoteRepo {
                    host: "github.com".to_owned(),
                    owner: "octo".to_owned(),
                    name: "widgets".to_owned(),
                },
                run_id: 30,
            },
            context,
            cx,
        )
    });
    cx.run_until_parked();
    fixture.held.hold();
    scope.update(cx, |scope, cx| scope.set_shown(true, cx));
    cx.run_until_parked();
    assert_eq!(
        fixture.held.release(cx),
        [
            "GET /repos/octo/widgets/actions/runs/30",
            "GET /repos/octo/widgets/actions/runs/30/jobs"
        ],
        "the run and its jobs together"
    );
    scope.read_with(cx, |scope, _| {
        let partial = scope.partial().expect("the jobs show after one round trip");
        assert_eq!(partial.jobs.len(), 2);
        assert!(scope.value().is_none());
    });
    assert_eq!(
        fixture.held.release(cx),
        [
            "GET /repos/octo/widgets/actions/runs/30/artifacts",
            format!("GET /repos/octo/widgets/commits/{SHA}/check-runs").as_str()
        ],
        "artifacts and check runs together"
    );
    assert_eq!(
        fixture.held.release(cx),
        ["GET /repos/octo/widgets/check-runs/40/annotations"]
    );
    scope.read_with(cx, |scope, _| {
        let detail = scope.value().expect("the whole detail");
        assert_eq!(detail.annotations.len(), 2);
        assert!(scope.partial().is_none());
    });
    fixture.assert_finished();
}

/// Stored validators vouch only for the value they came
/// with. Start-up eviction (`CacheDb::evict`) deletes the `details` row of a closed item not
/// updated for a long time, but keeps its `sync_state` while that was synced recently (the
/// item was looked at yesterday), so reopening it found no value and sent the stored probe
/// ETag: GitHub answered 304 and the screen stayed blank at every poll. Without a complete
/// value the scope must ask in full.
#[gpui::test]
fn validators_without_their_value_are_not_sent(cx: &mut TestAppContext) {
    let fixture = fixture(
        cx,
        None,
        vec![
            probe(None, 200, "W/\"2\""),
            graphql("IssueTitle", "Spin the widget"),
        ],
    );
    let cache = fixture.context.cache.clone();
    let long_ago = chrono::Utc::now() - chrono::TimeDelta::days(200);
    cache
        .put_detail(&CachedDetail {
            closed: true,
            updated_at: long_ago,
            ..detail("Spin the widget")
        })
        .unwrap();
    // Synced yesterday: eviction drops only sync states as old as the rows it drops.
    let state = SyncState {
        etag: Some("W/\"1\"".to_owned()),
        synced_at: chrono::Utc::now() - chrono::TimeDelta::days(1),
        ..SyncState::default()
    };
    cache.set_sync_state(SYNC_KEY, &state).unwrap();
    cache.evict(chrono::Utc::now()).unwrap();
    assert!(
        cache.detail(SYNC_KEY).unwrap().is_none(),
        "the row was evicted"
    );
    assert!(
        cache.sync_state(SYNC_KEY).unwrap().is_some(),
        "its validators stay"
    );

    let scope = fixture.scope(false, cx);
    show(&scope, cx);
    assert_eq!(fixture.held.replay.unmatched(), Vec::<String>::new());
    assert_eq!(title(&scope, cx).as_deref(), Some("Spin the widget"));
    fixture.assert_finished();
}

/// The same for the cursor: a run's detail keeps its run and jobs ETags in the stored cursor, not
/// in the ETag columns. With no cached detail for them to vouch for, the cursor goes too, so
/// the run is asked in full instead of earning a 304 that shows nothing.
#[gpui::test]
fn a_cursor_without_its_value_is_not_sent_either(cx: &mut TestAppContext) {
    let fixture = fixture(cx, None, failed_run());
    let run_etags = json!({ "run": "W/\"run\"", "jobs": "W/\"jobs\"" }).to_string();
    let state = SyncState {
        cursor: Some(json!({ "cursor": run_etags }).to_string()),
        synced_at: chrono::Utc::now(),
        ..SyncState::default()
    };
    fixture
        .context
        .cache
        .set_sync_state(&format!("{RUNS}/actions/runs/30"), &state)
        .unwrap();
    let context = fixture.context.clone();
    let scope = cx.new(|cx| {
        ScopeSync::new(
            RunDetailScope {
                repo: RemoteRepo {
                    host: "github.com".to_owned(),
                    owner: "octo".to_owned(),
                    name: "widgets".to_owned(),
                },
                run_id: 30,
            },
            context,
            cx,
        )
    });
    cx.run_until_parked();
    scope.update(cx, |scope, cx| scope.set_shown(true, cx));
    cx.run_until_parked();
    assert_eq!(fixture.held.replay.unmatched(), Vec::<String>::new());
    scope.read_with(cx, |scope, _| {
        assert_eq!(scope.value().map(|detail| detail.jobs.len()), Some(2));
    });
    fixture.assert_finished();
}

/// A run of the commit `SHA`: `id` of workflow `workflow` for `event`, finished as `conclusion`.
fn commit_run(id: u64, workflow: u64, event: &str, conclusion: &str) -> Value {
    json!({
        "id": id, "workflow_id": workflow, "name": format!("workflow {workflow}"),
        "path": format!(".github/workflows/{workflow}.yml"), "display_title": "Add the widget",
        "run_number": id, "run_attempt": 1, "event": event, "status": "completed",
        "conclusion": conclusion, "head_branch": "widget", "head_sha": SHA,
        "actor": { "login": "ada" }, "created_at": "2026-12-03T14:20:00Z",
        "run_started_at": "2026-12-03T14:20:00Z", "updated_at": "2026-12-03T14:23:12Z",
        "html_url": format!("https://github.com/octo/widgets/actions/runs/{id}"),
        "pull_requests": [], "head_repository": { "full_name": "octo/widgets" }
    })
}

/// An Actions job's check run: job `id` of run `run`, finished as `conclusion`.
fn job_check(id: u64, run: u64, conclusion: &str) -> Value {
    json!({
        "id": id, "name": format!("job {id}"), "status": "completed", "conclusion": conclusion,
        "started_at": "2026-12-03T14:20:10Z", "completed_at": "2026-12-03T14:21:00Z",
        "details_url": format!("https://github.com/octo/widgets/actions/runs/{run}/job/{id}"),
        "html_url": null, "app": { "slug": "github-actions", "name": "GitHub Actions" },
        "output": { "title": null, "summary": null, "text": null, "annotations_count": 0 }
    })
}

/// A commit's checks read jobs only for the latest run of each workflow per
/// trigger, skipped runs aside, and all of those reads go out together. A superseded run is
/// left out; a skipped run's jobs come from the check runs already read.
#[gpui::test]
fn a_commits_checks_read_the_jobs_of_each_workflows_latest_run_at_once(cx: &mut TestAppContext) {
    let runs = [
        commit_run(61, 1, "pull_request", "success"),
        commit_run(60, 1, "pull_request", "success"),
        commit_run(62, 2, "pull_request", "skipped"),
        commit_run(63, 3, "pull_request", "failure"),
        commit_run(64, 1, "push", "success"),
    ];
    let jobs = |run: u64, conclusion: &str| {
        get(
            &format!("{RUNS}/actions/runs/{run}/jobs?filter=latest&per_page=100"),
            json!({ "total_count": 1, "jobs": [{
                "id": run * 10, "run_id": run, "run_attempt": 1, "name": format!("job {}", run * 10),
                "status": "completed", "conclusion": conclusion,
                "started_at": "2026-12-03T14:20:10Z", "completed_at": "2026-12-03T14:21:00Z",
                "html_url": null, "runner_name": "GitHub Actions 2",
                "steps": [{ "number": 1, "name": "Run tests", "status": "completed",
                            "conclusion": conclusion, "started_at": "2026-12-03T14:20:10Z",
                            "completed_at": "2026-12-03T14:21:00Z" }]
            }] }),
        )
    };
    let codecov = json!({
        "id": 900, "name": "codecov/patch", "status": "completed", "conclusion": "success",
        "started_at": null, "completed_at": null, "details_url": "https://codecov.example/x",
        "html_url": null, "app": { "slug": "codecov", "name": "Codecov" },
        "output": { "title": null, "summary": null, "text": null, "annotations_count": 0 }
    });
    let fixture = fixture(
        cx,
        None,
        vec![
            get(
                &format!("{RUNS}/commits/{SHA}/check-runs?filter=latest&per_page=100"),
                json!({ "total_count": 7, "check_runs": [
                    job_check(610, 61, "success"), job_check(600, 60, "success"),
                    job_check(621, 62, "skipped"), job_check(620, 62, "skipped"),
                    job_check(630, 63, "failure"), job_check(640, 64, "success"), codecov
                ] }),
            ),
            get(
                &format!("{RUNS}/commits/{SHA}/status?per_page=100"),
                json!({ "state": "pending", "statuses": [] }),
            ),
            get(
                &format!("{RUNS}/actions/runs?head_sha={SHA}&per_page=50&page=1"),
                json!({ "total_count": runs.len(), "workflow_runs": runs }),
            ),
            jobs(61, "success"),
            jobs(63, "failure"),
            jobs(64, "success"),
        ],
    );
    let context = fixture.context.clone();
    let scope = cx.new(|cx| {
        ScopeSync::new(
            lycoris_state::CommitChecksScope {
                repo: RemoteRepo {
                    host: "github.com".to_owned(),
                    owner: "octo".to_owned(),
                    name: "widgets".to_owned(),
                },
                sha: SHA.to_owned(),
            },
            context,
            cx,
        )
    });
    cx.run_until_parked();
    fixture.held.hold();
    scope.update(cx, |scope, cx| scope.set_shown(true, cx));
    cx.run_until_parked();
    assert_eq!(
        fixture.held.release(cx),
        [
            format!("GET /repos/octo/widgets/commits/{SHA}/check-runs"),
            format!("GET /repos/octo/widgets/commits/{SHA}/status"),
        ],
        "the check runs and the statuses together"
    );
    assert_eq!(
        fixture.held.release(cx),
        ["GET /repos/octo/widgets/actions/runs"]
    );
    assert_eq!(
        fixture.held.release(cx),
        [
            "GET /repos/octo/widgets/actions/runs/61/jobs",
            "GET /repos/octo/widgets/actions/runs/63/jobs",
            "GET /repos/octo/widgets/actions/runs/64/jobs",
        ],
        "one round trip for the jobs, none for the superseded or the skipped run"
    );
    scope.read_with(cx, |scope, _| {
        let checks = scope.value().expect("the checks");
        let listed: Vec<(u64, Vec<u64>, usize)> = checks
            .workflows
            .iter()
            .map(|workflow| {
                let jobs = workflow.jobs.iter().map(|job| job.id).collect();
                let steps = workflow.jobs.iter().map(|job| job.steps.len()).sum();
                (workflow.run.id, jobs, steps)
            })
            .collect();
        assert_eq!(
            listed,
            [
                (61, vec![610], 1),
                (62, vec![620, 621], 0),
                (63, vec![630], 1),
                (64, vec![640], 1),
            ]
        );
        let skipped = &checks.workflows[1].jobs;
        assert!(
            skipped
                .iter()
                .all(|job| job.state == lycoris_github::RunState::Skipped)
        );
        assert_eq!(checks.others.len(), 1, "Codecov's check");
    });
    fixture.assert_finished();
}

// ---------------------------------------------------------------------------------------
// Commit statuses beside the check runs.

/// The exchange of a GET of `url` sent with `validator` (`None`: without one), answered with
/// `status`, `etag` and `body`.
fn answered(
    url: &str,
    validator: Option<&str>,
    status: u16,
    etag: Option<&str>,
    body: Option<Value>,
) -> Value {
    let mut exchange = json!({
        "request": { "method": "GET", "url": url },
        "response": { "status": status, "headers": {} }
    });
    if let Some(validator) = validator {
        exchange["request"]["headers"] = json!({ "if-none-match": validator });
    }
    if let Some(etag) = etag {
        exchange["response"]["headers"]["etag"] = json!(etag);
    }
    if let Some(body) = body {
        exchange["response"]["body"] = body;
    }
    exchange
}

/// A commit status as the combined status lists it.
fn commit_status(id: u64, context: &str, state: &str, description: &str) -> Value {
    json!({
        "id": id, "context": context, "state": state, "description": description,
        "target_url": format!("https://ci.example.com/{context}"),
        "created_at": "2026-12-03T14:20:00Z", "updated_at": "2026-12-03T14:21:00Z"
    })
}

fn commit_checks(
    fixture: &Fixture,
    cx: &mut TestAppContext,
) -> Entity<ScopeSync<lycoris_state::CommitChecksScope>> {
    let context = fixture.context.clone();
    let scope = cx.new(|cx| {
        ScopeSync::new(
            lycoris_state::CommitChecksScope {
                repo: RemoteRepo {
                    host: "github.com".to_owned(),
                    owner: "octo".to_owned(),
                    name: "widgets".to_owned(),
                },
                sha: SHA.to_owned(),
            },
            context,
            cx,
        )
    });
    cx.run_until_parked();
    scope
}

/// The statuses of the scope's value: context, outcome, description.
fn statuses_of(
    scope: &Entity<ScopeSync<lycoris_state::CommitChecksScope>>,
    cx: &mut TestAppContext,
) -> Option<Vec<(String, lycoris_github::CheckOutcome, Option<String>)>> {
    scope.read_with(cx, |scope, _| {
        scope.value().map(|checks| {
            checks
                .statuses
                .iter()
                .map(|status| {
                    (
                        status.context.clone(),
                        status.outcome,
                        status.description.clone(),
                    )
                })
                .collect()
        })
    })
}

/// A commit whose CI reports through the statuses API alone has checks: its statuses. The
/// check runs and the statuses are asked together and revalidate each with its own ETag:
/// while both answer 304 nothing else is asked; when only a status changed, the check runs
/// (which answered 304) are read again and the value is rebuilt with the new status, and the
/// next fetch sends the new validators.
#[gpui::test]
fn a_commits_statuses_join_its_checks_and_revalidate_beside_them(cx: &mut TestAppContext) {
    use lycoris_github::CheckOutcome;

    const RUNS_1: &str = "W/\"runs-1\"";
    const STATUSES_1: &str = "W/\"statuses-1\"";
    const STATUSES_2: &str = "W/\"statuses-2\"";
    let runs_url = format!("{RUNS}/commits/{SHA}/check-runs?filter=latest&per_page=100");
    let status_url = format!("{RUNS}/commits/{SHA}/status?per_page=100");
    let no_runs = || json!({ "total_count": 0, "check_runs": [] });
    let deploy = || commit_status(2, "deploy/preview", "success", "Deployed");
    let building = json!({ "state": "pending", "statuses": [
        commit_status(1, "ci/build", "pending", "Build started"), deploy()
    ] });
    let failed = json!({ "state": "failure", "statuses": [
        commit_status(3, "ci/build", "failure", "Build failed"), deploy()
    ] });
    let fixture = fixture(
        cx,
        None,
        vec![
            // The first read.
            answered(&runs_url, None, 200, Some(RUNS_1), Some(no_runs())),
            answered(&status_url, None, 200, Some(STATUSES_1), Some(building)),
            // Nothing changed.
            answered(&runs_url, Some(RUNS_1), 304, Some(RUNS_1), None),
            answered(&status_url, Some(STATUSES_1), 304, Some(STATUSES_1), None),
            // The build failed: only the statuses answer, so the check runs are read again.
            answered(&runs_url, Some(RUNS_1), 304, Some(RUNS_1), None),
            answered(
                &status_url,
                Some(STATUSES_1),
                200,
                Some(STATUSES_2),
                Some(failed),
            ),
            answered(&runs_url, None, 200, Some(RUNS_1), Some(no_runs())),
            // The validators of that answer are the ones sent next.
            answered(&runs_url, Some(RUNS_1), 304, Some(RUNS_1), None),
            answered(&status_url, Some(STATUSES_2), 304, Some(STATUSES_2), None),
        ],
    );
    let scope = commit_checks(&fixture, cx);
    let both = [
        format!("GET /repos/octo/widgets/commits/{SHA}/check-runs"),
        format!("GET /repos/octo/widgets/commits/{SHA}/status"),
    ];
    fixture.held.hold();
    scope.update(cx, |scope, cx| scope.set_shown(true, cx));
    cx.run_until_parked();
    assert_eq!(fixture.held.release(cx), both, "asked together");
    let first = vec![
        (
            "ci/build".to_owned(),
            CheckOutcome::Pending,
            Some("Build started".to_owned()),
        ),
        (
            "deploy/preview".to_owned(),
            CheckOutcome::Success,
            Some("Deployed".to_owned()),
        ),
    ];
    assert_eq!(statuses_of(&scope, cx), Some(first.clone()));
    scope.read_with(cx, |scope, _| {
        let checks = scope.value().expect("the checks");
        assert!(!checks.is_empty(), "statuses alone are checks");
        assert!(checks.any_pending(), "a pending status keeps the poll");
        assert!(checks.workflows.is_empty() && checks.others.is_empty());
    });

    scope.update(cx, ScopeSync::refresh);
    cx.run_until_parked();
    assert_eq!(fixture.held.release(cx), both);
    assert_eq!(
        fixture.held.in_flight(),
        Vec::<String>::new(),
        "two 304s ask nothing more"
    );
    assert_eq!(statuses_of(&scope, cx), Some(first));

    scope.update(cx, ScopeSync::refresh);
    cx.run_until_parked();
    assert_eq!(fixture.held.release(cx), both);
    assert_eq!(
        fixture.held.release(cx),
        [format!("GET /repos/octo/widgets/commits/{SHA}/check-runs")],
        "the half that answered 304 is read again"
    );
    assert_eq!(
        statuses_of(&scope, cx),
        Some(vec![
            (
                "ci/build".to_owned(),
                CheckOutcome::Failure,
                Some("Build failed".to_owned()),
            ),
            (
                "deploy/preview".to_owned(),
                CheckOutcome::Success,
                Some("Deployed".to_owned()),
            ),
        ])
    );
    assert!(
        !scope.read_with(cx, |scope, _| {
            scope
                .value()
                .is_some_and(lycoris_state::CommitChecks::any_pending)
        }),
        "nothing is pending any more"
    );

    scope.update(cx, ScopeSync::refresh);
    cx.run_until_parked();
    assert_eq!(fixture.held.release(cx), both);
    assert_eq!(fixture.held.in_flight(), Vec::<String>::new());
    fixture.assert_finished();
}

/// A token that may read checks but not statuses still gets its checks: the refused read is
/// not the scope's problem, and a later fetch that finds the check runs unchanged asks
/// nothing more (it does not read them again for statuses it cannot have). The refusal is
/// remembered for the token, so the later fetch does not ask for the statuses either.
#[gpui::test]
fn statuses_the_account_may_not_read_leave_the_checks_showing(cx: &mut TestAppContext) {
    const RUNS_1: &str = "W/\"runs-1\"";
    let runs_url = format!("{RUNS}/commits/{SHA}/check-runs?filter=latest&per_page=100");
    let status_url = format!("{RUNS}/commits/{SHA}/status?per_page=100");
    let codecov = json!({
        "id": 900, "name": "codecov/patch", "status": "completed", "conclusion": "success",
        "started_at": null, "completed_at": null, "details_url": "https://codecov.example/x",
        "html_url": null, "app": { "slug": "codecov", "name": "Codecov" },
        "output": { "title": null, "summary": null, "text": null, "annotations_count": 0 }
    });
    let refused = || {
        answered(
            &status_url,
            None,
            403,
            None,
            Some(json!({ "message": "Resource not accessible by personal access token" })),
        )
    };
    let fixture = fixture(
        cx,
        None,
        vec![
            answered(
                &runs_url,
                None,
                200,
                Some(RUNS_1),
                Some(json!({ "total_count": 1, "check_runs": [codecov] })),
            ),
            refused(),
            answered(&runs_url, Some(RUNS_1), 304, Some(RUNS_1), None),
        ],
    );
    let scope = commit_checks(&fixture, cx);
    let both = [
        format!("GET /repos/octo/widgets/commits/{SHA}/check-runs"),
        format!("GET /repos/octo/widgets/commits/{SHA}/status"),
    ];
    fixture.held.hold();
    scope.update(cx, |scope, cx| scope.set_shown(true, cx));
    cx.run_until_parked();
    assert_eq!(fixture.held.release(cx), both);
    let shown = |cx: &mut TestAppContext| {
        scope.read_with(cx, |scope, _| {
            assert_eq!(scope.problem(), None, "the refused statuses are no problem");
            let checks = scope.value().expect("the checks");
            (checks.others.len(), checks.statuses.len())
        })
    };
    assert_eq!(shown(cx), (1, 0), "Codecov's check, no statuses");

    scope.update(cx, ScopeSync::refresh);
    cx.run_until_parked();
    assert_eq!(
        fixture.held.release(cx),
        [both[0].clone()],
        "the refused statuses are not asked for again"
    );
    assert_eq!(
        fixture.held.in_flight(),
        Vec::<String>::new(),
        "unchanged check runs are not read again"
    );
    assert_eq!(shown(cx), (1, 0));
    fixture.assert_finished();
}
