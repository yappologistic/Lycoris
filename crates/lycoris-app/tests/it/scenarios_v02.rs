//! User stories of v0.2.0 (a user simulation), end to end through the real UI: the
//! keys a person presses and the elements they click, then what they see, with git as the
//! oracle for local work and the recorded T3 Code fixtures (`tests/fixtures/t3code/`) as
//! GitHub.
//!
//! Three people:
//!
//! 1. **A switcher from another desktop client, first day**: clones, finds History, opens
//!    the largest commit, stages part of a file, commits, pushes, undoes and gets through a
//!    conflict.
//! 2. **A maintainer who lived on github.com**: the Inbox to a pull request, its timeline,
//!    commits and checks, a failed run's log, an issue and an issue form, GitHub failing
//!    with 5xx, going offline and back, all from the keyboard, switching repositories
//!    halfway.
//! 3. **A keyboard power user with odd setups**: the shortcuts sheet, the palette and the
//!    branch switcher, keys pressed fast, Esc and Enter in dialogs and where the focus goes
//!    after them, two instances on one data directory, and a repository with submodules.
//!
//! Each story also times what the person waits for (wall clock in the test process, which
//! runs background work inline: the numbers are the work, in whatever profile the test
//! binary was built) and checks that no loading placeholder covers data the app already
//! has. Stories print their timings (`--no-capture` shows them).
//!
//! A story that hit a bug stepped around it, said so, and a small
//! test beside it pins the bug. All seven are fixed: the stories now walk the fixed
//! path and the small tests run.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::FutureExt as _;
use futures::future::BoxFuture;
use gpui::http_client::http::{HeaderMap, StatusCode, header};
use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext};
use lycoris_app::actions_screen::{ActionsScreen, OpenRun};
use lycoris_app::inbox::InboxScreen;
use lycoris_app::issues::IssuesScreen;
use lycoris_app::pull_request_list::{DetailTab, PullRequestsScreen};
use lycoris_app::{AppState, Screen, Shell};
use lycoris_git::RemoteRepo;
use lycoris_github::{
    ManualClock, ReplayTransport, Request, Response, Scheduler, Transport, TransportError,
    WRITE_SPACING,
};
use lycoris_state::{Connectivity, Severity};
use lycoris_store::{Settings, ThemeSetting};
use lycoris_testkit::TestRepo;
use parking_lot::Mutex;
use serde_json::{Value, json};

use crate::operations::all_notices;
use crate::repositories::{identity, sign_in};
use crate::support::{Dirs, app_state, test_services};

// ---------------------------------------------------------------------------------------
// The person's hands and eyes.

/// Redraws the window and lets the work it started finish.
fn redraw(cx: &mut VisualTestContext) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

/// Presses `keystrokes` (space-separated) and lets everything they started finish.
fn keys(cx: &mut VisualTestContext, keystrokes: &str) {
    cx.simulate_keystrokes(keystrokes);
    redraw(cx);
}

/// Types `text` into whatever has the focus.
fn type_text(cx: &mut VisualTestContext, text: &str) {
    cx.simulate_input(text);
    redraw(cx);
}

/// Presses one key and returns at once, before the work it starts runs: the start of a
/// timed step.
fn press(cx: &mut VisualTestContext, keystroke: &'static str) {
    let keystroke = gpui::Keystroke::parse(keystroke).unwrap();
    cx.update(|window, cx| {
        window.dispatch_keystroke(keystroke, cx);
    });
}

/// What has the keyboard focus, as its key contexts from the window inward.
fn focus(cx: &mut VisualTestContext) -> String {
    cx.update(|window, _| {
        window
            .context_stack()
            .iter()
            .map(|context| format!("{context:?}"))
            .collect::<Vec<_>>()
            .join(" > ")
    })
}

fn drawn(cx: &mut VisualTestContext, selector: &'static str) -> bool {
    redraw(cx);
    cx.debug_bounds(selector).is_some()
}

fn click(cx: &mut VisualTestContext, selector: &'static str) {
    redraw(cx);
    let bounds = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("`{selector}` is drawn"));
    cx.simulate_click(bounds.center(), Modifiers::none());
    redraw(cx);
}

/// Lets `seconds` pass one at a time (each step fires the deadlines due by then).
fn wait(cx: &mut VisualTestContext, seconds: u64) {
    for _ in 0..seconds {
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
    }
}

fn shell(cx: &mut VisualTestContext) -> Entity<Shell> {
    cx.update(|_, cx| AppState::global(cx).shell())
        .expect("the main window's shell")
}

fn screen(cx: &mut VisualTestContext) -> Screen {
    shell(cx).read_with(cx, |shell, _| shell.screen())
}

/// The loading placeholders (skeletons and loading states) drawn now.
const LOADING: [&str; 9] = [
    "pull-list-loading",
    "pull-detail-loading",
    "pull-commits-loading",
    "issues-loading",
    "issue-detail-loading",
    "inbox-loading",
    "actions-loading",
    "actions-detail-loading",
    "checks-loading",
];

fn loading_drawn(cx: &mut VisualTestContext) -> Vec<&'static str> {
    redraw(cx);
    LOADING
        .into_iter()
        .filter(|selector| cx.debug_bounds(selector).is_some())
        .collect()
}

/// The error notices showing (banners and toasts), as titles.
fn errors(cx: &mut VisualTestContext) -> Vec<String> {
    all_notices(cx)
        .into_iter()
        .filter(|notice| notice.severity == Severity::Error)
        .map(|notice| notice.title.to_string())
        .collect()
}

/// Milliseconds since `started`.
fn ms(started: Instant) -> f64 {
    started.elapsed().as_secs_f64() * 1_000.0
}

/// Runs `step`, then the app's tasks one at a time until `ready` holds (GPUI's test mode
/// draws a dirty window at the end of every update, so that is when the person sees it),
/// then everything else it started. Returns the milliseconds to `ready` and to settled.
fn until(
    cx: &mut VisualTestContext,
    step: impl FnOnce(&mut VisualTestContext),
    ready: impl Fn(&mut VisualTestContext) -> bool,
) -> (f64, f64) {
    let started = Instant::now();
    step(cx);
    let mut first = None;
    let deadline = Instant::now() + Duration::from_secs(60);
    while first.is_none() && Instant::now() < deadline {
        if ready(cx) {
            first = Some(ms(started));
        } else if !cx.executor().tick() {
            std::thread::yield_now();
        }
    }
    cx.run_until_parked();
    let settled = ms(started);
    (first.unwrap_or(f64::NAN), settled)
}

/// Like [`until`] with several milestones: the milliseconds until each predicate first held
/// (NaN for one that never did within a minute), then to settled.
fn milestones(
    cx: &mut VisualTestContext,
    step: impl FnOnce(&mut VisualTestContext),
    marks: &[&dyn Fn(&mut VisualTestContext) -> bool],
) -> (Vec<f64>, f64) {
    let started = Instant::now();
    step(cx);
    let mut seen: Vec<Option<f64>> = vec![None; marks.len()];
    let deadline = Instant::now() + Duration::from_secs(60);
    while seen.iter().any(Option::is_none) && Instant::now() < deadline {
        let mut progressed = false;
        for (index, mark) in marks.iter().enumerate() {
            if seen[index].is_none() && mark(cx) {
                seen[index] = Some(ms(started));
                progressed = true;
            }
        }
        if !progressed && !cx.executor().tick() {
            std::thread::yield_now();
        }
    }
    cx.run_until_parked();
    let settled = ms(started);
    (
        seen.into_iter().map(|m| m.unwrap_or(f64::NAN)).collect(),
        settled,
    )
}

/// The timings a story collected, printed as one table at its end.
#[derive(Default)]
struct Timings(Vec<(String, f64, f64)>);

impl Timings {
    fn add(&mut self, row: &str, (first, settled): (f64, f64)) {
        self.0.push((row.to_owned(), first, settled));
    }

    fn print(&self, story: &str) {
        use std::fmt::Write as _;
        let mut table = format!(
            "\n[{story}] ({} build)\n{:<58} {:>10} {:>10}\n",
            if cfg!(debug_assertions) {
                "debug"
            } else {
                "optimised"
            },
            "step",
            "shown ms",
            "settled ms"
        );
        for (row, first, settled) in &self.0 {
            writeln!(table, "{row:<58} {first:>10.1} {settled:>10.1}").unwrap();
        }
        println!("{table}");
    }
}

// ---------------------------------------------------------------------------------------
// GitHub for the maintainer: the T3 Code recordings, merged, behind a network that can fail.

const T3: &str = "https://api.github.com/repos/pingdotgg/t3code";
const NOTIFICATIONS: &str =
    "https://api.github.com/notifications?all=true&is_done=false&per_page=50";

fn t3code() -> RemoteRepo {
    RemoteRepo {
        host: "github.com".to_owned(),
        owner: "pingdotgg".to_owned(),
        name: "t3code".to_owned(),
    }
}

/// The recorded T3 Code session `stem` (through the bench's loader, which owns the format).
fn t3_fixture(stem: &str) -> ReplayTransport {
    let text = crate::bench_t3code_github::fixture_text(stem)
        .unwrap_or_else(|| panic!("no T3 Code fixture {stem}"));
    let recording = ReplayTransport::from_json(&text).unwrap();
    recording.allow_unused("a recorded session holds more than any one story asks for");
    recording
}

/// What the network does with the next request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Weather {
    /// Answers from the recordings.
    Fine,
    /// GitHub answers 502 Bad Gateway to everything.
    Trouble,
    /// No connection at all.
    Offline,
}

/// The recordings of several sessions answering together (the first recording with an
/// unused match wins), behind a network whose [`Weather`] the story sets. A request the
/// recordings no longer hold an unused answer for gets the last answer served for the same
/// request (GitHub repeating itself on a poll), or a 304 when it is conditional; a request
/// never recorded at all is listed in [`Network::gaps`], and an API one also fails the test
/// when it ends (through `unrecorded`, a replay that serves nothing).
struct Network {
    recordings: Vec<ReplayTransport>,
    unrecorded: ReplayTransport,
    weather: Mutex<Weather>,
    last: Mutex<Vec<(String, Response)>>,
    gaps: Mutex<Vec<String>>,
    failed: Mutex<Vec<String>>,
    repeats: Mutex<usize>,
    sent: Mutex<Vec<String>>,
}

