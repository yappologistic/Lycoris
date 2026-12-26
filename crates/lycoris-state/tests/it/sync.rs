//! The sync service: stale-while-revalidate over the cache, the polling cadence on
//! the test clock, and what offline, rate limits and a 401 do to it.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use gpui::{AppContext as _, Entity, TestAppContext};
use lycoris_github::{
    FromBody, Host, PullState, ReplayTransport, RepoRef, Request, Response, RollupState, Secret,
    Transport, TransportError,
};
use lycoris_state::{
    BranchTarget, Collaborators, Connectivity, NoticeCenter, OpenPullsState, RepoList,
    RepoListState, Session, SyncEvent, SyncService, SyncStatus,
};
use lycoris_store::{CacheDb, CachedResponse, MemoryStore};
use serde_json::{Value, json};

use crate::support::{FakeGh, replay, session, temp_paths, viewer_exchange};

const TOKEN: &str = "ghp_FAKEsynctoken";
const HEAD: &str = "6dcb09b5b57875f334f61aebed695e2e4193db5e";
const PULLS: &str = "https://api.github.com/repos/octocat/hello/pulls?head=octocat%3Afeature&state=all&sort=updated&direction=desc&per_page=10";
const PULLS_KEY: &str =
    "https://api.github.com/repos/octocat/hello/pulls?head=octocat:feature&state=all";

fn runs_url() -> String {
    format!("https://api.github.com/repos/octocat/hello/commits/{HEAD}/check-runs?per_page=100")
}

fn status_url() -> String {
    format!("https://api.github.com/repos/octocat/hello/commits/{HEAD}/status?per_page=100")
}

fn target(branch: &str) -> BranchTarget {
    BranchTarget {
        host: "github.com".to_owned(),
        repo: RepoRef::new("octocat", "hello"),
        branch: branch.to_owned(),
        pushed: Some(HEAD.to_owned()),
    }
}

/// One GET and its answer; `etag_in` is the `If-None-Match` it must carry.
fn get(
    url: &str,
    etag_in: Option<&str>,
    status: u16,
    etag_out: Option<&str>,
    body: Option<Value>,
) -> Value {
    let mut request = json!({ "method": "GET", "url": url });
    if let Some(etag) = etag_in {
        request["headers"] = json!({ "if-none-match": etag });
    }
    let mut response = json!({ "status": status });
    if let Some(etag) = etag_out {
        response["headers"] = json!({ "etag": etag });
    }
    if let Some(body) = body {
        response["body"] = body;
    }
    json!({ "request": request, "response": response })
}

fn pull(number: u64, state: &str, merged: bool) -> Value {
    json!({
        "number": number,
        "title": format!("Pull request {number}"),
        "state": state,
        "draft": false,
        "html_url": format!("https://github.com/octocat/hello/pull/{number}"),
        "user": { "login": "octocat" },
        "base": { "ref": "main" },
        "head": {
            "ref": "feature",
            "sha": HEAD,
            "repo": { "name": "hello", "owner": { "login": "octocat" } }
        },
        "updated_at": "2026-12-03T10:00:00Z",
        "merged_at": if merged { json!("2026-12-03T11:00:00Z") } else { Value::Null },
    })
}

fn runs(status: &str, conclusion: Option<&str>) -> Value {
    json!({
        "total_count": 1,
        "check_runs": [{
            "name": "build",
            "status": status,
            "conclusion": conclusion,
            "started_at": "2026-12-03T10:00:00Z",
            "completed_at": null,
            "details_url": null,
            "html_url": null,
            "app": { "slug": "github-actions" }
        }]
    })
}

fn no_statuses() -> Value {
    json!({ "state": "pending", "statuses": [] })
}

/// The first rollup of `HEAD`: one check, running.
fn running_checks() -> Vec<Value> {
    vec![
        get(
            &runs_url(),
            None,
            200,
            Some("W/\"r1\""),
            Some(runs("in_progress", None)),
        ),
        get(
            &status_url(),
            None,
            200,
            Some("W/\"s1\""),
            Some(no_statuses()),
        ),
    ]
}

/// The rollup unchanged since `r1`/`s1`.
fn unchanged_checks() -> Vec<Value> {
    vec![
        get(&runs_url(), Some("W/\"r1\""), 304, None, None),
        get(&status_url(), Some("W/\"s1\""), 304, None, None),
    ]
}

/// The check finished successfully since `r1`.
fn finished_checks() -> Vec<Value> {
    vec![
        get(
            &runs_url(),
            Some("W/\"r1\""),
            200,
            Some("W/\"r2\""),
            Some(runs("completed", Some("success"))),
        ),
        get(&status_url(), Some("W/\"s1\""), 304, None, None),
        get(
            &status_url(),
            None,
            200,
            Some("W/\"s1\""),
            Some(no_statuses()),
        ),
    ]
}

/// A transport that can be unplugged: while offline every request fails to connect.
#[derive(Debug)]
struct Unpluggable {
    replay: Arc<ReplayTransport>,
    offline: AtomicBool,
    attempts: parking_lot::Mutex<Vec<String>>,
}

impl Unpluggable {
    fn new(replay: Arc<ReplayTransport>) -> Arc<Unpluggable> {
        Arc::new(Unpluggable {
            replay,
            offline: AtomicBool::new(false),
            attempts: parking_lot::Mutex::new(Vec::new()),
        })
    }

    fn set_offline(&self, offline: bool) {
        self.offline.store(offline, Ordering::SeqCst);
    }

    /// Requests sent while offline whose URL contains `part`.
    fn failed_attempts(&self, part: &str) -> usize {
        self.attempts
            .lock()
            .iter()
            .filter(|url| url.contains(part))
            .count()
    }
}

impl Transport for Unpluggable {
    fn send(&self, request: Request) -> BoxFuture<'static, Result<Response, TransportError>> {
        if self.offline.load(Ordering::SeqCst) {
            self.attempts.lock().push(request.url().to_string());
            return async { Err(TransportError::Connect("network is unreachable".into())) }.boxed();
        }
        self.replay.send(request)
    }
}

struct Fixture {
    _root: tempfile::TempDir,
    cache: Arc<CacheDb>,
    notices: Entity<NoticeCenter>,
    session: Entity<Session>,
}

/// A session signed in to github.com over `transport` (whose first exchange must be the
/// profile check) and an empty cache.
fn signed_in(cx: &mut TestAppContext, transport: Arc<dyn Transport>) -> Fixture {
    signed_in_after(cx, transport, Duration::ZERO)
}

