//! An issue's detail over the replay transport: revalidated behind a conditional REST probe of
//! the issue, so an issue that did not change costs free 304s, not a GraphQL query a minute.
//!
//! The probe exchanges are hand-written from docs.github.com "REST API endpoints for issues"
//! (`GET /repos/{owner}/{repo}/issues/{issue_number}`) and "Best practices for using the REST
//! API" (conditional requests), API version 2026-03-10, read 2026-12-04; the GraphQL answers
//! are `lycoris-github`'s `issues_detail` fixture. Repositories and people are fictional.
//!
//! An older GitHub Enterprise Server: the answers are `lycoris-github`'s
//! `issues_ghes_list` and `issues_ghes_detail` fixtures, whose `source` documents the shape of
//! a schema refusal; the meta and user exchanges follow `enterprise_server.rs`.

use std::sync::Arc;

use gpui::{AppContext as _, TestAppContext};
use lycoris_github::{Host, ReplayTransport, RepoRef, Secret, Subscription};
use lycoris_state::{
    Capabilities, GitHubContext, GitHubWrites, IssueDetailScope, IssueListScope, IssueTab,
    ScopeSync, WindowActivity,
};
use lycoris_store::{AccountKey, CacheDb, DataDb, MemoryStore};
use serde_json::{Value, json};

use crate::support::{FakeGh, advance, replay, session, temp_paths, viewer_exchange};

const TOKEN: &str = "ghp_FAKEissuetoken";
const ISSUE: &str = "https://api.github.com/repos/octo-org/hello-world/issues/231";

/// The `issues_detail` fixture's exchanges (the detail and its second timeline page).
fn detail_exchanges() -> Vec<Value> {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../lycoris-github/tests/fixtures/issues_detail.json"
    ))
    .unwrap();
    fixture["exchanges"].as_array().unwrap().clone()
}

/// The probe of issue 231: answered 200 with `etag`, or 304 when asked with `if_none_match`.
fn probe(if_none_match: Option<&str>, etag: &str) -> Value {
    let mut request = json!({ "method": "GET", "url": ISSUE });
    let response = match if_none_match {
        Some(tag) => {
            request["headers"] = json!({ "if-none-match": tag });
            json!({ "status": 304, "headers": { "etag": etag } })
        }
        None => json!({
            "status": 200,
            "headers": { "etag": etag },
            "body": { "number": 231, "state": "open", "updated_at": "2026-12-04T08:00:00Z" }
        }),
    };
    json!({ "request": request, "response": response })
}

