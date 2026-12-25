//! The GitHub request budget of one simulated hour: the
//! app signed in over ada/widgets visits every GitHub screen for a few minutes each, with the
//! clock advanced one second at a time, and the requests are counted per screen. Then the
//! window is hidden (only the Inbox's poll may continue) and the network goes away: each
//! scope then retries on the offline schedule (15 s after its first failure, doubling up to
//! 5 minutes; `OFFLINE_FIRST_RETRY`, `OFFLINE_MAX_RETRY`), so the app notices the network
//! coming back without being focused while costing one attempt per scope every five minutes
//! once it has been gone a while.
//!
//! The transport answers like a GitHub where nothing changes during the hour: the first
//! answer of each request comes from the screens' own fixtures, and later conditional
//! requests get a 304 with the same validator, which is the steady state the cadence table
//! is written for.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use gpui::http_client::http::{self, HeaderMap, HeaderValue, StatusCode};
use gpui::{TestAppContext, VisualTestContext};
use lycoris_app::Shell;
use lycoris_app::actions_screen::OpenRun;
use lycoris_app::issues::OpenIssue;
use lycoris_app::pull_requests::OpenPullRequest;
use lycoris_git::RemoteRepo;
use lycoris_github::{Request, Response, Transport, TransportError};
use lycoris_state::{
    Connectivity, OFFLINE_FIRST_RETRY, OFFLINE_MAX_RETRY, PULL_LIST_INTERVAL, PULL_SEARCH_INTERVAL,
    RECHECK_DELAYS,
};
use parking_lot::Mutex;
use serde_json::{Value, json};

use crate::pull_request_list::filters::filter_options;
use crate::pull_request_list::{
    REVIEW_SEARCH, dashboard_searches, filtered, node, open_page, probe, search, widgets,
};
use crate::pull_requests::{get, graphql, repository, review_thread_pages};
use crate::repositories::{identity, sign_in, viewer};
use crate::support::{Dirs, app_state, test_services};

/// The Inbox's listing.
const NOTIFICATIONS: &str =
    "https://api.github.com/notifications?all=true&is_done=false&per_page=50";

/// A GitHub where nothing changes: each request is answered by the first template that
/// matches it (method, URL with its query as a set, and the template body as a subset of the
/// JSON body), with a 304 when the request carries the template's own `ETag`.
pub(crate) struct SteadyGitHub {
    templates: Mutex<Vec<Value>>,
    /// Every request: the second of the test it went out in, and its line.
    log: Mutex<Vec<(u64, String)>>,
    /// The seconds the test has advanced the clock by.
    second: Mutex<u64>,
    unmatched: Mutex<Vec<String>>,
    offline: Mutex<bool>,
    /// Where the current stretch's count starts.
    mark: Mutex<usize>,
}

impl SteadyGitHub {
    pub(crate) fn new(templates: &[String]) -> Arc<SteadyGitHub> {
        Arc::new(SteadyGitHub {
            templates: Mutex::new(templates.iter().map(|t| with_etag(t)).collect()),
            log: Mutex::new(Vec::new()),
            second: Mutex::new(0),
            unmatched: Mutex::new(Vec::new()),
            offline: Mutex::new(false),
            mark: Mutex::new(0),
        })
    }

    /// Puts `templates` before the others, so they answer from now on.
    pub(crate) fn prefer(&self, templates: &[String]) {
        let mut all: Vec<Value> = templates.iter().map(|t| with_etag(t)).collect();
        all.extend(self.templates.lock().drain(..));
        *self.templates.lock() = all;
    }

    pub(crate) fn count(&self) -> usize {
        self.log.lock().len()
    }

    /// The requests since `from`, counted by method, path and GraphQL operation.
    pub(crate) fn since(&self, from: usize) -> BTreeMap<String, usize> {
        let mut counts = BTreeMap::new();
        for (_, line) in self.log.lock().iter().skip(from) {
            *counts.entry(line.clone()).or_default() += 1;
        }
        counts
    }

    /// The seconds the requests since `from` went out in, by method, path and operation.
    fn times_since(&self, from: usize) -> BTreeMap<String, Vec<u64>> {
        let mut times: BTreeMap<String, Vec<u64>> = BTreeMap::new();
        for (second, line) in self.log.lock().iter().skip(from) {
            times.entry(line.clone()).or_default().push(*second);
        }
        times
    }

    fn answer(&self, request: &Request) -> Result<Response, TransportError> {
        let body: Option<Value> = serde_json::from_slice(request.body_bytes()).ok();
        let operation = body
            .as_ref()
            .and_then(|b| b.get("operationName"))
            .and_then(Value::as_str)
            .map_or_else(String::new, |op| format!(" {op}"));
        let line = format!("{} {}{operation}", request.method(), request.url().path());
        let conditional = request.headers().contains_key("if-none-match");
        let second = *self.second.lock();
        self.log.lock().push((
            second,
            if conditional {
                format!("{line} (conditional)")
            } else {
                line.clone()
            },
        ));
        if *self.offline.lock() {
            return Err(TransportError::Connect("offline in the test".into()));
        }
        let templates = self.templates.lock();
        let Some(template) = templates
            .iter()
            .find(|t| matches(t, request, body.as_ref()))
        else {
            self.unmatched
                .lock()
                .push(format!("{line} {}", request.url()));
            return Err(TransportError::Other(format!("unmatched {line}").into()));
        };
        let response = &template["response"];
        let mut headers = HeaderMap::new();
        if let Some(map) = response["headers"].as_object() {
            for (name, value) in map {
                headers.append(
                    http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
                    HeaderValue::from_str(value.as_str().unwrap()).unwrap(),
                );
            }
        }
        let etag = headers.get("etag").cloned();
        let validated = request
            .headers()
            .get("if-none-match")
            .is_some_and(|sent| Some(sent) == etag.as_ref());
        if validated {
            return Ok(Response {
                status: StatusCode::NOT_MODIFIED,
                headers,
                body: Vec::<u8>::new().into(),
            });
        }
        let body = match (&response["body"], &response["body_text"]) {
            (Value::Null, Value::String(text)) => text.clone().into_bytes(),
            (Value::Null, _) => Vec::new(),
            (json, _) => json.to_string().into_bytes(),
        };
        Ok(Response {
            status: StatusCode::from_u16(
                u16::try_from(response["status"].as_u64().unwrap()).unwrap(),
            )
            .unwrap(),
            headers,
            body: body.into(),
        })
    }
}

/// Job 50's whole log, read once run 32 finished: the API's redirect to a signed URL on
/// another host, then the text from there (the shape of `lycoris-github`'s `actions_job_log`
/// fixture, from docs.github.com "Download job logs for a workflow run").
fn finished_job_log() -> Vec<String> {
    const SIGNED: &str =
        "https://results-receiver.actions.example.com/logs/50.txt?sig=c2lnbmF0dXJl";
    vec![
        json!({
            "request": {
                "method": "GET",
                "url": "https://api.github.com/repos/ada/widgets/actions/jobs/50/logs"
            },
            "response": { "status": 302, "headers": { "location": SIGNED } }
        })
        .to_string(),
        json!({
            "request": { "method": "GET", "url": SIGNED },
            "response": {
                "status": 200,
                "headers": { "content-type": "text/plain" },
                "body_text": "2026-12-03T14:20:10.0000000Z Current runner version: '2.330.0'\n\
                              2026-12-03T14:21:40.0000000Z test spins ... ok\n"
            }
        })
        .to_string(),
    ]
}

/// The template, with a weak `ETag` on a successful REST `GET` answer that has none, as
/// GitHub sends one with every such answer.
fn with_etag(template: &str) -> Value {
    let mut value: Value = serde_json::from_str(template).unwrap();
    let get = value["request"]["method"] == "GET";
    let ok = value["response"]["status"] == 200;
    let rest = !value["request"]["url"]
        .as_str()
        .unwrap_or_default()
        .ends_with("/graphql");
    if get && ok && rest && value["response"]["headers"].get("etag").is_none() {
        let tag = format!("W/\"{:x}\"", template.len());
        if !value["response"]["headers"].is_object() {
            value["response"]["headers"] = json!({});
        }
        value["response"]["headers"]["etag"] = json!(tag);
    }
    value
}

fn matches(template: &Value, request: &Request, body: Option<&Value>) -> bool {
    let wanted = &template["request"];
    if wanted["method"].as_str() != Some(request.method().as_str()) {
        return false;
    }
    if wanted["headers"].get("if-none-match").is_some() {
        // A conditional template: this transport answers conditional requests itself.
        return false;
    }
    let (base, query) = wanted["url"].as_str().unwrap().split_once('?').map_or_else(
        || (wanted["url"].as_str().unwrap(), Vec::new()),
        |(base, query)| {
            let mut pairs: Vec<(String, String)> = query
                .split('&')
                .map(|pair| {
                    let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
                    (k.to_owned(), v.replace("%3A", ":").replace('+', " "))
                })
                .collect();
            pairs.sort();
            (base, pairs)
        },
    );
    let mut sent: Vec<(String, String)> = request
        .url()
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    sent.sort();
    let sent_base = request.url().as_str().split('?').next().unwrap_or_default();
    if base != sent_base || query != sent {
        return false;
    }
    match (&wanted["body"], body) {
        (Value::Null, _) => true,
        (subset, Some(body)) => is_subset(subset, body),
        (_, None) => false,
    }
}

