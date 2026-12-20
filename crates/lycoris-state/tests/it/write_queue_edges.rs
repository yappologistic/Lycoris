//! Write-queue, scope and inbox edges. Discarding a queued write rolls its edit back; a 409
//! reads as "changed on GitHub"; a retried write goes behind the writes already queued; a
//! change made on GitHub after a confirmed edit shows; and marking a saved thread done
//! unsaves it.
//!
//! Exchanges follow docs.github.com (API version 2026-03-10, read 2026-12-04): "Update an issue"
//! (`PATCH /repos/{owner}/{repo}/issues/{issue_number}`), conditional requests with
//! `If-None-Match`, and "Mark a thread as done" (`DELETE /notifications/threads/{id}`, 204).
//! Repositories, people and titles are fictional.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt as _;
use futures::channel::oneshot;
use futures::future::BoxFuture;
use gpui::{AppContext as _, Entity, TestAppContext};
use lycoris_github::{
    ApiError, Client, Host, ReplayTransport, Request, Response, Secret, ThreadId, Transport,
    TransportError, WriteRequest,
};
use lycoris_state::{
    Capabilities, FetchContext, GitHubContext, GitHubScope, GitHubWrites, Inbox, NewWrite,
    ProbeRequest, ScopeAnswer, ScopeSync, ThreadKey, WindowActivity, WriteError, WriteState,
};
use lycoris_store::{
    AccountKey, CacheDb, CachedDetail, DataDb, MemoryStore, StoreError, SyncState,
};
use parking_lot::Mutex;
use serde_json::{Value, json};

use crate::support::{FakeGh, replay, session, temp_paths, viewer_exchange};

const TOKEN: &str = "ghp_FAKEg5writestoken";
const PROBE: &str = "https://api.github.com/repos/octo/widgets/issues?per_page=1";
const SYNC_KEY: &str = "https://api.github.com/repos/octo/widgets/issues/7";

/// The title of issue 7 on `octo/widgets`: probed over REST, fetched over GraphQL.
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
        Some(Duration::from_secs(60))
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

fn probe(etag: &str, new_etag: &str) -> Value {
    json!({
        "request": { "method": "GET", "url": PROBE, "headers": { "if-none-match": etag } },
        "response": {
            "status": 200,
            "headers": { "etag": new_etag, "x-ratelimit-remaining": "4990" },
            "body": [{ "number": 7 }]
        }
    })
}

/// `exchange` asked without validators.
fn unconditional(mut exchange: Value) -> Value {
    if let Some(request) = exchange["request"].as_object_mut() {
        request.remove("headers");
    }
    exchange
}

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

/// The replay behind a gate: reads pass; while `holding`, each write waits until the test
/// lets it through (`release_next`), so the order writes leave in is observable.
#[derive(Clone)]
struct Gate {
    replay: Arc<ReplayTransport>,
    holding: Arc<Mutex<bool>>,
    waiting: Arc<Mutex<VecDeque<oneshot::Sender<()>>>>,
}

impl Gate {
    fn release_next(&self) {
        let next = self.waiting.lock().pop_front();
        if let Some(open) = next {
            let _ = open.send(());
        }
    }

    /// Forgets the held writes: they never reach GitHub (the app quit while they were held).
    fn drop_held(&self) {
        self.waiting.lock().clear();
    }
}

impl Transport for Gate {
    fn send(&self, request: Request) -> BoxFuture<'static, Result<Response, TransportError>> {
        if request.method().as_str() == "GET" || !*self.holding.lock() {
            return self.replay.send(request);
        }
        let (open, opened) = oneshot::channel();
        self.waiting.lock().push_back(open);
        let replay = self.replay.clone();
        async move {
            match opened.await {
                Ok(()) => replay.send(request).await,
                Err(_) => futures::future::pending().await,
            }
        }
        .boxed()
    }
}

struct Fixture {
    context: GitHubContext,
    data: Arc<DataDb>,
    replay: Arc<ReplayTransport>,
    gate: Gate,
    _root: tempfile::TempDir,
}

impl Fixture {
    fn hold_writes(&self, holding: bool) {
        *self.gate.holding.lock() = holding;
    }

    fn scope(&self, cx: &mut TestAppContext) -> Entity<ScopeSync<IssueTitle>> {
        let context = self.context.clone();
        let scope = cx.new(|cx| ScopeSync::new(IssueTitle, context, cx));
        cx.run_until_parked();
        scope
    }

    /// The titles the writes that reached GitHub asked for, in order.
    fn sent_titles(&self) -> Vec<String> {
        self.replay
            .requests()
            .iter()
            .filter(|request| request.method().as_str() == "PATCH")
            .map(|request| {
                let body: Value = serde_json::from_slice(request.body_bytes()).unwrap();
                body["title"].as_str().unwrap_or_default().to_owned()
            })
            .collect()
    }
}