/// `METHOD url operation`: the request as the recordings key it.
fn request_key(request: &Request) -> String {
    let operation = serde_json::from_slice::<Value>(request.body_bytes())
        .ok()
        .and_then(|body| body["operationName"].as_str().map(str::to_owned))
        .unwrap_or_default();
    format!("{} {} {operation}", request.method(), request.url())
}

impl Network {
    fn new(recordings: Vec<ReplayTransport>) -> Arc<Network> {
        for recording in &recordings {
            recording.allow_unmatched(
                "the recordings are tried in turn: a miss here is served by another recording, \
                 a repeat or a 304, or is an API gap that `unrecorded` fails",
            );
        }
        Arc::new(Network {
            recordings,
            unrecorded: ReplayTransport::new(Vec::new()),
            weather: Mutex::new(Weather::Fine),
            last: Mutex::new(Vec::new()),
            gaps: Mutex::new(Vec::new()),
            failed: Mutex::new(Vec::new()),
            repeats: Mutex::new(0),
            sent: Mutex::new(Vec::new()),
        })
    }

    fn set(&self, weather: Weather) {
        *self.weather.lock() = weather;
    }

    /// API requests no recording holds (images to other hosts are left out: the recorder
    /// never sent them).
    fn gaps(&self) -> Vec<String> {
        self.gaps
            .lock()
            .iter()
            .filter(|line| line.contains("https://api.github.com/"))
            .cloned()
            .collect()
    }

    /// Every request other than a `GET` or a GraphQL query, as `METHOD path`.
    fn writes(&self) -> Vec<String> {
        self.sent
            .lock()
            .iter()
            .filter(|key| !key.starts_with("GET ") && !key.contains("/graphql"))
            .map(|key| key.split(' ').take(2).collect::<Vec<_>>().join(" "))
            .collect()
    }

    fn answer(&self, request: &Request) -> Result<Response, TransportError> {
        let key = request_key(request);
        self.sent.lock().push(key.clone());
        match *self.weather.lock() {
            Weather::Fine => {}
            Weather::Trouble => {
                self.failed.lock().push(key);
                return Ok(Response {
                    status: StatusCode::BAD_GATEWAY,
                    headers: HeaderMap::new(),
                    body: b"<html>502 Bad Gateway</html>".as_slice().into(),
                });
            }
            Weather::Offline => {
                let storm = {
                    let mut failed = self.failed.lock();
                    failed.push(key);
                    failed.len() > 400
                };
                assert!(!storm, "a request storm while offline");
                return Err(TransportError::Connect("network is unreachable".into()));
            }
        }
        for recording in &self.recordings {
            if let Some(Ok(response)) = recording.send(request.clone()).now_or_never() {
                let mut last = self.last.lock();
                last.retain(|(seen, _)| *seen != key);
                last.push((key, response.clone()));
                return Ok(response);
            }
        }
        if request.headers().contains_key(header::IF_NONE_MATCH) {
            *self.repeats.lock() += 1;
            return Ok(Response {
                status: StatusCode::NOT_MODIFIED,
                headers: HeaderMap::new(),
                body: Vec::new().into(),
            });
        }
        let repeated = self
            .last
            .lock()
            .iter()
            .find(|(seen, _)| *seen == key)
            .map(|(_, response)| response.clone());
        if let Some(response) = repeated {
            *self.repeats.lock() += 1;
            return Ok(response);
        }
        self.gaps.lock().push(key.clone());
        if key.contains("https://api.github.com/") {
            let _ = self.unrecorded.send(request.clone()).now_or_never();
        }
        Err(TransportError::Other(
            format!("no recording holds {key}").into(),
        ))
    }
}

impl Transport for Network {
    fn send(&self, request: Request) -> BoxFuture<'static, Result<Response, TransportError>> {
        futures::future::ready(self.answer(&request)).boxed()
    }
}

/// A notification thread of the T3 Code repository about `kind` `number`, updated
/// `minutes` before now.
fn t3_thread(id: &str, kind: &str, number: u64, title: &str, reason: &str, minutes: i64) -> Value {
    let path = if kind == "PullRequest" {
        format!("pulls/{number}")
    } else {
        format!("issues/{number}")
    };
    let updated = chrono::Utc::now() - chrono::Duration::minutes(minutes);
    json!({
        "id": id,
        "repository": { "name": "t3code", "full_name": "pingdotgg/t3code", "owner": { "login": "pingdotgg" } },
        "subject": {
            "title": title,
            "url": format!("{T3}/{path}"),
            "latest_comment_url": null,
            "type": kind
        },
        "reason": reason,
        "unread": true,
        "updated_at": updated.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        "last_read_at": null
    })
}

/// The maintainer's morning Inbox: a review request on #7152 (141 bot review threads) and a
/// mention in issue #7338 (81 comments), and what opening the repository asks of the branch.
/// The subjects' states are [`morning_subjects`], asked only once the Inbox shows.
fn morning_inbox() -> Vec<Value> {
    let threads = [
        t3_thread(
            "900001",
            "PullRequest",
            7152,
            "Review the session store",
            "review_requested",
            5,
        ),
        t3_thread("900002", "Issue", 7338, "Updates on Android", "mention", 30),
    ];
    vec![
        json!({
            "request": { "method": "GET", "url": NOTIFICATIONS },
            "response": {
                "status": 200,
                "headers": { "etag": "W/\"sim-morning\"", "x-poll-interval": "60" },
                "body": threads
            }
        }),
        // The branch's pull request and checks, asked once the repository is active again
        // (the local commit is not on GitHub).
        json!({
            "request": { "method": "GET", "url": format!("{T3}/pulls?head=pingdotgg%3Amain&state=all&sort=updated&direction=desc&per_page=10") },
            "response": { "status": 200, "body": [] }
        }),
        json!({
            "request": { "method": "GET", "url": format!("{T3}/commits/b107f6f04b9f2696d25881795f687365b76edd6b/check-runs?per_page=100") },
            "response": { "status": 200, "body": { "total_count": 0, "check_runs": [] } }
        }),
        json!({
            "request": { "method": "GET", "url": format!("{T3}/commits/b107f6f04b9f2696d25881795f687365b76edd6b/status?per_page=100") },
            "response": { "status": 200, "body": { "state": "pending", "total_count": 0, "statuses": [] } }
        }),
        // The followed branch's rules, read once when the repository opens: none.
        json!({
            "request": { "method": "GET", "url": format!("{T3}/rules/branches/main?per_page=100") },
            "response": { "status": 200, "body": [] }
        }),
    ]
}

/// The states of the morning threads' subjects, which the Inbox asks once it shows.
fn morning_subjects() -> Value {
    let mut data = json!({
        "rateLimit": { "cost": 1, "remaining": 4990, "resetAt": "2030-01-01T00:00:00Z" }
    });
    data["subject0"] = json!({ "issueOrPullRequest":
        { "__typename": "PullRequest", "pullState": "MERGED", "isDraft": false, "reviewDecision": null } });
    data["subject1"] = json!({ "issueOrPullRequest":
        { "__typename": "Issue", "issueState": "CLOSED", "stateReason": "COMPLETED" } });
    json!({
        "request": {
            "method": "POST",
            "url": "https://api.github.com/graphql",
            "body": { "operationName": "NotificationSubjects" }
        },
        "response": { "status": 200, "body": { "data": data } }
    })
}

/// Opening thread `id` from the Inbox marks it read.
fn marked_read(id: &str) -> Value {
    json!({
        "request": { "method": "PATCH", "url": format!("https://api.github.com/notifications/threads/{id}") },
        "response": { "status": 205 }
    })
}

/// The T3 Code issue forms: one bug form with a required field, blank issues off.
fn t3_issue_forms() -> Vec<Value> {
    crate::issues::templates()
        .into_iter()
        .map(|text| {
            serde_json::from_str(&text.replace("https://api.github.com/repos/ada/widgets", T3))
                .unwrap()
        })
        .collect()
}

fn recording(exchanges: &[Value]) -> ReplayTransport {
    ReplayTransport::from_json(&json!({ "exchanges": exchanges }).to_string()).unwrap()
}

/// Two working copies the person named: `t3code`, whose `origin` is the T3 Code repository
/// (one deterministic commit, so every recorded request matches), and `notes`, local only.
/// Both are clones of fixture repositories, in folders named as a person names them.
struct Named {
    seeds: (TestRepo, TestRepo),
    root: tempfile::TempDir,
}

impl Named {
    fn new() -> Named {
        let t3 = TestRepo::script("write README.md hello\ncommit Initial commit");
        let notes = TestRepo::script("write notes.md todo\ncommit Notes");
        let root = tempfile::tempdir().unwrap();
        for (seed, name) in [(&t3, "t3code"), (&notes, "notes")] {
            lycoris_testkit::git_in(
                root.path(),
                &["clone", "-q", &seed.path().to_string_lossy(), name],
            );
        }
        lycoris_testkit::git_in(
            &root.path().join("t3code"),
            &[
                "remote",
                "set-url",
                "origin",
                "https://github.com/pingdotgg/t3code.git",
            ],
        );
        lycoris_testkit::git_in(&root.path().join("notes"), &["remote", "remove", "origin"]);
        identity(t3.home());
        Named {
            seeds: (t3, notes),
            root,
        }
    }

    fn t3code(&self) -> PathBuf {
        std::fs::canonicalize(self.root.path().join("t3code")).unwrap()
    }

    fn notes(&self) -> PathBuf {
        std::fs::canonicalize(self.root.path().join("notes")).unwrap()
    }

    fn home(&self) -> &Path {
        self.seeds.0.home()
    }
}

/// The app over `t3code` (active) and `notes`, GitHub through `network` behind the real
/// scheduler on a manual clock, background fetching off (the remote is the real
/// repository), the window active, signed in.
fn maintainer_app<'a>(
    named: &Named,
    network: Arc<Network>,
    cx: &'a mut TestAppContext,
) -> (Dirs, &'a mut VisualTestContext) {
    let clock = ManualClock::starting_at(chrono::Utc::now());
    maintainer_app_on(named, network, clock, cx)
}