fn is_subset(subset: &Value, value: &Value) -> bool {
    match (subset, value) {
        (Value::Object(a), Value::Object(b)) => a
            .iter()
            .all(|(k, v)| b.get(k).is_some_and(|w| is_subset(v, w))),
        _ => subset == value,
    }
}

impl Transport for SteadyGitHub {
    fn send(&self, request: Request) -> BoxFuture<'static, Result<Response, TransportError>> {
        futures::future::ready(self.answer(&request)).boxed()
    }
}

// ---------------------------------------------------------------------------------------

pub(crate) fn widgets_ref() -> RemoteRepo {
    RemoteRepo {
        host: "github.com".to_owned(),
        owner: "ada".to_owned(),
        name: "widgets".to_owned(),
    }
}

/// The templates every screen of the hour needs for its first answer.
pub(crate) fn templates() -> Vec<String> {
    let mut all = vec![
        viewer(),
        repository(),
        // The Inbox: GitHub's usual poll interval, with a validator.
        format!(
            r#"{{ "request": {{ "method": "GET", "url": "{NOTIFICATIONS}" }},
                 "response": {{ "status": 200,
                               "headers": {{ "etag": "W/\"inbox\"", "x-poll-interval": "60" }},
                               "body": [] }} }}"#
        ),
        probe(),
        open_page(
            vec![node(12, "Make the widget spin"), node(11, "Spin faster")],
            2,
            None,
            None,
        ),
        search(REVIEW_SEARCH, Vec::new()),
    ];
    all.extend(dashboard_searches());
    all.extend(crate::issues::templates());
    all.push(crate::issues::probe());
    all.push(crate::issues::open_page(
        &[crate::issues::row(7, "The widget squeaks")],
        true,
    ));
    all.push(crate::issues::detail_probe(7));
    all.push(crate::issues::detail(7, "The widget squeaks", "OPEN", None));
    all.push(crate::actions::workflows());
    all.push(crate::actions::runs_on_main(&[
        crate::actions::run(32, 5, "in_progress", None),
        crate::actions::run(30, 5, "completed", Some("failure")),
    ]));
    all.extend(crate::actions::running_run("in_progress", None));
    all.push(crate::actions::step_log());
    all.extend(crate::actions::failed_run());
    all.push(graphql(
        "AssignableUsers",
        json!({ "owner": "ada", "name": "widgets" }),
        json!({ "repository": { "assignableUsers": { "nodes": [] } } }),
    ));
    // Pull request octocat/Hello-World#1347 as `pull_conversation_review_comments.json`
    // answers it (a review with 145 inline comments, so each read of the conversation also
    // sends two `ReviewComments` follow-up pages), after the REST probe the detail sends first.
    all.push(get(
        "https://api.github.com/repos/octocat/Hello-World/pulls/1347",
        json!({ "number": 1347, "state": "open", "updated_at": "2026-12-04T09:30:00Z" }),
    ));
    let conversation: Value = serde_json::from_str(include_str!(
        "../../../lycoris-github/tests/fixtures/pull_conversation_review_comments.json"
    ))
    .unwrap();
    all.extend(
        conversation["exchanges"]
            .as_array()
            .unwrap()
            .iter()
            .map(Value::to_string),
    );
    // Its review threads (two pages), which the detail reads after each conversation read
    // that shows inline comments.
    all.extend(review_thread_pages());
    all.push(graphql(
        "AssignableUsers",
        json!({ "owner": "octocat", "name": "Hello-World" }),
        json!({ "repository": { "assignableUsers": { "nodes": [] } } }),
    ));
    // What a finished run 32 asks for besides itself.
    all.push(get(
        "https://api.github.com/repos/ada/widgets/actions/runs/32/artifacts?per_page=100",
        json!({ "total_count": 0, "artifacts": [] }),
    ));
    all.push(get(
        "https://api.github.com/repos/ada/widgets/commits/6dcb09b5b57875f334f61aebed695e2e4193db5e/check-runs?filter=latest&per_page=100",
        json!({ "total_count": 0, "check_runs": [] }),
    ));
    all
}

/// The REST probe of #1347 once the pull request changed at `updated_at`: a new validator, so
/// the next conditional probe gets a 200 and the detail reads the conversation again.
fn changed_probe(updated_at: &str, etag: &str) -> String {
    json!({
        "request": {
            "method": "GET",
            "url": "https://api.github.com/repos/octocat/Hello-World/pulls/1347"
        },
        "response": {
            "status": 200,
            "headers": { "etag": etag },
            "body": { "number": 1347, "state": "open", "updated_at": updated_at }
        }
    })
    .to_string()
}

pub(crate) fn hello_world() -> RemoteRepo {
    RemoteRepo {
        host: "github.com".to_owned(),
        owner: "octocat".to_owned(),
        name: "Hello-World".to_owned(),
    }
}

/// Advances the clock `seconds` times by one second, stamping the requests of each second.
fn step(seconds: u64, github: &SteadyGitHub, cx: &mut VisualTestContext) {
    for _ in 0..seconds {
        *github.second.lock() += 1;
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
    }
}

