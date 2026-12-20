//! Through the review threads' scope: a resolve shows at once and is
//! confirmed by the refetch that follows; a delete GitHub fails on (a 502) shows at once and
//! rolls back, the comment back where it was.
//!
//! The reads are `lycoris-github`'s `review_threads` fixture (two pages); the writes follow
//! docs.github.com/en/graphql/reference/mutations (`resolveReviewThread`,
//! `deletePullRequestReviewComment`, read 2026-12-05). People and ids are fictional.

use std::sync::Arc;

use gpui::{AppContext as _, Entity, TestAppContext};
use lycoris_git::RemoteRepo;
use lycoris_github::{CommentNodeId, Host, Secret, ThreadNodeId};
use lycoris_state::{
    Capabilities, GitHubContext, GitHubWrites, ReviewThreadsScope, ScopeSync, ThreadChange,
    WindowActivity, submit_thread_change,
};
use lycoris_store::{AccountKey, CacheDb, DataDb, MemoryStore};
use serde_json::{Value, json};

use crate::support::{FakeGh, replay, session, temp_paths, viewer_exchange};

const TOKEN: &str = "ghp_FAKEthreadstoken";

/// The fixture's two `ReviewThreads` pages.
fn thread_pages() -> Vec<Value> {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../lycoris-github/tests/fixtures/review_threads.json"
    ))
    .unwrap();
    fixture["exchanges"].as_array().unwrap().clone()
}

fn mutation(operation: &str, id: &str, status: u16, data: &Value) -> Value {
    json!({
        "request": { "method": "POST", "url": "https://api.github.com/graphql",
            "body": { "operationName": operation, "variables": { "id": id } } },
        "response": { "status": status, "body": { "data": data } }
    })
}

struct Fixture {
    threads: Entity<ScopeSync<ReviewThreadsScope>>,
    account: AccountKey,
    transport: Arc<lycoris_github::ReplayTransport>,
    _root: tempfile::TempDir,
}

fn open(cx: &mut TestAppContext, exchanges: Vec<Value>) -> Fixture {
    let transport = replay(Value::Array(exchanges));
    let (_, session) = session(
        cx,
        Arc::new(MemoryStore::new()),
        transport.clone(),
        Arc::new(FakeGh::default()),
    );
    let host = Host::new("github.com").unwrap();
    let task = session.update(cx, |session, cx| {
        session.sign_in_with_token(host.clone(), Secret::new(TOKEN.to_owned()), cx)
    });
    cx.run_until_parked();
    cx.foreground_executor().block_test(task).unwrap();
    let (root, paths) = temp_paths();
    let data = Arc::new(DataDb::open(&paths).unwrap());
    let context = GitHubContext {
        session: session.clone(),
        cache: Arc::new(CacheDb::open(&paths).unwrap()),
        writes: cx.new(|_| GitHubWrites::new(session.clone(), data)),
        activity: cx.new(|_| WindowActivity::new()),
        capabilities: cx.new(|_| Capabilities::new()),
    };
    let repo = RemoteRepo {
        host: "github.com".to_owned(),
        owner: "octocat".to_owned(),
        name: "Hello-World".to_owned(),
    };
    let threads = cx.new(|cx| ScopeSync::new(ReviewThreadsScope::new(repo, 1347), context, cx));
    threads.update(cx, |threads, cx| threads.set_shown(true, cx));
    cx.run_until_parked();
    Fixture {
        threads,
        account: AccountKey::new("github.com", "octocat"),
        transport,
        _root: root,
    }
}

fn change(fixture: &Fixture, change: ThreadChange, cx: &mut TestAppContext) -> gpui::Task<()> {
    let task = fixture.threads.update(cx, |threads, cx| {
        submit_thread_change(threads, fixture.account.clone(), change, cx)
    });
    let task = task.expect("the threads are loaded");
    cx.background_spawn(async move {
        let _ = task.await;
    })
}

fn comments_of(fixture: &Fixture, thread: &str, cx: &mut TestAppContext) -> Vec<String> {
    fixture.threads.read_with(cx, |threads, _| {
        threads.value().map_or_else(Vec::new, |value| {
            value.threads.get(thread).map_or_else(Vec::new, |thread| {
                thread
                    .comments
                    .iter()
                    .map(|comment| comment.id.clone())
                    .collect()
            })
        })
    })
}

#[gpui::test]
fn a_delete_github_fails_on_rolls_back(cx: &mut TestAppContext) {
    let mut exchanges = vec![viewer_exchange(TOKEN, "octocat")];
    exchanges.extend(thread_pages());
    exchanges.push(json!({
        "request": { "method": "POST", "url": "https://api.github.com/graphql",
            "body": { "operationName": "DeleteReviewComment",
                "variables": { "id": "PRRC_kwDOAAABmc000002" } } },
        "response": { "status": 502, "body_text": "Bad Gateway" }
    }));
    let fixture = open(cx, exchanges);
    let thread = "PRRT_kwDOAAABmc000001";
    assert_eq!(comments_of(&fixture, thread, cx).len(), 2);

    let sent = change(
        &fixture,
        ThreadChange::Delete(CommentNodeId::new("PRRC_kwDOAAABmc000002")),
        cx,
    );
    assert_eq!(
        comments_of(&fixture, thread, cx),
        ["PRRC_kwDOAAABmc000001"],
        "gone at once"
    );
    cx.run_until_parked();
    cx.foreground_executor().block_test(sent);
    assert_eq!(
        comments_of(&fixture, thread, cx),
        ["PRRC_kwDOAAABmc000001", "PRRC_kwDOAAABmc000002"],
        "back after the failure"
    );
    assert_eq!(fixture.transport.unmatched(), Vec::<String>::new());
    assert_eq!(fixture.transport.unused(), Vec::<String>::new());
}