/// [`maintainer_app`] with the scheduler on `clock`, which the story advances (writes go
/// out at least [`WRITE_SPACING`] apart on it).
fn maintainer_app_on<'a>(
    named: &Named,
    network: Arc<Network>,
    clock: Arc<ManualClock>,
    cx: &'a mut TestAppContext,
) -> (Dirs, &'a mut VisualTestContext) {
    let dirs = Dirs::new();
    let mut settings = Settings::default();
    settings.appearance.theme = ThemeSetting::Dark;
    settings.behaviour.auto_fetch_minutes = 0;
    lycoris_store::save_settings(&dirs.paths, &settings).unwrap();
    let scheduler: Arc<dyn Transport> = Arc::new(Scheduler::new(network, clock));
    let (home, paths) = (named.home().to_owned(), dirs.paths.clone());
    let (t3, notes) = (named.t3code(), named.notes());
    cx.update(|cx| {
        let mut services = test_services(Some(paths), Some(&home), cx);
        services.transport = scheduler;
        let earlier = chrono::Utc::now() - chrono::Duration::hours(1);
        let notes = services.data.add_repo(&notes, earlier).unwrap();
        services.data.mark_opened(notes, earlier).unwrap();
        let id = services.data.add_repo(&t3, chrono::Utc::now()).unwrap();
        services.data.mark_opened(id, chrono::Utc::now()).unwrap();
        lycoris_app::init(services, cx);
    });
    let (_shell, cx) = cx.add_window_view(Shell::new);
    cx.run_until_parked();
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    sign_in(cx);
    cx.run_until_parked();
    (dirs, cx)
}

/// The active repository's folder name.
fn active_name(cx: &mut VisualTestContext) -> Option<String> {
    let model = crate::support::active_model(cx)?;
    model.read_with(cx, |model, _| {
        model
            .path()
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
    })
}

fn pulls_screen(cx: &mut VisualTestContext) -> Option<Entity<PullRequestsScreen>> {
    shell(cx).read_with(cx, |shell, _| {
        shell
            .screen_view(Screen::PullRequests)
            .and_then(|view| view.downcast::<PullRequestsScreen>().ok())
    })
}

/// The open pull request: its number, whether its conversation is in, and its tab.
fn pull_detail(cx: &mut VisualTestContext) -> Option<(u64, bool, DetailTab)> {
    let screen = pulls_screen(cx)?;
    screen.read_with(cx, |screen, cx| {
        screen.detail().map(|detail| {
            let detail = detail.read(cx);
            (
                detail.number(),
                detail.conversation(cx).is_some(),
                detail.tab(),
            )
        })
    })
}

fn issues_screen(cx: &mut VisualTestContext) -> Option<Entity<IssuesScreen>> {
    shell(cx).read_with(cx, |shell, _| {
        shell
            .screen_view(Screen::Issues)
            .and_then(|view| view.downcast::<IssuesScreen>().ok())
    })
}

/// The open issue: its number and whether its conversation is in.
fn issue_detail(cx: &mut VisualTestContext) -> Option<(u64, bool)> {
    let screen = issues_screen(cx)?;
    screen.read_with(cx, |screen, cx| {
        screen.detail().map(|detail| {
            let detail = detail.read(cx);
            (detail.number(), detail.detail(cx).is_some())
        })
    })
}

fn inbox_rows(cx: &mut VisualTestContext) -> Vec<String> {
    let Some(view) = shell(cx).read_with(cx, |shell, _| shell.screen_view(Screen::Inbox)) else {
        return Vec::new();
    };
    let screen = view.downcast::<InboxScreen>().unwrap();
    screen.read_with(cx, |screen, cx| {
        screen
            .shown_keys(cx)
            .into_iter()
            .map(|key| key.id.to_string())
            .collect()
    })
}

fn actions_screen(cx: &mut VisualTestContext) -> Option<Entity<ActionsScreen>> {
    shell(cx).read_with(cx, |shell, _| {
        shell
            .screen_view(Screen::Actions)
            .and_then(|view| view.downcast::<ActionsScreen>().ok())
    })
}

/// The shown run's id and the error lines its log found.
fn run_log(cx: &mut VisualTestContext) -> Option<(u64, usize, Option<usize>)> {
    let screen = actions_screen(cx)?;
    screen.read_with(cx, |screen, cx| {
        screen.detail().map(|detail| {
            let detail = detail.read(cx);
            let log = detail.log().read(cx);
            (detail.run_id(), log.errors().len(), log.marked())
        })
    })
}

fn connectivity(cx: &mut VisualTestContext) -> Connectivity {
    app_state(cx, |state, cx| state.session.read(cx).connectivity())
}

/// The failed CI run on `main` and its failed job, as the recordings hold them.
const FAILED_RUN: (u64, u64) = (47_460_762_792, 145_485_508_024);

/// What a maintainer story does beyond opening the app, so that the hand-written answers
/// are exactly what it asks for (the recorded sessions may hold more).
#[derive(Clone, Copy, Default)]
struct Story {
    /// Shows the Inbox, which asks its threads' subject states.
    inbox: bool,
    /// The threads opened from the Inbox, each marked read.
    opens: &'static [&'static str],
    /// Opens the new-issue form, which reads the issue forms.
    issue_form: bool,
}

/// GitHub for the maintainer's morning: the Inbox, issue forms, #7152, the Actions runs,
/// #7338 and the pull request and issue lists, the hand-written answers as `story` asks.
fn maintainer_network(story: Story) -> Arc<Network> {
    let mut ours = morning_inbox();
    if story.inbox {
        ours.push(morning_subjects());
    }
    ours.extend(story.opens.iter().map(|id| marked_read(id)));
    if story.issue_form {
        ours.extend(t3_issue_forms());
    }
    let mut recordings = vec![recording(&ours)];
    for name in ["pull-7152", "actions", "issue-7338", "pulls", "issues"] {
        recordings.push(t3_fixture(name));
    }
    Network::new(recordings)
}

// ---------------------------------------------------------------------------------------
// Story 2: the maintainer.

