//! Property tests that generalise the GitHub engine bugs fixed so far:
//! where the token may go, whose rate-limit headers
//! count, `Link` pagination, the scheduler's holds, nesting limits of issue templates, and the
//! request paths built from user-supplied file names.
//!
//! The client runs over [`Recorder`], a transport that answers from a script and records every
//! request, so arbitrary URLs and headers can be thrown at it without fixtures.
//!
//! Case counts are small so the suite stays fast; `PROPTEST_CASES=<n>` raises every property
//! here for a long fuzz run. Failures are not persisted to files.

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use chrono::{DateTime, TimeDelta, Utc};
use futures::FutureExt as _;
use futures::future::BoxFuture;
use http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use lycoris_github::{
    ApiError, Client, Host, IssueTemplates, ManualClock, RateResource, RepoRef, Request, Response,
    SECONDARY_FIRST_WAIT, SECONDARY_MAX_WAIT, Scheduler, Secret, TemplateFile, Transport,
    TransportError,
};
use parking_lot::Mutex;
use proptest::prelude::*;
use proptest::test_runner::Config;
use url::Url;

use crate::support::{TOKEN, run};

/// `default` cases, or `PROPTEST_CASES` when set; no failure files.
#[expect(
    clippy::disallowed_methods,
    reason = "`PROPTEST_CASES` is proptest's own knob for a longer run, read by its tests"
)]
fn config(default: u32) -> Config {
    let cases = std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default);
    Config {
        cases,
        failure_persistence: None,
        ..Config::default()
    }
}

/// One scripted answer.
#[derive(Debug, Clone)]
struct Answer {
    status: u16,
    headers: Vec<(&'static str, String)>,
    body: String,
}

impl Answer {
    fn ok(body: impl Into<String>) -> Answer {
        Answer {
            status: 200,
            headers: Vec::new(),
            body: body.into(),
        }
    }

    fn response(&self) -> Response {
        let mut headers = HeaderMap::new();
        for (name, value) in &self.headers {
            if let Ok(value) = HeaderValue::from_str(value) {
                headers.append(HeaderName::from_static(name), value);
            }
        }
        Response {
            status: StatusCode::from_u16(self.status).unwrap(),
            headers,
            body: Bytes::from(self.body.clone()),
        }
    }
}

/// A transport that answers from a script (the last answer repeats) and records requests.
#[derive(Default)]
struct Recorder {
    script: Mutex<VecDeque<Answer>>,
    requests: Mutex<Vec<Request>>,
}

impl Recorder {
    fn new(script: impl IntoIterator<Item = Answer>) -> Arc<Recorder> {
        Arc::new(Recorder {
            script: Mutex::new(script.into_iter().collect()),
            requests: Mutex::new(Vec::new()),
        })
    }

    fn requests(&self) -> Vec<Request> {
        self.requests.lock().clone()
    }
}

impl Transport for Recorder {
    fn send(&self, request: Request) -> BoxFuture<'static, Result<Response, TransportError>> {
        self.requests.lock().push(request);
        let mut script = self.script.lock();
        let answer = if script.len() > 1 {
            script.pop_front()
        } else {
            script.front().cloned()
        };
        let response = answer.unwrap_or_else(|| Answer::ok("")).response();
        async move { Ok(response) }.boxed()
    }
}

fn client_over(transport: Arc<dyn Transport>) -> Client {
    Client::new(
        Host::new("github.com").unwrap(),
        Secret::new(TOKEN.to_owned()),
        transport,
    )
}

/// Whether a request carries the token, in any header.
fn carries_token(request: &Request) -> bool {
    request.headers().values().any(|value| {
        value
            .as_bytes()
            .windows(TOKEN.len())
            .any(|window| window == TOKEN.as_bytes())
    })
}

/// Whether `url` is GitHub's API or its own attachment path: the only places the token is
/// documented to go (`Host::is_api_url`, `comments::is_attachment`).
fn may_receive_token(url: &Url) -> bool {
    let plain = url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none();
    let api = url.host_str() == Some("api.github.com");
    let attachment =
        url.host_str() == Some("github.com") && url.path().starts_with("/user-attachments/");
    plain && (api || attachment)
}

