//! How a [`ScopeSync`] retries after a failed revalidation: a failing scope backs off instead
//! of retrying at its poll cadence forever, GitHub failing on its side is retried quietly
//! before the screen hears of it, an offline scope notices the network coming back without a
//! window focus, and an organization's single sign-on pauses polling until the user comes back
//! to the window.
//!
//! GitHub is a scripted transport whose answer the test switches: a 400, a 502, no
//! connection, a 403 with `X-GitHub-SSO: required; url=…` (docs.github.com, "Authenticating
//! to the REST API"), or a 200. Repositories and URLs are fictional.

use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use futures::future::BoxFuture;
use gpui::{AppContext as _, Entity, TestAppContext};
use lycoris_github::{
    ApiError, Client, Host, ReplayTransport, Request, Response, Secret, Transport, TransportError,
};
use lycoris_state::{
    Capabilities, FetchContext, GitHubContext, GitHubScope, GitHubWrites, ProbeRequest,
    ScopeAnswer, ScopeProblem, ScopeSync, WindowActivity,
};
use lycoris_store::{CacheDb, DataDb, MemoryStore, StoreError};
use parking_lot::Mutex;
use serde_json::{Value, json};

use crate::support::{FakeGh, advance, session, temp_paths};

const TOKEN: &str = "ghp_FAKEretriestoken";
const AUTHORIZE: &str = "https://github.com/orgs/acme/sso?authorization_request=FAKE456";
/// The scope's poll cadence, like a running workflow run's.
const CADENCE: Duration = Duration::from_secs(5);

/// What the scripted GitHub answers to the scope's probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Answer {
    Ok,
    BadRequest,
    BadGateway,
    Offline,
    Sso,
}

/// Answers `GET /user` for the sign-in and every other request per [`Answer`], counting the
/// probes.
struct Scripted {
    answer: Mutex<Answer>,
    probes: Mutex<usize>,
}

impl Scripted {
    fn set(&self, answer: Answer) {
        *self.answer.lock() = answer;
    }

    fn probes(&self) -> usize {
        *self.probes.lock()
    }
}

/// Serves `request` with `response` (a recorded exchange's response object), whatever it asks.
fn answer_with(
    request: Request,
    response: &Value,
) -> BoxFuture<'static, Result<Response, TransportError>> {
    let mut matcher = json!({ "method": request.method().as_str(), "url": request.url().as_str() });
    // Replay matches a conditional request only when the exchange lists its validator.
    if let Some(etag) = request.headers().get("if-none-match") {
        matcher["headers"] = json!({ "if-none-match": etag.to_str().unwrap() });
    }
    let exchange = json!({ "exchanges": [{ "request": matcher, "response": response }]});
    ReplayTransport::from_json(&exchange.to_string())
        .unwrap()
        .send(request)
}

impl Transport for Scripted {
    fn send(&self, request: Request) -> BoxFuture<'static, Result<Response, TransportError>> {
        if request.url().path() == "/user" {
            let viewer = json!({
                "status": 200,
                "headers": { "x-oauth-scopes": "repo" },
                "body": {
                    "login": "octocat",
                    "id": 1,
                    "name": null,
                    "avatar_url": "https://avatars.githubusercontent.com/u/1"
                }
            });
            return answer_with(request, &viewer);
        }
        *self.probes.lock() += 1;
        let response = match *self.answer.lock() {
            Answer::Offline => {
                return Box::pin(async {
                    Err(TransportError::Connect("network is unreachable".into()))
                });
            }
            Answer::Ok => json!({ "status": 200, "headers": { "etag": "\"v1\"" }, "body": [] }),
            Answer::BadRequest => {
                json!({ "status": 400, "body": { "message": "Problems parsing JSON" } })
            }
            Answer::BadGateway => json!({ "status": 502, "body_text": "<html>bad gateway</html>" }),
            Answer::Sso => json!({
                "status": 403,
                "headers": { "x-github-sso": format!("required; url={AUTHORIZE}") },
                "body": { "message": "Resource protected by organization SAML enforcement." }
            }),
        };
        answer_with(request, &response)
    }
}

/// The open issues of `acme/internal`, probed every [`CADENCE`]; the fetch sends nothing.
#[derive(Clone)]
struct Issues;

impl GitHubScope for Issues {
    type Value = Vec<u64>;

    fn host(&self) -> &'static str {
        "github.com"
    }

    fn key(&self) -> String {
        "repos/acme/internal/issues#open".to_owned()
    }

    fn read_cache(&self, _cache: &CacheDb) -> Result<Option<Vec<u64>>, StoreError> {
        Ok(None)
    }

    fn write_cache(&self, _cache: &CacheDb, _value: &Vec<u64>) -> Result<(), StoreError> {
        Ok(())
    }

    fn probe(&self) -> Option<ProbeRequest> {
        Some(ProbeRequest::new(
            &["repos", "acme", "internal", "issues"],
            &[("per_page", "1")],
        ))
    }

    fn fetch(
        &self,
        _client: Client,
        _context: FetchContext,
    ) -> BoxFuture<'static, Result<ScopeAnswer<Vec<u64>>, ApiError>> {
        Box::pin(async { Ok(ScopeAnswer::fresh(vec![1])) })
    }

    fn next_poll(&self, _value: Option<&Vec<u64>>) -> Option<Duration> {
        Some(CADENCE)
    }
}