fn press(keys: &str, cx: &mut VisualTestContext) {
    cx.simulate_keystrokes(keys);
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

pub(crate) fn dispatch(action: Box<dyn gpui::Action>, cx: &mut VisualTestContext) {
    cx.update(|window, cx| window.dispatch_action(action, cx));
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

/// One stretch of the hour: what the user looked at, for how long, and what it asked.
/// Requests are counted from the end of the previous stretch, so the ones a navigation
/// sends belong to the screen it opened.
fn stretch(
    label: &str,
    minutes: u64,
    github: &SteadyGitHub,
    report: &mut Vec<(String, u64, BTreeMap<String, usize>)>,
    cx: &mut VisualTestContext,
) -> BTreeMap<String, usize> {
    let from = *github.mark.lock();
    step(minutes * 60, github, cx);
    *github.mark.lock() = github.count();
    let counts = github.since(from);
    report.push((label.to_owned(), minutes, counts.clone()));
    counts
}

fn total(counts: &BTreeMap<String, usize>) -> usize {
    counts.values().sum()
}

fn print(report: &[(String, u64, BTreeMap<String, usize>)]) {
    for (label, minutes, counts) in report {
        println!("{label} ({minutes} min): {} requests", total(counts));
        for (line, n) in counts {
            println!("    {n:4}  {line}");
        }
    }
}

/// `Pss`, `Pss_Anon` and `Rss` of this process from `/proc/self/smaps_rollup`, in MB.
fn memory() -> String {
    let rollup = std::fs::read_to_string("/proc/self/smaps_rollup").unwrap_or_default();
    let field = |name: &str| {
        rollup
            .lines()
            .find_map(|line| line.strip_prefix(name))
            .and_then(|rest| rest.trim().strip_suffix("kB"))
            .and_then(|kb| kb.trim().parse::<f64>().ok())
            .map_or(0.0, |kb| kb / 1024.0)
    };
    format!(
        "Rss {:.1} MB, Pss {:.1} MB, Pss_Anon {:.1} MB, Pss_File {:.1} MB",
        field("Rss:"),
        field("Pss:"),
        field("Pss_Anon:"),
        field("Pss_File:")
    )
}

#[gpui::test]
fn one_simulated_hour_over_every_github_screen_stays_within_the_cadence(cx: &mut TestAppContext) {
    println!("memory before the app: {}", memory());
    let github = SteadyGitHub::new(&templates());
    let dirs = Dirs::new();
    let repo = widgets();
    identity(repo.home());
    let paths = dirs.paths;
    let home = repo.home().to_owned();
    let served: Arc<dyn Transport> = github.clone();
    cx.update(|cx| {
        let mut services = test_services(Some(paths), Some(&home), cx);
        services.transport = served;
        let id = services
            .data
            .add_repo(repo.path(), chrono::Utc::now())
            .unwrap();
        services.data.mark_opened(id, chrono::Utc::now()).unwrap();
        lycoris_app::init(services, cx);
    });
    let (_shell, cx) = cx.add_window_view(Shell::new);
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    sign_in(cx);
    cx.run_until_parked();

    let mut report = Vec::new();
    let start = github.count();
    *github.mark.lock() = start;
    stretch("Changes (sign-in, then idle)", 5, &github, &mut report, cx);
    press("ctrl-3", cx);
    stretch("Pull requests list", 10, &github, &mut report, cx);
    dispatch(
        Box::new(OpenPullRequest {
            repo: hello_world(),
            number: 1347,
        }),
        cx,
    );
    // The pull request changes twice while it is shown (a new comment, say): each change
    // reads the conversation again, its follow-up pages included.
    step(4 * 60, &github, cx);
    github.prefer(&[changed_probe("2026-12-04T10:04:00Z", "W/\"1347-second\"")]);
    step(3 * 60, &github, cx);
    github.prefer(&[changed_probe("2026-12-04T10:07:00Z", "W/\"1347-third\"")]);
    let detail = stretch(
        "Pull request #1347 detail (changes twice)",
        3,
        &github,
        &mut report,
        cx,
    );
    press("ctrl-4", cx);
    let issues = stretch("Issues list", 5, &github, &mut report, cx);
    dispatch(
        Box::new(OpenIssue {
            repo: widgets_ref(),
            number: 7,
        }),
        cx,
    );
    stretch("Issue #7 detail", 5, &github, &mut report, cx);
    press("ctrl-5", cx);
    stretch(
        "Actions list (run 32 in progress)",
        5,
        &github,
        &mut report,
        cx,
    );
    dispatch(
        Box::new(OpenRun {
            repo: widgets_ref(),
            run_id: 32,
            job_id: Some(50),
        }),
        cx,
    );
    stretch("Run 32 detail, in progress", 3, &github, &mut report, cx);
    github.prefer(&crate::actions::running_run("completed", Some("success")));
    github.prefer(&finished_job_log());
    let finished = stretch("Run 32 detail, finished", 2, &github, &mut report, cx);
    press("ctrl-6", cx);
    stretch("Inbox", 5, &github, &mut report, cx);
    press("ctrl-1", cx);
    stretch("Changes", 5, &github, &mut report, cx);
    let hour = github.since(start);
    println!("memory after the hour: {}", memory());

    // Hidden over the Pull requests list: only the Inbox may keep polling.
    press("ctrl-3", cx);
    stretch("Pull requests list again", 1, &github, &mut report, cx);
    let activity = app_state(cx, |state, _| state.github.activity.clone());
    activity.update(cx, |activity, cx| activity.set_visible(false, cx));
    let hidden = stretch(
        "Window hidden (Pull requests shown)",
        30,
        &github,
        &mut report,
        cx,
    );
    activity.update(cx, |activity, cx| activity.set_visible(true, cx));
    let shown_again = stretch("Visible again", 1, &github, &mut report, cx);

    // Offline for twenty minutes, still focused and visible: each scope retries on the offline
    // schedule (K9), never faster.
    *github.offline.lock() = true;
    let offline_from = github.count();
    let offline_start = *github.second.lock();
    let offline = stretch(
        "Offline (Pull requests shown)",
        20,
        &github,
        &mut report,
        cx,
    );
    let attempts = github.times_since(offline_from);
    let offline_since = app_state(cx, |state, cx| state.session.read(cx).connectivity());
    // Back online: the next retry finds the network and every scope answers again, without a
    // focus change.
    *github.offline.lock() = false;
    let online_from = github.count();
    let back = stretch("Network back", 5, &github, &mut report, cx);
    let online_after = app_state(cx, |state, cx| state.session.read(cx).connectivity());
    let back_times = github.times_since(online_from);
    print(&report);
    println!("hour: {} requests", total(&hour));
    let mut unmatched = github.unmatched.lock().clone();
    unmatched.dedup();
    println!("unmatched (deduplicated): {unmatched:#?}");
    assert_eq!(
        unmatched,
        Vec::<String>::new(),
        "every request the screens send is one the hour expects"
    );
    // The selected job finished: its whole log is downloaded once (the API's redirect, then
    // the signed URL on the other host), and never again for the rest of the hour.
    assert_eq!(
        finished.get("GET /repos/ada/widgets/actions/jobs/50/logs"),
        Some(&1),
        "{finished:#?}"
    );
    assert_eq!(
        hour.get("GET /repos/ada/widgets/actions/jobs/50/logs"),
        Some(&1),
        "{hour:#?}"
    );

    // Three reads of the conversation (the first open and two changes), each with the
    // review's two follow-up pages; the 304s in between read nothing.
    assert_eq!(
        detail.get("POST /graphql PullTimeline"),
        Some(&3),
        "{detail:#?}"
    );
    assert_eq!(
        detail.get("POST /graphql ReviewComments"),
        Some(&6),
        "every follow-up page is counted: {detail:#?}"
    );
    // The review threads follow the conversation: both pages after each of its three reads,
    // never on a timer of their own.
    assert_eq!(
        detail.get("POST /graphql ReviewThreads"),
        Some(&6),
        "{detail:#?}"
    );

    // The list's first page brings the pinned issues in the same query, read
    // once when the screen opens; the probes in between read nothing.
    assert_eq!(
        issues.get("POST /graphql IssueList"),
        Some(&1),
        "one IssueList for the page and its pinned issues: {issues:#?}"
    );

    let inbox_hidden = hidden
        .iter()
        .filter(|(line, _)| line.contains("/notifications"))
        .map(|(_, n)| n)
        .sum::<usize>();
    assert_eq!(
        total(&hidden),
        inbox_hidden,
        "only the Inbox polls while hidden: {hidden:#?}"
    );
    assert!(
        inbox_hidden <= 31,
        "the Inbox polls at most every X-Poll-Interval"
    );
    assert!(
        total(&shown_again) > 0,
        "becoming visible revalidates the shown scopes"
    );
    assert!(
        matches!(offline_since, Connectivity::Offline { .. }),
        "the session says it is offline"
    );
    assert_eq!(
        attempts.keys().collect::<Vec<_>>(),
        shown_again.keys().collect::<Vec<_>>(),
        "exactly the scopes that poll while visible retry offline: {offline:#?}"
    );
    for (scope, times) in &attempts {
        let first = times[0] - offline_start;
        // A scope first fails at its next poll: searches poll every five minutes, the rest
        // every two at most.
        let cadence = if scope.contains("SearchPullRequests") {
            PULL_SEARCH_INTERVAL
        } else {
            PULL_LIST_INTERVAL
        };
        let gaps: Vec<u64> = times.windows(2).map(|pair| pair[1] - pair[0]).collect();
        let expected: Vec<u64> = (0..gaps.len())
            .map(|failures| offline_retry(failures).as_secs())
            .collect();
        assert!(
            first <= cadence.as_secs(),
            "{scope} first fails at its next poll (at most {cadence:?}), not at {first} s"
        );
        assert_eq!(
            gaps, expected,
            "{scope} retries 15 s after its first failure, doubling up to 5 min"
        );
        // What is left of the twenty minutes after the first failure holds the five doublings
        // (465 s), then capped waits: two for a scope that polls every two minutes, one for a
        // search, whose first failure can come up to five minutes in.
        let doublings: u64 = (0..5)
            .map(|failures| offline_retry(failures).as_secs())
            .sum();
        let capped = (20 * 60 - first).saturating_sub(doublings) / OFFLINE_MAX_RETRY.as_secs();
        assert!(
            gaps.iter()
                .filter(|&&gap| gap == OFFLINE_MAX_RETRY.as_secs())
                .count() as u64
                >= capped,
            "{scope} settles at one attempt every five minutes: {gaps:?}"
        );
    }
    assert_eq!(
        online_after,
        Connectivity::Online,
        "the session is online again"
    );
    for scope in attempts.keys() {
        let answered = back_times.get(scope).map_or(0, Vec::len);
        assert!(
            answered > 0,
            "{scope} asks again once the network is back, without focus: {back:#?}"
        );
        let first = back_times[scope][0] - (offline_start + 20 * 60);
        assert!(
            first <= OFFLINE_MAX_RETRY.as_secs(),
            "{scope} notices within one capped wait, not after {first} s"
        );
    }
}

/// The offline wait after `failures + 1` failures in a row: `OFFLINE_FIRST_RETRY` doubled per
/// further failure, at most `OFFLINE_MAX_RETRY`.
fn offline_retry(failures: usize) -> Duration {
    let doubled = OFFLINE_FIRST_RETRY.saturating_mul(1 << failures.min(16));
    doubled.min(OFFLINE_MAX_RETRY)
}

/// The app over ada/widgets, signed in, answering from `github`.
fn start<'a>(github: &Arc<SteadyGitHub>, cx: &'a mut TestAppContext) -> &'a mut VisualTestContext {
    let dirs = Dirs::new();
    let repo = widgets();
    identity(repo.home());
    let paths = dirs.paths;
    let home = repo.home().to_owned();
    let served: Arc<dyn Transport> = github.clone();
    cx.update(|cx| {
        let mut services = test_services(Some(paths), Some(&home), cx);
        services.transport = served;
        let id = services
            .data
            .add_repo(repo.path(), chrono::Utc::now())
            .unwrap();
        services.data.mark_opened(id, chrono::Utc::now()).unwrap();
        lycoris_app::init(services, cx);
    });
    let (_shell, cx) = cx.add_window_view(Shell::new);
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    sign_in(cx);
    cx.run_until_parked();
    cx
}

/// The gaps between the seconds of `line`'s requests since `from`, and when the first went.
fn schedule(github: &SteadyGitHub, from: usize, line: &str) -> (Vec<u64>, Vec<u64>) {
    let times: Vec<u64> = github
        .times_since(from)
        .into_iter()
        .filter(|(sent, _)| sent.starts_with(line))
        .flat_map(|(_, times)| times)
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    let gaps = times.windows(2).map(|pair| pair[1] - pair[0]).collect();
    (times, gaps)
}