/// "I lived on github.com. Morning: the Inbox, the review request, read the conversation
/// (bots everywhere), the commits, the checks; then the failed run on main and its log; the
/// issue I was mentioned in; start a bug report from the form and think better of it. GitHub
/// has a bad minute, then my Wi-Fi drops, then I hop to my notes repository and back. I never
/// touch the mouse."
#[gpui::test]
fn a_maintainer_works_the_t3_code_repository_from_the_keyboard(cx: &mut TestAppContext) {
    let network = maintainer_network(Story {
        inbox: true,
        opens: &["900001", "900002"],
        issue_form: true,
    });
    let named = Named::new();
    let clock = ManualClock::starting_at(chrono::Utc::now());
    let (_dirs, cx) = maintainer_app_on(&named, network.clone(), clock.clone(), cx);
    assert_eq!(active_name(cx).as_deref(), Some("t3code"));
    let mut timings = Timings::default();

    // 1. Ctrl+6: the Inbox, newest first.
    timings.add(
        "Inbox rows (Ctrl+6, cold)",
        until(cx, |cx| press(cx, "ctrl-6"), |cx| inbox_rows(cx).len() == 2),
    );
    redraw(cx);
    assert_eq!(screen(cx), Screen::Inbox);
    assert_eq!(inbox_rows(cx), ["900001", "900002"]);

    // 2. Enter on the review request opens #7152 here, not in a browser.
    let (marks, settled) = milestones(
        cx,
        |cx| press(cx, "enter"),
        &[
            &|cx: &mut VisualTestContext| pull_detail(cx).is_some(),
            &|cx: &mut VisualTestContext| pull_detail(cx).is_some_and(|(_, loaded, _)| loaded),
        ],
    );
    timings.add(
        "#7152 from the Inbox (Enter): detail open",
        (marks[0], settled),
    );
    timings.add("#7152: conversation in", (marks[1], settled));
    redraw(cx);
    assert_eq!(screen(cx), Screen::PullRequests);
    assert_eq!(pull_detail(cx), Some((7152, true, DetailTab::Conversation)));

    // 3. Alt+2 the commits, Alt+3 the checks.
    timings.add(
        "#7152 commits (Alt+2)",
        until(
            cx,
            |cx| press(cx, "alt-2"),
            |cx| !loading_drawn(cx).contains(&"pull-commits-loading"),
        ),
    );
    assert_eq!(
        pull_detail(cx).map(|(_, _, tab)| tab),
        Some(DetailTab::Commits)
    );
    timings.add(
        "#7152 checks (Alt+3)",
        until(
            cx,
            |cx| press(cx, "alt-3"),
            |cx| !loading_drawn(cx).contains(&"checks-loading"),
        ),
    );
    assert_eq!(
        pull_detail(cx).map(|(_, _, tab)| tab),
        Some(DetailTab::Checks)
    );
    assert_eq!(loading_drawn(cx), Vec::<&str>::new());

    // 4. Escape leaves the pull request, back to the Inbox the person came from.
    keys(cx, "escape");
    assert_eq!(screen(cx), Screen::Inbox);
    assert_eq!(pull_detail(cx), None);

    // 5. The failed run on main: its log, F6 into it, Ctrl+E marks the first error.
    //    (a pasted run link does not open from Ctrl+P, and the run is past the
    //    list's first page; the run is opened as the link would open it.)
    timings.add(
        "failed run's log in (open run)",
        until(
            cx,
            |cx| {
                cx.update(|window, cx| {
                    window.dispatch_action(
                        Box::new(OpenRun {
                            repo: t3code(),
                            run_id: FAILED_RUN.0,
                            job_id: Some(FAILED_RUN.1),
                        }),
                        cx,
                    );
                });
            },
            |cx| run_log(cx).is_some_and(|(_, errors, _)| errors > 0),
        ),
    );
    redraw(cx);
    assert_eq!(screen(cx), Screen::Actions);
    let (run, error_lines, _) = run_log(cx).expect("the run is shown");
    assert_eq!(run, FAILED_RUN.0);
    assert!(error_lines > 0, "the log's errors are found");
    assert!(focus(cx).contains("RunList"), "{}", focus(cx));
    keys(cx, "f6");
    assert!(focus(cx).contains("RunJobs"), "{}", focus(cx));
    keys(cx, "f6");
    assert!(focus(cx).contains("LogView"), "{}", focus(cx));
    keys(cx, "ctrl-e");
    let first_error = run_log(cx).and_then(|(_, _, marked)| marked);
    assert!(first_error.is_some(), "Ctrl+E marks the first error");

    // 6. The mention: Ctrl+6 (the review request I opened is read now, so it left the Unread
    //    view), Enter opens issue #7338 here.
    timings.add(
        "Inbox again (warm, Ctrl+6)",
        until(
            cx,
            |cx| press(cx, "ctrl-6"),
            |cx| !inbox_rows(cx).is_empty(),
        ),
    );
    assert_eq!(inbox_rows(cx), ["900002"]);
    assert_eq!(loading_drawn(cx), Vec::<&str>::new());
    timings.add(
        "#7338 from the Inbox (Enter)",
        until(
            cx,
            |cx| press(cx, "enter"),
            |cx| issue_detail(cx).is_some_and(|(_, loaded)| loaded),
        ),
    );
    redraw(cx);
    assert_eq!(screen(cx), Screen::Issues);
    assert_eq!(issue_detail(cx), Some((7338, true)));
    // Marking the mention read is the second write: it goes out a write spacing after the
    // first (step 2's), on the scheduler's clock.
    clock.advance(WRITE_SPACING);
    cx.run_until_parked();
    assert!(
        network
            .writes()
            .contains(&"PATCH https://api.github.com/notifications/threads/900002".to_owned()),
        "{:?}",
        network.writes()
    );

    // 7. A bug report from the form: Ctrl+I opens the form (its template read) with the
    //    title focused; Escape leaves it, back to the issue I was reading.
    keys(cx, "ctrl-i");
    let form = issues_screen(cx)
        .and_then(|screen| screen.read_with(cx, |screen, _| screen.create_sheet().cloned()))
        .expect("Ctrl+I opens the form");
    assert!(
        form.read_with(cx, |form, _| form.templates().is_some()),
        "the form's templates are read"
    );
    assert!(
        focus(cx).contains("IssueCreate > TextInput"),
        "{}",
        focus(cx)
    );
    keys(cx, "escape");
    assert!(
        issues_screen(cx)
            .and_then(|screen| screen.read_with(cx, |screen, _| screen.create_sheet().cloned()))
            .is_none(),
        "Escape leaves the form"
    );
    assert_eq!(issue_detail(cx), Some((7338, true)));

    // 8. GitHub has a bad minute: F5 on the issue keeps what it shows, says so in a calm
    //    banner, no error notice; it clears once GitHub answers again.
    network.set(Weather::Trouble);
    keys(cx, "f5");
    wait(cx, 3);
    assert_eq!(issue_detail(cx), Some((7338, true)), "the issue stays");
    assert_eq!(loading_drawn(cx), Vec::<&str>::new(), "no skeleton over it");
    assert_eq!(errors(cx), Vec::<String>::new());
    let trouble_banner_at_3s = drawn(cx, "issue-detail-banner");
    // Before any banner, the status bar quietly says the app is retrying (where Offline
    // shows), with no spinner over the issue.
    assert!(
        drawn(cx, "github-retrying"),
        "the status bar says Retrying…"
    );
    let mut trouble_banner_after = None;
    for second in 4..=60 {
        wait(cx, 1);
        if drawn(cx, "issue-detail-banner") {
            trouble_banner_after = Some(second);
            break;
        }
    }
    let trouble_requests = network.failed.lock().clone();
    network.set(Weather::Fine);
    wait(cx, 40);
    assert_eq!(issue_detail(cx), Some((7338, true)));
    assert!(!drawn(cx, "issue-detail-banner"), "the banner goes");
    assert!(!drawn(cx, "github-retrying"), "and so does Retrying…");

    // 9. The Wi-Fi drops: the status bar says Offline, the issue stays; it comes back.
    network.set(Weather::Offline);
    keys(cx, "f5");
    wait(cx, 2);
    assert!(matches!(connectivity(cx), Connectivity::Offline { .. }));
    assert!(drawn(cx, "offline"), "the status bar's Offline item");
    assert_eq!(issue_detail(cx), Some((7338, true)), "the issue stays");
    assert_eq!(loading_drawn(cx), Vec::<&str>::new());
    assert_eq!(errors(cx), Vec::<String>::new());
    let offline_banner = drawn(cx, "issue-detail-banner");
    network.set(Weather::Fine);
    wait(cx, 20);
    assert!(!matches!(connectivity(cx), Connectivity::Offline { .. }));
    assert!(!drawn(cx, "offline"));

    // 10. Over to the notes repository (Ctrl+T, type, Enter) and back: the issue I was
    //     reading is open again.
    keys(cx, "ctrl-t");
    type_text(cx, "notes");
    keys(cx, "enter");
    assert_eq!(active_name(cx).as_deref(), Some("notes"));
    keys(cx, "ctrl-t");
    type_text(cx, "t3code");
    timings.add(
        "back to t3code (Ctrl+T, Enter)",
        until(
            cx,
            |cx| press(cx, "enter"),
            |cx| active_name(cx).as_deref() == Some("t3code"),
        ),
    );
    let back = (screen(cx), issue_detail(cx));
    assert_eq!(back, (Screen::Issues, Some((7338, true))));
    assert_eq!(loading_drawn(cx), Vec::<&str>::new());
    timings.print("maintainer");
    println!(
        "5xx banner at 3 s {trouble_banner_at_3s}, first after {trouble_banner_after:?} s, 5xx requests {trouble_requests:?}; offline banner {offline_banner}; back in t3code {back:?}; \
         repeated answers {}; refused {}",
        network.repeats.lock(),
        network.failed.lock().len(),
    );
    assert_eq!(
        network.gaps(),
        Vec::<String>::new(),
        "requests no recording holds"
    );
    assert_eq!(errors(cx), Vec::<String>::new());
}

// ---------------------------------------------------------------------------------------
// Story 1: the switcher's first day.

/// How many small commits the switcher's team repository has before the big one.
const HISTORY_COMMITS: usize = 40;
/// Files and lines of the big commit (a vendored dependency, say).
const BIG_FILES: usize = 300;
const BIG_LINES: usize = 60;

/// A bare remote with a team's history: [`HISTORY_COMMITS`] small commits, one commit
/// adding [`BIG_FILES`] files (the largest commit), then three more; `notes.txt` holds twelve
/// lines. Returns the remote and the clone that built it (a teammate's working copy).
fn team_remote() -> (TestRepo, TestRepo) {
    let origin = TestRepo::new_bare();
    let teammate = TestRepo::clone_of(&origin);
    teammate.write("notes.txt", "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12\n");
    teammate.git(&["add", "-A"]);
    teammate.git(&["commit", "-qm", "Start the notes"]);
    for index in 0..HISTORY_COMMITS {
        teammate.write(
            &format!("src/m{index}.rs"),
            format!("pub fn m{index}() {{}}\n"),
        );
        teammate.git(&["add", "-A"]);
        teammate.git(&["commit", "-qm", &format!("Add module {index}")]);
    }
    for file in 0..BIG_FILES {
        let text: String = (0..BIG_LINES).fold(String::new(), |mut text, line| {
            let _ = writeln!(text, "pub const V{file}_{line}: u32 = {line};");
            text
        });
        teammate.write(&format!("vendor/dep/f{file}.rs"), &text);
    }
    teammate.git(&["add", "-A"]);
    teammate.git(&["commit", "-qm", "Vendor the parser"]);
    for index in 0..3 {
        teammate.write(&format!("docs/d{index}.md"), "# Notes\n");
        teammate.git(&["add", "-A"]);
        teammate.git(&["commit", "-qm", &format!("Document part {index}")]);
    }
    teammate.git(&["push", "-q", "origin", "HEAD"]);
    (origin, teammate)
}

fn history_screen(
    cx: &mut VisualTestContext,
) -> Option<Entity<lycoris_app::history::HistoryScreen>> {
    shell(cx).read_with(cx, |shell, _| {
        shell
            .screen_view(Screen::History)
            .and_then(|view| view.downcast::<lycoris_app::history::HistoryScreen>().ok())
    })
}

fn history_shown_rows(cx: &mut VisualTestContext) -> usize {
    history_screen(cx).map_or(0, |screen| {
        screen.read_with(cx, lycoris_app::history::HistoryScreen::shown_rows)
    })
}

fn history_detail(cx: &mut VisualTestContext) -> (Option<String>, Option<usize>) {
    history_screen(cx).map_or((None, None), |screen| {
        screen.read_with(cx, |screen, cx| {
            (
                screen.detail_commit(cx).map(|oid| oid.to_string()),
                screen.detail_files(cx).map(|files| files.len()),
            )
        })
    })
}