/// URLs built from the parts that once fooled host checks: look-alike hosts, user info,
/// ports, `http`, encoded and dot segments.
fn hostile_url() -> impl Strategy<Value = String> {
    let scheme = prop_oneof![Just("https"), Just("http")];
    let userinfo = prop_oneof![
        Just(""),
        Just("user@"),
        Just("user:pw@"),
        Just("api.github.com@")
    ];
    let host = prop_oneof![
        Just("github.com"),
        Just("api.github.com"),
        Just("evil.example"),
        Just("github.com.evil.example"),
        Just("api.github.com.evil.example"),
        Just("evilgithub.com"),
        Just("GITHUB.COM"),
        Just("camo.githubusercontent.com"),
        Just("127.0.0.1"),
    ];
    let port = prop_oneof![Just(""), Just(":443"), Just(":8443")];
    let path = prop_oneof![
        Just("/user-attachments/assets/1"),
        Just("/user-attachments/../repos/a/b"),
        Just("/repos/a/b/labels"),
        Just("/%2e%2e/user-attachments/x"),
        Just("/x"),
        Just(""),
    ];
    (scheme, userinfo, host, port, path).prop_map(|(scheme, userinfo, host, port, path)| {
        format!("{scheme}://{userinfo}{host}{port}{path}")
    })
}

/// Rate-limit headers claiming the `core` budget is spent until 2100.
fn spent_budget() -> Vec<(&'static str, String)> {
    vec![
        ("x-ratelimit-limit", "5000".into()),
        ("x-ratelimit-remaining", "0".into()),
        ("x-ratelimit-reset", "4102444800".into()),
        ("x-ratelimit-resource", "core".into()),
    ]
}

proptest! {
    #![proptest_config(config(256))]

    /// For any URL a comment's Markdown can hold, fetching it as an image sends the token only
    /// to GitHub's API or this host's own attachments, and a hostile answer's rate-limit
    /// headers never become the client's GitHub budget.
    ///
    /// Covers: a foreign image host setting the REST budget and parking background polling,
    /// the token half of a host allow-list, an over-broad host match, and the
    /// user-attachments token rule.
    #[test]
    fn an_image_url_never_gets_the_token_or_sets_the_budget(url in hostile_url()) {
        check_image_url(&url, false)?;
    }

    /// The same, including anonymous image requests to `api.github.com` itself.
    #[test]
    fn an_anonymous_answer_from_the_api_host_never_sets_the_budget(url in hostile_url()) {
        check_image_url(&url, true)?;
    }
}

/// Fetches `url` as a comment image over a hostile answer and checks where the token went and
/// whose budget the answer set. `strict` also checks anonymous requests to `api.github.com`.
fn check_image_url(url: &str, strict: bool) -> Result<(), TestCaseError> {
    {
        let Ok(url) = Url::parse(url) else {
            return Ok(());
        };
        let recorder = Recorder::new([Answer {
            status: 200,
            headers: spent_budget(),
            body: "\u{89}PNG".into(),
        }]);
        let client = client_over(recorder.clone());
        let _ = run(client.comment_image(&url));
        for request in recorder.requests() {
            if carries_token(&request) {
                prop_assert!(
                    may_receive_token(request.url()),
                    "the token went to {}",
                    request.url()
                );
            } else if request.url().host_str() != Some("api.github.com") || strict {
                // An answer to a request without the token speaks for another budget (an image
                // host's, or the anonymous one), never for this client's.
                prop_assert_eq!(
                    client.rate_limit(RateResource::Core),
                    None,
                    "{} set the budget",
                    request.url()
                );
            }
        }
    }
    Ok(())
}

/// Shrunk by `an_anonymous_answer_from_the_api_host_never_sets_the_budget`: an image URL on
/// `api.github.com` passed the app's image allow-list (a subdomain of `github.com`), was fetched
/// without the token (it is not an attachment), and `Client::send` recorded its rate-limit
/// headers as this client's `core` budget because the URL is on the API host; the scheduler's
/// lane did the same. The anonymous budget (60 an hour, per address) then stood for the
/// signed-in one: a few dozen such images in one body made background polling wait, and an
/// exhausted anonymous budget held every request until its reset. Limits are now recorded only
/// for requests that carry the token (`Client::send` and the scheduler's lane), and `api.` is
/// no image host (`image_hosts::is_github_image_host`).
#[test]
fn an_image_on_the_api_host_does_not_set_the_budget() {
    check_image_url("https://api.github.com/user-attachments/assets/1", true).unwrap();
}