/// The open issues of `acme/internal`, whose reads GitHub refuses until the reset while
/// `limited`; it counts the reads.
#[derive(Clone)]
struct LimitedIssues {
    limited: Arc<Mutex<bool>>,
    reads: Arc<Mutex<usize>>,
}

impl GitHubScope for LimitedIssues {
    type Value = Vec<u64>;

    fn host(&self) -> &'static str {
        "github.com"
    }

    fn key(&self) -> String {
        Issues.key()
    }

    fn read_cache(&self, _cache: &CacheDb) -> Result<Option<Vec<u64>>, StoreError> {
        Ok(None)
    }

    fn write_cache(&self, _cache: &CacheDb, _value: &Vec<u64>) -> Result<(), StoreError> {
        Ok(())
    }

    fn fetch(
        &self,
        _client: Client,
        _context: FetchContext,
    ) -> BoxFuture<'static, Result<ScopeAnswer<Vec<u64>>, ApiError>> {
        *self.reads.lock() += 1;
        let answer = if *self.limited.lock() {
            Err(ApiError::RateLimited {
                reset_at: Utc::now() + chrono::TimeDelta::seconds(120),
            })
        } else {
            Ok(ScopeAnswer::fresh(vec![1]))
        };
        Box::pin(async { answer })
    }

    fn next_poll(&self, _value: Option<&Vec<u64>>) -> Option<Duration> {
        Some(Duration::from_hours(1))
    }
}

struct Fixture {
    github: Arc<Scripted>,
    context: GitHubContext,
    scope: Entity<ScopeSync<Issues>>,
    activity: Entity<WindowActivity>,
    _root: tempfile::TempDir,
}

impl Fixture {
    fn problem(&self, cx: &mut TestAppContext) -> Option<ScopeProblem> {
        self.scope
            .read_with(cx, |scope, _| scope.problem().cloned())
    }
}