/// Signed in to github.com as `octocat`, the cache holding issue 7 titled "Spin the widget"
/// (probe ETag `W/"1"`), and `exchanges` answering what follows.
fn fixture(cx: &mut TestAppContext, exchanges: Vec<Value>) -> Fixture {
    let mut all = vec![viewer_exchange(TOKEN, "octocat")];
    all.extend(exchanges);
    let replay = replay(Value::Array(all));
    let gate = Gate {
        replay: replay.clone(),
        holding: Arc::new(Mutex::new(false)),
        waiting: Arc::new(Mutex::new(VecDeque::new())),
    };
    let (_, session) = session(
        cx,
        Arc::new(MemoryStore::new()),
        Arc::new(gate.clone()),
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
    cache.put_detail(&detail("Spin the widget")).unwrap();
    let validators = SyncState {
        etag: Some("W/\"1\"".to_owned()),
        synced_at: chrono::Utc::now(),
        ..SyncState::default()
    };
    cache.set_sync_state(SYNC_KEY, &validators).unwrap();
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
        gate,
        _root: root,
    }
}

fn value(scope: &Entity<ScopeSync<IssueTitle>>, cx: &mut TestAppContext) -> Option<String> {
    scope.read_with(cx, |scope, _| scope.value().cloned())
}

#[gpui::test]
fn discarding_a_queued_write_rolls_its_edit_back(cx: &mut TestAppContext) {
    let fixture = fixture(cx, Vec::new());
    fixture.hold_writes(true);
    let scope = fixture.scope(cx);
    let set = |title: &'static str| move |value: &mut String| *value = title.to_owned();

    // The first rename is on its way; the second waits behind it.
    let _first = scope.update(cx, |scope, cx| {
        scope.write(rename_write("Spin it"), set("Spin it"), cx)
    });
    let _second = scope.update(cx, |scope, cx| {
        scope.write(rename_write("Spin it faster"), set("Spin it faster"), cx)
    });
    cx.run_until_parked();
    assert_eq!(value(&scope, cx).as_deref(), Some("Spin it faster"));
    let queued = fixture.context.writes.read_with(cx, |writes, _| {
        writes
            .entries()
            .into_iter()
            .find(|entry| entry.state == WriteState::Queued)
            .map(|entry| entry.id)
    });
    let queued = queued.expect("the second rename is queued");

    fixture
        .context
        .writes
        .update(cx, |writes, cx| writes.discard(queued, cx));
    cx.run_until_parked();
    assert_eq!(
        value(&scope, cx).as_deref(),
        Some("Spin it"),
        "the discarded rename no longer shows; the one being sent still does"
    );
    assert_eq!(fixture.sent_titles(), Vec::<String>::new());
}