/// The scheduler's half of the same bug: an anonymous image answered `403` with a spent budget
/// (the address's 60 an hour) must not hold the account's own requests, while the same answer
/// to a request that carried the token does.
#[test]
fn a_spent_anonymous_budget_does_not_hold_the_accounts_requests() {
    let refused = || Answer {
        status: 403,
        headers: spent_budget(),
        body: "{\"message\":\"API rate limit exceeded\"}".into(),
    };
    let recorder = Recorder::new([refused(), Answer::ok("{}"), refused()]);
    let clock = ManualClock::starting_at(Utc::now());
    let scheduler = Arc::new(Scheduler::new(recorder.clone(), clock));
    let client = client_over(scheduler);
    let image = Url::parse("https://api.github.com/x.png").unwrap();

    let _ = run(client.comment_image(&image));
    let own = run(client.viewer());
    assert!(
        !matches!(own, Err(ApiError::RateLimited { .. })),
        "an anonymous answer held the account's requests: {own:?}"
    );
    assert_eq!(
        recorder.requests().len(),
        2,
        "the account's request was sent"
    );

    // Control: the same refusal to a request with the token holds the next one unsent.
    let _ = run(client.viewer());
    let held = run(client.viewer());
    assert!(
        matches!(held, Err(ApiError::RateLimited { .. })),
        "a spent budget of the account's own must hold: {held:?}"
    );
    assert_eq!(
        recorder.requests().len(),
        3,
        "the held request was not sent"
    );
}

// ---------------------------------------------------------------------------------------------
// Pagination
// ---------------------------------------------------------------------------------------------

/// Where a page's `next` link points, and how the header spells it.
#[derive(Debug, Clone)]
struct PageLink {
    target: String,
    style: u8,
}

fn page_link() -> impl Strategy<Value = PageLink> {
    let target = prop_oneof![
        8 => Just("https://api.github.com/repositories/1/labels?per_page=100&page={n}".to_owned()),
        1 => Just("https://api.github.com.evil.example/labels?page={n}".to_owned()),
        1 => Just("http://api.github.com/labels?page={n}".to_owned()),
        1 => Just("https://user@api.github.com/labels?page={n}".to_owned()),
        1 => Just("https://api.github.com:8443/labels?page={n}".to_owned()),
    ];
    (target, 0u8..5).prop_map(|(target, style)| PageLink { target, style })
}

/// The `Link` header for page `n` linking to `next`, spelled in one of the forms GitHub and
/// RFC 8288 allow.
fn link_header(next: &str, style: u8) -> String {
    let prev = "<https://api.github.com/repositories/1/labels?page=1>";
    match style {
        0 => format!("<{next}>; rel=\"next\""),
        1 => format!("{prev}; rel=\"prev\", <{next}>; rel=\"next\", {prev}; rel=\"last\""),
        2 => format!("<{next}>;rel=next"),
        3 => format!("{prev}; rel=\"first\",  <{next}> ; rel=\"next\""),
        _ => format!("<{next}>; REL=\"next\""),
    }
}