/// "Day one after switching. I clone the team repository from its URL, look around History
/// for the big vendoring commit everyone talks about, then do my first change: stage only
/// part of it, commit, push, regret it and undo, and get through my first conflict when a
/// teammate touched the same lines."
#[gpui::test]
fn a_switcher_clones_explores_history_commits_pushes_undoes_and_merges_a_conflict(
    cx: &mut TestAppContext,
) {
    let (origin, teammate) = team_remote();
    let (app, cx) = crate::support::TestApp::new(cx);
    identity(&app.dirs.home());
    let mut timings = Timings::default();

    // 1. Ctrl+Shift+O: the clone dialog. Where does the keyboard start, and can a pasted URL
    //    go in without the mouse?
    keys(cx, "ctrl-shift-o");
    let dialog_focus = focus(cx);
    let url = origin.path().to_string_lossy().into_owned();
    let clone = crate::operations::dialog::<lycoris_app::repositories::CloneDialog>(&app, cx)
        .expect("Ctrl+Shift+O opens the clone dialog");
    let before = clone.read_with(cx, |clone, cx| clone.request(cx).map(|r| r.dest));
    type_text(cx, &url);
    let after_url = clone.read_with(cx, |clone, cx| clone.request(cx).map(|r| r.dest));
    assert!(
        dialog_focus.contains("Dialog > TextInput"),
        "{dialog_focus}"
    );
    assert_eq!(before, None, "nothing to clone before the URL");
    let dest = after_url.expect("a pasted URL is enough: the folder follows from it");
    assert!(dest.starts_with(app.dirs.home()), "{}", dest.display());

    // 2. Enter clones and opens it on Changes.
    timings.add(
        "clone, then Changes shown (Enter)",
        until(
            cx,
            |cx| press(cx, "enter"),
            |cx| crate::support::active_model(cx).is_some() && drawn(cx, "changes-empty"),
        ),
    );
    let repo_path = std::fs::canonicalize(&dest).unwrap();
    let git = |args: &[&str]| lycoris_testkit::git_in(&repo_path, args);
    assert_eq!(screen(cx), Screen::Changes);
    assert_eq!(
        git(&["rev-parse", "HEAD"]),
        origin.git(&["rev-parse", "main"])
    );

    // 3. History, by clicking it in the sidebar as anyone new would.
    timings.add(
        "History first rows (sidebar click)",
        until(
            cx,
            |cx| {
                let bounds = cx
                    .debug_bounds("nav-History")
                    .expect("History in the sidebar");
                cx.simulate_click(bounds.center(), Modifiers::none());
            },
            |cx| history_shown_rows(cx) > 0,
        ),
    );
    assert_eq!(screen(cx), Screen::History);
    assert_eq!(history_shown_rows(cx), HISTORY_COMMITS + 5);
    assert!(focus(cx).contains("HistoryList"), "{}", focus(cx));

    // 4. Down to the big commit (fourth from the top): its 300 files show.
    let big = git(&["rev-parse", "HEAD~3"]).trim().to_owned();
    keys(cx, "down down");
    timings.add(
        "largest commit's files (Down)",
        until(
            cx,
            |cx| press(cx, "down"),
            |cx| history_detail(cx) == (Some(big.clone()), Some(BIG_FILES)),
        ),
    );
    assert_eq!(history_detail(cx), (Some(big.clone()), Some(BIG_FILES)));
    // Enter steps into the commit's files, Escape back out to the list.
    keys(cx, "enter");
    assert!(focus(cx).contains("HistoryFiles"), "{}", focus(cx));
    keys(cx, "escape");
    assert!(focus(cx).contains("HistoryList"), "{}", focus(cx));

    // 5. Back on Changes: two edits in my editor, only the first staged.
    keys(cx, "ctrl-1");
    cx.deactivate_window();
    std::fs::write(
        repo_path.join("notes.txt"),
        "1\nmine\n2\n3\n4\n5\n6\n7\n8\n9\n10\n11\ntwelve\n",
    )
    .unwrap();
    cx.update(|window, _| window.activate_window());
    redraw(cx);
    assert!(
        drawn(cx, "changes-row-notes.txt"),
        "the edit shows without F5"
    );
    // In the diff, Space selects the line under the cursor and Enter stages the selection
    // (in the list, Space stages the whole file).
    keys(cx, "enter down down space enter");
    assert_eq!(
        git(&["show", ":notes.txt"]),
        "1\nmine\n2\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12\n",
        "only the selected line is staged"
    );

    // 6. Commit (Ctrl+G, the summary, Ctrl+Enter) and push with the sync button.
    keys(cx, "ctrl-g");
    type_text(cx, "Say who wrote this");
    keys(cx, "ctrl-enter");
    assert_eq!(git(&["log", "-1", "--format=%s"]), "Say who wrote this\n");
    assert_eq!(
        git(&["status", "--porcelain"]),
        " M notes.txt\n",
        "the rest stays"
    );
    let committed = git(&["rev-parse", "HEAD"]);
    click(cx, "sync-button");
    assert_eq!(origin.git(&["rev-parse", "main"]), committed, "pushed");

    // 7. Regret: Ctrl+Z right after the push asks first, "Already pushed";
    //    Enter undoes the commit here (the remote keeps it).
    keys(cx, "ctrl-z");
    assert!(drawn(cx, "confirm-dialog"), "Ctrl+Z asks about the push");
    assert_eq!(git(&["rev-parse", "HEAD"]), committed, "nothing undone yet");
    keys(cx, "enter");
    assert_eq!(
        git(&["rev-parse", "HEAD"]),
        origin.git(&["rev-parse", "main~1"])
    );
    assert_eq!(git(&["status", "--porcelain"]), "MM notes.txt\n");
    assert_eq!(
        origin.git(&["rev-parse", "main"]),
        committed,
        "the remote keeps it"
    );
    let undo_toast = crate::operations::last_toast(cx).map(|toast| toast.title.to_string());
    assert_eq!(undo_toast.as_deref(), Some("Undid the commit"));
    // Ctrl+Shift+Z puts it back: in step with the remote again.
    keys(cx, "ctrl-shift-z");
    assert_eq!(git(&["rev-parse", "HEAD"]), committed);
    assert_eq!(git(&["status", "--porcelain"]), " M notes.txt\n");

    // 8. A teammate changes the last line too and pushes; I commit mine and pull: it asks
    //    how to join them, Merge, the conflict shows; I keep mine and finish the merge.
    teammate.run("git pull -q --ff-only");
    teammate.write(
        "notes.txt",
        "1\nmine\n2\n3\n4\n5\n6\n7\n8\n9\n10\n11\nTWELVE\n",
    );
    teammate.run("git add -A\ngit commit -qm 'Shout the last line'\ngit push -q origin HEAD");
    keys(cx, "ctrl-alt-a ctrl-g");
    type_text(cx, "Spell out twelve");
    keys(cx, "ctrl-enter");
    assert_eq!(git(&["status", "--porcelain"]), "");
    keys(cx, "ctrl-shift-down");
    let asked = drawn(cx, "sync-ask-merge");
    if asked {
        click(cx, "sync-ask-merge");
    }
    let conflicted = git(&["diff", "--name-only", "--diff-filter=U"]);
    assert_eq!(conflicted, "notes.txt\n", "asked first: {asked}");
    assert!(
        crate::operations::banners(cx)
            .iter()
            .any(|banner| banner.title.to_lowercase().contains("conflict")),
        "a banner says there are conflicts: {:?}",
        crate::operations::banners(cx)
            .iter()
            .map(|banner| banner.title.to_string())
            .collect::<Vec<_>>()
    );
    assert!(asked, "a diverged pull asks how to join first");
    assert!(
        focus(cx).contains("Conflicts"),
        "the conflicts take the keys: {}",
        focus(cx)
    );
    assert!(drawn(cx, "conflict-legend"));
    // Alt+1 keeps my side; Ctrl+Enter finishes the merge.
    keys(cx, "alt-1");
    assert_eq!(git(&["diff", "--name-only", "--diff-filter=U"]), "");
    keys(cx, "ctrl-enter");
    assert_eq!(
        std::fs::read_to_string(repo_path.join("notes.txt")).unwrap(),
        "1\nmine\n2\n3\n4\n5\n6\n7\n8\n9\n10\n11\ntwelve\n"
    );
    assert_eq!(
        git(&["rev-list", "--parents", "-1", "HEAD"])
            .split_whitespace()
            .count(),
        3,
        "a merge commit"
    );
    assert_eq!(git(&["status", "--porcelain"]), "");
    keys(cx, "ctrl-shift-up");
    assert_eq!(
        origin.git(&["rev-parse", "main"]),
        git(&["rev-parse", "HEAD"])
    );
    assert_eq!(errors(cx), Vec::<String>::new());
    timings.print("switcher");
}

// ---------------------------------------------------------------------------------------
// Story 3: the keyboard power user.

/// Thirty commits on `main`, a `feature` branch at the tenth from the top, and an edit in
/// the working tree.
fn busy_repo() -> TestRepo {
    let mut script = String::new();
    for index in 0..30 {
        let _ = writeln!(script, "write f{index}.txt {index}\ncommit c{index}");
    }
    let repo = TestRepo::script(&script);
    repo.git(&["branch", "feature", "HEAD~9"]);
    repo.write("f0.txt", "edited\n");
    repo
}

fn history_selected(cx: &mut VisualTestContext) -> Vec<String> {
    history_screen(cx).map_or_else(Vec::new, |screen| {
        screen.read_with(cx, |screen, cx| {
            screen
                .selected_commits(cx)
                .iter()
                .map(ToString::to_string)
                .collect()
        })
    })
}

fn dialog_open(app: &crate::support::TestApp, cx: &mut VisualTestContext) -> bool {
    app.shell.read_with(cx, |shell, _| shell.dialog().is_some())
}