/// The later schedules: a pull request search tab and
/// the sidebar's review count share one search every five minutes while the list probe keeps
/// its two; a merge state GitHub is still computing is read again 2, 4 and 8 s after the
/// detail opens and never while the window is hidden.
#[gpui::test]
fn pull_request_searches_and_merge_rechecks_keep_their_schedule(cx: &mut TestAppContext) {
    let github = SteadyGitHub::new(&templates());
    let cx = start(&github, cx);
    press("ctrl-3", cx);
    press("ctrl-tab", cx);

    // On "Needs my review": one search every five minutes (the count shares it), no probe.
    let from = github.count();
    step(16 * 60, &github, cx);
    let (searches, search_gaps) = schedule(&github, from, "POST /graphql SearchPullRequests");
    let (probes, _) = schedule(&github, from, "GET /repos/ada/widgets/pulls");
    assert_eq!(
        search_gaps,
        vec![PULL_SEARCH_INTERVAL.as_secs(); 2],
        "the search tab asks every five minutes: {searches:?}"
    );
    assert_eq!(
        probes,
        Vec::<u64>::new(),
        "the hidden Open tab is not probed"
    );

    // Back on Open: its probe every two minutes, the count's search still every five.
    press("ctrl-shift-tab", cx);
    let from = github.count();
    step(16 * 60, &github, cx);
    let (_, search_gaps) = schedule(&github, from, "POST /graphql SearchPullRequests");
    let (probes, probe_gaps) = schedule(&github, from, "GET /repos/ada/widgets/pulls");
    assert!(
        !search_gaps.is_empty()
            && search_gaps
                .iter()
                .all(|&gap| gap == PULL_SEARCH_INTERVAL.as_secs()),
        "the review count searches every five minutes: {search_gaps:?}"
    );
    assert!(
        probe_gaps.len() >= 6
            && probe_gaps
                .iter()
                .all(|&gap| gap == PULL_LIST_INTERVAL.as_secs()),
        "the list probes every two minutes: {probes:?}"
    );

    // #1347 opens with its merge state still being computed.
    let scenario: Value = serde_json::from_str(include_str!(
        "../../../lycoris-github/tests/fixtures/merge_pull_detail.json"
    ))
    .unwrap();
    let computing: Vec<String> = scenario["exchanges"]
        .as_array()
        .unwrap()
        .iter()
        .map(|exchange| {
            let mut exchange = exchange.clone();
            if exchange["request"]["body"]["operationName"] == "PullDetail" {
                let pull = &mut exchange["response"]["body"]["data"]["repository"]["pullRequest"];
                pull["mergeStateStatus"] = "UNKNOWN".into();
                pull["mergeable"] = "UNKNOWN".into();
                pull["autoMergeRequest"] = Value::Null;
            }
            exchange.to_string()
        })
        .collect();
    github.prefer(&computing);
    let from = github.count();
    let opened = *github.second.lock();
    dispatch(
        Box::new(OpenPullRequest {
            repo: hello_world(),
            number: 1347,
        }),
        cx,
    );
    // Within the detail's own 60 s poll.
    step(30, &github, cx);
    let (rechecks, _) = schedule(
        &github,
        from,
        "GET /repos/octocat/Hello-World/pulls/1347 (conditional)",
    );
    let mut at = opened;
    let expected: Vec<u64> = RECHECK_DELAYS
        .iter()
        .map(|delay| {
            at += delay.as_secs();
            at
        })
        .collect();
    assert_eq!(
        rechecks, expected,
        "read again 2, 4 and 8 s apart, then left to the detail's own poll"
    );

    // Hidden with the detail shown: only the Inbox polls, and no recheck comes back.
    let activity = app_state(cx, |state, _| state.github.activity.clone());
    activity.update(cx, |activity, cx| activity.set_visible(false, cx));
    let from = github.count();
    step(10 * 60, &github, cx);
    let hidden: BTreeMap<String, usize> = github
        .since(from)
        .into_iter()
        .filter(|(line, _)| !line.contains("/notifications"))
        .collect();
    assert_eq!(
        hidden,
        BTreeMap::new(),
        "nothing but the Inbox while hidden"
    );
    let mut unmatched = github.unmatched.lock().clone();
    unmatched.dedup();
    assert_eq!(unmatched, Vec::<String>::new());
}

// The Files tab's two scopes.

/// The Files tab's listing (`pull_files.json`, two pages) and the viewer's marks
/// (`pull_files_viewed.json`, two GraphQL pages) for #1347.
fn files_templates() -> Vec<String> {
    [
        include_str!("../../../lycoris-github/tests/fixtures/pull_files.json"),
        include_str!("../../../lycoris-github/tests/fixtures/pull_files_viewed.json"),
    ]
    .into_iter()
    .flat_map(|file| {
        let scenario: Value = serde_json::from_str(file).unwrap();
        scenario["exchanges"]
            .as_array()
            .unwrap()
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
    })
    .collect()
}

/// The Files tab's schedule (`PullFilesScope`, `PullViewedScope`): its listing and the
/// viewer's marks are read once when the tab is first shown and never on a timer; showing it
/// again later only revalidates the pull request (a 304), reading neither again; nothing is
/// asked for it while another tab is shown.
#[gpui::test]
fn the_files_tab_reads_its_files_once_and_never_polls(cx: &mut TestAppContext) {
    let github = SteadyGitHub::new(&templates());
    github.prefer(&files_templates());
    let cx = start(&github, cx);
    dispatch(
        Box::new(OpenPullRequest {
            repo: hello_world(),
            number: 1347,
        }),
        cx,
    );
    step(5, &github, cx);
    let reads = |counts: &BTreeMap<String, usize>| -> BTreeMap<String, usize> {
        counts
            .iter()
            .filter(|(line, _)| line.contains("/files") || line.contains("ViewedFiles"))
            .map(|(line, n)| (line.clone(), *n))
            .collect()
    };

    // Shown for ten minutes: one read of each page, then nothing.
    let from = github.count();
    let opened = *github.second.lock();
    press("alt-4", cx);
    step(10 * 60, &github, cx);
    let shown = github.since(from);
    assert_eq!(
        reads(&shown),
        BTreeMap::from([
            (
                "GET /repos/octocat/Hello-World/pulls/1347/files".to_owned(),
                1
            ),
            ("GET /repositories/1296269/pulls/1347/files".to_owned(), 1),
            ("POST /graphql ViewedFiles".to_owned(), 2),
        ]),
        "{shown:#?}"
    );
    let last_read = github
        .times_since(from)
        .into_iter()
        .filter(|(line, _)| line.contains("/files") || line.contains("ViewedFiles"))
        .flat_map(|(_, times)| times)
        .max();
    assert!(
        last_read.is_some_and(|second| second <= opened + 1),
        "both are read as the tab opens, never later: {last_read:?} after {opened}"
    );

    // Neither scope polls: the pull request is probed by the detail alone, at most once a
    // minute (a timer on either scope would add its own probes).
    let probes = shown
        .get("GET /repos/octocat/Hello-World/pulls/1347 (conditional)")
        .copied()
        .unwrap_or_default();
    println!("Files tab, ten minutes: {probes} conditional probes");
    assert!(
        probes <= 10,
        "only the detail's own poll probes the pull request: {shown:#?}"
    );

    // Another tab for five minutes: nothing for the Files tab.
    let from = github.count();
    press("alt-1", cx);
    step(5 * 60, &github, cx);
    assert_eq!(reads(&github.since(from)), BTreeMap::new());

    // Shown again, older than `DETAIL_POLL`: the pull request is probed, nothing is re-read.
    assert!(5 * 60 > lycoris_state::DETAIL_POLL.as_secs());
    let from = github.count();
    press("alt-4", cx);
    step(2 * 60, &github, cx);
    let again = github.since(from);
    assert_eq!(reads(&again), BTreeMap::new(), "{again:#?}");
    assert!(
        again
            .get("GET /repos/octocat/Hello-World/pulls/1347 (conditional)")
            .is_some_and(|&n| n >= 1),
        "the pull request is revalidated: {again:#?}"
    );
    let mut unmatched = github.unmatched.lock().clone();
    unmatched.dedup();
    assert_eq!(unmatched, Vec::<String>::new());
}

// A GitHub Enterprise Server's meta probe.

/// An Enterprise Server 3.21 that answers its meta probe and `GET /user` for two tokens
/// (the shape of `lycoris-github`'s `ghes_sign_in` fixture, from docs.github.com GHES 3.21
/// "Get GitHub Enterprise Server meta information"), and an empty notification inbox.
fn enterprise_templates() -> Vec<String> {
    let user = |token: &str, login: &str| {
        json!({
            "request": {
                "method": "GET",
                "url": "https://ghe.example.com/api/v3/user",
                "headers": { "authorization": format!("Bearer {token}") }
            },
            "response": {
                "status": 200,
                "headers": { "x-oauth-scopes": "repo, read:org, workflow" },
                "body": { "login": login, "id": 3, "name": null, "avatar_url": "" }
            }
        })
        .to_string()
    };
    vec![
        json!({
            "request": { "method": "GET", "url": "https://ghe.example.com/api/v3/meta" },
            "response": {
                "status": 200,
                "body": { "verifiable_password_authentication": false, "installed_version": "3.21.0" }
            }
        })
        .to_string(),
        user("ghp_FAKEenterprisemona", "mona"),
        user("ghp_FAKEenterprisehubot", "hubot"),
        json!({
            "request": {
                "method": "GET",
                "url": "https://ghe.example.com/api/v3/notifications?all=true&is_done=false&per_page=50"
            },
            "response": { "status": 200, "headers": { "etag": "\"ghe-inbox\"" }, "body": [] }
        })
        .to_string(),
    ]
}