proptest! {
    #![proptest_config(config(128))]

    /// A label listing spread over pages, whatever form each `Link` header takes, reads every
    /// label of every page it may follow, in order, and stops at the first link off GitHub's
    /// API (the token would go with it) or after the page cap; no request leaves the API host.
    ///
    /// Covers: truncated listings, the "links only on the
    /// client's own host" rule (`Client::next_cursor`), and the Link parsing every listing uses.
    #[test]
    fn a_paged_listing_reads_every_page_it_may_follow(
        pages in prop::collection::vec((0usize..4, prop::option::of(page_link())), 1..14)
    ) {
        let mut script = Vec::new();
        let mut expected = Vec::new();
        let mut followed = true;
        let mut label = 0;
        for (index, (count, link)) in pages.iter().enumerate() {
            let names: Vec<String> = (0..*count).map(|_| { label += 1; format!("l{label}") }).collect();
            if followed && index < 10 {
                expected.extend(names.iter().cloned());
            }
            let body = serde_json::to_string(
                &names.iter().map(|name| serde_json::json!({"name": name, "color": "d73a4a"})).collect::<Vec<_>>(),
            ).unwrap();
            let mut headers = Vec::new();
            if let Some(link) = link {
                let next = link.target.replace("{n}", &(index + 2).to_string());
                headers.push(("link", link_header(&next, link.style)));
                // Links come from GitHub's own answers; one on the API host is followed even
                // with user info (the token goes to the same host either way).
                if !(next.starts_with("https://api.github.com/") || next.starts_with("https://user@api.github.com/")) {
                    followed = false;
                }
            } else {
                followed = false;
            }
            script.push(Answer { status: 200, headers, body });
            if !followed {
                break;
            }
        }
        // The page after the last link: empty, linking nowhere.
        script.push(Answer::ok("[]"));
        let recorder = Recorder::new(script);
        let client = client_over(recorder.clone());
        let labels = run(client.labels(&RepoRef::new("acme", "widgets"))).unwrap();
        let names: Vec<String> = labels.into_iter().map(|label| label.name).collect();
        prop_assert_eq!(names, expected);
        for request in recorder.requests() {
            prop_assert_eq!(request.url().host_str(), Some("api.github.com"), "{}", request.url());
            prop_assert_eq!(request.url().scheme(), "https");
            prop_assert!(request.url().port().is_none());
        }
        prop_assert!(recorder.requests().len() <= 10, "the page cap holds");
    }
}

// ---------------------------------------------------------------------------------------------
// Scheduler holds
// ---------------------------------------------------------------------------------------------

/// One step of a scheduler run: a request answered with `answer`, two requests in flight at
/// once (both sent before either is answered, answered in order), or time passing.
#[derive(Debug, Clone)]
enum Step {
    Send(Reply),
    Pair(Reply, Reply),
    Wait(u32),
}

/// A transport whose answers wait until [`Gated::release`]: requests sent together are all
/// in flight before the first answer arrives, as concurrent requests are.
#[derive(Default)]
struct Gated {
    script: Mutex<VecDeque<Answer>>,
    waiting: Mutex<Vec<futures::channel::oneshot::Sender<()>>>,
    sent: Mutex<usize>,
}

impl Gated {
    fn release(&self) {
        for sender in self.waiting.lock().drain(..) {
            let _ = sender.send(());
        }
    }

    fn sent(&self) -> usize {
        *self.sent.lock()
    }
}

impl Transport for Gated {
    fn send(&self, _request: Request) -> BoxFuture<'static, Result<Response, TransportError>> {
        *self.sent.lock() += 1;
        let response = self
            .script
            .lock()
            .pop_front()
            .unwrap_or_else(|| Answer::ok("{}"))
            .response();
        let (sender, receiver) = futures::channel::oneshot::channel();
        self.waiting.lock().push(sender);
        async move {
            let _ = receiver.await;
            Ok(response)
        }
        .boxed()
    }
}

/// The answers that matter to holds.
#[derive(Debug, Clone, Copy)]
enum Reply {
    Ok,
    RetryAfter { status: u16, seconds: u32 },
    Secondary { status: u16 },
    Forbidden,
    Exhausted { status: u16, reset_in: u32 },
}

fn step() -> impl Strategy<Value = Step> {
    let status = prop_oneof![Just(403u16), Just(429u16)];
    let reply = prop_oneof![
        3 => Just(Reply::Ok),
        2 => (status.clone(), prop_oneof![1 => Just(0u32), 9 => 1u32..600]).prop_map(|(status, seconds)| Reply::RetryAfter { status, seconds }),
        2 => status.prop_map(|status| Reply::Secondary { status }),
        1 => Just(Reply::Forbidden),
        1 => (prop_oneof![Just(200u16), Just(403u16)], 1u32..900).prop_map(|(status, reset_in)| Reply::Exhausted { status, reset_in }),
    ];
    prop_oneof![
        3 => reply.clone().prop_map(Step::Send),
        1 => (reply.clone(), reply).prop_map(|(first, second)| Step::Pair(first, second)),
        2 => (0u32..1200).prop_map(Step::Wait),
    ]
}