#[gpui::test]
fn a_resolve_shows_at_once_and_the_refetch_confirms_it(cx: &mut TestAppContext) {
    let mut exchanges = vec![viewer_exchange(TOKEN, "octocat")];
    exchanges.extend(thread_pages());
    let thread = "PRRT_kwDOAAABmc000001";
    exchanges.push(mutation(
        "ResolveReviewThread",
        thread,
        200,
        &json!({ "resolveReviewThread": { "thread": { "id": thread, "isResolved": true } } }),
    ));
    // The confirmed write reads the threads again (no probe: the threads have none);
    // GitHub now reports the thread resolved.
    let mut pages = thread_pages();
    pages[0]["response"]["body"]["data"]["repository"]["pullRequest"]["reviewThreads"]["nodes"]
        [0]["isResolved"] = true.into();
    exchanges.extend(pages);
    let fixture = open(cx, exchanges);
    let resolved = |cx: &mut TestAppContext| {
        fixture.threads.read_with(cx, |threads, _| {
            threads
                .value()
                .and_then(|value| value.threads.get(thread).map(|thread| thread.resolved))
        })
    };
    assert_eq!(resolved(cx), Some(false));
    let sent = change(
        &fixture,
        ThreadChange::Resolve(ThreadNodeId::new(thread)),
        cx,
    );
    assert_eq!(resolved(cx), Some(true), "shown before GitHub answers");
    cx.run_until_parked();
    cx.foreground_executor().block_test(sent);
    assert_eq!(resolved(cx), Some(true), "confirmed by the refetch");
    assert_eq!(fixture.transport.unmatched(), Vec::<String>::new());
    assert_eq!(fixture.transport.unused(), Vec::<String>::new());
    let bodies: Vec<Value> = fixture
        .transport
        .requests()
        .iter()
        .filter_map(|request| serde_json::from_slice(request.body_bytes()).ok())
        .collect();
    let resolve = bodies
        .iter()
        .find(|body| body["operationName"] == "ResolveReviewThread")
        .unwrap();
    assert_eq!(resolve["variables"], json!({ "id": thread }), "body exact");
}

/// The threads have no probe and never poll: shown for an hour, they are read once, when
/// shown; the conversation's probe decides when they are read again (the app's
/// `ReviewThreads::follow_conversation`).
#[gpui::test]
fn the_threads_are_read_when_asked_and_never_poll(cx: &mut TestAppContext) {
    let mut exchanges = vec![viewer_exchange(TOKEN, "octocat")];
    exchanges.extend(thread_pages());
    let fixture = open(cx, exchanges);
    let reads = |fixture: &Fixture| fixture.transport.requests().len();
    let after_show = reads(&fixture);
    assert!(
        fixture
            .threads
            .read_with(cx, |threads, _| threads.value().is_some()),
        "read when shown"
    );
    for _ in 0..60 {
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(60));
        cx.run_until_parked();
    }
    assert_eq!(
        reads(&fixture),
        after_show,
        "an hour shown sends nothing more"
    );
    assert_eq!(fixture.transport.unmatched(), Vec::<String>::new());
    assert_eq!(fixture.transport.unused(), Vec::<String>::new());
}

/// Deleting a thread's only comment removes the thread, as on GitHub, and the count of
/// threads with it; applying it again changes nothing.
#[test]
fn deleting_the_only_comment_of_a_thread_removes_the_thread() {
    use lycoris_github::FromBody as _;
    let pages: Vec<Value> = thread_pages()
        .into_iter()
        .map(|exchange| exchange["response"]["body"]["data"].clone())
        .collect();
    let body = json!({ "pages": pages }).to_string();
    let mut threads = lycoris_github::ReviewThreads::from_body(body.as_bytes()).unwrap();
    let resolved = "PRRT_kwDOAAABmc000003";
    let only = threads
        .get(resolved)
        .expect("the resolved thread")
        .comments
        .clone();
    let [comment] = &only[..] else {
        panic!("the resolved thread has one comment, got {}", only.len());
    };
    let (count, total) = (threads.threads.len(), threads.total);

    let delete = ThreadChange::Delete(CommentNodeId::new(comment.id.clone()));
    delete.apply(&mut threads);
    assert!(threads.get(resolved).is_none(), "the thread goes with it");
    assert_eq!(threads.threads.len(), count - 1);
    assert_eq!(threads.total, total - 1);
    delete.apply(&mut threads);
    assert_eq!(
        threads.threads.len(),
        count - 1,
        "applying it twice changes nothing"
    );
}