/// The meta probe runs once per host and run: one request when the first account
/// signs in to the server, none for a second account half an hour later, none in the rest of
/// the hour.
#[gpui::test]
fn an_enterprise_server_is_probed_once_in_an_hour(cx: &mut TestAppContext) {
    let github = SteadyGitHub::new(&templates());
    github.prefer(&enterprise_templates());
    let cx = start(&github, cx);
    let from = github.count();
    let sign_in_enterprise = |token: &str, cx: &mut VisualTestContext| {
        let host = lycoris_github::Host::from_address("https://ghe.example.com").unwrap();
        let token = lycoris_github::Secret::new(token.to_owned());
        let task = cx.update(|_, cx| {
            let session = lycoris_app::AppState::global(cx).session.clone();
            session.update(cx, |session, cx| {
                session.sign_in_with_token(host, token, cx)
            })
        });
        cx.run_until_parked();
        cx.foreground_executor().block_test(task).unwrap();
    };
    sign_in_enterprise("ghp_FAKEenterprisemona", cx);
    step(30 * 60, &github, cx);
    sign_in_enterprise("ghp_FAKEenterprisehubot", cx);
    step(30 * 60, &github, cx);
    let counts = github.since(from);
    assert_eq!(
        counts.get("GET /api/v3/meta").copied(),
        Some(1),
        "{counts:#?}"
    );
    let mut unmatched = github.unmatched.lock().clone();
    unmatched.dedup();
    assert_eq!(unmatched, Vec::<String>::new());
}

// The lists' filter.

/// The filter's schedule (`PullQuery::Filtered`, `FilterOptionsScope`): a filter GitHub has
/// to answer is one counted search once typing pauses, asked again every five minutes while
/// its list is shown, with the tab's own list not probed behind it and nothing asked while
/// another screen is shown; the repository's filter choices are asked once, by the first
/// menu opened, and never on a timer or when the window comes back.
#[gpui::test]
fn a_filtered_list_searches_every_five_minutes_and_asks_its_choices_once(cx: &mut TestAppContext) {
    const FILTERED: &str = "POST /graphql FilteredPullRequests";
    const CHOICES: &str = "POST /graphql RepoFilterOptions";
    let github = SteadyGitHub::new(&templates());
    github.prefer(&[
        filtered("widget", vec![node(12, "Make the widget spin")], 1, 3),
        filter_options(),
    ]);
    let cx = start(&github, cx);
    press("ctrl-3", cx);
    step(5, &github, cx);

    // Six keystrokes, then sixteen minutes on the filtered list.
    let from = github.count();
    press("/", cx);
    for key in ["w", "i", "d", "g", "e", "t"] {
        cx.simulate_input(key);
    }
    step(16 * 60, &github, cx);
    let (searches, gaps) = schedule(&github, from, FILTERED);
    println!("Filtered list, sixteen minutes: searches at {searches:?}");
    assert_eq!(
        gaps,
        vec![PULL_SEARCH_INTERVAL.as_secs(); 3],
        "one search for the six keystrokes, then one every five minutes: {searches:?}"
    );
    let shown = github.since(from);
    assert_eq!(shown.get(FILTERED), Some(&4), "{shown:#?}");
    let (probes, _) = schedule(&github, from, "GET /repos/ada/widgets/pulls");
    assert_eq!(
        probes,
        Vec::<u64>::new(),
        "the tab's own list is not probed behind its filter"
    );
    assert_eq!(shown.get(CHOICES), None, "no menu was opened: {shown:#?}");

    // The first menu asks for the repository's choices; ten minutes later, and after other
    // menus, that is still the one request.
    let from = github.count();
    click("pull-filter-label", cx);
    press("escape", cx);
    click("pull-filter-author", cx);
    press("escape", cx);
    step(10 * 60, &github, cx);
    click("pull-filter-milestone", cx);
    press("escape", cx);
    let menus = github.since(from);
    assert_eq!(menus.get(CHOICES), Some(&1), "{menus:#?}");

    // The window hidden for a minute and visible again: the shown scopes revalidate, and
    // the choices, good for a day, are not among them.
    let activity = app_state(cx, |state, _| state.github.activity.clone());
    activity.update(cx, |activity, cx| activity.set_visible(false, cx));
    step(60, &github, cx);
    let from = github.count();
    activity.update(cx, |activity, cx| activity.set_visible(true, cx));
    step(5, &github, cx);
    let visible = github.since(from);
    assert_eq!(visible.get(FILTERED), Some(&1), "{visible:#?}");
    assert_eq!(visible.get(CHOICES), None, "{visible:#?}");

    // Another screen for eleven minutes: the filtered list is hidden and asks nothing.
    press("ctrl-1", cx);
    let from = github.count();
    step(11 * 60, &github, cx);
    let hidden = github.since(from);
    assert_eq!(hidden.get(FILTERED), None, "{hidden:#?}");
    assert_eq!(hidden.get(CHOICES), None, "{hidden:#?}");

    let mut unmatched = github.unmatched.lock().clone();
    unmatched.dedup();
    assert_eq!(unmatched, Vec::<String>::new());
}

fn click(selector: &'static str, cx: &mut VisualTestContext) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let bounds = cx.debug_bounds(selector);
    assert!(bounds.is_some(), "`{selector}` is drawn");
    if let Some(bounds) = bounds {
        cx.simulate_click(bounds.center(), gpui::Modifiers::none());
        cx.run_until_parked();
    }
}

// Saved replies, and an hour without a window.

/// Saved replies (`viewer.savedReplies`) cost one request per account per
/// run: the first composer's focus reads them once at idle, and neither the picker, nor a
/// second composer, nor the rest of the hour asks again.
#[gpui::test]
fn saved_replies_are_read_once_per_account_in_an_hour(cx: &mut TestAppContext) {
    const READ: &str = "POST /graphql SavedReplies";
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../lycoris-github/tests/fixtures/saved_replies.json"
    ))
    .unwrap();
    let github = SteadyGitHub::new(&templates());
    github.prefer(&[fixture["exchanges"][0].to_string()]);
    let cx = start(&github, cx);
    let from = github.count();
    let reads = |github: &SteadyGitHub| github.since(from).get(READ).copied().unwrap_or(0);

    let (_first, _, composer_cx) = crate::drafts::open_composer(&mut cx.cx);
    composer_cx.update(|window, _| window.activate_window());
    composer_cx.run_until_parked();
    assert_eq!(reads(&github), 0, "nothing in the frame of the focus");
    step(10, &github, composer_cx);
    assert_eq!(reads(&github), 1, "read once at idle");

    // The picker lists from memory, open or closed, as often as it is asked for.
    for _ in 0..3 {
        press("ctrl-.", composer_cx);
        press("escape", composer_cx);
    }
    step(10 * 60, &github, composer_cx);
    let (_second, _, second_cx) = crate::drafts::open_composer(&mut cx.cx);
    second_cx.update(|window, _| window.activate_window());
    second_cx.run_until_parked();
    press("ctrl-.", second_cx);
    step(50 * 60, &github, second_cx);
    assert_eq!(
        reads(&github),
        1,
        "one read per account per run: {:#?}",
        github.since(from)
    );
    let mut unmatched = github.unmatched.lock().clone();
    unmatched.dedup();
    assert_eq!(unmatched, Vec::<String>::new());
}

/// An hour without a window: with "Keep running after the window closes"
/// on, closing the main window over the Pull requests list leaves the process running and
/// only the Inbox asking, at most once per `X-Poll-Interval`. Opening a window again
/// brings the other scopes back.
#[gpui::test]
fn an_hour_in_the_background_sends_only_notification_requests(cx: &mut TestAppContext) {
    let github = SteadyGitHub::new(&templates());
    let cx = start(&github, cx);
    // A screen whose scopes poll while a window shows them.
    press("ctrl-3", cx);
    step(3 * 60, &github, cx);
    let settings = app_state(cx, |state, _| state.settings.clone());
    settings.update(cx, |settings, cx| {
        settings.update(|settings| settings.background.keep_running = true, cx);
    });

    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
    let app = &mut cx.cx;
    assert_eq!(app.update(|cx| cx.windows().len()), 0);
    assert!(
        !app.update(|cx| lycoris_app::background::quit_requested(cx)),
        "the process stays"
    );
    assert!(app.update(|cx| lycoris_app::background::is_hidden(cx)));

    let from = github.count();
    for _ in 0..3600 {
        *github.second.lock() += 1;
        app.executor().advance_clock(Duration::from_secs(1));
        app.run_until_parked();
    }
    let hour = github.since(from);
    println!("an hour without a window: {hour:#?}");
    let inbox: usize = hour
        .iter()
        .filter(|(line, _)| line.contains("/notifications"))
        .map(|(_, n)| n)
        .sum();
    assert_eq!(
        total(&hour),
        inbox,
        "only the Inbox asks while no window is open: {hour:#?}"
    );
    assert!(
        (30..=61).contains(&inbox),
        "the Inbox keeps polling, at most every X-Poll-Interval: {inbox}"
    );

    // Starting Lycoris again opens a window, and its screens ask again.
    let from = github.count();
    assert!(app.update(lycoris_app::background::show_main_window));
    app.run_until_parked();
    assert_eq!(app.update(|cx| cx.windows().len()), 1);
    let window = app
        .update(|cx| lycoris_app::AppState::global(cx).main_window())
        .expect("the new main window");
    let cx = VisualTestContext::from_window(window, app).into_mut();
    cx.update(|window, _| window.activate_window());
    press("ctrl-3", cx);
    step(3 * 60, &github, cx);
    let shown = github.since(from);
    assert!(
        shown.keys().any(|line| !line.contains("/notifications")),
        "a window brings the other scopes back: {shown:#?}"
    );
    let mut unmatched = github.unmatched.lock().clone();
    unmatched.dedup();
    assert_eq!(unmatched, Vec::<String>::new());
}