fn start() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-12-04T06:30:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

fn answer_for(reply: Reply, now: DateTime<Utc>) -> Answer {
    match reply {
        Reply::Ok => Answer::ok("{}"),
        Reply::RetryAfter { status, seconds } => Answer {
            status,
            headers: vec![("retry-after", seconds.to_string())],
            body: "{\"message\":\"You have exceeded a secondary rate limit\"}".into(),
        },
        Reply::Secondary { status } => Answer {
            status,
            headers: Vec::new(),
            body: "{\"message\":\"You have exceeded a secondary rate limit\"}".into(),
        },
        Reply::Forbidden => Answer {
            status: 403,
            headers: Vec::new(),
            body: "{\"message\":\"Resource not accessible by integration\"}".into(),
        },
        Reply::Exhausted { status, reset_in } => Answer {
            status,
            headers: vec![
                ("x-ratelimit-limit", "5000".into()),
                ("x-ratelimit-remaining", "0".into()),
                (
                    "x-ratelimit-reset",
                    (now + TimeDelta::seconds(i64::from(reset_in)))
                        .timestamp()
                        .to_string(),
                ),
                ("x-ratelimit-resource", "core".into()),
            ],
            body: "{}".into(),
        },
    }
}

/// What the scheduler's module docs promise, step by step.
#[derive(Debug, Default)]
struct Model {
    host_hold: Option<DateTime<Utc>>,
    core_spent: Option<DateTime<Utc>>,
    secondary_streak: u32,
}

impl Model {
    fn blocks(&self, now: DateTime<Utc>) -> bool {
        self.host_hold.is_some_and(|until| until > now)
            || self.core_spent.is_some_and(|until| until > now)
    }

    fn hold(&mut self, until: DateTime<Utc>) {
        self.host_hold = Some(self.host_hold.map_or(until, |held| held.max(until)));
    }

    /// Answers within a host hold come from requests already on their way when it began
    /// (`schedule.rs` `observe`): a secondary refusal among them is the same burst and a success
    /// predates the hold, so neither moves the doubling. A spent budget is a refusal (even on a
    /// 200: GraphQL's primary limit answers so) and never ends the doubling. A `retry-after` of
    /// 0 is a refusal that gives no wait, as a secondary one without the header.
    fn observe(&mut self, reply: Reply, now: DateTime<Utc>) {
        let held = self.host_hold.is_some_and(|until| until > now);
        match reply {
            Reply::RetryAfter {
                seconds: seconds @ 1..,
                ..
            } => {
                self.hold(now + TimeDelta::seconds(i64::from(seconds)));
            }
            Reply::Exhausted { reset_in, .. } => {
                // The reset header has whole seconds.
                let reset = now + TimeDelta::seconds(i64::from(reset_in));
                self.core_spent = DateTime::from_timestamp(reset.timestamp(), 0);
            }
            Reply::RetryAfter { .. } | Reply::Secondary { .. } | Reply::Ok | Reply::Forbidden
                if held => {}
            Reply::RetryAfter { .. } | Reply::Secondary { .. } => {
                let wait = SECONDARY_FIRST_WAIT
                    .saturating_mul(1 << self.secondary_streak.min(4))
                    .min(SECONDARY_MAX_WAIT);
                self.secondary_streak += 1;
                self.hold(now + TimeDelta::from_std(wait).unwrap());
            }
            Reply::Ok | Reply::Forbidden => self.secondary_streak = 0,
        }
    }
}