#[gpui::test]
fn a_conflict_reads_as_changed_on_github_and_rolls_back(cx: &mut TestAppContext) {
    let fixture = fixture(
        cx,
        vec![rename("Spin it", 409, json!({ "message": "Conflict" }))],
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
    let error = cx.foreground_executor().block_test(result).unwrap_err();
    assert_eq!(error, WriteError::Changed, "{error}");
    assert_eq!(value(&scope, cx).as_deref(), Some("Spin the widget"));
}

#[gpui::test]
fn a_retried_write_goes_behind_the_writes_already_queued(cx: &mut TestAppContext) {
    let fixture = fixture(
        cx,
        vec![
            rename("First", 200, json!({ "number": 7 })),
            rename("Second", 200, json!({ "number": 7 })),
            rename("Left at quit", 200, json!({ "number": 7 })),
        ],
    );
    fixture.hold_writes(true);
    // A previous run quits while its write is held.
    fixture.context.writes.update(cx, |writes, cx| {
        writes.submit(rename_write("Left at quit"), cx)
    });
    cx.run_until_parked();
    fixture.gate.drop_held();

    let session = fixture.context.session.clone();
    let data = fixture.data.clone();
    let next_run = cx.new(|cx| {
        let mut writes = GitHubWrites::new(session, data);
        writes.load(cx);
        writes
    });
    cx.run_until_parked();
    let left = next_run.read_with(cx, |writes, _| writes.entries()[0].id);

    // This run sends "First" (held at the gate) with "Second" queued, then the user retries.
    next_run.update(cx, |writes, cx| {
        writes.submit(rename_write("First"), cx);
        writes.submit(rename_write("Second"), cx);
    });
    cx.run_until_parked();
    next_run.update(cx, |writes, cx| writes.retry(left, cx));
    cx.run_until_parked();
    for _ in 0..3 {
        fixture.gate.release_next();
        cx.run_until_parked();
    }
    assert_eq!(fixture.sent_titles(), ["First", "Second", "Left at quit"]);
    assert_eq!(fixture.replay.unmatched(), Vec::<String>::new());
}

#[gpui::test]
fn a_change_on_github_after_a_confirmed_edit_shows(cx: &mut TestAppContext) {
    let fixture = fixture(
        cx,
        vec![
            rename("Spin it", 200, json!({ "number": 7, "title": "Spin it" })),
            // The refetch after a write skips the probe; the refresh after it does not.
            unconditional(probe("W/\"1\"", "W/\"2\"")),
            fetch("Spin it"),
            probe("W/\"2\"", "W/\"3\""),
            fetch("Renamed by a teammate"),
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

    // The confirmed edit is in the refetched value; it must not mask a later rename.
    scope.update(cx, ScopeSync::refresh);
    cx.run_until_parked();
    assert_eq!(value(&scope, cx).as_deref(), Some("Renamed by a teammate"));
    assert_eq!(fixture.replay.unused(), Vec::<String>::new());
}

const LISTING: &str = "https://api.github.com/notifications?all=true&is_done=false&per_page=50";

fn listing(if_none_match: Option<&str>, etag: &str, threads: &[Value]) -> Value {
    let mut request = json!({ "method": "GET", "url": LISTING });
    if let Some(tag) = if_none_match {
        request["headers"] = json!({ "if-none-match": tag });
    }
    json!({
        "request": request,
        "response": {
            "status": 200,
            "headers": {
                "etag": etag,
                "last-modified": "Fri, 04 Dec 2026 15:20:36 GMT",
                "x-poll-interval": "60"
            },
            "body": threads
        }
    })
}

fn thread_31() -> Value {
    json!({
        "id": "31",
        "repository": { "name": "scheduler", "full_name": "octo-org/scheduler" },
        "subject": {
            "title": "Thread 31",
            "url": "https://api.github.com/repos/octo-org/scheduler/issues/77",
            "latest_comment_url": null,
            "type": "Issue"
        },
        "reason": "comment",
        "unread": true,
        "updated_at": "2026-12-04T15:00:00Z",
        "last_read_at": null,
        "url": "https://api.github.com/notifications/threads/31"
    })
}

#[gpui::test]
fn marking_a_saved_thread_done_unsaves_it(cx: &mut TestAppContext) {
    let viewer = json!({
        "request": {
            "method": "GET",
            "url": "https://api.github.com/user",
            "headers": { "authorization": format!("Bearer {TOKEN}") }
        },
        "response": {
            "status": 200,
            "headers": { "x-oauth-scopes": "notifications, repo" },
            "body": { "login": "octocat", "id": 1, "name": null,
                      "avatar_url": "https://avatars.githubusercontent.com/u/1?v=4" }
        }
    });
    let transport = replay(json!([
        viewer,
        listing(None, "W/\"e1\"", &[thread_31()]),
        {
            "request": { "method": "DELETE", "url": "https://api.github.com/notifications/threads/31" },
            "response": { "status": 204 }
        },
        listing(Some("W/\"e1\""), "W/\"e2\"", &[]),
    ]));
    let (_, session) = session(
        cx,
        Arc::new(MemoryStore::new()),
        transport.clone(),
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
    let (_root, paths) = temp_paths();
    let cache = Arc::new(CacheDb::open(&paths).unwrap());
    let data = Arc::new(DataDb::open(&paths).unwrap());
    let inbox = cx.new(|cx| {
        let writes = cx.new(|_| GitHubWrites::new(session.clone(), data.clone()));
        let context = GitHubContext {
            session: session.clone(),
            cache,
            writes,
            activity: cx.new(|_| WindowActivity::new()),
            capabilities: cx.new(|_| Capabilities::new()),
        };
        Inbox::new(context, data.clone(), cx)
    });
    cx.run_until_parked();
    let key = ThreadKey {
        host: "github.com".to_owned(),
        id: ThreadId::new("31"),
    };
    let account = AccountKey::new("github.com", "octocat");

    inbox.update(cx, |inbox, cx| {
        inbox.set_saved(std::slice::from_ref(&key), true, cx);
    });
    cx.run_until_parked();
    assert_eq!(data.saved_notifications(&account).unwrap().len(), 1);

    inbox.update(cx, |inbox, cx| inbox.mark_done(&[key], cx));
    cx.run_until_parked();
    assert_eq!(
        data.saved_notifications(&account).unwrap(),
        Vec::new(),
        "done takes it out of Saved too"
    );
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}