// The Actions extras and a run of another repository.

/// What the Actions screen's extra reads cost. The workflow file behind "Run workflow…" is
/// read once per workflow for the run, and the form's later opens show its inputs in the
/// frame they open in with nothing sent. A waiting run's environments are read with the run
/// and never by a poll that found nothing new. An earlier attempt costs nothing until the
/// picker is used, then two requests. A run of another repository polls like any run while
/// it shows and stops when the screen is left; its repository is read once.
#[gpui::test]
fn actions_extras_are_read_on_use_and_a_run_elsewhere_stops_when_hidden(cx: &mut TestAppContext) {
    use lycoris_app::actions_screen::{ActionsScreen, DispatchDialog, RunWorkflow};

    use crate::actions::{job, run};
    use crate::actions_writes::{deploy_yml, pending_environments, waiting_run, workflow_file};

    const HELLO: &str = "https://api.github.com/repos/octocat/Hello-World";
    let widgets_api = crate::actions::API;
    let none = json!({ "total_count": 0, "jobs": [] });
    let mut second = run(36, 5, "completed", Some("success"));
    second["run_attempt"] = json!(2);
    let mut elsewhere = run(77, 5, "in_progress", None);
    elsewhere["html_url"] = json!("https://github.com/octocat/Hello-World/actions/runs/77");
    let mut extras = vec![
        workflow_file("ci.yml", &deploy_yml()),
        get(
            &format!("{widgets_api}/actions/runs/34/pending_deployments"),
            pending_environments(),
        ),
        get(&format!("{widgets_api}/actions/runs/36"), second),
        get(
            &format!("{widgets_api}/actions/runs/36/jobs?filter=latest&per_page=100"),
            none.clone(),
        ),
        get(
            &format!("{widgets_api}/actions/runs/36/artifacts?per_page=100"),
            json!({ "total_count": 0, "artifacts": [] }),
        ),
        get(
            &format!("{widgets_api}/actions/runs/36/attempts/1"),
            run(36, 5, "completed", Some("failure")),
        ),
        get(
            &format!("{widgets_api}/actions/runs/36/attempts/1/jobs?per_page=100"),
            none,
        ),
        get(
            HELLO,
            json!({
                "id": 1_296_269, "node_id": "R_1", "name": "Hello-World",
                "owner": { "login": "octocat" }, "full_name": "octocat/Hello-World",
                "private": false, "fork": false, "archived": false, "default_branch": "master",
                "html_url": "https://github.com/octocat/Hello-World",
                "clone_url": "https://github.com/octocat/Hello-World.git",
                "ssh_url": "git@github.com:octocat/Hello-World.git", "parent": null,
                "permissions": { "admin": false, "push": false, "pull": true }
            }),
        ),
        get(&format!("{HELLO}/actions/runs/77"), elsewhere),
        get(
            &format!("{HELLO}/actions/runs/77/jobs?filter=latest&per_page=100"),
            json!({ "total_count": 1, "jobs": [job(78, 77, "test", "in_progress", None, &[])] }),
        ),
    ];
    extras.extend(waiting_run("waiting"));
    let github = SteadyGitHub::new(&templates());
    github.prefer(&extras);
    let cx = start(&github, cx);
    press("ctrl-5", cx);
    step(5, &github, cx);
    let screen = app_state(cx, |state, cx| {
        state
            .shell()
            .and_then(|shell| shell.read(cx).screen_view(lycoris_app::Screen::Actions))
            .and_then(|view| view.downcast::<ActionsScreen>().ok())
    })
    .expect("the Actions screen is built");
    let matching = |counts: &BTreeMap<String, usize>, part: &str| -> BTreeMap<String, usize> {
        counts
            .iter()
            .filter(|(line, _)| line.contains(part))
            .map(|(line, n)| (line.clone(), *n))
            .collect()
    };

    // "Run workflow…" three times over nine minutes: one read of the workflow file.
    let from = github.count();
    for _ in 0..3 {
        dispatch(Box::new(RunWorkflow), cx);
        step(60, &github, cx);
        press("escape", cx);
        step(120, &github, cx);
    }
    let file = "GET /repos/ada/widgets/contents/.github/workflows/ci.yml";
    let asked = github.since(from);
    assert_eq!(
        matching(&asked, "/contents/"),
        BTreeMap::from([(file.to_owned(), 1)]),
        "{asked:#?}"
    );
    // Remembered: the form has its inputs before anything else runs, and asks nothing.
    let list = screen
        .read_with(cx, |screen, _| screen.list().cloned())
        .expect("the runs list");
    let from = github.count();
    list.update_in(cx, |list, window, cx| list.run_workflow(None, window, cx));
    let form = app_state(cx, |state, cx| {
        state
            .shell()
            .and_then(|shell| shell.read(cx).dialog().cloned())
            .and_then(|view| view.downcast::<DispatchDialog>().ok())
    })
    .expect("the form opened at once");
    assert_eq!(
        form.read_with(cx, |form, cx| form.values(cx).map(|values| values.len())),
        Some(4),
        "the inputs show in the form's first frame"
    );
    assert_eq!(github.count(), from, "and nothing was sent for them");
    cx.run_until_parked();
    press("escape", cx);

    // A waiting run, shown for two minutes of polls that find nothing new: its
    // environments are read once, with the run.
    let from = github.count();
    dispatch(
        Box::new(OpenRun {
            repo: widgets_ref(),
            run_id: 34,
            job_id: None,
        }),
        cx,
    );
    step(120, &github, cx);
    let waiting = github.since(from);
    assert_eq!(
        matching(&waiting, "/pending_deployments"),
        BTreeMap::from([(
            "GET /repos/ada/widgets/actions/runs/34/pending_deployments".to_owned(),
            1
        )]),
        "{waiting:#?}"
    );
    assert!(
        waiting
            .get("GET /repos/ada/widgets/actions/runs/34 (conditional)")
            .is_some_and(|&polls| polls >= 20),
        "the waiting run itself is polled: {waiting:#?}"
    );

    // A run on its second attempt: nothing asks for attempt 1 until the picker does, and
    // then it is two requests, once.
    let from = github.count();
    dispatch(
        Box::new(OpenRun {
            repo: widgets_ref(),
            run_id: 36,
            job_id: None,
        }),
        cx,
    );
    step(120, &github, cx);
    assert_eq!(matching(&github.since(from), "/attempts/"), BTreeMap::new());
    let detail = screen
        .read_with(cx, |screen, _| screen.detail().cloned())
        .expect("run 36 is shown");
    detail.update(cx, |detail, cx| detail.show_attempt(1, cx));
    step(120, &github, cx);
    assert_eq!(
        matching(&github.since(from), "/attempts/"),
        BTreeMap::from([
            (
                "GET /repos/ada/widgets/actions/runs/36/attempts/1".to_owned(),
                1
            ),
            (
                "GET /repos/ada/widgets/actions/runs/36/attempts/1/jobs".to_owned(),
                1
            ),
        ])
    );

    // A run of a repository that is not open here: the run-detail cadence (every 5 s while
    // it runs), one read of its repository, and nothing once the screen is left.
    let from = github.count();
    dispatch(
        Box::new(OpenRun {
            repo: hello_world(),
            run_id: 77,
            job_id: None,
        }),
        cx,
    );
    step(60, &github, cx);
    let shown = github.since(from);
    let polls = shown
        .get("GET /repos/octocat/Hello-World/actions/runs/77 (conditional)")
        .copied()
        .unwrap_or_default();
    assert!(
        (11..=12).contains(&polls),
        "one poll every 5 s: {polls} in a minute, {shown:#?}"
    );
    assert_eq!(
        shown.get("GET /repos/octocat/Hello-World"),
        Some(&1),
        "its repository is read once: {shown:#?}"
    );
    let from = github.count();
    press("ctrl-1", cx);
    step(5 * 60, &github, cx);
    assert_eq!(
        matching(&github.since(from), "/Hello-World/"),
        BTreeMap::new(),
        "a hidden run is not asked for"
    );

    let mut unmatched = github.unmatched.lock().clone();
    unmatched.dedup();
    assert_eq!(unmatched, Vec::<String>::new());
}

// History's pull request badges cost no request.

/// The branch switcher's listing of ada/widgets' open pull requests, with one whose head is
/// `head`.
fn open_pulls_with_head(number: u64, head: &str) -> String {
    graphql(
        "OpenPulls",
        json!({ "owner": "ada", "name": "widgets", "first": 25, "after": null }),
        json!({ "repository": { "pullRequests": {
            "pageInfo": { "endCursor": null, "hasNextPage": false },
            "nodes": [{
                "number": number, "title": "Make the widget spin", "isDraft": false,
                "url": format!("https://github.com/ada/widgets/pull/{number}"),
                "updatedAt": "2026-12-03T10:00:00Z",
                "maintainerCanModify": true, "author": { "login": "grace" },
                "baseRefName": "main", "headRefName": "spin", "headRefOid": head,
                "headRepository": { "name": "widgets", "owner": { "login": "ada" } },
                "commits": { "nodes": [] }
            }]
        } } }),
    )
}