proptest! {
    #![proptest_config(config(256))]

    /// Over any sequence of answers, concurrent pairs and pauses, the scheduler sends a request
    /// exactly when the rate-limit rules allow it: a `retry-after` holds the host for that long
    /// and a shorter one (from a request in flight meanwhile) never cuts a longer hold short, a
    /// spent budget waits for its reset, secondary-limit refusals wait a minute doubling up to
    /// the cap, and any other answer ends the doubling.
    ///
    /// Covers: a success that did not end the run of refusals, a shorter `retry-after` from a
    /// request in flight replacing a longer hold, one burst escalating the backoff, and
    /// the primary-limit hold the scheduler tests pin with single examples.
    #[test]
    fn the_scheduler_sends_exactly_when_the_rules_allow(steps in prop::collection::vec(step(), 1..24)) {
        let clock = ManualClock::starting_at(start());
        let gated = Arc::new(Gated::default());
        let scheduler = Arc::new(Scheduler::new(gated.clone(), clock.clone()));
        let client = client_over(scheduler.clone());
        let mut model = Model::default();
        let mut now = start();
        for step in steps {
            match step {
                Step::Wait(seconds) => {
                    clock.advance(Duration::from_secs(u64::from(seconds)));
                    now += TimeDelta::seconds(i64::from(seconds));
                }
                Step::Send(reply) => {
                    *gated.script.lock() = VecDeque::from([answer_for(reply, now)]);
                    let sent_before = gated.sent();
                    let release = futures::future::lazy(|_| gated.release());
                    let (result, ()) = run(futures::future::join(client.probe(&["repos", "acme", "widgets"], &[], None), release));
                    let sent = gated.sent() > sent_before;
                    let blocked = model.blocks(now);
                    prop_assert_eq!(sent, !blocked, "at {}: model {:?}, result {:?}", now, model, result);
                    if blocked {
                        prop_assert!(matches!(result, Err(ApiError::RateLimited { .. })), "{:?}", result);
                    } else {
                        model.observe(reply, now);
                    }
                    prop_assert_eq!(
                        scheduler.held_until("api.github.com"),
                        model.host_hold.filter(|until| *until > now),
                        "host hold at {}", now
                    );
                }
                Step::Pair(first, second) => {
                    *gated.script.lock() = VecDeque::from([answer_for(first, now), answer_for(second, now)]);
                    let sent_before = gated.sent();
                    // Both are admitted before the gate opens; then the first is answered first.
                    let release = futures::future::lazy(|_| gated.release());
                    let probe = || client.probe(&["repos", "acme", "widgets"], &[], None);
                    let (a, b, ()) = run(futures::future::join3(probe(), probe(), release));
                    let sent = gated.sent() - sent_before;
                    let blocked = model.blocks(now);
                    prop_assert_eq!(sent, if blocked { 0 } else { 2 }, "at {}: model {:?}, results {:?} {:?}", now, model, a, b);
                    if !blocked {
                        model.observe(first, now);
                        model.observe(second, now);
                    }
                    prop_assert_eq!(
                        scheduler.held_until("api.github.com"),
                        model.host_hold.filter(|until| *until > now),
                        "host hold at {} after a pair", now
                    );
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Issue templates
// ---------------------------------------------------------------------------------------------

/// YAML nested `depth` levels deep in one of the shapes a parser recurses on.
fn nested_yaml(shape: u8, depth: usize) -> String {
    match shape {
        0 => format!("{}x", "- ".repeat(depth)),
        1 => format!("body: {}{}", "[".repeat(depth), "]".repeat(depth)),
        2 => format!("body: {}{}", "{a: ".repeat(depth), "}".repeat(depth)),
        3 => (0..depth).fold(String::new(), |mut yaml, level| {
            let _ = writeln!(yaml, "{}k{level}:", "  ".repeat(level));
            yaml
        }),
        _ => (0..depth).fold("body:\n".to_owned(), |mut yaml, level| {
            let _ = writeln!(yaml, "{}- ", "  ".repeat(level));
            yaml
        }),
    }
}

proptest! {
    #![proptest_config(config(48))]

    /// An issue form or a template's front matter nested to any depth, in any of the shapes a
    /// YAML parser recurses on, is read or refused, never a crash: the process would abort on
    /// a stack overflow, failing this test. A form nested in blocks past the cap is refused for
    /// its depth.
    ///
    /// Covers: 40 KiB of `- - -` in an issue template aborting the app (the fix capped the
    /// depth), and the same class in flow sequences, flow maps and indentation.
    #[test]
    fn issue_templates_of_any_depth_never_crash(shape in 0u8..5, depth in 1usize..30_000, front_matter in any::<bool>()) {
        // The indented shapes grow with the square of their depth; a few hundred levels are
        // already far past any depth limit.
        let depth = if shape >= 3 { depth % 400 + 1 } else { depth };
        let yaml = nested_yaml(shape, depth);
        let file = if front_matter {
            TemplateFile { filename: "bug.md".into(), text: format!("---\nname: Bug\nabout: x\nlabels: {yaml}\n---\nBody\n") }
        } else {
            TemplateFile { filename: "bug.yml".into(), text: format!("name: Bug\ndescription: x\n{yaml}\n") }
        };
        let parsed = IssueTemplates::parse(vec![file]);
        // A form nested in blocks past the cap is refused for its depth, by the reader's own
        // words, rather than read further (`yaml.rs` `MAX_DEPTH`, 32).
        if !front_matter && shape >= 3 && depth > 40 {
            let reasons: Vec<&str> = parsed.problems.iter().map(|problem| problem.reason.as_str()).collect();
            let refused = reasons.iter().any(|reason| reason.contains("nested more than 32 levels deep"));
            prop_assert!(refused, "depth {} read as {:?}", depth, reasons);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Paths from file names
// ---------------------------------------------------------------------------------------------

/// A file path a review comment can name: plain segments, dot segments, encoded slashes.
fn review_path() -> impl Strategy<Value = String> {
    let segment = prop_oneof![
        Just("src"),
        Just("a.rs"),
        Just(".."),
        Just("."),
        Just("%2e%2e"),
        Just("a%2Fb"),
        Just("?x=1"),
        Just("#frag"),
        Just(""),
    ];
    prop::collection::vec(segment, 1..5).prop_map(|segments| segments.join("/"))
}

/// A URL path segment with its percent-escapes undone.
fn percent_decode(segment: &str) -> String {
    let bytes = segment.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let escape = (bytes[index] == b'%')
            .then(|| segment.get(index + 1..index + 3))
            .flatten()
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        if let Some(byte) = escape {
            decoded.push(byte);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

proptest! {
    #![proptest_config(config(256))]

    /// Whatever path a suggestion names, the authenticated contents request stays under
    /// `/repos/<owner>/<name>/contents/` and keeps the `ref` it was given: a file name never
    /// climbs to another endpoint.
    ///
    /// Covers path traversal. The first fix rejected the traversal (the URL builder drops `.` and
    /// `..` segments instead of resolving them), but dropping them still asked for another
    /// resource: `..` alone requested the directory listing and `src/../a.rs` read `src/a.rs`.
    /// `Client::file_at` now refuses a path no git tree can hold without sending anything,
    /// and asks for every other path segment by segment.
    #[test]
    fn a_file_path_never_leaves_the_contents_endpoint(path in review_path()) {
        let recorder = Recorder::new([Answer::ok("x")]);
        let client = client_over(recorder.clone());
        let read = run(client.file_at(&RepoRef::new("acme", "widgets"), "0123abcd", &path));
        let storable = path.split('/').all(|segment| !matches!(segment, "" | "." | ".."));
        prop_assert_eq!(
            recorder.requests().len(),
            usize::from(storable),
            "{:?}: one request for a path git can store, none otherwise", path
        );
        if !storable {
            prop_assert!(matches!(read, Err(ApiError::NotFound)), "{:?} read as {:?}", path, read);
        }
        for request in recorder.requests() {
            // The request names exactly the path's segments, each percent-encoded as one.
            let asked: Vec<String> = request
                .url()
                .path_segments()
                .into_iter()
                .flatten()
                .skip(4)
                .map(percent_decode)
                .collect();
            let named: Vec<String> = path.split('/').map(str::to_owned).collect();
            prop_assert_eq!(asked, named, "{:?} requested {}", path, request.url());
            prop_assert!(
                request.url().path().starts_with("/repos/acme/widgets/contents/"),
                "{:?} requested {}", path, request.url()
            );
            let pairs: Vec<(String, String)> = request.url().query_pairs().map(|(k, v)| (k.into_owned(), v.into_owned())).collect();
            prop_assert_eq!(pairs, vec![("ref".to_owned(), "0123abcd".to_owned())], "{:?}", path);
        }
    }
}