/// A signed-in session and a shown scope whose first probe gets `answer`.
fn fixture(cx: &mut TestAppContext, answer: Answer) -> Fixture {
    let github = Arc::new(Scripted {
        answer: Mutex::new(answer),
        probes: Mutex::new(0),
    });
    let (_, session) = session(
        cx,
        Arc::new(MemoryStore::new()),
        github.clone(),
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
    let data = Arc::new(DataDb::open(&paths).unwrap());
    let activity = cx.new(|_| WindowActivity::new());
    let context = GitHubContext {
        session: session.clone(),
        cache: Arc::new(CacheDb::open(&paths).unwrap()),
        writes: cx.new(|_| GitHubWrites::new(session.clone(), data)),
        activity: activity.clone(),
        capabilities: cx.new(|_| Capabilities::new()),
    };
    let scope = cx.new(|cx| ScopeSync::new(Issues, context.clone(), cx));
    cx.run_until_parked();
    scope.update(cx, |scope, cx| scope.set_shown(true, cx));
    cx.run_until_parked();
    Fixture {
        github,
        context,
        scope,
        activity,
        _root: root,
    }
}

/// Moves the clock forward one second at a time, so each timer re-arms from when it fired.
fn advance_seconds(cx: &mut TestAppContext, seconds: u64) {
    for _ in 0..seconds {
        advance(cx, 1000);
    }
}

#[gpui::test]
fn a_failing_scope_backs_off_and_resumes_its_cadence_once_github_answers(cx: &mut TestAppContext) {
    let fixture = fixture(cx, Answer::BadRequest);
    assert!(matches!(fixture.problem(cx), Some(ScopeProblem::Failed(_))));

    // Retries 5, 10, 20, 40, 80 s apart: at 5, 15, 35, 75 and 155 s, not every 5 s (60 times).
    advance_seconds(cx, 300);
    assert_eq!(fixture.github.probes(), 6, "the first try and five retries");

    // The next retry (160 s after the last) succeeds, and polling is back to every 5 s.
    fixture.github.set(Answer::Ok);
    advance_seconds(cx, 15);
    assert_eq!(fixture.problem(cx), None);
    assert_eq!(fixture.github.probes(), 7);
    advance_seconds(cx, 10);
    assert_eq!(fixture.github.probes(), 9, "every 5 s again");
}

/// A 502 is retried after 2 s and 8 s without a word to the screen, which
/// keeps loading; the third failure shows `Unavailable`, and the scope keeps trying (30 s, then
/// doubling) until GitHub answers. Whoever waits for the read's answer can tell the quiet
/// wait (`is_retrying_quietly`) from a read that ended.
#[gpui::test]
fn github_failing_on_its_side_is_retried_quietly_then_named(cx: &mut TestAppContext) {
    let fixture = fixture(cx, Answer::BadGateway);
    let loading =
        |cx: &mut TestAppContext| fixture.scope.read_with(cx, |scope, _| scope.is_loading());
    let retrying = |cx: &mut TestAppContext| {
        fixture
            .scope
            .read_with(cx, |scope, _| scope.is_retrying_quietly())
    };
    assert_eq!(fixture.problem(cx), None, "one bad gateway is not news");
    assert!(loading(cx), "the screen keeps loading");
    assert!(retrying(cx), "the read has not answered: it is tried again");

    advance_seconds(cx, 2);
    assert_eq!(fixture.github.probes(), 2, "retried after 2 s");
    assert_eq!(fixture.problem(cx), None);
    assert!(loading(cx));

    advance_seconds(cx, 7);
    assert_eq!(fixture.github.probes(), 2, "the next try waits 8 s");
    advance_seconds(cx, 1);
    assert_eq!(fixture.github.probes(), 3);
    assert_eq!(fixture.problem(cx), Some(ScopeProblem::Unavailable));
    assert!(!loading(cx), "the screen says what is wrong instead");
    assert!(!retrying(cx), "the failure is named: no longer quiet");

    // 30 s, then 60, 120: at 40, 100 and 220 s.
    advance_seconds(cx, 210);
    assert_eq!(fixture.github.probes(), 6);
    assert_eq!(fixture.problem(cx), Some(ScopeProblem::Unavailable));

    // GitHub recovers; the next try (240 s after the last, at 460 s) finds it.
    fixture.github.set(Answer::Ok);
    advance_seconds(cx, 240);
    assert_eq!(fixture.github.probes(), 7);
    assert_eq!(fixture.problem(cx), None);
    assert!(!retrying(cx));
    advance_seconds(cx, 10);
    assert_eq!(fixture.github.probes(), 9, "back to its cadence");
}

#[gpui::test]
fn an_offline_scope_notices_the_network_coming_back_without_a_focus(cx: &mut TestAppContext) {
    let fixture = fixture(cx, Answer::Offline);
    assert_eq!(fixture.problem(cx), Some(ScopeProblem::Offline));

    // 15 s, then doubling: at 15, 45, 105 and 225 s.
    advance_seconds(cx, 240);
    assert_eq!(fixture.github.probes(), 5);
    assert_eq!(fixture.problem(cx), Some(ScopeProblem::Offline));

    // The network is back; the next retry (240 s after the last, at 465 s) finds it.
    fixture.github.set(Answer::Ok);
    advance_seconds(cx, 228);
    assert_eq!(
        fixture.problem(cx),
        None,
        "online again with no window focus"
    );
    assert_eq!(fixture.github.probes(), 6);
}

#[gpui::test]
fn single_sign_on_pauses_polling_until_the_user_returns_to_the_window(cx: &mut TestAppContext) {
    let fixture = fixture(cx, Answer::Sso);
    assert_eq!(
        fixture.problem(cx),
        Some(ScopeProblem::SsoRequired {
            url: AUTHORIZE.to_owned()
        })
    );
    advance_seconds(cx, 120);
    assert_eq!(
        fixture.github.probes(),
        1,
        "no polling while authorization is missing"
    );

    // The user authorized in the browser and comes back to the window.
    fixture.github.set(Answer::Ok);
    fixture.activity.update(cx, WindowActivity::focused);
    cx.run_until_parked();
    assert_eq!(fixture.github.probes(), 2);
    assert_eq!(fixture.problem(cx), None);
}

/// Hiding drops the retry a rate limit planned; showing plans it again, so a screen left and
/// reopened before the reset does not stay rate limited after it.
#[gpui::test]
fn a_rate_limited_scope_left_and_reopened_still_resumes_at_the_reset(cx: &mut TestAppContext) {
    let fixture = fixture(cx, Answer::Ok);
    let issues = LimitedIssues {
        limited: Arc::new(Mutex::new(true)),
        reads: Arc::default(),
    };
    let scope = cx.new(|cx| ScopeSync::new(issues.clone(), fixture.context.clone(), cx));
    cx.run_until_parked();
    scope.update(cx, |scope, cx| scope.set_shown(true, cx));
    cx.run_until_parked();
    let limited = |cx: &mut TestAppContext| {
        scope.read_with(cx, |scope, _| {
            matches!(scope.problem(), Some(ScopeProblem::RateLimited { .. }))
        })
    };
    assert!(limited(cx));

    scope.update(cx, |scope, cx| scope.set_shown(false, cx));
    advance_seconds(cx, 10);
    scope.update(cx, |scope, cx| scope.set_shown(true, cx));
    advance_seconds(cx, 60);
    assert_eq!(*issues.reads.lock(), 1, "nothing is asked before the reset");

    *issues.limited.lock() = false;
    advance_seconds(cx, 70);
    assert_eq!(*issues.reads.lock(), 2, "asked once the limit was reset");
    assert!(!limited(cx));
}