#[gpui::test]
fn an_unchanged_issue_is_probed_not_read_again(cx: &mut TestAppContext) {
    let mut exchanges = vec![viewer_exchange(TOKEN, "octocat"), probe(None, "W/\"i1\"")];
    exchanges.extend(detail_exchanges());
    exchanges.extend((0..4).map(|_| probe(Some("W/\"i1\""), "W/\"i1\"")));
    let transport = replay(Value::Array(exchanges));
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
    let data = Arc::new(DataDb::open(&paths).unwrap());
    let context = GitHubContext {
        session: session.clone(),
        cache: Arc::new(CacheDb::open(&paths).unwrap()),
        writes: cx.new(|_| GitHubWrites::new(session.clone(), data)),
        activity: cx.new(|_| WindowActivity::new()),
        capabilities: cx.new(|_| Capabilities::new()),
    };
    let scope = IssueDetailScope {
        host: "github.com".to_owned(),
        repo: RepoRef::new("octo-org", "hello-world"),
        number: 231,
    };
    let detail = cx.new(|cx| ScopeSync::new(scope, context, cx));
    detail.update(cx, |detail, cx| detail.set_shown(true, cx));
    cx.run_until_parked();
    assert_eq!(
        detail.read_with(cx, |detail, _| detail
            .value()
            .map(|value| value.detail.summary.number)),
        Some(231)
    );

    // Four minutes on screen: a probe a minute, each a 304.
    advance(cx, 4 * 60 * 1000);

    let requests: Vec<String> = transport
        .requests()
        .iter()
        .skip(1)
        .map(|request| format!("{} {}", request.method(), request.url().path()))
        .collect();
    let probes = requests
        .iter()
        .filter(|request| *request == "GET /repos/octo-org/hello-world/issues/231")
        .count();
    let queries = requests
        .iter()
        .filter(|request| *request == "POST /graphql")
        .count();
    assert_eq!(probes, 5, "on open, then every minute");
    assert_eq!(
        queries, 2,
        "the detail and its second timeline page, once: {requests:?}"
    );
    assert_eq!(transport.unused(), Vec::<String>::new());
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// An issue kept by a version that did not ask whether the viewer follows it is read again
/// although GitHub would answer "unchanged", and only once.
#[gpui::test]
fn an_issue_kept_without_the_newer_fields_is_read_again_once(cx: &mut TestAppContext) {
    // The fixture was recorded without them: what an older version kept.
    let mut with_fields = detail_exchanges();
    for exchange in &mut with_fields {
        let issue = &mut exchange["response"]["body"]["data"]["repository"]["issue"];
        issue["viewerCanSubscribe"] = json!(true);
        issue["viewerSubscription"] = json!("SUBSCRIBED");
    }
    let mut exchanges = vec![viewer_exchange(TOKEN, "octocat"), probe(None, "W/\"i1\"")];
    exchanges.extend(detail_exchanges());
    exchanges.push(probe(None, "W/\"i1\""));
    exchanges.extend(with_fields);
    exchanges.push(probe(Some("W/\"i1\""), "W/\"i1\""));
    let transport = replay(Value::Array(exchanges));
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
    let data = Arc::new(DataDb::open(&paths).unwrap());
    let context = GitHubContext {
        session: session.clone(),
        cache: Arc::new(CacheDb::open(&paths).unwrap()),
        writes: cx.new(|_| GitHubWrites::new(session.clone(), data)),
        activity: cx.new(|_| WindowActivity::new()),
        capabilities: cx.new(|_| Capabilities::new()),
    };
    // Each start of the app opens the issue from what the last one kept.
    let mut open = || {
        let scope = IssueDetailScope {
            host: "github.com".to_owned(),
            repo: RepoRef::new("octo-org", "hello-world"),
            number: 231,
        };
        let detail = cx.new(|cx| ScopeSync::new(scope, context.clone(), cx));
        detail.update(cx, |detail, cx| detail.set_shown(true, cx));
        cx.run_until_parked();
        detail.read_with(cx, |detail, _| {
            detail.value().and_then(|value| value.detail.subscription)
        })
    };
    assert_eq!(open(), None);
    assert_eq!(open(), Some(Subscription::Subscribed));
    assert_eq!(open(), Some(Subscription::Subscribed));
    assert_eq!(transport.unmatched(), Vec::<String>::new());
    assert_eq!(transport.unused(), Vec::<String>::new());
}

/// A detail hidden and shown again within the minute its answer stays good asks nothing on
/// show, and its next probe comes when the dropped poll was due, a minute after the last
/// answer, not a minute after the show.
#[gpui::test]
fn a_detail_shown_again_polls_when_its_poll_was_due(cx: &mut TestAppContext) {
    let mut exchanges = vec![viewer_exchange(TOKEN, "octocat"), probe(None, "W/\"i1\"")];
    exchanges.extend(detail_exchanges());
    exchanges.push(probe(Some("W/\"i1\""), "W/\"i1\""));
    let transport = replay(Value::Array(exchanges));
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
    let data = Arc::new(DataDb::open(&paths).unwrap());
    let context = GitHubContext {
        session: session.clone(),
        cache: Arc::new(CacheDb::open(&paths).unwrap()),
        writes: cx.new(|_| GitHubWrites::new(session.clone(), data)),
        activity: cx.new(|_| WindowActivity::new()),
        capabilities: cx.new(|_| Capabilities::new()),
    };
    let scope = IssueDetailScope {
        host: "github.com".to_owned(),
        repo: RepoRef::new("octo-org", "hello-world"),
        number: 231,
    };
    let detail = cx.new(|cx| ScopeSync::new(scope, context, cx));
    let probes = || {
        transport
            .requests()
            .iter()
            .filter(|request| request.url().path() == "/repos/octo-org/hello-world/issues/231")
            .count()
    };
    detail.update(cx, |detail, cx| detail.set_shown(true, cx));
    cx.run_until_parked();
    assert_eq!(probes(), 1, "on open");

    advance(cx, 30 * 1000);
    detail.update(cx, |detail, cx| detail.set_shown(false, cx));
    advance(cx, 10 * 1000);
    detail.update(cx, |detail, cx| detail.set_shown(true, cx));
    cx.run_until_parked();
    assert_eq!(
        probes(),
        1,
        "shown again 40 s after its answer: nothing asked"
    );

    advance(cx, 19 * 1000);
    assert_eq!(probes(), 1, "59 s after the answer");
    advance(cx, 1000);
    assert_eq!(
        probes(),
        2,
        "a minute after the answer, as the dropped poll was due"
    );
    assert_eq!(transport.unused(), Vec::<String>::new());
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

// ---------------------------------------------------------------------------------------
// An older GitHub Enterprise Server

const SERVER: &str = "ghe.example.com";
const MONA: &str = "ghp_FAKEolderservermona";
const HUBOT: &str = "ghp_FAKEolderserverhubot";

/// The exchanges of a `lycoris-github` fixture.
fn fixture_exchanges(text: &str) -> Vec<Value> {
    let fixture: Value = serde_json::from_str(text).unwrap();
    fixture["exchanges"].as_array().unwrap().clone()
}

/// A `GET` under the server's REST root answered 200 with `body`.
fn server_get(path: &str, token: Option<&str>, body: &Value) -> Value {
    let mut request = json!({
        "method": "GET",
        "url": format!("https://{SERVER}/api/v3/{path}")
    });
    if let Some(token) = token {
        request["headers"] = json!({ "authorization": format!("Bearer {token}") });
    }
    json!({
        "request": request,
        "response": { "status": 200, "headers": { "etag": "W/\"e1\"" }, "body": body }
    })
}

/// The GraphQL operation names `transport` received, in order.
fn operations(transport: &ReplayTransport) -> Vec<String> {
    transport
        .requests()
        .iter()
        .filter_map(|request| serde_json::from_slice::<Value>(request.body_bytes()).ok())
        .filter_map(|body| body["operationName"].as_str().map(str::to_owned))
        .collect()
}

/// A server whose schema refuses the full issue documents: the Open list is read from the
/// basic document after one refusal and shows its rows without the extras; the Closed list,
/// a later page read by another account of the same server, and that account's own reads
/// then ask for the basic documents alone. The same holds for the issue's detail. So each
/// full document is refused once per run, whichever account asks.
#[gpui::test]
fn an_older_server_lists_issues_without_extras_and_is_not_asked_twice_per_run(
    cx: &mut TestAppContext,
) {
    let list = fixture_exchanges(include_str!(
        "../../../lycoris-github/tests/fixtures/issues_ghes_list.json"
    ));
    let detail = fixture_exchanges(include_str!(
        "../../../lycoris-github/tests/fixtures/issues_ghes_detail.json"
    ));
    // The Closed list: the basic first page again, asked for the closed issues.
    let mut closed = list[1].clone();
    closed["request"]["body"]["variables"]["states"] = json!(["CLOSED"]);
    let user = |token: &str, login: &str| {
        server_get(
            "user",
            Some(token),
            &json!({ "login": login, "id": 3, "name": null, "avatar_url": "" }),
        )
    };
    let issues = "repos/octo-org/hello-world/issues";
    let list_probe = || {
        server_get(
            &format!("{issues}?state=all&sort=updated&direction=desc&per_page=1"),
            None,
            &json!([]),
        )
    };
    let mut exchanges = vec![
        server_get(
            "meta",
            None,
            &json!({ "verifiable_password_authentication": false, "installed_version": "3.20.0" }),
        ),
        user(MONA, "mona"),
        user(HUBOT, "hubot"),
        // The Open list: probed, refused, read from the basic document.
        list_probe(),
        list[0].clone(),
        list[1].clone(),
        // The Closed list and the Open list's second page: basic at once.
        list_probe(),
        closed,
        list[2].clone(),
        // The issue: probed, refused, read from the basic documents.
        server_get(
            &format!("{issues}/231"),
            None,
            &json!({ "number": 231, "state": "open", "updated_at": "2026-12-04T08:00:00Z" }),
        ),
    ];
    // The refusal, then the basic detail and its second page, twice (the second account's).
    exchanges.extend(detail[..5].iter().cloned());
    let transport = replay(Value::Array(exchanges));
    let (_, session) = session(
        cx,
        Arc::new(MemoryStore::new()),
        transport.clone(),
        Arc::new(FakeGh::default()),
    );
    for token in [MONA, HUBOT] {
        let task = session.update(cx, |session, cx| {
            session.sign_in_with_token(
                Host::from_address(SERVER).unwrap(),
                Secret::new(token.to_owned()),
                cx,
            )
        });
        cx.run_until_parked();
        cx.foreground_executor().block_test(task).unwrap();
    }
    let (_root, paths) = temp_paths();
    let data = Arc::new(DataDb::open(&paths).unwrap());
    let context = GitHubContext {
        session: session.clone(),
        cache: Arc::new(CacheDb::open(&paths).unwrap()),
        writes: cx.new(|_| GitHubWrites::new(session.clone(), data)),
        activity: cx.new(|_| WindowActivity::new()),
        capabilities: cx.new(|_| Capabilities::new()),
    };
    let repo = RepoRef::new("octo-org", "hello-world");
    let hubot = session
        .read_with(cx, |session, _| {
            session.client_for_account(&AccountKey::new(SERVER, "hubot"))
        })
        .expect("the second account is signed in");

    // The Open list, by the server's default account.
    let open_scope = IssueListScope::new(SERVER, repo.clone(), IssueTab::Open, "");
    let open = cx.new(|cx| ScopeSync::new(open_scope.clone(), context.clone(), cx));
    open.update(cx, |open, cx| open.set_shown(true, cx));
    cx.run_until_parked();
    let shown = open
        .read_with(cx, |open, _| open.value().cloned())
        .expect("the list is shown, not an error");
    assert_eq!(
        shown
            .issues
            .iter()
            .map(|issue| issue.number)
            .collect::<Vec<_>>(),
        [231, 230]
    );
    assert_eq!(shown.total, Some(3));
    assert!(
        shown.pinned.is_empty(),
        "no pinned issues without the extras"
    );
    assert!(
        shown.issues.iter().all(|issue| issue.issue_type.is_none()),
        "and no issue types"
    );
    assert_eq!(operations(&transport), ["IssueList", "IssueListBasic"]);

    // The Closed list, and the Open list's next page read with the other account's client.
    let closed_scope = IssueListScope::new(SERVER, repo.clone(), IssueTab::Closed, "");
    let closed = cx.new(|cx| ScopeSync::new(closed_scope, context.clone(), cx));
    closed.update(cx, |closed, cx| closed.set_shown(true, cx));
    cx.run_until_parked();
    assert!(closed.read_with(cx, |closed, _| closed.value().is_some()));
    let cursor = shown.next.expect("the list has a second page");
    let page = futures::executor::block_on(open_scope.page(hubot.clone(), cursor)).unwrap();
    assert_eq!(page.issues.len(), 1);
    assert_eq!(
        operations(&transport)[2..],
        ["IssueListBasic", "IssueListBasic"],
        "the full list is not asked for again, by either account"
    );

    // The issue's detail: refused once, then basic for both accounts.
    let detail_scope = IssueDetailScope {
        host: SERVER.to_owned(),
        repo: repo.clone(),
        number: 231,
    };
    let issue = cx.new(|cx| ScopeSync::new(detail_scope, context, cx));
    issue.update(cx, |issue, cx| issue.set_shown(true, cx));
    cx.run_until_parked();
    let value = issue
        .read_with(cx, |issue, _| issue.value().cloned())
        .expect("the issue is shown, not an error");
    assert_eq!(value.detail.summary.number, 231);
    assert_eq!(value.detail.linked_pulls.len(), 1);
    assert!(value.detail.sub_issues.is_empty());
    assert!(value.detail.blocked_by.is_empty());
    assert_eq!(value.detail.fields, []);
    assert_eq!(value.detail.linked_branches, []);
    let (again, _) = futures::executor::block_on(hubot.issue_detail(&repo, 231)).unwrap();
    assert_eq!(again, value.detail);
    assert_eq!(
        operations(&transport)[4..],
        [
            "IssueDetail",
            "IssueDetailBasic",
            "IssueTimelineBasic",
            "IssueDetailBasic",
            "IssueTimelineBasic"
        ],
        "the full detail is refused once in the run"
    );
    assert_eq!(transport.unused(), Vec::<String>::new());
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}