/// [`signed_in`] over a transport that takes `delay` to answer.
fn signed_in_after(
    cx: &mut TestAppContext,
    transport: Arc<dyn Transport>,
    delay: Duration,
) -> Fixture {
    let (root, paths) = temp_paths();
    let cache = Arc::new(CacheDb::open(&paths).unwrap());
    let (notices, session) = session(
        cx,
        Arc::new(MemoryStore::new()),
        transport,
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
    cx.executor().advance_clock(delay);
    cx.run_until_parked();
    cx.foreground_executor().block_test(task).unwrap();
    Fixture {
        _root: root,
        cache,
        notices,
        session,
    }
}

fn exchanges(groups: Vec<Vec<Value>>) -> Value {
    let mut all = vec![viewer_exchange(TOKEN, "octocat")];
    all.extend(groups.into_iter().flatten());
    Value::Array(all)
}

fn sync_service(cx: &mut TestAppContext, fixture: &Fixture) -> Entity<SyncService> {
    let session = fixture.session.clone();
    let cache = fixture.cache.clone();
    cx.new(|cx| SyncService::new(session, cache, cx))
}

fn count(transport: &ReplayTransport, path: &str) -> usize {
    transport
        .requests()
        .iter()
        .filter(|request| request.url().path().ends_with(path))
        .count()
}

fn advance(cx: &mut TestAppContext, seconds: u64) {
    cx.executor().advance_clock(Duration::from_secs(seconds));
    cx.run_until_parked();
}

fn assert_scenario_done(transport: &ReplayTransport) {
    assert_eq!(transport.unmatched(), Vec::<String>::new());
    assert_eq!(transport.unused(), Vec::<String>::new());
}

/// Fills the cache through a first service: pull request #7 open on `HEAD`, checks passed.
fn fill_cache(cx: &mut TestAppContext, fixture: &Fixture) {
    let sync = sync_service(cx, fixture);
    sync.update(cx, |sync, cx| sync.set_target(Some(target("feature")), cx));
    cx.run_until_parked();
    sync.read_with(cx, |sync, _| {
        assert_eq!(sync.branch().pull.as_ref().unwrap().number, 7);
        assert_eq!(
            sync.branch().checks.as_ref().unwrap().state(),
            Some(RollupState::Success)
        );
    });
    // Age the cached pull list so a revalidation is visible.
    let old = fixture.cache.get_response(PULLS_KEY).unwrap().unwrap();
    fixture
        .cache
        .put_response(
            PULLS_KEY,
            &CachedResponse {
                fetched_at: chrono::DateTime::from_timestamp(1_600_000_000, 0).unwrap(),
                ..old
            },
        )
        .unwrap();
}

fn cached_pulls() -> Vec<Value> {
    vec![
        get(
            PULLS,
            None,
            200,
            Some("W/\"p1\""),
            Some(json!([pull(7, "open", false)])),
        ),
        get(
            &runs_url(),
            None,
            200,
            Some("W/\"r1\""),
            Some(runs("completed", Some("success"))),
        ),
        get(
            &status_url(),
            None,
            200,
            Some("W/\"s1\""),
            Some(no_statuses()),
        ),
    ]
}

#[gpui::test]
fn the_cached_pull_request_shows_first_and_a_304_keeps_it(cx: &mut TestAppContext) {
    let transport = replay(exchanges(vec![
        cached_pulls(),
        // The second service revalidates; the finished checks are not asked again.
        vec![get(PULLS, Some("W/\"p1\""), 304, Some("W/\"p1\""), None)],
        // Another branch, then back to `feature`.
        vec![get(
            "https://api.github.com/repos/octocat/hello/pulls?head=octocat%3Aother&state=all&sort=updated&direction=desc&per_page=10",
            None,
            200,
            None,
            Some(json!([])),
        )],
        vec![get(PULLS, Some("W/\"p1\""), 304, Some("W/\"p1\""), None)],
    ]));
    let fixture = signed_in(cx, transport.clone());
    fill_cache(cx, &fixture);

    let sync = sync_service(cx, &fixture);
    sync.update(cx, |sync, cx| sync.set_target(Some(target("feature")), cx));
    cx.run_until_parked();
    sync.read_with(cx, |sync, _| {
        let branch = sync.branch();
        assert_eq!(branch.pull.as_ref().unwrap().number, 7);
        assert_eq!(branch.pull.as_ref().unwrap().state, PullState::Open);
        assert_eq!(
            branch.checks.as_ref().unwrap().state(),
            Some(RollupState::Success)
        );
        assert!(branch.synced_at.is_some());
        assert_eq!(sync.status(), SyncStatus::Syncing);
    });
    let revalidated = fixture.cache.get_response(PULLS_KEY).unwrap().unwrap();
    assert!(revalidated.fetched_at.timestamp() > 1_600_000_000);
    assert_eq!(revalidated.etag.as_deref(), Some("W/\"p1\""));

    // Back on a branch seen this run, its state is there before anything runs.
    sync.update(cx, |sync, cx| {
        let mut other = target("other");
        other.pushed = None;
        sync.set_target(Some(other), cx);
    });
    cx.run_until_parked();
    sync.read_with(cx, |sync, _| assert_eq!(sync.branch().pull, None));
    sync.update(cx, |sync, cx| sync.set_target(Some(target("feature")), cx));
    sync.read_with(cx, |sync, _| {
        assert_eq!(sync.branch().pull.as_ref().unwrap().number, 7);
    });
    cx.run_until_parked();
    assert_scenario_done(&transport);
}

#[gpui::test]
fn a_200_replaces_the_cached_pull_request(cx: &mut TestAppContext) {
    let transport = replay(exchanges(vec![
        cached_pulls(),
        vec![get(
            PULLS,
            Some("W/\"p1\""),
            200,
            Some("W/\"p2\""),
            Some(json!([pull(7, "closed", true), pull(9, "open", false)])),
        )],
    ]));
    let fixture = signed_in(cx, transport.clone());
    fill_cache(cx, &fixture);

    let sync = sync_service(cx, &fixture);
    sync.update(cx, |sync, cx| sync.set_target(Some(target("feature")), cx));
    cx.run_until_parked();
    // The open pull request wins over the more recently updated merged one.
    sync.read_with(cx, |sync, _| {
        assert_eq!(sync.branch().pull.as_ref().unwrap().number, 9);
    });
    let cached = fixture.cache.get_response(PULLS_KEY).unwrap().unwrap();
    assert_eq!(cached.etag.as_deref(), Some("W/\"p2\""));
    assert!(
        String::from_utf8(cached.body.unwrap())
            .unwrap()
            .contains("\"number\":9")
    );
    assert_scenario_done(&transport);
}

#[gpui::test]
fn a_merged_pull_request_shows_when_none_is_open(cx: &mut TestAppContext) {
    let transport = replay(exchanges(vec![vec![
        get(
            PULLS,
            None,
            200,
            Some("W/\"p1\""),
            Some(json!([pull(7, "closed", true)])),
        ),
        get(
            &runs_url(),
            None,
            200,
            Some("W/\"r1\""),
            Some(runs("completed", Some("failure"))),
        ),
        get(
            &status_url(),
            None,
            200,
            Some("W/\"s1\""),
            Some(no_statuses()),
        ),
    ]]));
    let fixture = signed_in(cx, transport.clone());
    let sync = sync_service(cx, &fixture);
    sync.update(cx, |sync, cx| sync.set_target(Some(target("feature")), cx));
    cx.run_until_parked();
    sync.read_with(cx, |sync, _| {
        assert_eq!(
            sync.branch().pull.as_ref().unwrap().state,
            PullState::Merged
        );
        // Without an open pull request the checks are those of the pushed commit.
        assert_eq!(sync.branch().checks_commit.as_deref(), Some(HEAD));
        assert_eq!(
            sync.branch().checks.as_ref().unwrap().state(),
            Some(RollupState::Failure)
        );
    });
    assert_scenario_done(&transport);
}

#[gpui::test]
fn running_checks_poll_every_ten_seconds_and_stop_when_finished(cx: &mut TestAppContext) {
    let transport = replay(exchanges(vec![
        vec![get(
            PULLS,
            None,
            200,
            Some("W/\"p1\""),
            Some(json!([pull(7, "open", false)])),
        )],
        running_checks(),
        unchanged_checks(),
        unchanged_checks(),
        unchanged_checks(),
        finished_checks(),
        vec![get(PULLS, Some("W/\"p1\""), 304, Some("W/\"p1\""), None)],
    ]));
    let fixture = signed_in(cx, transport.clone());
    let sync = sync_service(cx, &fixture);
    sync.update(cx, |sync, cx| sync.set_target(Some(target("feature")), cx));
    cx.run_until_parked();
    assert_eq!(count(&transport, "/check-runs"), 1);
    sync.read_with(cx, |sync, _| {
        assert_eq!(
            sync.branch().checks.as_ref().unwrap().state(),
            Some(RollupState::Pending)
        );
    });

    advance(cx, 9);
    assert_eq!(count(&transport, "/check-runs"), 1);
    advance(cx, 1);
    assert_eq!(count(&transport, "/check-runs"), 2);
    advance(cx, 10);
    advance(cx, 10);
    assert_eq!(count(&transport, "/check-runs"), 4);
    advance(cx, 10);
    assert_eq!(count(&transport, "/check-runs"), 5);
    sync.read_with(cx, |sync, _| {
        assert_eq!(
            sync.branch().checks.as_ref().unwrap().state(),
            Some(RollupState::Success)
        );
    });

    // Finished: the checks are not asked again, even when the pull request refreshes.
    advance(cx, 60);
    assert_eq!(count(&transport, "/check-runs"), 5);
    advance(cx, 30);
    assert_eq!(count(&transport, "/pulls"), 2);
    assert_eq!(count(&transport, "/check-runs"), 5);
    assert_scenario_done(&transport);
}

#[gpui::test]
fn running_checks_poll_every_minute_while_hidden(cx: &mut TestAppContext) {
    let transport = replay(exchanges(vec![
        vec![get(
            PULLS,
            None,
            200,
            Some("W/\"p1\""),
            Some(json!([pull(7, "open", false)])),
        )],
        running_checks(),
        unchanged_checks(),
    ]));
    let fixture = signed_in(cx, transport.clone());
    let sync = sync_service(cx, &fixture);
    sync.update(cx, |sync, cx| {
        sync.set_visible(false, cx);
        sync.set_target(Some(target("feature")), cx);
    });
    cx.run_until_parked();
    advance(cx, 59);
    assert_eq!(count(&transport, "/check-runs"), 1);
    advance(cx, 1);
    assert_eq!(count(&transport, "/check-runs"), 2);
    assert_scenario_done(&transport);
}

#[gpui::test]
fn the_pull_request_refreshes_every_two_minutes_and_on_focus(cx: &mut TestAppContext) {
    let mut no_pull = target("feature");
    no_pull.pushed = None;
    let transport = replay(exchanges(vec![
        vec![get(PULLS, None, 200, Some("W/\"p1\""), Some(json!([])))],
        vec![get(PULLS, Some("W/\"p1\""), 304, Some("W/\"p1\""), None)],
        vec![get(PULLS, Some("W/\"p1\""), 304, Some("W/\"p1\""), None)],
    ]));
    let fixture = signed_in(cx, transport.clone());
    let sync = sync_service(cx, &fixture);
    sync.update(cx, |sync, cx| sync.set_target(Some(no_pull), cx));
    cx.run_until_parked();
    assert_eq!(count(&transport, "/pulls"), 1);
    advance(cx, 119);
    assert_eq!(count(&transport, "/pulls"), 1);
    advance(cx, 1);
    assert_eq!(count(&transport, "/pulls"), 2);
    sync.update(cx, SyncService::focus);
    cx.run_until_parked();
    assert_eq!(count(&transport, "/pulls"), 3);
    // Nothing to check: no pull request and nothing pushed.
    assert_eq!(count(&transport, "/check-runs"), 0);
    assert_scenario_done(&transport);
}

/// A push to the followed branch changes only its pushed commit: an answer or a cache read
/// still in flight for the branch stays valid, and the pull request keeps its cadence.
#[gpui::test]
fn a_new_push_to_the_followed_branch_keeps_the_pull_request_polled(cx: &mut TestAppContext) {
    let mut unpushed = target("feature");
    unpushed.pushed = None;
    let transport = replay(exchanges(vec![
        vec![get(PULLS, None, 200, Some("W/\"p1\""), Some(json!([])))],
        vec![
            get(
                &runs_url(),
                None,
                200,
                Some("W/\"r1\""),
                Some(runs("completed", Some("success"))),
            ),
            get(
                &status_url(),
                None,
                200,
                Some("W/\"s1\""),
                Some(no_statuses()),
            ),
        ],
        vec![get(PULLS, Some("W/\"p1\""), 304, Some("W/\"p1\""), None)],
    ]));
    let fixture = signed_in(cx, transport.clone());
    let sync = sync_service(cx, &fixture);

    sync.update(cx, |sync, cx| {
        sync.set_target(Some(unpushed), cx);
        // The branch is pushed while its cached state is still loading.
        sync.set_target(Some(target("feature")), cx);
    });
    cx.run_until_parked();
    assert_eq!(
        count(&transport, "/pulls"),
        1,
        "the pull request is asked for"
    );
    assert_eq!(
        count(&transport, "/check-runs"),
        1,
        "the pushed commit's checks too"
    );

    advance(cx, 120);
    assert_eq!(
        count(&transport, "/pulls"),
        2,
        "and polled every two minutes"
    );
    assert_scenario_done(&transport);
}

#[gpui::test]
fn offline_keeps_the_cache_backs_off_and_one_answer_brings_it_back(cx: &mut TestAppContext) {
    let replayed = replay(exchanges(vec![
        cached_pulls(),
        vec![get(PULLS, Some("W/\"p1\""), 304, Some("W/\"p1\""), None)],
    ]));
    let transport = Unpluggable::new(replayed.clone());
    let fixture = signed_in(cx, transport.clone());
    fill_cache(cx, &fixture);
    transport.set_offline(true);

    let sync = sync_service(cx, &fixture);
    sync.update(cx, |sync, cx| sync.set_target(Some(target("feature")), cx));
    cx.run_until_parked();
    sync.read_with(cx, |sync, _| {
        assert_eq!(sync.status(), SyncStatus::Offline);
        assert_eq!(sync.branch().pull.as_ref().unwrap().number, 7);
    });
    fixture.session.read_with(cx, |session, _| {
        assert!(matches!(
            session.connectivity(),
            Connectivity::Offline { .. }
        ));
    });
    assert_eq!(transport.failed_attempts("/pulls"), 1);

    // Retries after 15 s, then 30 s, then 60 s.
    advance(cx, 14);
    assert_eq!(transport.failed_attempts("/pulls"), 1);
    advance(cx, 1);
    assert_eq!(transport.failed_attempts("/pulls"), 2);
    advance(cx, 30);
    assert_eq!(transport.failed_attempts("/pulls"), 3);
    advance(cx, 60);
    assert_eq!(transport.failed_attempts("/pulls"), 4);
    // The checks wait for the connection instead of probing too.
    assert_eq!(transport.failed_attempts("/check-runs"), 0);

    transport.set_offline(false);
    advance(cx, 120);
    sync.read_with(cx, |sync, _| assert_eq!(sync.status(), SyncStatus::Syncing));
    fixture.session.read_with(cx, |session, _| {
        assert_eq!(session.connectivity(), Connectivity::Online);
    });
    fixture
        .notices
        .read_with(cx, |notices, _| assert_eq!(notices.notices(), []));
    assert_scenario_done(&replayed);
}

#[gpui::test]
fn a_401_while_polling_signs_out_once_and_polling_stops(cx: &mut TestAppContext) {
    // The pull request and the pushed commit's checks are asked at once; both get a 401.
    let rejected = |url: &str| {
        json!({
            "request": {
                "method": "GET",
                "url": url,
                "headers": { "authorization": format!("Bearer {TOKEN}") }
            },
            "response": { "status": 401, "body": { "message": "Bad credentials" } }
        })
    };
    let transport = replay(exchanges(vec![vec![
        rejected(PULLS),
        rejected(&runs_url()),
    ]]));
    let fixture = signed_in(cx, transport.clone());
    let sync = sync_service(cx, &fixture);
    sync.update(cx, |sync, cx| sync.set_target(Some(target("feature")), cx));
    cx.run_until_parked();
    sync.read_with(cx, |sync, _| {
        assert_eq!(sync.status(), SyncStatus::SignedOut);
    });
    fixture.notices.read_with(cx, |notices, _| {
        assert_eq!(notices.notices().len(), 1);
        assert_eq!(notices.notices()[0].title.as_ref(), "Signed out of octocat");
    });
    let sent = transport.requests().len();
    advance(cx, 600);
    sync.update(cx, SyncService::focus);
    cx.run_until_parked();
    assert_eq!(transport.requests().len(), sent);
    fixture
        .notices
        .read_with(cx, |notices, _| assert_eq!(notices.notices().len(), 1));
    assert_scenario_done(&transport);
}

#[gpui::test]
fn a_rate_limit_holds_every_request_until_the_reset(cx: &mut TestAppContext) {
    let transport = replay(exchanges(vec![vec![json!({
        "request": { "method": "GET", "url": PULLS },
        "response": {
            "status": 403,
            "headers": { "retry-after": "3600", "x-ratelimit-remaining": "0" },
            "body": { "message": "API rate limit exceeded" }
        }
    })]]));
    let fixture = signed_in(cx, transport.clone());
    let sync = sync_service(cx, &fixture);
    sync.update(cx, |sync, cx| sync.set_target(Some(target("feature")), cx));
    cx.run_until_parked();
    sync.read_with(cx, |sync, _| {
        assert!(
            matches!(sync.status(), SyncStatus::RateLimited { until } if until > chrono::Utc::now())
        );
    });
    let sent = transport.requests().len();
    advance(cx, 600);
    sync.update(cx, SyncService::focus);
    cx.run_until_parked();
    assert_eq!(transport.requests().len(), sent);
    fixture
        .notices
        .read_with(cx, |notices, _| assert_eq!(notices.notices(), []));
    assert_scenario_done(&transport);
}

#[gpui::test]
fn without_an_account_nothing_is_requested(cx: &mut TestAppContext) {
    let transport = replay(json!([]));
    let (root, paths) = temp_paths();
    let cache = Arc::new(CacheDb::open(&paths).unwrap());
    let (_, session) = session(
        cx,
        Arc::new(MemoryStore::new()),
        transport.clone(),
        Arc::new(FakeGh::default()),
    );
    let sync = cx.new(|cx| SyncService::new(session, cache, cx));
    sync.update(cx, |sync, cx| sync.set_target(Some(target("feature")), cx));
    cx.run_until_parked();
    sync.read_with(cx, |sync, _| {
        assert_eq!(sync.status(), SyncStatus::NoAccount);
    });
    assert!(transport.requests().is_empty());
    drop(root);
}

const MY_REPOS: &str = "https://api.github.com/user/repos?per_page=100&sort=pushed";
const MY_REPOS_PAGE_2: &str = "https://api.github.com/user/repos?per_page=100&sort=pushed&page=2";

fn summary(owner: &str, name: &str, description: Option<&str>) -> Value {
    json!({
        "name": name,
        "owner": { "login": owner },
        "description": description,
        "private": false,
        "fork": false,
        "archived": false,
        "pushed_at": "2026-12-01T09:00:00Z",
        "clone_url": format!("https://github.com/{owner}/{name}.git"),
        "ssh_url": format!("git@github.com:{owner}/{name}.git"),
    })
}

fn repo_pages() -> Vec<Value> {
    vec![
        json!({
            "request": { "method": "GET", "url": MY_REPOS },
            "response": {
                "status": 200,
                "headers": { "link": format!("<{MY_REPOS_PAGE_2}>; rel=\"next\", <{MY_REPOS_PAGE_2}>; rel=\"last\"") },
                "body": [
                    summary("octocat", "Spoon-Knife", Some("This repo is for demonstration purposes only.")),
                    summary("octo-org", "hello-world", None),
                ]
            }
        }),
        json!({
            "request": { "method": "GET", "url": MY_REPOS_PAGE_2 },
            "response": { "status": 200, "body": [summary("octocat", "hello", Some("My first repository"))] }
        }),
    ]
}

fn names(repos: &[&lycoris_github::RepoSummary]) -> Vec<String> {
    repos
        .iter()
        .map(|repo| repo.full_name.to_string())
        .collect()
}

#[gpui::test]
fn my_repositories_load_page_by_page_and_come_back_from_the_cache(cx: &mut TestAppContext) {
    let transport = replay(exchanges(vec![repo_pages()]));
    let fixture = signed_in(cx, transport.clone());
    let session = fixture.session.clone();
    let cache = fixture.cache.clone();
    let list = cx.new(|cx| RepoList::new("github.com".to_owned(), session, cache, cx));
    cx.run_until_parked();
    list.read_with(cx, |list, _| {
        assert_eq!(list.repos(), []);
        assert_eq!(*list.state(), RepoListState::Cached);
    });
    list.update(cx, RepoList::refresh);
    cx.run_until_parked();
    list.read_with(cx, |list, _| {
        assert!(matches!(list.state(), RepoListState::Loaded(_)));
        let all: Vec<_> = list.repos().iter().collect();
        assert_eq!(
            names(&all),
            [
                "octocat/Spoon-Knife",
                "octo-org/hello-world",
                "octocat/hello"
            ]
        );
        // Every word must match; names starting with the first word come first.
        assert_eq!(
            names(&list.filter("hello")),
            ["octocat/hello", "octo-org/hello-world"]
        );
        assert_eq!(
            names(&list.filter("OCTO-ORG hello")),
            ["octo-org/hello-world"]
        );
        assert_eq!(names(&list.filter("spoon")), ["octocat/Spoon-Knife"]);
        assert_eq!(
            list.filter("nothing-like-this"),
            Vec::<&lycoris_github::RepoSummary>::new()
        );
    });
    assert_scenario_done(&transport);

    // The next dialog shows the list at once from the cache, before any request.
    let session = fixture.session.clone();
    let cache = fixture.cache;
    let again = cx.new(|cx| RepoList::new("github.com".to_owned(), session, cache, cx));
    cx.run_until_parked();
    again.read_with(cx, |list, _| {
        let all: Vec<_> = list.repos().iter().collect();
        assert_eq!(
            names(&all),
            [
                "octocat/Spoon-Knife",
                "octo-org/hello-world",
                "octocat/hello"
            ]
        );
        assert_eq!(
            list.repos()[0].description.as_deref(),
            Some("This repo is for demonstration purposes only.")
        );
    });
}

#[gpui::test]
fn a_failed_refresh_keeps_the_listed_repositories(cx: &mut TestAppContext) {
    let replayed = replay(exchanges(vec![repo_pages()]));
    let transport = Unpluggable::new(replayed);
    let fixture = signed_in(cx, transport.clone());
    let session = fixture.session.clone();
    let cache = fixture.cache.clone();
    let list = cx.new(|cx| RepoList::new("github.com".to_owned(), session, cache, cx));
    list.update(cx, RepoList::refresh);
    cx.run_until_parked();
    transport.set_offline(true);
    list.update(cx, RepoList::refresh);
    cx.run_until_parked();
    list.read_with(cx, |list, _| {
        assert_eq!(
            *list.state(),
            RepoListState::Failed(
                "Couldn't reach GitHub. Showing the repositories listed before.".to_owned()
            )
        );
        assert_eq!(list.repos().len(), 3);
    });
    fixture.session.read_with(cx, |session, _| {
        assert!(matches!(
            session.connectivity(),
            Connectivity::Offline { .. }
        ));
    });
}

/// One page of the `OpenPulls` GraphQL listing for octocat/hello: the request asks for
/// `first` pull requests after the cursor `after`, and the answer lists `numbers` (from
/// `feature`) with `next` as the cursor of the following page, if GitHub has one.
fn open_pulls_page(numbers: &[u64], first: u32, after: Option<&str>, next: Option<&str>) -> Value {
    let nodes: Vec<Value> = numbers
        .iter()
        .map(|number| {
            json!({
                "number": number,
                "title": format!("Pull request {number}"),
                "isDraft": false,
                "url": format!("https://github.com/octocat/hello/pull/{number}"),
                "updatedAt": "2026-12-03T10:00:00Z",
                "maintainerCanModify": false,
                "author": { "login": "octocat" },
                "baseRefName": "main",
                "headRefName": "feature",
                "headRefOid": HEAD,
                "headRepository": { "name": "hello", "owner": { "login": "octocat" } },
                "commits": { "nodes": [ { "commit": { "statusCheckRollup": { "state": "PENDING" } } } ] }
            })
        })
        .collect();
    json!({
        "request": {
            "method": "POST",
            "url": "https://api.github.com/graphql",
            "body": { "operationName": "OpenPulls", "variables": {
                "owner": "octocat", "name": "hello", "first": first, "after": after
            } }
        },
        "response": { "status": 200, "body": { "data": { "repository": { "pullRequests": {
            "pageInfo": { "endCursor": next, "hasNextPage": next.is_some() },
            "nodes": nodes
        } } } } }
    })
}

/// The whole listing in its first page (of 25): octocat/hello has only `numbers` open.
fn open_pulls(numbers: &[u64]) -> Value {
    open_pulls_page(numbers, 25, None, None)
}

fn open_numbers(sync: &Entity<SyncService>, cx: &mut TestAppContext) -> Vec<u64> {
    sync.read_with(cx, |sync, _| {
        sync.open_pulls()
            .pulls
            .iter()
            .map(|pull| pull.number)
            .collect()
    })
}

#[gpui::test]
fn open_pull_requests_show_cached_then_refresh_at_most_once_a_minute(cx: &mut TestAppContext) {
    let followed = target("feature");
    let repository = Some((followed.host.clone(), followed.repo));
    let transport = replay(exchanges(vec![
        vec![open_pulls(&[9, 8])],
        vec![open_pulls(&[10, 9])],
    ]));
    let fixture = signed_in(cx, transport.clone());

    // The list follows the repository, not a branch: no branch is followed here.
    let first = sync_service(cx, &fixture);
    first.update(cx, |sync, cx| sync.set_repository(repository.clone(), cx));
    cx.run_until_parked();
    assert_eq!(open_numbers(&first, cx), Vec::<u64>::new());
    first.update(cx, SyncService::refresh_open_pulls);
    cx.run_until_parked();
    assert_eq!(open_numbers(&first, cx), [9, 8]);
    assert!(matches!(
        first.read_with(cx, |sync, _| sync.open_pulls().state.clone()),
        OpenPullsState::Loaded(_)
    ));
    // Within a minute a second refresh sends nothing.
    first.update(cx, SyncService::refresh_open_pulls);
    cx.run_until_parked();
    assert_eq!(count(&transport, "/graphql"), 1);
    drop(first);
    cx.run_until_parked();

    // A new run shows the cached list before GitHub is asked, then the fresh one.
    let second = sync_service(cx, &fixture);
    second.update(cx, |sync, cx| sync.set_repository(repository.clone(), cx));
    cx.run_until_parked();
    assert_eq!(open_numbers(&second, cx), [9, 8]);
    second.update(cx, SyncService::refresh_open_pulls);
    cx.run_until_parked();
    assert_eq!(open_numbers(&second, cx), [10, 9]);

    // No repository drops the list.
    second.update(cx, |sync, cx| sync.set_repository(None, cx));
    assert_eq!(open_numbers(&second, cx), Vec::<u64>::new());
    assert_scenario_done(&transport);
}

#[gpui::test]
fn a_created_pull_request_shows_before_the_next_poll(cx: &mut TestAppContext) {
    let transport = replay(exchanges(vec![
        vec![get(PULLS, None, 200, Some("W/\"p1\""), Some(json!([])))],
        // No pull request: the pushed commit's checks are polled, and have finished.
        cached_pulls().split_off(1),
    ]));
    let fixture = signed_in(cx, transport.clone());
    let sync = sync_service(cx, &fixture);
    let followed = target("feature");
    sync.update(cx, |sync, cx| {
        sync.set_repository(Some((followed.host.clone(), followed.repo.clone())), cx);
        sync.set_target(Some(followed), cx);
    });
    cx.run_until_parked();
    sync.read_with(cx, |sync, _| assert_eq!(sync.branch().pull, None));

    let created = fixture_pull(12);
    sync.update(cx, |sync, cx| sync.pull_created(created, cx));
    sync.read_with(cx, |sync, _| {
        assert_eq!(sync.branch().pull.as_ref().unwrap().number, 12);
        assert_eq!(sync.open_pulls().pulls[0].number, 12);
    });
    cx.run_until_parked();
    // The pull request's head is the commit already watched: no new request went out.
    assert_eq!(count(&transport, "/pulls"), 1);
    assert_scenario_done(&transport);
}

#[gpui::test]
fn finished_checks_are_polled_again_after_a_rerun(cx: &mut TestAppContext) {
    let transport = replay(exchanges(vec![
        vec![get(
            PULLS,
            None,
            200,
            Some("W/\"p1\""),
            Some(json!([pull(7, "open", false)])),
        )],
        vec![
            get(
                &runs_url(),
                None,
                200,
                Some("W/\"r1\""),
                Some(runs("completed", Some("failure"))),
            ),
            get(
                &status_url(),
                None,
                200,
                Some("W/\"s1\""),
                Some(no_statuses()),
            ),
        ],
        vec![
            get(
                &runs_url(),
                Some("W/\"r1\""),
                200,
                Some("W/\"r2\""),
                Some(runs("queued", None)),
            ),
            get(&status_url(), Some("W/\"s1\""), 304, None, None),
            get(
                &status_url(),
                None,
                200,
                Some("W/\"s1\""),
                Some(no_statuses()),
            ),
        ],
    ]));
    let fixture = signed_in(cx, transport.clone());
    let sync = sync_service(cx, &fixture);
    sync.update(cx, |sync, cx| sync.set_target(Some(target("feature")), cx));
    cx.run_until_parked();
    let state = |sync: &Entity<SyncService>, cx: &mut TestAppContext| {
        sync.read_with(cx, |sync, _| sync.branch().checks.as_ref().unwrap().state())
    };
    assert_eq!(state(&sync, cx), Some(RollupState::Failure));
    advance(cx, 30);
    assert_eq!(
        count(&transport, "/check-runs"),
        1,
        "finished checks are not polled"
    );

    sync.update(cx, SyncService::refresh_checks);
    cx.run_until_parked();
    assert_eq!(count(&transport, "/check-runs"), 2);
    assert_eq!(state(&sync, cx), Some(RollupState::Pending));
    assert_scenario_done(&transport);
}

/// The pull request #`number` as the create endpoint returns it, from `feature` at `HEAD`.
fn fixture_pull(number: u64) -> lycoris_github::PullSummary {
    let body = serde_json::to_vec(&json!([pull(number, "open", false)])).unwrap();
    let mut pulls = <Vec<lycoris_github::PullSummary> as FromBody>::from_body(&body).unwrap();
    pulls.remove(0)
}

/// The `AssignableUsers` answer for octocat/hello with one user.
fn assignable(login: &str, id: u64) -> Value {
    json!({
        "request": {
            "method": "POST",
            "url": "https://api.github.com/graphql",
            "body": { "operationName": "AssignableUsers",
                      "variables": { "owner": "octocat", "name": "hello", "search": "" } }
        },
        "response": { "status": 200, "body": { "data": { "repository": { "assignableUsers": {
            "nodes": [ { "login": login, "databaseId": id, "name": null,
                         "avatarUrl": "https://avatars.example.com/u/1" } ]
        } } } } }
    })
}

#[gpui::test]
fn collaborators_answer_from_the_cache_and_refresh_once_per_run(cx: &mut TestAppContext) {
    let transport = replay(exchanges(vec![
        vec![assignable("monalisa", 2)],
        vec![assignable("hubot", 3)],
    ]));
    let fixture = signed_in(cx, transport.clone());
    let repo = RepoRef::new("octocat", "hello");
    let logins = |users: Vec<lycoris_github::UserSummary>| -> Vec<String> {
        users.into_iter().map(|user| user.login).collect()
    };

    // Nothing cached: the answer waits for GitHub; asking again this run sends nothing.
    let first = {
        let (session, cache) = (fixture.session.clone(), fixture.cache.clone());
        cx.new(|_| Collaborators::new(session, cache))
    };
    let task = first.update(cx, |list, cx| list.load("github.com", &repo, cx));
    cx.run_until_parked();
    assert_eq!(
        logins(cx.foreground_executor().block_test(task)),
        ["monalisa"]
    );
    let again = first.update(cx, |list, cx| list.load("github.com", &repo, cx));
    assert_eq!(
        logins(cx.foreground_executor().block_test(again)),
        ["monalisa"]
    );
    assert_eq!(count(&transport, "/graphql"), 1);

    // The next run answers with the cached list at once, then shows GitHub's.
    let second = {
        let (session, cache) = (fixture.session.clone(), fixture.cache);
        cx.new(|_| Collaborators::new(session, cache))
    };
    let task = second.update(cx, |list, cx| list.load("github.com", &repo, cx));
    cx.run_until_parked();
    assert_eq!(
        logins(cx.foreground_executor().block_test(task)),
        ["monalisa"]
    );
    second.read_with(cx, |list, cx| {
        assert_eq!(list.users("github.com", &repo, cx)[0].login, "hubot");
        assert_eq!(list.users("github.com", &repo, cx)[0].id, Some(3));
    });
    assert_scenario_done(&transport);
}

/// GitHub failing on its side (502 Bad Gateway) on the first page of octocat/hello's open
/// pull requests, or on the page after the cursor `after`: its answer to a query too heavy
/// for a busy repository.
fn open_pulls_bad_gateway(after: Option<&str>) -> Value {
    let first = if after.is_some() { 50 } else { 25 };
    let mut exchange = open_pulls_page(&[], first, after, None);
    exchange["response"] = json!({ "status": 502, "body_text": "<html>bad gateway</html>" });
    exchange
}

fn open_pulls_state(sync: &Entity<SyncService>, cx: &mut TestAppContext) -> OpenPullsState {
    sync.read_with(cx, |sync, _| sync.open_pulls().state.clone())
}

/// A service listing octocat/hello's open pull requests, its cached list (if any) loaded.
fn listing_open_pulls(cx: &mut TestAppContext, fixture: &Fixture) -> Entity<SyncService> {
    let followed = target("feature");
    let sync = sync_service(cx, fixture);
    sync.update(cx, |sync, cx| {
        sync.set_repository(Some((followed.host, followed.repo)), cx);
    });
    cx.run_until_parked();
    sync
}

/// Runs one refresh to its end in a service of its own, which leaves the list cached.
fn cache_open_pulls(cx: &mut TestAppContext, fixture: &Fixture) {
    let sync = listing_open_pulls(cx, fixture);
    sync.update(cx, SyncService::refresh_open_pulls);
    cx.run_until_parked();
    assert!(matches!(
        open_pulls_state(&sync, cx),
        OpenPullsState::Loaded(_)
    ));
    drop(sync);
    cx.run_until_parked();
}

#[gpui::test]
fn a_502_listing_open_pull_requests_is_retried_quietly_then_the_list_shows(
    cx: &mut TestAppContext,
) {
    let transport = replay(exchanges(vec![vec![
        open_pulls_bad_gateway(None),
        open_pulls(&[9, 8]),
    ]]));
    let fixture = signed_in(cx, transport.clone());
    let sync = listing_open_pulls(cx, &fixture);

    sync.update(cx, SyncService::refresh_open_pulls);
    cx.run_until_parked();
    assert_eq!(open_pulls_state(&sync, cx), OpenPullsState::Retrying);
    assert_eq!(count(&transport, "/graphql"), 1);
    // Opening the tab again while the retry waits asks nothing more.
    sync.update(cx, SyncService::refresh_open_pulls);
    advance(cx, 1);
    assert_eq!(count(&transport, "/graphql"), 1);
    assert_eq!(open_pulls_state(&sync, cx), OpenPullsState::Retrying);

    // The first quiet retry comes after 2 s.
    advance(cx, 1);
    assert_eq!(count(&transport, "/graphql"), 2);
    assert_eq!(open_numbers(&sync, cx), [9, 8]);
    assert!(matches!(
        open_pulls_state(&sync, cx),
        OpenPullsState::Loaded(_)
    ));
    assert_scenario_done(&transport);
}

/// Whether the session says GitHub is failing on its side (the status bar's "Retrying…").
fn github_failing(fixture: &Fixture, cx: &mut TestAppContext) -> bool {
    fixture
        .session
        .read_with(cx, |session, _| session.github_failing())
}

#[gpui::test]
fn a_cached_open_pull_list_stays_through_four_502s_then_says_so_calmly_and_tries_again(
    cx: &mut TestAppContext,
) {
    let transport = replay(exchanges(vec![
        vec![open_pulls(&[9, 8])],
        vec![open_pulls_bad_gateway(None); 4],
        vec![open_pulls(&[10, 9])],
    ]));
    let fixture = signed_in(cx, transport.clone());
    cache_open_pulls(cx, &fixture);

    // The next run shows the cached list and keeps it while GitHub answers 502: without a
    // word of error after the first three (asked again after 2, 8 and 30 s), then saying so.
    let sync = listing_open_pulls(cx, &fixture);
    let states = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    cx.update(|cx| {
        let states = states.clone();
        cx.subscribe(&sync, move |sync, event: &SyncEvent, cx| {
            if *event == SyncEvent::OpenPullsChanged {
                states
                    .borrow_mut()
                    .push(sync.read(cx).open_pulls().state.clone());
            }
        })
        .detach();
    });
    sync.update(cx, SyncService::refresh_open_pulls);
    cx.run_until_parked();
    for (wait, sent) in [(2, 2), (8, 3), (30, 4)] {
        assert_eq!(open_pulls_state(&sync, cx), OpenPullsState::Retrying);
        assert!(github_failing(&fixture, cx), "the status bar says so");
        assert_eq!(open_numbers(&sync, cx), [9, 8], "the cached list stays");
        // Not a second early.
        advance(cx, wait - 1);
        assert_eq!(count(&transport, "/graphql"), sent);
        advance(cx, 1);
        assert_eq!(count(&transport, "/graphql"), sent + 1);
    }
    let failed = OpenPullsState::Failed("GitHub isn't answering right now.".to_owned());
    assert_eq!(open_pulls_state(&sync, cx), failed);
    assert_eq!(open_numbers(&sync, cx), [9, 8], "the cached list stays");
    assert!(
        !github_failing(&fixture, cx),
        "nothing retries any more, so the status bar must not say Retrying…"
    );
    // Never an error between the attempts: loading, retrying, and one calm failure at the end.
    assert_eq!(
        *states.borrow(),
        [
            OpenPullsState::Loading,
            OpenPullsState::Retrying,
            OpenPullsState::Retrying,
            OpenPullsState::Retrying,
            failed,
        ]
    );

    // No retry storm: the refresh is over, and an hour later nothing more was sent.
    advance(cx, 3600);
    assert_eq!(count(&transport, "/graphql"), 5);

    // "Try again" asks at once.
    sync.update(cx, SyncService::refresh_open_pulls);
    cx.run_until_parked();
    assert_eq!(count(&transport, "/graphql"), 6);
    assert_eq!(open_numbers(&sync, cx), [10, 9]);
    assert!(matches!(
        open_pulls_state(&sync, cx),
        OpenPullsState::Loaded(_)
    ));
    assert_scenario_done(&transport);
}

#[gpui::test]
fn open_pull_requests_fill_page_by_page_ahead_of_the_cached_list(cx: &mut TestAppContext) {
    let transport = replay(exchanges(vec![
        vec![open_pulls(&[9, 8, 7])],
        vec![
            open_pulls_page(&[10, 9], 25, None, Some("cursor-1")),
            open_pulls_page(&[8], 50, Some("cursor-1"), None),
        ],
    ]));
    let fixture = signed_in(cx, transport.clone());
    cache_open_pulls(cx, &fixture);

    let sync = listing_open_pulls(cx, &fixture);
    assert_eq!(open_numbers(&sync, cx), [9, 8, 7]);
    let lists = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    cx.update(|cx| {
        let lists = lists.clone();
        cx.subscribe(&sync, move |sync, event: &SyncEvent, cx| {
            if *event == SyncEvent::OpenPullsChanged {
                let list = sync.read(cx).open_pulls();
                let numbers: Vec<u64> = list.pulls.iter().map(|pull| pull.number).collect();
                let loaded = matches!(list.state, OpenPullsState::Loaded(_));
                lists.borrow_mut().push((numbers, loaded));
            }
        })
        .detach();
    });
    sync.update(cx, SyncService::refresh_open_pulls);
    cx.run_until_parked();
    // Asked: the cached list. First page: its pull requests lead, the cached ones it does
    // not name follow. Last page: what GitHub listed (#7 was closed meanwhile).
    assert_eq!(
        *lists.borrow(),
        [
            (vec![9, 8, 7], false),
            (vec![10, 9, 8, 7], false),
            (vec![10, 9, 8], true),
        ]
    );
    assert_scenario_done(&transport);
}

/// The quiet retries belong to the refresh, not to each page: a repository whose every page
/// fails once still costs a bounded number of requests. Each retry asks for the page that
/// failed (the exchanges name its cursor), not for the list from its start.
#[gpui::test]
fn one_refresh_retries_three_times_in_all_and_resumes_at_the_failed_page(cx: &mut TestAppContext) {
    let transport = replay(exchanges(vec![vec![
        open_pulls_page(&[20], 25, None, Some("cursor-1")),
        open_pulls_bad_gateway(Some("cursor-1")),
        open_pulls_page(&[19], 50, Some("cursor-1"), Some("cursor-2")),
        open_pulls_bad_gateway(Some("cursor-2")),
        open_pulls_page(&[18], 50, Some("cursor-2"), Some("cursor-3")),
        open_pulls_bad_gateway(Some("cursor-3")),
        open_pulls_page(&[17], 50, Some("cursor-3"), Some("cursor-4")),
        open_pulls_bad_gateway(Some("cursor-4")),
    ]]));
    let fixture = signed_in(cx, transport.clone());
    let sync = listing_open_pulls(cx, &fixture);

    sync.update(cx, SyncService::refresh_open_pulls);
    cx.run_until_parked();
    assert_eq!(count(&transport, "/graphql"), 2);
    assert_eq!(open_pulls_state(&sync, cx), OpenPullsState::Retrying);
    assert_eq!(open_numbers(&sync, cx), [20], "the page read stays listed");
    advance(cx, 2);
    assert_eq!(count(&transport, "/graphql"), 4);
    advance(cx, 8);
    assert_eq!(count(&transport, "/graphql"), 6);
    advance(cx, 30);
    // The fourth failure ends the refresh: no fourth retry, now or later.
    assert_eq!(count(&transport, "/graphql"), 8);
    assert_eq!(
        open_pulls_state(&sync, cx),
        OpenPullsState::Failed("GitHub isn't answering right now.".to_owned())
    );
    assert_eq!(open_numbers(&sync, cx), [20, 19, 18, 17]);
    advance(cx, 3600);
    assert_eq!(count(&transport, "/graphql"), 8);
    assert_scenario_done(&transport);
}

/// With the lighter pages, a repository with more open pull requests than
/// ten pages hold is read only that far (a first page of 25, then pages of 50), and says so,
/// from the cache too: "no pull request for this branch" cannot be told then.
#[gpui::test]
fn open_pulls_past_ten_pages_say_the_list_is_cut_short(cx: &mut TestAppContext) {
    let cursor = |page: u64| format!("cursor-{page}");
    let pages: Vec<Value> = (0..10)
        .map(|page| {
            let after = (page > 0).then(|| cursor(page));
            let first = if page == 0 { 25 } else { 50 };
            let next = cursor(page + 1);
            open_pulls_page(&[100 - page], first, after.as_deref(), Some(&next))
        })
        .collect();
    let transport = replay(exchanges(vec![pages]));
    let fixture = signed_in(cx, transport.clone());
    let sync = listing_open_pulls(cx, &fixture);
    sync.update(cx, SyncService::refresh_open_pulls);
    cx.run_until_parked();

    assert_eq!(count(&transport, "/graphql"), 10, "ten pages and no more");
    let numbers: Vec<u64> = (91..=100).rev().collect();
    assert_eq!(open_numbers(&sync, cx), numbers);
    assert!(sync.read_with(cx, |sync, _| sync.open_pulls().truncated));
    assert!(matches!(
        open_pulls_state(&sync, cx),
        OpenPullsState::Loaded(_)
    ));
    drop(sync);
    cx.run_until_parked();

    let cached = listing_open_pulls(cx, &fixture);
    assert_eq!(open_numbers(&cached, cx), numbers);
    assert!(cached.read_with(cx, |sync, _| sync.open_pulls().truncated));
    assert_scenario_done(&transport);
}

/// A refusal is not an outage: GitHub saying no (here 400) is said at once and not asked again.
#[gpui::test]
fn a_refusal_listing_open_pull_requests_is_not_retried(cx: &mut TestAppContext) {
    let mut refused = open_pulls(&[]);
    refused["response"] = json!({ "status": 400, "body": { "message": "Bad request" } });
    let transport = replay(exchanges(vec![vec![refused]]));
    let fixture = signed_in(cx, transport.clone());
    let sync = listing_open_pulls(cx, &fixture);
    sync.update(cx, SyncService::refresh_open_pulls);
    cx.run_until_parked();
    assert_eq!(
        open_pulls_state(&sync, cx),
        OpenPullsState::Failed("Couldn't list the pull requests.".to_owned())
    );
    advance(cx, 3600);
    assert_eq!(count(&transport, "/graphql"), 1);
    assert_scenario_done(&transport);
}

/// A list cached before the listing went light (one page of 100 whose nodes also say their
/// state and review decision) still shows when the repository is set.
#[gpui::test]
fn a_list_cached_by_an_earlier_version_still_shows(cx: &mut TestAppContext) {
    let transport = replay(exchanges(Vec::new()));
    let fixture = signed_in(cx, transport.clone());
    let mut page = open_pulls(&[9, 8])["response"]["body"]["data"].clone();
    for node in page["repository"]["pullRequests"]["nodes"]
        .as_array_mut()
        .unwrap()
    {
        node["state"] = json!("OPEN");
        node["reviewDecision"] = json!("REVIEW_REQUIRED");
    }
    fixture
        .cache
        .put_response(
            "https://api.github.com/repos/octocat/hello/pulls?state=open",
            &CachedResponse {
                etag: None,
                last_modified: None,
                fetched_at: chrono::Utc::now(),
                status: 200,
                body: Some(json!([page]).to_string().into_bytes()),
            },
        )
        .unwrap();

    let sync = listing_open_pulls(cx, &fixture);
    assert_eq!(open_numbers(&sync, cx), [9, 8]);
    assert_eq!(open_pulls_state(&sync, cx), OpenPullsState::Cached);
    assert_scenario_done(&transport);
}

/// A repository bound to the host's second account is polled with that account's
/// token, not the host default's: the branch's pull request and the open pull
/// request list alike.
#[gpui::test]
fn a_repository_bound_to_another_account_is_polled_with_its_token(cx: &mut TestAppContext) {
    const BOUND: &str = "ghp_FAKEsyncboundtoken";
    let other = "https://api.github.com/repos/octocat/hello/pulls?head=octocat%3Aother&state=all&sort=updated&direction=desc&per_page=10";
    let transport = replay(Value::Array(vec![
        viewer_exchange(TOKEN, "octocat"),
        viewer_exchange(BOUND, "hubot"),
        get(other, None, 200, None, Some(json!([]))),
    ]));
    let fixture = signed_in(cx, transport.clone());
    let task = fixture.session.update(cx, |session, cx| {
        session.sign_in_with_token(
            Host::new("github.com").unwrap(),
            Secret::new(BOUND.to_owned()),
            cx,
        )
    });
    cx.run_until_parked();
    cx.foreground_executor().block_test(task).unwrap();
    let (root, paths) = temp_paths();
    let data = lycoris_store::DataDb::open(&paths).unwrap();
    let repo = data
        .add_repo(&root.path().join("hello"), chrono::Utc::now())
        .unwrap();
    fixture.session.update(cx, |session, cx| {
        session.set_repository_bindings(
            vec![lycoris_state::RepositoryBinding {
                repo,
                remote: Some(target("other").remote()),
                account: lycoris_store::AccountKey::new("github.com", "hubot"),
            }],
            cx,
        );
    });
    cx.run_until_parked();

    let sync = sync_service(cx, &fixture);
    sync.update(cx, |sync, cx| {
        let mut other = target("other");
        other.pushed = None;
        sync.set_target(Some(other), cx);
    });
    cx.run_until_parked();
    let tokens: Vec<String> = transport
        .requests()
        .iter()
        .filter(|request| request.url().path().ends_with("/pulls"))
        .filter_map(|request| {
            request
                .headers()
                .get("authorization")
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned)
        })
        .collect();
    assert_eq!(tokens, [format!("Bearer {BOUND}")]);
    assert_scenario_done(&transport);
}