/// "I live on the keyboard. History, a look at the shortcuts with `?`, back to where I was;
/// the palette, the branch switcher, a new branch from a dialog and one I cancel; keys
/// hammered faster than the app draws. After every popover and dialog, the next key must
/// land where I was."
#[gpui::test]
fn a_keyboard_user_hammers_keys_through_sheets_palette_switcher_and_dialogs(
    cx: &mut TestAppContext,
) {
    let (app, cx) = crate::support::TestApp::with(busy_repo(), cx);
    let repo = app.repo();
    let commit = |rev: &str| repo.rev_parse(rev);
    let mut timings = Timings::default();

    // 1. Ctrl+2, three rows down, typed in one burst before the rows are drawn.
    for keystroke in ["ctrl-2", "down", "down", "down"] {
        press(cx, keystroke);
    }
    redraw(cx);
    assert_eq!(history_selected(cx), [commit("HEAD~3")]);
    assert!(focus(cx).contains("HistoryList"), "{}", focus(cx));

    // 2. `?` shows the shortcuts; Esc closes it; the next Down lands in History.
    timings.add(
        "shortcut sheet (?)",
        until(cx, |cx| press(cx, "?"), |cx| dialog_open(&app, cx)),
    );
    let sheet_open = dialog_open(&app, cx);
    keys(cx, "escape");
    assert!(focus(cx).contains("HistoryList"), "{}", focus(cx));
    keys(cx, "down");
    assert!(sheet_open, "? opens the sheet");
    assert!(!dialog_open(&app, cx));
    assert_eq!(
        history_selected(cx),
        [commit("HEAD~4")],
        "focus came back to History"
    );

    // 3. The palette: Esc closes it and the next key lands in History again; Enter on a
    //    command runs it once and gives the keys back.
    timings.add(
        "palette opens (Ctrl+K)",
        until(cx, |cx| press(cx, "ctrl-k"), |cx| drawn(cx, "palette")),
    );
    keys(cx, "escape down");
    assert_eq!(
        history_selected(cx),
        [commit("HEAD~5")],
        "Esc gave the keys back"
    );
    keys(cx, "ctrl-k");
    type_text(cx, "Show changes");
    keys(cx, "enter");
    assert_eq!(screen(cx), Screen::Changes);
    assert!(!focus(cx).contains("Palette"), "{}", focus(cx));

    // 4. `?` while writing a commit message is a question mark.
    keys(cx, "ctrl-g");
    type_text(cx, "why?");
    assert!(!dialog_open(&app, cx), "no sheet while typing");
    // Escape in the summary keeps the keys there.
    keys(cx, "escape");

    // 5. The branch switcher: Ctrl+B, a few letters, Enter checks out `feature`; Esc on a
    //    second opening gives the keys back.
    timings.add(
        "branch switcher opens (Ctrl+B)",
        until(
            cx,
            |cx| press(cx, "ctrl-b"),
            |cx| drawn(cx, "branch-switcher"),
        ),
    );
    type_text(cx, "feat");
    // The edit in the working tree makes it ask first, inside the switcher; Enter again
    // brings the changes along.
    keys(cx, "enter");
    assert!(
        drawn(cx, "branch-switcher"),
        "it asks about the changes first"
    );
    keys(cx, "enter");
    assert!(!drawn(cx, "branch-switcher"));
    assert_eq!(repo.read("f0.txt"), b"edited\n", "the edit came along");
    assert_eq!(repo.git(&["branch", "--show-current"]).trim(), "feature");
    assert!(!focus(cx).contains("BranchSwitcher"), "{}", focus(cx));
    keys(cx, "ctrl-b escape");
    assert!(!drawn(cx, "branch-switcher"));
    assert!(!focus(cx).contains("BranchSwitcher"), "{}", focus(cx));

    // 6. Hammered: twenty-five Downs in one burst in History, then screens flipped four times.
    keys(cx, "ctrl-2 home");
    let burst = vec!["down"; 25].join(" ");
    timings.add(
        "25 Downs in one burst (History)",
        until(cx, |cx| cx.simulate_keystrokes(&burst), |_| true),
    );
    redraw(cx);
    let feature_tip = commit("feature");
    let rows: Vec<String> = repo
        .git(&["rev-list", "feature"])
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(rows[0], feature_tip);
    assert_eq!(
        history_selected(cx),
        [rows[rows.len().min(26) - 1].clone()],
        "each Down moved one row"
    );
    keys(cx, "ctrl-1 ctrl-2 ctrl-1 ctrl-2");
    assert_eq!(screen(cx), Screen::History);
    assert!(focus(cx).contains("HistoryList"), "{}", focus(cx));

    // 7. A new branch from the dialog (Ctrl+Shift+N, name, Enter): created and checked out,
    //    the keys back in History. Then one cancelled with Esc: nothing made.
    keys(cx, "ctrl-shift-n");
    assert!(dialog_open(&app, cx));
    type_text(cx, "topic");
    keys(cx, "enter");
    // The edit in the working tree: the switch asks what to do with it (a second dialog);
    // Enter brings it along.
    assert!(
        crate::operations::dialog::<lycoris_app::branches::SwitchDialog>(&app, cx).is_some(),
        "the switch asks about the changes"
    );
    keys(cx, "enter");
    assert!(!dialog_open(&app, cx));
    assert_eq!(repo.git(&["branch", "--show-current"]).trim(), "topic");
    // The keys are back in History: Up moves its selection (it sat on the last row).
    let before = history_selected(cx);
    keys(cx, "up");
    assert_ne!(
        history_selected(cx),
        before,
        "Up after the dialog moved the selection"
    );
    keys(cx, "ctrl-shift-n");
    type_text(cx, "nope");
    keys(cx, "escape");
    assert!(!dialog_open(&app, cx));
    assert_eq!(repo.git(&["branch", "--list", "nope"]), "");
    assert!(focus(cx).contains("HistoryList"), "{}", focus(cx));
    assert_eq!(errors(cx), Vec::<String>::new());
    timings.print("keyboard");
}

// ---------------------------------------------------------------------------------------
// Story 3b: two instances on one data directory.

/// One instance of the app over `named`'s repositories and the shared data directory
/// `dirs`, GitHub through `network`, signed in.
fn instance<'a>(
    named: &Named,
    dirs: &Dirs,
    network: Arc<Network>,
    cx: &'a mut TestAppContext,
) -> &'a mut VisualTestContext {
    let clock = ManualClock::starting_at(chrono::Utc::now());
    let scheduler: Arc<dyn Transport> = Arc::new(Scheduler::new(network, clock));
    let (home, paths, t3) = (named.home().to_owned(), dirs.paths.clone(), named.t3code());
    cx.update(|cx| {
        let mut services = test_services(Some(paths), Some(&home), cx);
        services.transport = scheduler;
        let id = services.data.add_repo(&t3, chrono::Utc::now()).unwrap();
        services.data.mark_opened(id, chrono::Utc::now()).unwrap();
        lycoris_app::init(services, cx);
    });
    let (_shell, cx) = cx.add_window_view(Shell::new);
    cx.run_until_parked();
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    sign_in(cx);
    cx.run_until_parked();
    cx
}

/// "I keep a second window open on another workspace (a second instance on the same data
/// directory). In the first I mark a review request done; while its Undo is still offered,
/// the second starts. Only the first tells GitHub, once, and the second never shows the
/// thread I put away."
#[gpui::test]
fn two_instances_on_one_data_directory_send_a_held_done_once(
    first: &mut TestAppContext,
    second: &mut TestAppContext,
) {
    let named = Named::new();
    let dirs = Dirs::new();
    let mut settings = Settings::default();
    settings.behaviour.auto_fetch_minutes = 0;
    lycoris_store::save_settings(&dirs.paths, &settings).unwrap();
    // The first instance lists the Inbox. The second starts on the listing the first stored
    // and revalidates it with its ETag: unchanged (304).
    let inbox = |done: bool| {
        let mut exchanges = morning_inbox();
        if !done {
            for exchange in &mut exchanges {
                if exchange["request"]["url"] == NOTIFICATIONS {
                    exchange["request"]["headers"] =
                        json!({ "if-none-match": "W/\"sim-morning\"" });
                    exchange["response"] =
                        json!({ "status": 304, "headers": { "x-poll-interval": "60" } });
                }
            }
        }
        exchanges.push(morning_subjects());
        if done {
            exchanges.push(json!({
                "request": { "method": "DELETE", "url": "https://api.github.com/notifications/threads/900001" },
                "response": { "status": 204 }
            }));
        }
        Network::new(vec![
            recording(&exchanges),
            t3_fixture("inbox"),
            t3_fixture("pulls"),
        ])
    };
    let (network_a, network_b) = (inbox(true), inbox(false));
    let a = instance(&named, &dirs, network_a.clone(), first);
    keys(a, "ctrl-6");
    assert_eq!(inbox_rows(a), ["900001", "900002"]);
    keys(a, "e");
    assert_eq!(inbox_rows(a), ["900002"], "done at once, Undo offered");
    assert_eq!(
        network_a.writes(),
        Vec::<String>::new(),
        "held while Undo is offered"
    );

    // The second instance starts during the hold.
    let b = instance(&named, &dirs, network_b.clone(), second);
    keys(b, "ctrl-6");
    let b_rows_during_hold = inbox_rows(b);

    // The hold ends in the first.
    wait(a, 9);
    wait(b, 12);
    let writes_a = network_a.writes();
    let writes_b = network_b.writes();
    // The second still lists the thread the first holds until its own next poll (by
    // design: only the instance holding a Done hides it).
    assert_eq!(b_rows_during_hold, ["900001", "900002"]);
    assert_eq!(
        writes_a,
        ["DELETE https://api.github.com/notifications/threads/900001"]
    );
    assert_eq!(
        writes_b,
        Vec::<String>::new(),
        "the second never sends the first's Done"
    );
    let listings_b = network_b
        .sent
        .lock()
        .iter()
        .filter(|key| key.contains(NOTIFICATIONS))
        .count();
    assert_eq!(
        listings_b, 1,
        "the second revalidates the stored listing once"
    );
}

// ---------------------------------------------------------------------------------------
// Story 3c: a repository with submodules.

/// "Our app vendors a library as a submodule. I bump it (new commits inside), see that in
/// Changes, commit the bump; a fresh clone of mine has the submodule not checked out, and
/// Discard all there must not touch it."
#[gpui::test]
fn a_repository_with_submodules_shows_bumps_commits_them_and_discards_around_them(
    cx: &mut TestAppContext,
) {
    let library = TestRepo::script("write lib.rs v1\ncommit Library v1");
    let app_repo = TestRepo::script("write main.rs fn main() {}\ncommit App");
    app_repo.git(&[
        "-c",
        "protocol.file.allow=always",
        "submodule",
        "add",
        "-q",
        &library.path().to_string_lossy(),
        "libs/library",
    ]);
    app_repo.git(&["commit", "-qm", "Add the library"]);
    // The bump: a new commit inside the submodule's checkout.
    let inside = app_repo.path().join("libs/library");
    lycoris_testkit::git_in(
        &inside,
        &[
            "-c",
            "user.name=T",
            "-c",
            "user.email=t@e",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "Library v2",
        ],
    );
    let bumped = lycoris_testkit::git_in(&inside, &["rev-parse", "HEAD"]);
    assert_eq!(
        app_repo.git(&["status", "--porcelain"]),
        " M libs/library\n"
    );

    let (app, cx) = crate::support::TestApp::with(app_repo, cx);
    let repo = app.repo();
    assert!(
        drawn(cx, "changes-row-libs/library"),
        "the bumped submodule is listed in Changes"
    );
    // Space stages the bump, Ctrl+G and Ctrl+Enter commit it.
    keys(cx, "ctrl-1 space");
    assert!(
        repo.git(&["diff", "--cached", "--submodule=short"])
            .contains(bumped.trim()),
        "the bump is staged"
    );
    keys(cx, "ctrl-g");
    type_text(cx, "Bump the library");
    keys(cx, "ctrl-enter");
    let committed = repo.git(&["ls-tree", "HEAD", "libs/library"]);
    assert!(committed.contains(bumped.trim()), "the bump is committed");
    assert_eq!(repo.git(&["status", "--porcelain"]), "");
    assert_eq!(errors(cx), Vec::<String>::new());
}