/// [`start`] over `repo`, which the caller keeps alive (History reads its files).
fn start_over<'a>(
    repo: &lycoris_testkit::TestRepo,
    github: &Arc<SteadyGitHub>,
    cx: &'a mut TestAppContext,
) -> &'a mut VisualTestContext {
    let dirs = Dirs::new();
    identity(repo.home());
    let paths = dirs.paths;
    let home = repo.home().to_owned();
    let served: Arc<dyn Transport> = github.clone();
    cx.update(|cx| {
        let mut services = test_services(Some(paths), Some(&home), cx);
        services.transport = served;
        let id = services
            .data
            .add_repo(repo.path(), chrono::Utc::now())
            .unwrap();
        services.data.mark_opened(id, chrono::Utc::now()).unwrap();
        lycoris_app::init(services, cx);
    });
    let (_shell, cx) = cx.add_window_view(Shell::new);
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    sign_in(cx);
    cx.run_until_parked();
    cx
}

/// A History row shows the badge of the open pull request whose head
/// it is, taken from the list the sync service already holds (the branch switcher's), and
/// History itself asks GitHub nothing: opening it, moving over its rows and the badge
/// appearing send zero requests beyond the one listing the switcher would send anyway.
#[gpui::test]
fn history_badges_the_head_of_an_open_pull_request_without_a_request(cx: &mut TestAppContext) {
    let github = SteadyGitHub::new(&templates());
    let repo = widgets();
    let cx = start_over(&repo, &github, cx);
    let from = github.count();

    // No clock advances here: a commit that rests half a second asks for its pull requests
    // (the commit page), which is not what this counts.
    dispatch(Box::new(lycoris_app::history::Show), cx);
    let shell = cx
        .update(|window, _| window.root::<Shell>())
        .flatten()
        .expect("the window shows the shell");
    let screen = shell
        .read_with(cx, |shell, _| {
            shell.screen_view(lycoris_app::Screen::History)
        })
        .expect("the screen was built")
        .downcast::<lycoris_app::history::HistoryScreen>()
        .expect("a history screen");
    press("down", cx);
    press("up", cx);
    assert_eq!(
        github.since(from),
        BTreeMap::new(),
        "opening History and moving over its rows asks GitHub nothing"
    );
    let loaded = screen.read_with(cx, lycoris_app::history::HistoryScreen::loaded_commits);
    let head = *loaded.first().expect("History lists the head commit");
    assert!(cx.debug_bounds("pull-badge #41").is_none());
    assert_eq!(
        screen.read_with(cx, lycoris_app::history::HistoryScreen::cursor_pull),
        None,
        "\"First\" names no pull request"
    );

    // The switcher's listing arrives (it is what refreshes the list): the row follows it.
    github.prefer(&[open_pulls_with_head(41, &head.to_string())]);
    cx.update(|_, cx| {
        let sync = lycoris_app::AppState::global(cx).sync.clone();
        sync.update(cx, lycoris_state::SyncService::refresh_open_pulls);
    });
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("pull-badge #41").is_some(),
        "the head commit's row shows #41"
    );
    assert_eq!(
        screen.read_with(cx, lycoris_app::history::HistoryScreen::cursor_pull),
        Some(41)
    );
    assert_eq!(
        github.since(from),
        BTreeMap::from([("POST /graphql OpenPulls".to_owned(), 1)]),
        "only the listing itself went out"
    );

    let from = github.count();
    for keys in ["down", "up", "down"] {
        press(keys, cx);
    }
    assert_eq!(github.since(from), BTreeMap::new());
    let mut unmatched = github.unmatched.lock().clone();
    unmatched.dedup();
    assert_eq!(unmatched, Vec::<String>::new());
}

// Branch rules and the Branches screen.

const RULES_MAIN: &str = "GET /repos/ada/widgets/rules/branches/main";

/// The rules of ada/widgets' `main`: one rule that wants pull requests (the shape of
/// `lycoris-github`'s `branch_rules_main` fixture).
fn rules_of_main() -> String {
    get(
        "https://api.github.com/repos/ada/widgets/rules/branches/main?per_page=100",
        json!([{
            "type": "pull_request",
            "parameters": {
                "dismiss_stale_reviews_on_push": false, "require_code_owner_review": false,
                "require_last_push_approval": false, "required_approving_review_count": 1,
                "required_review_thread_resolution": false
            },
            "ruleset_source_type": "Repository", "ruleset_source": "ada/widgets", "ruleset_id": 42
        }]),
    )
}

/// The followed branch's rules are asked once when the repository opens
/// and never polled; switching away and back asks nothing again; the Branches screen (rows,
/// pull request badges) asks GitHub nothing.
#[gpui::test]
fn branch_rules_are_read_once_per_branch_and_the_branches_screen_asks_nothing(
    cx: &mut TestAppContext,
) {
    let mut all = templates();
    all.push(rules_of_main());
    let github = SteadyGitHub::new(&all);
    let repo = widgets();
    // `main` tracks `origin/main`, so the sync service follows it.
    repo.git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
    repo.git(&["branch", "-q", "-u", "origin/main", "main"]);
    let cx = start_over(&repo, &github, cx);
    let rules = |github: &SteadyGitHub| github.since(0).get(RULES_MAIN).copied().unwrap_or(0);
    assert_eq!(
        rules(&github),
        1,
        "asked when the repository opened: {:?}",
        github.since(0)
    );
    assert_eq!(
        cx.update(|_, cx| lycoris_app::sync::direct_push_note(cx))
            .map(|note| note.to_string()),
        Some("You can't push to main directly".to_owned())
    );

    let from = github.count();
    dispatch(Box::new(lycoris_app::branches::Show), cx);
    step(1, &github, cx);
    press("down", cx);
    press("up", cx);
    assert_eq!(
        github.since(from),
        BTreeMap::new(),
        "the Branches screen asks GitHub nothing"
    );

    for _ in 0..60 {
        step(60, &github, cx);
    }
    assert_eq!(rules(&github), 1, "an hour later: never polled");

    repo.git(&["switch", "-q", "-c", "topic"]);
    crate::operations::refresh(cx);
    repo.git(&["switch", "-q", "main"]);
    crate::operations::refresh(cx);
    assert_eq!(
        rules(&github),
        1,
        "back on main: the rules read this run stand"
    );
}

/// GitHub's pull requests for commit `sha` of ada/widgets.
fn commit_pulls_answer(sha: &str, pulls: Value) -> String {
    get(
        &format!("https://api.github.com/repos/ada/widgets/commits/{sha}/pulls?per_page=10"),
        pulls,
    )
}