/// Answers over the replay transport a moment after each request, as a network does, noting
/// which answers are awaited on the UI thread: a body is decoded where its request is awaited.
struct Watched {
    replay: Arc<ReplayTransport>,
    executor: gpui::BackgroundExecutor,
    on_ui_thread: Arc<parking_lot::Mutex<Vec<String>>>,
}

impl Transport for Watched {
    fn send(&self, request: Request) -> BoxFuture<'static, Result<Response, TransportError>> {
        let executor = self.executor.clone();
        let on_ui_thread = self.on_ui_thread.clone();
        let path = request.url().path().to_owned();
        let answer = self.replay.send(request);
        async move {
            executor.timer(Duration::from_millis(50)).await;
            let answer = answer.await;
            if executor.is_main_thread() {
                on_ui_thread.lock().push(path);
            }
            answer
        }
        .boxed()
    }
}

/// A commit's checks, a branch's pull request, the open pull requests and the user's
/// repositories come in answers of up to megabytes, some every few seconds. None of them is
/// awaited, and so decoded, on the UI thread.
#[gpui::test]
fn large_answers_are_never_decoded_on_the_ui_thread(cx: &mut TestAppContext) {
    let transport = replay(exchanges(vec![
        cached_pulls(),
        vec![open_pulls(&[7, 8])],
        repo_pages(),
    ]));
    let on_ui_thread = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let watched = Watched {
        replay: transport.clone(),
        executor: cx.executor(),
        on_ui_thread: on_ui_thread.clone(),
    };
    let fixture = signed_in_after(cx, Arc::new(watched), Duration::from_millis(50));
    // The profile, a small answer, is read by the sign-in itself.
    on_ui_thread.lock().clear();

    let sync = sync_service(cx, &fixture);
    sync.update(cx, |sync, cx| {
        sync.set_target(Some(target("feature")), cx);
        let repository = ("github.com".to_owned(), RepoRef::new("octocat", "hello"));
        sync.set_repository(Some(repository), cx);
        sync.refresh_open_pulls(cx);
    });
    let (session, cache) = (fixture.session.clone(), fixture.cache.clone());
    let list = cx.new(|cx| RepoList::new("github.com".to_owned(), session, cache, cx));
    list.update(cx, RepoList::refresh);
    cx.run_until_parked();
    // One request after another: at most four in a row.
    for _ in 0..4 {
        advance(cx, 1);
    }

    sync.read_with(cx, |sync, _| {
        assert!(sync.branch().checks.is_some());
        assert_eq!(sync.open_pulls().pulls.len(), 2);
    });
    assert_eq!(list.read_with(cx, |list, _| list.repos().len()), 3);
    assert_scenario_done(&transport);
    assert_eq!(*on_ui_thread.lock(), Vec::<String>::new());
}