/// The clone with the submodule not checked out: Discard all restores the edited file and
/// leaves the submodule's empty folder alone.
#[gpui::test]
fn discard_all_beside_a_submodule_that_is_not_checked_out_keeps_it(cx: &mut TestAppContext) {
    let library = TestRepo::script("write lib.rs v1\ncommit Library v1");
    let upstream = TestRepo::script("write main.rs fn main() {}\ncommit App");
    upstream.git(&[
        "-c",
        "protocol.file.allow=always",
        "submodule",
        "add",
        "-q",
        &library.path().to_string_lossy(),
        "libs/library",
    ]);
    upstream.git(&["commit", "-qm", "Add the library"]);
    let clone = TestRepo::clone_of(&upstream);
    assert!(
        clone.path().join("libs/library").is_dir(),
        "the empty mount folder"
    );
    clone.write("main.rs", "fn main() { todo() }\n");

    let (app, cx) = crate::support::TestApp::with(clone, cx);
    let repo = app.repo();
    keys(cx, "ctrl-shift-backspace");
    let asked = dialog_open(&app, cx);
    if asked {
        keys(cx, "enter");
    }
    let status = repo.git(&["status", "--porcelain"]);
    let mount = repo.path().join("libs/library").is_dir();
    assert!(!asked, "Discard all is undoable, so it does not ask");
    assert_eq!(status, "");
    assert!(mount, "the submodule's folder stays");
    assert_eq!(errors(cx), Vec::<String>::new());
}

// ---------------------------------------------------------------------------------------
// The bugs the stories stepped around, one test each, ignored until fixed.

/// #1: Ctrl+Z on a commit that is already on the remote warns that undoing it will need a
/// force push ("Already pushed; undoing will require a force push").
#[gpui::test]
fn undoing_a_pushed_commit_warns_that_it_needs_a_force_push(cx: &mut TestAppContext) {
    let origin = TestRepo::new_bare();
    let clone = TestRepo::clone_of(&origin);
    clone.write("a.txt", "one\n");
    clone.run("git add -A\ngit commit -qm First\ngit push -q origin HEAD");
    clone.write("a.txt", "two\n");
    let first = clone.rev_parse("HEAD");
    let (app, cx) = crate::support::TestApp::with(clone, cx);
    keys(cx, "ctrl-1 space ctrl-g");
    type_text(cx, "Second");
    keys(cx, "ctrl-enter ctrl-shift-up");
    let pushed = app.repo().rev_parse("HEAD");
    assert_eq!(origin.rev_parse("main"), pushed, "pushed");

    keys(cx, "ctrl-z");
    let said: Vec<String> = all_notices(cx)
        .iter()
        .map(|notice| {
            format!(
                "{} {}",
                notice.title,
                notice.detail.clone().unwrap_or_default()
            )
        })
        .collect();
    let asked = dialog_open(&app, cx);
    assert!(
        asked
            || said
                .iter()
                .any(|text| text.to_lowercase().contains("pushed")),
        "no word about the push: {said:?}"
    );
    assert!(asked, "it asks before undoing");
    assert!(drawn(cx, "confirm-dialog"));
    assert_eq!(
        app.repo().rev_parse("HEAD"),
        pushed,
        "nothing undone before the answer"
    );
    // Enter is "Undo locally".
    keys(cx, "enter");
    assert!(!dialog_open(&app, cx));
    assert_eq!(app.repo().rev_parse("HEAD"), first);
    assert_eq!(origin.rev_parse("main"), pushed, "the remote keeps it");
}

/// #2: Ctrl+P opens a pasted issue link and a pasted Actions run link, as it opens pull
/// request links.
#[gpui::test]
fn go_to_anything_opens_pasted_issue_and_run_links(cx: &mut TestAppContext) {
    let named = Named::new();
    let (_dirs, cx) = maintainer_app(&named, maintainer_network(Story::default()), cx);
    keys(cx, "ctrl-p");
    cx.simulate_input("https://github.com/pingdotgg/t3code/issues/7338");
    keys(cx, "enter");
    assert_eq!(screen(cx), Screen::Issues);
    assert_eq!(issue_detail(cx), Some((7338, true)));

    keys(cx, "ctrl-p");
    cx.simulate_input(&format!(
        "https://github.com/pingdotgg/t3code/actions/runs/{}/job/{}",
        FAILED_RUN.0, FAILED_RUN.1
    ));
    keys(cx, "enter");
    assert_eq!(screen(cx), Screen::Actions);
    assert_eq!(run_log(cx).map(|(run, _, _)| run), Some(FAILED_RUN.0));
}

/// #3: Escape in a pull request opened from the Inbox goes back to the Inbox.
#[gpui::test]
fn escape_from_a_pull_request_opened_in_the_inbox_returns_to_the_inbox(cx: &mut TestAppContext) {
    let named = Named::new();
    let story = Story {
        inbox: true,
        opens: &["900001"],
        issue_form: false,
    };
    let (_dirs, cx) = maintainer_app(&named, maintainer_network(story), cx);
    keys(cx, "ctrl-6");
    assert_eq!(inbox_rows(cx), ["900001", "900002"]);
    keys(cx, "enter");
    assert_eq!(pull_detail(cx).map(|(number, _, _)| number), Some(7152));
    keys(cx, "escape");
    assert_eq!(screen(cx), Screen::Inbox);
}

/// #4: Escape on the new-issue form goes back to the issue that was open under it.
#[gpui::test]
fn escape_on_the_new_issue_form_keeps_the_issue_that_was_open(cx: &mut TestAppContext) {
    let named = Named::new();
    let story = Story {
        issue_form: true,
        ..Story::default()
    };
    let (_dirs, cx) = maintainer_app(&named, maintainer_network(story), cx);
    open_issue_7338(cx);
    keys(cx, "ctrl-i");
    keys(cx, "escape");
    assert_eq!(screen(cx), Screen::Issues);
    assert_eq!(issue_detail(cx), Some((7338, true)));
}

/// #5: switching to another repository and back returns to the screen and item that were
/// open.
#[gpui::test]
fn a_repository_round_trip_returns_to_the_open_issue(cx: &mut TestAppContext) {
    let named = Named::new();
    let (_dirs, cx) = maintainer_app(&named, maintainer_network(Story::default()), cx);
    open_issue_7338(cx);
    keys(cx, "ctrl-t");
    type_text(cx, "notes");
    keys(cx, "enter");
    assert_eq!(active_name(cx).as_deref(), Some("notes"));
    keys(cx, "ctrl-t");
    type_text(cx, "t3code");
    keys(cx, "enter");
    assert_eq!(active_name(cx).as_deref(), Some("t3code"));
    assert_eq!(
        (screen(cx), issue_detail(cx)),
        (Screen::Issues, Some((7338, true)))
    );
}

/// Opens issue #7338 as the Inbox does.
fn open_issue_7338(cx: &mut VisualTestContext) {
    cx.update(|window, cx| {
        window.dispatch_action(
            Box::new(lycoris_app::issues::OpenIssue {
                repo: t3code(),
                number: 7338,
            }),
            cx,
        );
    });
    redraw(cx);
    assert_eq!(issue_detail(cx), Some((7338, true)));
}

/// #6: Downs typed right after Ctrl+2, before History has drawn its rows, still move the
/// selection.
#[gpui::test]
fn downs_typed_right_after_ctrl_2_move_the_selection(cx: &mut TestAppContext) {
    let (app, cx) = crate::support::TestApp::with(busy_repo(), cx);
    for keystroke in ["ctrl-2", "down", "down", "down"] {
        press(cx, keystroke);
    }
    redraw(cx);
    assert_eq!(history_selected(cx), [app.repo().rev_parse("HEAD~3")]);
}

/// #7: the shortcut sheet fits the smallest window the app allows (800 × 500, which a
/// 1366 × 768 laptop at 150 % is close to).
#[gpui::test]
fn the_shortcut_sheet_fits_the_smallest_window(cx: &mut TestAppContext) {
    let (_app, cx) = crate::support::TestApp::with(busy_repo(), cx);
    cx.simulate_resize(lycoris_theme::metrics::WINDOW_MIN_SIZE);
    redraw(cx);
    keys(cx, "?");
    let list = cx
        .debug_bounds("shortcuts-list")
        .expect("the sheet's list is drawn");
    assert!(
        list.bottom() <= lycoris_theme::metrics::WINDOW_MIN_SIZE.height,
        "the list ends at {:?}, below the window",
        list.bottom()
    );
}

// ---------------------------------------------------------------------------------------
// Where #7152's work runs (perceived speed). The maintainer story settles about 3.8 s after
// #7152's conversation appears; the test executor runs background tasks inline, so that
// number cannot tell UI-thread work from background work. This measurement drives the test
// scheduler one task at a time, running every queued background task before the next
// foreground one, and times each foreground task (an update and, the window being dirty,
// its frame) apart from the background ones. The text system is the real one over the
// bundled fonts, so layout and shaping cost what they cost in the app.