/// The commit page asks GitHub for a commit's pull requests only once
/// the commit stayed shown for half a second, once per commit per run, and nothing while
/// arrowing; the checks are read only while unfolded.
#[gpui::test]
fn the_commit_page_asks_for_pull_requests_once_it_rests_and_checks_when_unfolded(
    cx: &mut TestAppContext,
) {
    let github = SteadyGitHub::new(&templates());
    let repo = lycoris_testkit::TestRepo::script(
        "write a.txt 1\ncommit One\nwrite a.txt 2\ncommit Two\nwrite a.txt 3\ncommit Three\n\
         write a.txt 4\ncommit Four\nwrite a.txt 5\ncommit Five",
    );
    repo.git(&[
        "remote",
        "add",
        "origin",
        "https://github.com/ada/widgets.git",
    ]);
    let cx = start_over(&repo, &github, cx);
    dispatch(Box::new(lycoris_app::history::Show), cx);
    let shell = cx
        .update(|window, _| window.root::<Shell>())
        .flatten()
        .expect("the window shows the shell");
    let screen = shell
        .read_with(cx, |shell, _| {
            shell.screen_view(lycoris_app::Screen::History)
        })
        .expect("the screen was built")
        .downcast::<lycoris_app::history::HistoryScreen>()
        .expect("a history screen");
    let loaded = screen.read_with(cx, lycoris_app::history::HistoryScreen::loaded_commits);
    assert_eq!(loaded.len(), 5);
    let sha = |index: usize| loaded[index].to_string();
    let answers: Vec<String> = (0..5)
        .map(|index| {
            let pulls = if index == 2 {
                json!([{ "number": 99, "title": "Count to three", "state": "closed",
                          "draft": false, "merged_at": "2026-12-02T10:00:00Z" }])
            } else {
                json!([])
            };
            commit_pulls_answer(&sha(index), pulls)
        })
        .collect();
    github.prefer(&answers);
    let pulls_of = |github: &SteadyGitHub, from: usize, index: usize| {
        github
            .since(from)
            .get(&format!(
                "GET /repos/ada/widgets/commits/{}/pulls",
                sha(index)
            ))
            .copied()
            .unwrap_or(0)
    };
    let any_commit_read = |github: &SteadyGitHub, from: usize| {
        github
            .since(from)
            .keys()
            .any(|line| line.contains("/commits/"))
    };

    // Arrowing to the oldest commit without resting: nothing.
    let from = github.count();
    for _ in 0..4 {
        press("down", cx);
    }
    assert!(!any_commit_read(&github, from), "{:#?}", github.since(from));

    // Up to "Three" and rest: one read, and its pull request shows.
    press("up", cx);
    press("up", cx);
    step(1, &github, cx);
    assert_eq!(pulls_of(&github, from, 2), 1, "{:#?}", github.since(from));
    assert!(cx.debug_bounds("commit-pull #99").is_some());
    assert_eq!(
        github.since(from).len(),
        1,
        "nothing else: {:#?}",
        github.since(from)
    );

    // Away and back: the way back is answered from memory.
    press("down", cx);
    step(1, &github, cx);
    assert_eq!(pulls_of(&github, from, 3), 1);
    assert!(cx.debug_bounds("commit-pull-none").is_some());
    press("up", cx);
    step(1, &github, cx);
    assert_eq!(pulls_of(&github, from, 2), 1, "a second view sends nothing");
    assert!(cx.debug_bounds("commit-pull #99").is_some());

    // Checks: read only once unfolded, and no more once folded.
    let from = github.count();
    step(30, &github, cx);
    let checks = |github: &SteadyGitHub, from: usize| {
        github
            .since(from)
            .keys()
            .filter(|line| {
                line.contains("check") || line.contains("/status") || line.contains("/actions/runs")
            })
            .count()
    };
    assert_eq!(checks(&github, from), 0, "{:#?}", github.since(from));
    let toggle = cx
        .debug_bounds("commit-checks-toggle")
        .expect("the Checks row");
    cx.simulate_click(toggle.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    assert!(cx.debug_bounds("commit-checks").is_some());
    assert!(
        checks(&github, from) > 0,
        "unfolding reads the checks: {:#?}",
        github.since(from)
    );
    let toggle = cx
        .debug_bounds("commit-checks-toggle")
        .expect("the Checks row");
    cx.simulate_click(toggle.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    assert!(cx.debug_bounds("commit-checks").is_none());
    let from = github.count();
    step(60, &github, cx);
    assert_eq!(checks(&github, from), 0, "{:#?}", github.since(from));

    // Another account takes over: the answers are forgotten, and the shown commit's is read
    // again without leaving it.
    let from = github.count();
    github.prefer(&[crate::bound_account::bound_viewer()]);
    crate::bound_account::bind_active_to_second_account(cx);
    assert!(pulls_of(&github, from, 2) > 0, "{:#?}", github.since(from));
    assert!(cx.debug_bounds("commit-pull #99").is_some());
}

/// The Search screen stops refreshing when its window goes away: the search
/// model is the app's and outlives the screen, so a query left on the Search screen of a
/// closed window would otherwise be asked again every five minutes with nobody to see it.
#[gpui::test]
fn a_search_left_on_screen_asks_nothing_after_its_window_closes(cx: &mut TestAppContext) {
    let mut templates = templates();
    templates.push(graphql(
        "SearchItems",
        json!({ "query": "spin", "after": null }),
        json!({
            "rateLimit": crate::issues::rate_limit(),
            "search": {
                "issueCount": 0,
                "pageInfo": { "endCursor": null, "hasNextPage": false },
                "nodes": [],
            },
        }),
    ));
    let github = SteadyGitHub::new(&templates);
    let cx = start(&github, cx);
    press("ctrl-shift-k", cx);
    let model = cx
        .update(|_, cx| lycoris_app::search::model(cx))
        .expect("the search model");
    model.update(cx, |model, cx| model.set_query("spin", cx));
    step(11 * 60, &github, cx);
    let searches = |counts: &BTreeMap<String, usize>| -> usize {
        counts
            .iter()
            .filter(|(line, _)| line.contains("SearchItems"))
            .map(|(_, n)| n)
            .sum()
    };
    assert!(
        searches(&github.since(0)) >= 2,
        "the shown search asks, then refreshes: {:#?}",
        github.since(0)
    );
    let settings = app_state(cx, |state, _| state.settings.clone());
    settings.update(cx, |settings, cx| {
        settings.update(|settings| settings.background.keep_running = true, cx);
    });

    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
    let app = &mut cx.cx;
    assert_eq!(app.update(|cx| cx.windows().len()), 0);
    let from = github.count();
    for _ in 0..3600 {
        *github.second.lock() += 1;
        app.executor().advance_clock(Duration::from_secs(1));
        app.run_until_parked();
    }
    let hour = github.since(from);
    assert_eq!(
        searches(&hour),
        0,
        "no search while no window shows it: {hour:#?}"
    );
    let mut unmatched = github.unmatched.lock().clone();
    unmatched.dedup();
    assert_eq!(unmatched, Vec::<String>::new());
}

/// Opening the Watch dialog reads `RepositorySubscription` once per
/// repository per run and sends nothing while the dialog stays open or is reopened later.
#[gpui::test]
fn watch_menu_reads_once_per_repository_per_run(cx: &mut TestAppContext) {
    let mut templates = templates();
    templates.push(graphql(
        "RepositorySubscription",
        json!({ "owner": "ada", "name": "widgets" }),
        json!({
            "repository": { "id": "R_kgDOAAABmc", "viewerSubscription": "UNSUBSCRIBED" },
            "rateLimit": crate::issues::rate_limit(),
        }),
    ));
    let github = SteadyGitHub::new(&templates);
    let cx = start(&github, cx);
    cx.update(|_, cx| lycoris_app::watch::clear_cache(cx));

    let watches = |counts: &BTreeMap<String, usize>| -> usize {
        counts
            .iter()
            .filter(|(line, _)| line.contains("RepositorySubscription"))
            .map(|(_, n)| n)
            .sum()
    };
    let from = github.count();
    dispatch(Box::new(lycoris_app::watch::Open), cx);
    assert_eq!(watches(&github.since(from)), 1, "first open reads once");

    // Staying open and reopening later cost zero additional requests.
    step(300, &github, cx);
    press("escape", cx);
    dispatch(Box::new(lycoris_app::watch::Open), cx);
    assert_eq!(
        watches(&github.since(from)),
        1,
        "cached for the rest of the run: {:#?}",
        github.since(from)
    );
}

/// The Code screen asks GitHub for the About facts and the
/// contributors once per repository per run, and for a README only because this clone has
/// none (once). The Releases screen reads its list once, then asks whether it changed every
/// ten minutes while it is shown (a conditional request, answered 304), and nothing while
/// another screen is.
#[gpui::test]
fn code_asks_about_once_and_releases_ask_every_ten_minutes_only_while_shown(
    cx: &mut TestAppContext,
) {
    let mut templates = templates();
    templates.extend([
        crate::code::about(),
        crate::code::contributors(),
        crate::code::releases_probe(),
        crate::code::releases_page(
            None,
            vec![crate::code::release(
                "v1.0.0",
                "One",
                Some("Notes."),
                json!({ "totalCount": 0, "nodes": [] }),
            )],
            None,
        ),
    ]);
    let github = SteadyGitHub::new(&templates);
    let cx = start(&github, cx);
    let of = |counts: &BTreeMap<String, usize>, what: &str| -> usize {
        counts
            .iter()
            .filter(|(line, _)| line.contains(what))
            .map(|(_, n)| n)
            .sum()
    };
    let overview = |counts: &BTreeMap<String, usize>| {
        of(counts, "RepositoryAbout") + of(counts, "/contributors") + of(counts, "/readme")
    };

    // Twenty minutes on Code.
    let from = github.count();
    press("ctrl-7", cx);
    step(20 * 60, &github, cx);
    let code = github.since(from);
    assert_eq!(of(&code, "RepositoryAbout"), 1, "{code:#?}");
    assert_eq!(of(&code, "/contributors"), 1, "{code:#?}");
    assert_eq!(of(&code, "/readme"), 1, "{code:#?}");
    assert_eq!(of(&code, "/releases"), 0, "{code:#?}");

    // Thirty minutes on Releases: the list once, then one small question per ten minutes.
    let from = github.count();
    dispatch(Box::new(lycoris_app::releases::Show), cx);
    step(30 * 60, &github, cx);
    let releases = github.since(from);
    assert_eq!(of(&releases, "POST /graphql Releases"), 1, "{releases:#?}");
    let probes = of(&releases, "GET /repos/ada/widgets/releases");
    assert!((3..=4).contains(&probes), "{releases:#?}");
    assert_eq!(overview(&releases), 0, "{releases:#?}");

    // Thirty minutes on Changes, then Code again: nothing of either screen is asked.
    let from = github.count();
    press("ctrl-1", cx);
    step(30 * 60, &github, cx);
    press("ctrl-7", cx);
    step(60, &github, cx);
    let after = github.since(from);
    assert_eq!(
        of(&after, "/releases") + of(&after, "Releases"),
        0,
        "{after:#?}"
    );
    assert_eq!(overview(&after), 0, "{after:#?}");
}

/// An hour on Changes without writing a
/// commit asks GitHub nothing for the commit box. The account checks (addresses, GPG and
/// SSH signing keys) and the collaborators wait until the message is focused, then go once
/// per account per run at idle
/// (`commit_and_diff_extras::an_address_github_does_not_know_gets_a_note_and_use_noreply_fixes_it`
/// counts those); typing in the message never asks
/// (`commit_and_diff_extras::the_commit_message_completes_…`).
#[gpui::test]
fn the_commit_box_asks_nothing_until_it_is_used(cx: &mut TestAppContext) {
    let github = SteadyGitHub::new(&templates());
    let cx = start(&github, cx);
    let of = |counts: &BTreeMap<String, usize>, what: &str| -> usize {
        counts
            .iter()
            .filter(|(line, _)| line.contains(what))
            .map(|(_, n)| n)
            .sum()
    };
    step(60 * 60, &github, cx);
    let hour = github.since(0);
    assert_eq!(
        of(&hour, "/user/emails") + of(&hour, "_keys") + of(&hour, "AssignableUsers"),
        0,
        "{hour:#?}"
    );
    let mut unmatched = github.unmatched.lock().clone();
    unmatched.dedup();
    assert_eq!(unmatched, Vec::<String>::new());
}