/// Opening #7152 (141 bot review threads) applies its parsed bodies in a few updates, not in
/// one update (and, in this test window, one redraw) per body: with the parses done in the
/// background before the UI thread wakes, as many cores allow, the timeline notifies a
/// handful of times while every row comes in.
#[gpui::test]
fn a_bot_heavy_pull_request_applies_its_parsed_bodies_in_a_few_updates(cx: &mut TestAppContext) {
    let named = Named::new();
    let story = Story {
        inbox: true,
        opens: &["900001"],
        issue_form: false,
    };
    let (_dirs, cx) = maintainer_app(&named, maintainer_network(story), cx);
    keys(cx, "ctrl-6");
    assert_eq!(inbox_rows(cx), ["900001", "900002"]);
    press(cx, "enter");
    while pull_detail(cx).is_none() && cx.executor().tick() {}
    assert_eq!(
        pull_detail(cx),
        Some((7152, false, DetailTab::Conversation)),
        "the detail is open and its conversation not read yet"
    );
    let timeline = pulls_screen(cx)
        .and_then(|screen| screen.read_with(cx, |screen, _| screen.detail().cloned()))
        .map(|detail| detail.read_with(cx, |detail, _| detail.timeline().clone()))
        .expect("the detail");
    let notified = std::rc::Rc::new(std::cell::Cell::new(0_usize));
    let _counting = cx.update({
        let notified = notified.clone();
        move |_, cx| cx.observe(&timeline, move |_, _| notified.set(notified.get() + 1))
    });
    // Background work first, as worker threads finish it while the UI thread is busy.
    let scheduler = cx.dispatcher.scheduler().clone();
    loop {
        if scheduler.pending_task_counts().1 > 0 {
            scheduler.tick_background_only();
        } else if !scheduler.tick() {
            break;
        }
    }
    let shown = pulls_screen(cx)
        .and_then(|screen| screen.read_with(cx, |screen, _| screen.detail().cloned()))
        .map(|detail| {
            detail.read_with(cx, |detail, cx| {
                detail.timeline().read(cx).shown_row_count()
            })
        });
    assert!(
        shown.is_some_and(|rows| rows > 141),
        "every row shows: {shown:?}"
    );
    assert!(
        notified.get() <= 12,
        "the timeline notified {} times",
        notified.get()
    );
}

/// Foreground (UI thread) and background time of everything opening #7152 from the Inbox
/// starts, with the slowest foreground tasks; prints a table and asserts only that the pull
/// request opened.
#[test]
#[ignore = "measurement: where #7152's work after its conversation runs; prints a table"]
fn where_the_work_of_opening_7152_runs() {
    let dispatcher = gpui::TestDispatcher::new(0);
    let text_system = Arc::new(gpui_wgpu::CosmicTextSystem::new_without_system_fonts(
        lycoris_assets::UI_FONT_FAMILY,
    ));
    let mut app_cx = TestAppContext::build_with_text_system(dispatcher.clone(), None, text_system);
    let named = Named::new();
    let story = Story {
        inbox: true,
        opens: &["900001"],
        issue_form: false,
    };
    let (_dirs, cx) = maintainer_app(&named, maintainer_network(story), &mut app_cx);
    cx.simulate_resize(gpui::size(gpui::px(1440.), gpui::px(900.)));
    keys(cx, "ctrl-6");
    assert_eq!(inbox_rows(cx), ["900001", "900002"]);

    let scheduler = dispatcher.scheduler().clone();
    let started = Instant::now();
    press(cx, "enter");
    let (mut background, mut foreground) = (Duration::ZERO, Vec::new());
    let mut warm = Vec::new();
    let mut conversation_at = None;
    loop {
        let (queued_foreground, queued_background) = scheduler.pending_task_counts();
        let at = started.elapsed();
        if queued_background > 0 {
            scheduler.tick_background_only();
            background += started.elapsed().saturating_sub(at);
            continue;
        }
        if !scheduler.tick() {
            break;
        }
        let took = started.elapsed().saturating_sub(at);
        if queued_foreground > 0 {
            foreground.push((at, took));
            if took > Duration::from_millis(8) {
                // The same frame again, its text now laid out: what of the task was the
                // first layout of new rows rather than the update itself.
                let again = Instant::now();
                cx.update(|window, _| window.refresh());
                warm.push((at, again.elapsed()));
            }
        }
        if conversation_at.is_none() && pull_detail(cx).is_some_and(|(_, loaded, _)| loaded) {
            conversation_at = Some(started.elapsed());
        }
    }
    let settled = started.elapsed();
    assert_eq!(pull_detail(cx), Some((7152, true, DetailTab::Conversation)));
    // One frame of the settled conversation: in the app a frame is drawn once per vsync,
    // while the test window draws after every update that notified, so a foreground task
    // here costs its updates plus one frame per notify.
    let mut frames: Vec<Duration> = (0..5)
        .map(|_| {
            let at = Instant::now();
            cx.update(|window, _| window.refresh());
            at.elapsed()
        })
        .collect();
    frames.sort();
    let frame = frames[frames.len() / 2];
    // Scrolling down the conversation a screen at a time: each step lays out rows drawn for
    // the first time (the scroll handler notifies, so the step is one update and its frame).
    let scrolls: Vec<Duration> = (0..8)
        .map(|_| {
            let at = Instant::now();
            cx.simulate_event(gpui::ScrollEvent {
                position: gpui::point(gpui::px(900.), gpui::px(500.)),
                delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), gpui::px(-700.))),
                ..Default::default()
            });
            at.elapsed()
        })
        .collect();

    let conversation_at = conversation_at.unwrap_or(settled);
    let after: Vec<_> = foreground
        .iter()
        .filter(|(at, _)| *at >= conversation_at)
        .collect();
    let sum = |tasks: &[&(Duration, Duration)]| tasks.iter().map(|(_, took)| *took).sum();
    let over = |tasks: &[&(Duration, Duration)]| {
        tasks
            .iter()
            .filter(|(_, took)| *took > Duration::from_millis(8))
            .count()
    };
    let all: Vec<_> = foreground.iter().collect();
    let mut slowest = all.clone();
    slowest.sort_by_key(|(_, took)| std::cmp::Reverse(*took));
    let ms = |duration: Duration| duration.as_secs_f64() * 1_000.0;
    let mut table = format!(
        "\n[#7152 from the Inbox] ({} build, real text system, 1440x900)\n\
         conversation in {:.1} ms, settled {:.1} ms\n\
         foreground: {} tasks, {:.1} ms in all, {:.1} ms after the conversation ({} tasks), \
         {} tasks over 8 ms ({} after the conversation)\n\
         background: {:.1} ms\n\
         one frame of the settled conversation (median of 5): {:.1} ms\n\
         slowest foreground tasks (start ms, took ms):\n",
        if cfg!(debug_assertions) {
            "debug"
        } else {
            "optimised"
        },
        ms(conversation_at),
        ms(settled),
        all.len(),
        ms(sum(&all)),
        ms(sum(&after)),
        after.len(),
        over(&all),
        over(&after),
        ms(background),
        ms(frame),
    );
    for (at, took) in slowest.iter().take(12) {
        let again = warm
            .iter()
            .find(|(warm_at, _)| warm_at == at)
            .map_or_else(String::new, |(_, again)| {
                format!(" (the same frame again: {:.1})", ms(*again))
            });
        writeln!(table, "  {:>9.1} {:>8.1}{again}", ms(*at), ms(*took)).unwrap();
    }
    let scrolled: Vec<String> = scrolls
        .iter()
        .map(|step| format!("{:.1}", ms(*step)))
        .collect();
    writeln!(
        table,
        "scrolling 700 px at a time, each step (update + frame) ms: {}",
        scrolled.join(", ")
    )
    .unwrap();
    println!("{table}");
    cx.quit();
}

// ---------------------------------------------------------------------------------------
// Story 3d: odd displays. A module named `screens` so nextest runs these renders in its `gpu`
// group, one at a time.

mod screens {
    use gpui::{Context, Window};
    use lycoris_app::{Screen, Shell};
    use lycoris_store::ThemeSetting;

    use crate::screens::{assert_sheet_corners, at_scale, can_render, render_app_sized, save};

    type Setup = fn(&mut Shell, &mut Window, &mut Context<'_, Shell>);

    /// What the person has open: a screen, or a popover over History. The shortcut sheet is a
    /// dialog whose scrim covers the sheet's corners, so it skips that check (its fit is
    /// `the_shortcut_sheet_fits_the_smallest_window`).
    const SCENES: [(&str, Setup); 5] = [
        ("changes", |_, _, _| {}),
        ("history", |shell, window, cx| {
            shell.navigate(Screen::History, window, cx);
        }),
        ("palette", |shell, window, cx| {
            shell.navigate(Screen::History, window, cx);
            shell.toggle_palette(window, cx);
        }),
        ("shortcuts", |shell, window, cx| {
            shell.navigate(Screen::History, window, cx);
            window.dispatch_action(Box::new(lycoris_app::shortcuts::Show), cx);
        }),
        ("branch-switcher", |shell, window, cx| {
            shell.navigate(Screen::History, window, cx);
            window.dispatch_action(Box::new(lycoris_app::branches::Switch), cx);
        }),
    ];

    /// Renders every scene at the smallest window at display `scale`, in both themes, saved as
    /// `g-sim-v02-<scene>-<scale>-<theme>`, with round sheet corners in each.
    fn at_smallest_window(scale: f32) {
        if !can_render() {
            return;
        }
        let repo = super::busy_repo();
        // `WINDOW_MIN_SIZE`, the smallest window the app allows.
        let size = (800, 500);
        for (scene, setup) in SCENES {
            for (theme_name, theme) in
                [("dark", ThemeSetting::Dark), ("light", ThemeSetting::Light)]
            {
                let file = format!("g-sim-v02-{scene}-{scale}-{theme_name}");
                // The corner check reads the scale, so it runs inside `at_scale` too.
                at_scale(scale, || {
                    let (image, colors) = render_app_sized(theme, Some(&repo), &[], size, setup);
                    save(&file, &image);
                    if scene != "shortcuts" {
                        assert_sheet_corners(&file, &image, &colors);
                    }
                });
            }
        }
    }

    #[test]
    fn the_smallest_window_at_display_scale_1_25() {
        at_smallest_window(1.25);
    }

    #[test]
    fn the_smallest_window_at_display_scale_1_5() {
        at_smallest_window(1.5);
    }

    #[test]
    fn the_smallest_window_at_display_scale_2() {
        at_smallest_window(2.0);
    }
}
