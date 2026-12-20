//! The T3 Code repository's GitHub side, recorded once and replayed through the real app: the
//! pull request list, ten pull requests chosen for their extremes (hundreds of commits and
//! review threads, bot reviews, long discussions, a hundred thousand changed lines), issues,
//! Actions with a large failed job log, and the Inbox.
//!
//! - **Sessions** ([`sessions`]): each is a script of steps through the screens (open the
//!   list, switch tabs, open a pull request and its tabs, open a run's log) with screenshot
//!   points. One fixture per session lives in `tests/fixtures/t3code/<session>.json.gz`.
//! - **Fixtures** ([`fixture_text`]): gzip-compressed JSON, about a tenth of the plain size
//!   (`zcat` shows one). Every reader of `tests/fixtures/t3code/` goes through
//!   [`fixture_text`], which fails on a damaged file instead of replaying part of it.
//! - **Replay** (`replay_*`, part of the normal suite): every session runs against its
//!   fixture behind the real [`Scheduler`] on a manual clock. A request the fixture does not
//!   hold, an exchange left unused, an error notice, an error state on a detail, or a panic
//!   fails it.
//! - **Recording** (`record_t3code_fixtures`, opt-in with `LYCORIS_RECORD_T3CODE=1`): the same
//!   sessions with the app's requests answered by `gh api`, the GitHub CLI signed in as the
//!   person recording, so this code never holds a token. It only reads: a write, a GraphQL
//!   mutation or a request to another host is refused before it leaves, and the run stops
//!   past [`REQUEST_CAP`] requests. The recorder keeps what is public about the repository
//!   and scrubs what is about the recorder: their login becomes `monalisa`, `GET /user`
//!   becomes a minimal profile with the fixed scopes [`SCRUBBED_SCOPES`], organisation
//!   memberships become empty, and notifications of other repositories are dropped. Response
//!   headers are an allow-list ([`KEPT_HEADERS`]) without the token's scopes or its
//!   single-sign-on state. Job logs over [`LOG_CAP`] keep their head and tail. Commit
//!   authors' and committers' own email addresses become `<name>@example.com` everywhere in
//!   the fixture ([`scrub_emails`]); GitHub's noreply addresses stay.
//! - **Survey** (`survey_*`, opt-in): the sessions' screenshot points, and the local screens
//!   over a mirror of the clone (`LYCORIS_BENCH_REPO`, see `bench_t3code`), rendered at the
//!   minimum window, 1280, 1920 and 2560 wide in both themes into `LYCORIS_SCREENS_DIR`
//!   (`cargo xtask bench-t3code --survey` uses `.qa/t3code/`).
//!
//! The local repository of the GitHub sessions is a small deterministic fixture whose
//! `origin` names the T3 Code repository, so its commit ids, and with them every request, are
//! the same on every run.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use gpui::http_client::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use gpui::{
    App, AppContext as _, HeadlessAppContext, TestAppContext, VisualTestContext, Window, px, size,
};
use lycoris_app::actions_screen::OpenRun;
use lycoris_app::history::{HistoryScreen, Scope};
use lycoris_app::issues::{IssueDetailView, IssuesScreen, OpenIssue};
use lycoris_app::pull_request_list::{DetailTab, NextTab, PullRequestsScreen};
use lycoris_app::pull_requests::OpenPullRequest;
use lycoris_app::{AppState, ForceClientDecorations, Screen, Shell};
use lycoris_git::RemoteRepo;
use lycoris_github::{
    Host, ManualClock, ReplayTransport, Request, Response, Scheduler, Secret, Transport,
    TransportError,
};
use lycoris_state::Severity;
use lycoris_store::{Paths, Settings, ThemeSetting};
use lycoris_testkit::TestRepo;
use parking_lot::Mutex;
use serde_json::{Value, json};

use crate::repositories::{TOKEN, identity, sign_in};
use crate::support::{Dirs, TestApp, test_services};

const OWNER: &str = "pingdotgg";
const NAME: &str = "t3code";
const ORIGIN: &str = "https://github.com/pingdotgg/t3code.git";

/// The recorder stops sending past this many requests in one run (the budget for a
/// recording is 1,500, the rest kept for choosing the items by hand).
const REQUEST_CAP: usize = 1_200;

/// Job logs longer than this keep their first fifth and last four fifths of it.
const LOG_CAP: usize = 1_500_000;

/// The login every fixture uses for the person who recorded it.
const SCRUBBED_LOGIN: &str = "monalisa";

/// The `x-oauth-scopes` of every fixture's `GET /user`, in place of the recorder's token
/// scopes: exactly the scopes the app asks for ([`lycoris_state::NEEDED_SCOPES`]), so
/// the replayed account is a classic token lacking nothing, as when it was recorded. Without
/// the header the app would take it for a fine-grained token and skip the Inbox.
const SCRUBBED_SCOPES: &str = "repo, read:org, workflow";

/// The pull requests: (number, why it is here).
const PULLS: [(u64, &str); 10] = [
    (
        2829,
        "merged; 823 commits, 932 review threads, 283 reviews, +380k/-204k lines",
    ),
    (
        31032,
        "closed; 206 comments and 297 reviews: the longest discussion",
    ),
    (28845, "open; 1,137 commits over 970 files"),
    (
        49141,
        "open; +265k/-105k lines over 1,178 files, no reviews",
    ),
    (
        7152,
        "merged; an 8-file change with 141 review threads (bot reviews)",
    ),
    (47948, "open; 71 reviews and 53 threads, active"),
    (49155, "open; small, two bot reviews"),
    (41982, "open; tiny diff with 23 comments"),
    (3993, "closed draft with 174 reviews"),
    (49106, "merged; review threads with suggestions"),
];

/// The issues: (number, why it is here).
const ISSUES: [(u64, &str); 5] = [
    (7338, "closed as completed; 81 comments, labels"),
    (14871, "closed; 62 comments, a long announcement body"),
    (41973, "open; 55 comments"),
    (49142, "open; no comments"),
    (44592, "closed as not planned"),
];

/// A failed CI run on `main` and its failed job (`Build and Typecheck`, a 0.9 MB log of
/// about 7,500 lines with colour escapes).
const RUN: (u64, u64) = (47_460_762_792, 145_485_508_024);

fn t3code() -> RemoteRepo {
    RemoteRepo {
        host: "github.com".to_owned(),
        owner: OWNER.to_owned(),
        name: NAME.to_owned(),
    }
}

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/t3code")
}

/// Where fixture `stem` lives: `tests/fixtures/t3code/<stem>.json.gz`.
fn fixture_path(stem: &str) -> PathBuf {
    fixtures_dir().join(format!("{stem}.json.gz"))
}

/// The JSON text of fixture `stem` (a session such as `pull-31032`, or `media-items`), or
/// `None` before it was recorded. Panics on a damaged file: the gzip checksum covers every
/// byte, so a fixture never replays partly.
pub(crate) fn fixture_text(stem: &str) -> Option<String> {
    use std::io::Read as _;
    let file = match std::fs::File::open(fixture_path(stem)) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(error) => panic!("{stem}: {error}"),
    };
    let mut text = String::new();
    flate2::read::GzDecoder::new(file)
        .read_to_string(&mut text)
        .unwrap_or_else(|error| panic!("{stem}: a damaged fixture: {error}"));
    Some(text)
}

/// Writes `text` as fixture `stem`, its email addresses scrubbed ([`scrub_emails`]),
/// gzip-compressed at the best level (the header carries no time stamp, so the same text gives
/// the same bytes). The file is written beside the fixture and renamed over it, so a replay
/// running meanwhile reads the old fixture or the new one, never half of one.
fn write_fixture(stem: &str, text: &str) {
    use std::io::Write as _;
    let text = scrub_emails(text);
    std::fs::create_dir_all(fixtures_dir()).unwrap();
    let path = fixture_path(stem);
    let partial = path.with_extension("gz.partial");
    let file = std::fs::File::create(&partial).unwrap();
    let mut encoder = flate2::write::GzEncoder::new(file, flate2::Compression::best());
    encoder.write_all(text.as_bytes()).unwrap();
    encoder.finish().unwrap();
    std::fs::rename(&partial, &path).unwrap();
}

/// Mail domains whose addresses a fixture keeps: GitHub's noreply addresses
/// (`<id>+<login>@users.noreply.github.com`, `noreply@github.com`) and the reserved example
/// domain the scrubbed ones use. A service's `noreply@` address on any domain stays too.
const KEPT_EMAIL_DOMAINS: [&str; 3] = ["users.noreply.github.com", "github.com", "example.com"];

/// `text` (a fixture's JSON) with every commit author's or committer's own email address
/// replaced by `<name>@example.com`, `<name>` their name in lower case with each run of other
/// characters as one `-` (`Ada Lovelace <ada@home.example>` becomes
/// `ada-lovelace@example.com`). An address counts when an object holds it as `email` beside a
/// `name` (a git signature in REST and GraphQL responses), and is then replaced everywhere in
/// the text, so `Co-authored-by:` trailers in commit messages lose it too. Addresses on
/// [`KEPT_EMAIL_DOMAINS`] stay. Text that is not JSON is returned unchanged.
fn scrub_emails(text: &str) -> String {
    fn collect(value: &Value, found: &mut std::collections::BTreeMap<String, String>) {
        match value {
            Value::Object(object) => {
                if let (Some(name), Some(email)) = (
                    object.get("name").and_then(Value::as_str),
                    object.get("email").and_then(Value::as_str),
                ) && let Some((local, domain)) = email.rsplit_once('@')
                    && !local.eq_ignore_ascii_case("noreply")
                    && !KEPT_EMAIL_DOMAINS.contains(&domain.to_ascii_lowercase().as_str())
                {
                    found
                        .entry(email.to_owned())
                        .or_insert_with(|| format!("{}@example.com", slug(name)));
                }
                object.values().for_each(|value| collect(value, found));
            }
            Value::Array(values) => values.iter().for_each(|value| collect(value, found)),
            _ => {}
        }
    }
    fn slug(name: &str) -> String {
        let lower = name.to_lowercase();
        let words: Vec<&str> = lower
            .split(|c: char| !c.is_alphanumeric())
            .filter(|word| !word.is_empty())
            .collect();
        if words.is_empty() {
            "author".to_owned()
        } else {
            words.join("-")
        }
    }
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return text.to_owned();
    };
    let mut found = std::collections::BTreeMap::new();
    collect(&value, &mut found);
    // Longest first, so an address inside a longer one is never half replaced.
    let mut found: Vec<(String, String)> = found.into_iter().collect();
    found.sort_by_key(|(email, _)| std::cmp::Reverse(email.len()));
    found
        .iter()
        .fold(text.to_owned(), |text, (email, scrubbed)| {
            text.replace(email.as_str(), scrubbed)
        })
}

/// The scrub replaces a signature's own address in the signature and in commit message text,
/// keeps GitHub's noreply addresses, and leaves other text alone.
#[test]
fn scrub_emails_replaces_signature_addresses_everywhere() {
    let text = json!({
        "commit": {
            "message": "Fix it\n\nCo-authored-by: Ada Lovelace <ada@home.example>",
            "author": { "name": "Ada Lovelace", "email": "ada@home.example" },
            "committer": { "name": "GitHub", "email": "noreply@github.com" }
        },
        "other": { "name": "Grace", "email": "1+grace@users.noreply.github.com" },
        "bot": { "name": "A bot", "email": "noreply@bot.example" },
        "body": "mail me@elsewhere.example"
    })
    .to_string();
    let scrubbed: Value = serde_json::from_str(&scrub_emails(&text)).unwrap();
    assert_eq!(
        scrubbed,
        json!({
            "commit": {
                "message": "Fix it\n\nCo-authored-by: Ada Lovelace <ada-lovelace@example.com>",
                "author": { "name": "Ada Lovelace", "email": "ada-lovelace@example.com" },
                "committer": { "name": "GitHub", "email": "noreply@github.com" }
            },
            "other": { "name": "Grace", "email": "1+grace@users.noreply.github.com" },
            "bot": { "name": "A bot", "email": "noreply@bot.example" },
            "body": "mail me@elsewhere.example"
        })
    );
    assert_eq!(
        scrub_emails("not json ada@home.example"),
        "not json ada@home.example"
    );
}

/// Every recorded T3 Code fixture is already scrubbed: recording it again could not change a
/// single email address in it.
#[test]
fn t3code_fixtures_hold_no_personal_email_addresses() {
    let mut checked = 0;
    for entry in std::fs::read_dir(fixtures_dir()).unwrap() {
        let path = entry.unwrap().path();
        let Some(stem) = path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_suffix(".json.gz"))
        else {
            continue;
        };
        let text = fixture_text(stem).unwrap();
        assert!(
            scrub_emails(&text) == text,
            "{stem} holds a personal email address"
        );
        checked += 1;
    }
    assert!(checked >= 20, "only {checked} fixtures found");
}

/// The local repository of the GitHub sessions: deterministic, `origin` the T3 Code
/// repository.
fn local_repo() -> TestRepo {
    let repo = TestRepo::script("write README.md hello\ncommit Initial commit");
    repo.git(&["remote", "add", "origin", ORIGIN]);
    repo
}

// ---------------------------------------------------------------------------------------
// Sessions

/// Something a [`Step::Do`] does to the app.
type StepFn = Box<dyn Fn(&mut Window, &mut App)>;

/// One step of a session: something to do in the app, or a screenshot point.
enum Step {
    Do(StepFn),
    Shot(String),
}

/// A script through the screens and the fixture that answers it.
struct Session {
    name: String,
    description: String,
    steps: Vec<Step>,
    /// Whether the survey renders this session at every size and theme (otherwise only at
    /// 1280 in the dark theme).
    every_size: bool,
}

fn go(screen: Screen) -> Step {
    Step::Do(Box::new(move |window, cx| {
        if let Some(shell) = AppState::global(cx).shell() {
            shell.update(cx, |shell, cx| shell.navigate(screen, window, cx));
        }
    }))
}

fn dispatch(action: impl gpui::Action + Clone) -> Step {
    Step::Do(Box::new(move |window, cx| {
        window.dispatch_action(action.boxed_clone(), cx);
    }))
}

fn pull_tab(tab: DetailTab) -> Step {
    Step::Do(Box::new(move |window, cx| {
        let detail = AppState::global(cx)
            .shell()
            .and_then(|shell| shell.read(cx).screen_view(Screen::PullRequests))
            .and_then(|view| view.downcast::<PullRequestsScreen>().ok())
            .and_then(|screen| screen.read(cx).detail().cloned());
        if let Some(detail) = detail {
            detail.update(cx, |detail, cx| detail.show_tab(tab, window, cx));
        }
    }))
}

fn shot(name: impl Into<String>) -> Step {
    Step::Shot(name.into())
}

/// Every session, in recording order.
fn sessions() -> Vec<Session> {
    let mut all = vec![Session {
        name: "pulls".to_owned(),
        description: "The Pull requests screen: Open, Needs my review, Mine and Closed tabs"
            .to_owned(),
        steps: vec![
            go(Screen::PullRequests),
            shot("pr-list-open"),
            dispatch(NextTab),
            dispatch(NextTab),
            dispatch(NextTab),
            shot("pr-list-closed"),
        ],
        every_size: true,
    }];
    for (index, (number, why)) in PULLS.into_iter().enumerate() {
        all.push(Session {
            name: format!("pull-{number}"),
            description: format!("Pull request #{number} ({why}): conversation, commits, checks"),
            steps: vec![
                dispatch(OpenPullRequest {
                    repo: t3code(),
                    number,
                }),
                shot(format!("pr-{number}-conversation")),
                pull_tab(DetailTab::Commits),
                shot(format!("pr-{number}-commits")),
                pull_tab(DetailTab::Checks),
                shot(format!("pr-{number}-checks")),
            ],
            every_size: index == 1,
        });
    }
    all.push(Session {
        name: "issues".to_owned(),
        description: "The Issues screen, Open tab".to_owned(),
        steps: vec![go(Screen::Issues), shot("issues-open")],
        every_size: true,
    });
    for (index, (number, why)) in ISSUES.into_iter().enumerate() {
        all.push(Session {
            name: format!("issue-{number}"),
            description: format!("Issue #{number} ({why})"),
            steps: vec![
                dispatch(OpenIssue {
                    repo: t3code(),
                    number,
                }),
                shot(format!("issue-{number}")),
            ],
            every_size: index == 0,
        });
    }
    all.push(Session {
        name: "actions".to_owned(),
        description: format!(
            "The Actions screen, then run {} and the log of its failed job {}",
            RUN.0, RUN.1
        ),
        steps: vec![
            go(Screen::Actions),
            shot("actions-runs"),
            dispatch(OpenRun {
                repo: t3code(),
                run_id: RUN.0,
                job_id: Some(RUN.1),
            }),
            shot("actions-run-log"),
        ],
        every_size: true,
    });
    all.push(Session {
        name: "inbox".to_owned(),
        description: "The Inbox (the recorder's notifications of this repository only)".to_owned(),
        steps: vec![go(Screen::Inbox), shot("inbox")],
        every_size: true,
    });
    all
}

// ---------------------------------------------------------------------------------------
// Running a session in a test window

/// Settings in `theme` with background fetching off: the repositories' `origin` names the real
/// T3 Code repository, and a fetch would reach the network.
fn quiet_settings(theme: ThemeSetting) -> Settings {
    let mut settings = Settings::default();
    settings.appearance.theme = theme;
    settings.behaviour.auto_fetch_minutes = 0;
    settings
}

/// The app over [`local_repo`], its GitHub requests going through `transport` behind the real
/// scheduler on a manual clock, the window active and github.com signed in.
fn open_session_app(
    transport: Arc<dyn Transport>,
    cx: &mut TestAppContext,
) -> (TestApp, &mut VisualTestContext) {
    let dirs = Dirs::new();
    let repo = local_repo();
    identity(repo.home());
    let clock = ManualClock::starting_at(chrono::Utc::now());
    let scheduler: Arc<dyn Transport> = Arc::new(Scheduler::new(transport, clock));
    let home = repo.home().to_owned();
    let path = repo.path().to_owned();
    let paths = dirs.paths.clone();
    lycoris_store::save_settings(&paths, &quiet_settings(ThemeSetting::Dark)).unwrap();
    cx.update(|cx| {
        let mut services = test_services(Some(paths), Some(&home), cx);
        services.transport = scheduler;
        let id = services.data.add_repo(&path, chrono::Utc::now()).unwrap();
        services.data.mark_opened(id, chrono::Utc::now()).unwrap();
        lycoris_app::init(services, cx);
    });
    let (shell, cx) = cx.add_window_view(Shell::new);
    cx.run_until_parked();
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    sign_in(cx);
    cx.run_until_parked();
    let app = TestApp {
        dirs,
        repo: Some(repo),
        shell,
    };
    (app, cx)
}

/// Runs `session`'s steps, letting the app settle after each (screenshot points are only
/// settle points here).
fn run_steps(session: &Session, cx: &mut VisualTestContext) {
    for step in &session.steps {
        if let Step::Do(action) = step {
            cx.update(|window, cx| action(window, cx));
        }
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }
}

/// The error notices posted so far, as their titles.
fn error_notices(cx: &mut VisualTestContext) -> Vec<String> {
    crate::operations::all_notices(cx)
        .into_iter()
        .filter(|notice| notice.severity == Severity::Error)
        .map(|notice| notice.title.to_string())
        .collect()
}

/// What a session's detail shows once it settled.
#[derive(Debug, PartialEq, Eq)]
enum DetailState {
    /// No pull request or issue detail is open.
    None,
    /// Its conversation loaded and no write failed.
    Loaded,
    /// Only the pull request's header loaded: the timeline is still to come.
    HeaderOnly,
    /// It shows a failure: the conversation could not be read, or a write failed.
    Failed(Option<String>),
}

/// The state of the pull request or issue detail the session opened.
fn detail_state(app: &TestApp, cx: &mut VisualTestContext) -> DetailState {
    app.shell.read_with(cx, |shell, cx| {
        let pull = shell
            .screen_view(Screen::PullRequests)
            .and_then(|view| view.downcast::<PullRequestsScreen>().ok())
            .and_then(|screen| screen.read(cx).detail().cloned());
        if let Some(detail) = pull {
            let detail = detail.read(cx);
            return match (detail.conversation(cx), detail.error()) {
                (Some(conversation), None)
                    if !conversation.timeline_complete && conversation.timeline.is_empty() =>
                {
                    DetailState::HeaderOnly
                }
                (Some(_), None) => DetailState::Loaded,
                (_, error) => DetailState::Failed(error.map(ToString::to_string)),
            };
        }
        let issue = shell
            .screen_view(Screen::Issues)
            .and_then(|view| view.downcast::<IssuesScreen>().ok())
            .and_then(|screen| screen.read(cx).detail().cloned());
        if let Some(detail) = issue {
            let detail: &IssueDetailView = detail.read(cx);
            return match (detail.detail(cx).is_some(), detail.error()) {
                (true, None) => DetailState::Loaded,
                (_, error) => DetailState::Failed(error.map(ToString::to_string)),
            };
        }
        DetailState::None
    })
}

/// Sessions whose recording caught GitHub failing, kept as recorded: #2829's timeline query
/// (932 review threads) answered 502 Bad Gateway, and answers it again about every other try.
/// The detail keeps the header it read beside it and retries the timeline quietly (the replay
/// never moves the clock to that retry).
const RECORDED_FAILURES: [&str; 1] = ["pull-2829"];

// ---------------------------------------------------------------------------------------
// Replay

/// The exchanges of the recorded fixture `name`, or `None` before it was recorded.
fn fixture(name: &str) -> Option<ReplayTransport> {
    fixture_text(name).map(|text| ReplayTransport::from_json(&text).unwrap())
}

/// Replays session `name` and checks it ran clean.
fn replay(name: &str, cx: &mut TestAppContext) {
    let sessions = sessions();
    let session = sessions
        .iter()
        .find(|session| session.name == name)
        .unwrap();
    let Some(replay) = fixture(name) else {
        panic!("no fixture tests/fixtures/t3code/{name}.json.gz; record it first");
    };
    let replay = Arc::new(replay);
    replay.allow_unmatched(
        "comment images (camo, user attachments, gists) are fetched from hosts other than the \
         API; the recorder never sends them (the fixture lists them under `not_sent`), so no \
         fixture can hold them; every api.github.com request is asserted matched below",
    );
    let (app, cx) = open_session_app(replay.clone(), cx);
    run_steps(session, cx);
    // Comment images (camo, attachments, gists) go to other hosts; the recorder never sends
    // them (the fixture lists them under `not_sent`), so they fail the same way here and are
    // outside what the fixture holds. Every API request must be in it.
    let unexpected: Vec<String> = replay
        .unmatched()
        .into_iter()
        .filter(|line| line.contains(" https://api.github.com/"))
        .collect();
    assert_eq!(
        unexpected,
        Vec::<String>::new(),
        "{name}: requests the fixture lacks"
    );
    assert_eq!(
        replay.unused(),
        Vec::<String>::new(),
        "{name}: exchanges never asked for"
    );
    assert_eq!(
        error_notices(cx),
        Vec::<String>::new(),
        "{name}: error notices"
    );
    let state = detail_state(&app, cx);
    if RECORDED_FAILURES.contains(&name) {
        assert_eq!(
            state,
            DetailState::HeaderOnly,
            "{name}: the header shows while the timeline GitHub failed is asked again"
        );
    } else if name.starts_with("pull-") || name.starts_with("issue-") {
        assert_eq!(state, DetailState::Loaded, "{name}: the detail loaded");
    }
}

#[gpui::test]
fn replay_pulls(cx: &mut TestAppContext) {
    replay("pulls", cx);
}

#[gpui::test]
fn replay_pull_requests(cx: &mut TestAppContext) {
    for (number, _) in PULLS {
        let mut sub = cx.new_app();
        replay(&format!("pull-{number}"), &mut sub);
        drop(sub);
    }
}

#[gpui::test]
fn replay_issues(cx: &mut TestAppContext) {
    replay("issues", cx);
    for (number, _) in ISSUES {
        let mut sub = cx.new_app();
        replay(&format!("issue-{number}"), &mut sub);
    }
}

#[gpui::test]
fn replay_actions(cx: &mut TestAppContext) {
    replay("actions", cx);
}

#[gpui::test]
fn replay_inbox(cx: &mut TestAppContext) {
    replay("inbox", cx);
}

// ---------------------------------------------------------------------------------------
// Recording through `gh api`

/// Answers requests with `gh api`, records each exchange, and refuses anything that writes.
struct GhRecorder {
    exchanges: Mutex<Vec<Value>>,
    refused: Mutex<Vec<String>>,
    /// The recorder's login, learnt from `GET /user`, scrubbed from every fixture.
    login: Mutex<Option<String>>,
}

/// Requests sent to GitHub by this process's recorders.
static SENT: AtomicUsize = AtomicUsize::new(0);

/// Response headers worth keeping: validators, paging, polling, rate limits. An allow-list,
/// so what describes the recorder's token never lands in a fixture: its scopes
/// (`x-oauth-scopes`, `x-accepted-oauth-scopes`; `GET /user` gets [`SCRUBBED_SCOPES`]) and its
/// single sign-on state (`x-github-sso`).
const KEPT_HEADERS: [&str; 12] = [
    "content-type",
    "etag",
    "last-modified",
    "link",
    "location",
    "retry-after",
    "x-poll-interval",
    "x-ratelimit-limit",
    "x-ratelimit-remaining",
    "x-ratelimit-reset",
    "x-ratelimit-resource",
    "x-ratelimit-used",
];

impl GhRecorder {
    fn new() -> GhRecorder {
        GhRecorder {
            exchanges: Mutex::new(Vec::new()),
            refused: Mutex::new(Vec::new()),
            login: Mutex::new(None),
        }
    }

    /// Why `request` must not be sent, if it must not.
    fn refusal(request: &Request) -> Option<&'static str> {
        if request.url().host_str() != Some("api.github.com") {
            return Some("another host");
        }
        let is_graphql = request.url().path() == "/graphql";
        if is_graphql {
            let body: Value = serde_json::from_slice(request.body_bytes()).unwrap_or(Value::Null);
            let query = body["query"].as_str().unwrap_or("");
            let first_word = query
                .lines()
                .map(str::trim)
                .find(|line| !line.is_empty() && !line.starts_with('#'))
                .unwrap_or("");
            if first_word.starts_with("mutation") || first_word.starts_with("subscription") {
                return Some("a GraphQL mutation");
            }
            return None;
        }
        (!matches!(*request.method(), Method::GET | Method::HEAD)).then_some("a write")
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "the recorder answers through the GitHub CLI; it never runs git"
    )]
    fn gh(request: &Request) -> Response {
        use std::io::Write as _;
        let url = request.url();
        let mut endpoint = url.path().trim_start_matches('/').to_owned();
        if let Some(query) = url.query() {
            endpoint.push('?');
            endpoint.push_str(query);
        }
        let mut command = std::process::Command::new("gh");
        command
            // Job logs hold colour escapes, which `gh` withholds from its output without
            // `--allow-escape-sequences`; the bytes go to this process, never a terminal.
            .args(["api", "--method", request.method().as_str(), "--include"])
            .arg("--allow-escape-sequences")
            .arg(&endpoint);
        for (name, value) in request.headers() {
            let skip = ["authorization", "user-agent", "content-length", "host"];
            if skip.contains(&name.as_str()) {
                continue;
            }
            if let Ok(value) = value.to_str() {
                command.arg("-H").arg(format!("{name}: {value}"));
            }
        }
        let has_body = !request.body_bytes().is_empty();
        if has_body {
            command.args(["--input", "-"]);
        }
        let mut child = command
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        if has_body {
            stdin.write_all(request.body_bytes()).unwrap();
        }
        drop(stdin);
        let output = child.wait_with_output().unwrap();
        parse_include(&output.stdout)
    }

    fn record(&self, request: &Request, response: &Response) {
        let mut req = json!({ "method": request.method().as_str(), "url": request.url().as_str() });
        if let Some(etag) = request.headers().get(header::IF_NONE_MATCH) {
            req["headers"] = json!({ "if-none-match": etag.to_str().unwrap_or("") });
        }
        if !request.body_bytes().is_empty() {
            let body: Value = serde_json::from_slice(request.body_bytes()).unwrap_or(Value::Null);
            // GraphQL requests match on the operation and variables, not the query text.
            let mut kept = serde_json::Map::new();
            for key in ["operationName", "variables"] {
                if let Some(value) = body.get(key) {
                    kept.insert(key.to_owned(), value.clone());
                }
            }
            req["body"] = Value::Object(kept);
        }
        let mut headers = serde_json::Map::new();
        for name in KEPT_HEADERS {
            if let Some(value) = response.headers.get(name).and_then(|v| v.to_str().ok()) {
                headers.insert(name.to_owned(), Value::from(value));
            }
        }
        let mut res = json!({ "status": response.status.as_u16(), "headers": headers });
        if let Ok(body) = serde_json::from_slice::<Value>(&response.body) {
            res["body"] = body;
        } else if !response.body.is_empty() {
            let text = String::from_utf8_lossy(&response.body).into_owned();
            res["body_text"] = Value::from(trim_log(text));
        }
        let mut exchange = json!({ "request": req, "response": res });
        self.scrub_exchange(request.url().path(), &mut exchange);
        self.exchanges.lock().push(exchange);
    }

    /// Replaces what is about the recorder in one exchange (see the module docs).
    fn scrub_exchange(&self, path: &str, exchange: &mut Value) {
        if path == "/user"
            && let Some(headers) = exchange["response"]["headers"].as_object_mut()
        {
            headers.insert("x-oauth-scopes".to_owned(), Value::from(SCRUBBED_SCOPES));
        }
        // `get_mut`, not indexing: indexing would add `"body": null` to a text response.
        let Some(body) = exchange
            .get_mut("response")
            .and_then(|response| response.get_mut("body"))
        else {
            return;
        };
        match path {
            "/user" => {
                if let Some(login) = body["login"].as_str() {
                    *self.login.lock() = Some(login.to_owned());
                }
                *body = json!({
                    "login": SCRUBBED_LOGIN, "id": 1, "node_id": "U_monalisa",
                    "name": "Mona Lisa", "type": "User",
                    "avatar_url": "https://avatars.githubusercontent.com/u/1?v=4"
                });
            }
            "/user/orgs" | "/user/memberships/orgs" => *body = json!([]),
            "/notifications" => {
                if let Some(threads) = body.as_array_mut() {
                    threads.retain(|thread| {
                        thread["repository"]["full_name"] == format!("{OWNER}/{NAME}")
                    });
                }
            }
            _ => {}
        }
    }

    /// Writes the recorded exchanges as fixture `name` (compressed, see [`write_fixture`]), the
    /// recorder's login scrubbed.
    fn save(&self, name: &str, description: &str) {
        let exchanges = fold_notification_pages(std::mem::take(&mut *self.exchanges.lock()))
            .into_iter()
            .filter(names_only_this_repository)
            .collect::<Vec<_>>();
        let fixture = json!({
            "description": description,
            "source": "Recorded from the public pingdotgg/t3code repository through `gh api` \
                       (read-only) by bench_t3code_github::record_t3code_fixtures, API version \
                       2026-03-10. The recorder's login is replaced by monalisa, GET /user by a \
                       minimal profile with fixed scopes, organisation memberships by none, and \
                       notifications of other repositories are dropped; no response header \
                       names the token's scopes or single sign-on; long job logs keep head and \
                       tail; commit authors' own email addresses become example.com ones.",
            "not_sent": *self.refused.lock(),
            "exchanges": exchanges,
        });
        let mut text = serde_json::to_string_pretty(&fixture).unwrap();
        if let Some(login) = self.login.lock().clone() {
            text = text.replace(&login, SCRUBBED_LOGIN);
        }
        write_fixture(name, &text);
    }
}

impl Transport for GhRecorder {
    fn send(
        &self,
        request: Request,
    ) -> futures::future::BoxFuture<'static, Result<Response, TransportError>> {
        use futures::FutureExt as _;
        let line = format!("{} {}", request.method(), request.url());
        if let Some(reason) = GhRecorder::refusal(&request) {
            self.refused.lock().push(format!("{line} ({reason})"));
            let error = TransportError::Other(format!("the recorder refuses {reason}").into());
            return futures::future::ready(Err(error)).boxed();
        }
        if SENT.fetch_add(1, Ordering::SeqCst) >= REQUEST_CAP {
            self.refused
                .lock()
                .push(format!("{line} (over the request cap)"));
            let error = TransportError::Other("the recorder's request cap is spent".into());
            return futures::future::ready(Err(error)).boxed();
        }
        let response = GhRecorder::gh(&request);
        self.record(&request, &response);
        futures::future::ready(Ok(response)).boxed()
    }
}

/// The notification listing with the recorder's other repositories dropped: the threads left
/// on later pages move to the first page, which loses its `link` header, and the later pages
/// go, so the fixture does not tell how many notifications the recorder had elsewhere.
fn fold_notification_pages(exchanges: Vec<Value>) -> Vec<Value> {
    let is_listing = |exchange: &Value| {
        exchange["request"]["url"]
            .as_str()
            .is_some_and(|url| url.starts_with("https://api.github.com/notifications?"))
    };
    let is_later_page = |exchange: &Value| {
        exchange["request"]["url"]
            .as_str()
            .is_some_and(|url| url.contains("&page="))
    };
    let mut moved = Vec::new();
    let mut kept: Vec<Value> = Vec::new();
    for exchange in exchanges {
        if is_listing(&exchange) && is_later_page(&exchange) {
            if let Some(threads) = exchange["response"]["body"].as_array() {
                moved.extend(threads.iter().cloned());
            }
        } else {
            kept.push(exchange);
        }
    }
    if let Some(first) = kept.iter_mut().find(|exchange| is_listing(exchange)) {
        if let Some(headers) = first["response"]["headers"].as_object_mut() {
            headers.remove("link");
        }
        if let Some(threads) = first["response"]["body"].as_array_mut() {
            threads.extend(moved);
        }
    }
    kept
}

/// Whether a recorded GraphQL request names no repository but this one in its variables
/// (`owner`, `owner0`, `name3`…). The Inbox asks for its threads' subjects in one batch,
/// before the recorder dropped the other repositories' threads from the listing; that batch
/// names the recorder's other repositories, so it is not kept (the replay, seeing only this
/// repository's threads, asks for its own batch or none).
fn names_only_this_repository(exchange: &Value) -> bool {
    let Some(variables) = exchange["request"]["body"]["variables"].as_object() else {
        return true;
    };
    variables.iter().all(|(key, value)| {
        let key = key.trim_end_matches(|c: char| c.is_ascii_digit());
        match key {
            "owner" => value == OWNER,
            "name" => value == NAME,
            _ => true,
        }
    })
}

/// Parses `gh api --include` output: the status line, headers, a blank line, the body.
fn parse_include(output: &[u8]) -> Response {
    let split = output
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|at| (at, 4))
        .or_else(|| {
            output
                .windows(2)
                .position(|window| window == b"\n\n")
                .map(|at| (at, 2))
        });
    let (head, body) = match split {
        Some((at, gap)) => (&output[..at], &output[at + gap..]),
        None => (output, &[][..]),
    };
    let head = String::from_utf8_lossy(head);
    let mut lines = head.lines();
    let status = lines
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .and_then(|code| StatusCode::from_u16(code).ok())
        .unwrap_or(StatusCode::BAD_GATEWAY);
    let mut headers = HeaderMap::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':')
            && let (Ok(name), Ok(value)) = (
                HeaderName::from_bytes(name.trim().to_ascii_lowercase().as_bytes()),
                HeaderValue::from_str(value.trim()),
            )
        {
            headers.append(name, value);
        }
    }
    Response {
        status,
        headers,
        body: body.to_vec().into(),
    }
}

/// A job log cut to [`LOG_CAP`]: its first fifth and last four fifths (the failure is near
/// the end), with a line saying how much was left out.
fn trim_log(text: String) -> String {
    if text.len() <= LOG_CAP {
        return text;
    }
    let floor = |at: usize| {
        (0..=at)
            .rev()
            .find(|&i| text.is_char_boundary(i))
            .unwrap_or(0)
    };
    let head_end = floor(LOG_CAP / 5);
    let tail_start = floor(text.len() - LOG_CAP * 4 / 5);
    format!(
        "{}\n[… {} bytes left out of the recorded fixture …]\n{}",
        &text[..head_end],
        tail_start - head_end,
        &text[tail_start..]
    )
}

/// Whether recording was asked for.
#[expect(
    clippy::disallowed_methods,
    reason = "recording against the network is the caller's explicit choice"
)]
fn recording_asked() -> bool {
    std::env::var_os("LYCORIS_RECORD_T3CODE").is_some_and(|value| value == "1")
}

/// A filter over session names from the comma-separated list in the variable `name`; every
/// session passes when it is unset.
#[expect(clippy::disallowed_methods, reason = "an opt-in tool option")]
fn only_sessions(name: &str) -> impl Fn(&str) -> bool {
    let only: Option<Vec<String>> = std::env::var(name)
        .ok()
        .map(|names| names.split(',').map(str::to_owned).collect());
    move |session| {
        only.as_ref()
            .is_none_or(|only| only.iter().any(|name| name == session))
    }
}

/// Records every session's fixture (or only those named in `LYCORIS_RECORD_ONLY`, comma
/// separated).
#[gpui::test]
#[ignore = "talks to GitHub through gh; LYCORIS_RECORD_T3CODE=1 records the T3 Code fixtures"]
fn record_t3code_fixtures(cx: &mut TestAppContext) {
    assert!(recording_asked(), "set LYCORIS_RECORD_T3CODE=1 to record");
    let only = only_sessions("LYCORIS_RECORD_ONLY");
    for session in sessions() {
        if !only(&session.name) {
            continue;
        }
        let recorder = Arc::new(GhRecorder::new());
        let mut sub = cx.new_app();
        let (_app, vcx) = open_session_app(recorder.clone(), &mut sub);
        run_steps(&session, vcx);
        recorder.save(&session.name, &session.description);
        println!(
            "{}: {} exchanges, refused {:?}; {} sent so far",
            session.name,
            recorder.exchanges.lock().len(),
            recorder.refused.lock(),
            SENT.load(Ordering::SeqCst)
        );
    }
}

// ---------------------------------------------------------------------------------------
// Filling a fixture with a query added after it was recorded

/// GraphQL operations the app came to send after the fixtures were recorded, which
/// [`fill_t3code_fixtures`] may add to them: the review threads of a pull request.
const FILLED_OPERATIONS: [&str; 1] = ["ReviewThreads"];

/// REST reads the app came to send after the fixtures were recorded, which
/// [`fill_t3code_fixtures`] may add to them: the commit statuses a commit's checks read
/// beside its check runs.
const FILLED_READS: [&str; 1] = ["GET /repos/{owner}/{repo}/commits/{sha}/status"];

/// Answers from a session's fixture, and sends what it lacks of [`FILLED_OPERATIONS`] and
/// [`FILLED_READS`] through the recorder (with its refusals and cap). Any other request the
/// fixture lacks fails as in a replay, so filling never hides a new request of another kind.
struct Filler {
    replay: ReplayTransport,
    recorder: Arc<GhRecorder>,
    /// Held while one request is tried against the fixture, so the unmatched count read
    /// after it is that request's.
    trying: Mutex<()>,
}

impl Filler {
    /// Whether `request` is a GraphQL query of one of [`FILLED_OPERATIONS`] or one of the
    /// [`FILLED_READS`].
    fn fillable(request: &Request) -> bool {
        let operation = request.url().path() == "/graphql"
            && serde_json::from_slice::<Value>(request.body_bytes()).is_ok_and(|body| {
                body["operationName"]
                    .as_str()
                    .is_some_and(|name| FILLED_OPERATIONS.contains(&name))
            });
        operation || Filler::reads_commit_statuses(request)
    }

    /// Whether `request` reads the statuses of a commit of this repository.
    fn reads_commit_statuses(request: &Request) -> bool {
        *request.method() == Method::GET
            && request
                .url()
                .path()
                .strip_prefix(&format!("/repos/{OWNER}/{NAME}/commits/"))
                .and_then(|rest| rest.strip_suffix("/status"))
                .is_some_and(|sha| !sha.contains('/'))
    }
}

impl Transport for Filler {
    fn send(
        &self,
        request: Request,
    ) -> futures::future::BoxFuture<'static, Result<Response, TransportError>> {
        let fillable = Filler::fillable(&request);
        let _trying = self.trying.lock();
        let before = self.replay.unmatched().len();
        let answer = self.replay.send(request.clone());
        if fillable && self.replay.unmatched().len() > before {
            return self.recorder.send(request);
        }
        answer
    }
}

/// The login `gh` is signed in as, so a filled exchange that names it is scrubbed even though
/// the fixture, not GitHub, answered `GET /user`.
#[expect(
    clippy::disallowed_methods,
    reason = "the recorder answers through the GitHub CLI; it never runs git"
)]
fn gh_login() -> String {
    let output = std::process::Command::new("gh")
        .args(["api", "user", "--jq", ".login"])
        .output()
        .unwrap();
    assert!(output.status.success(), "gh api user failed");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

/// Adds to every session's fixture (or those named in `LYCORIS_RECORD_ONLY`) the requests
/// of [`FILLED_OPERATIONS`] and [`FILLED_READS`] it lacks, recorded through `gh api` like the
/// rest and scrubbed the same way, and notes them under `filled`. Everything the fixture held
/// stays as first recorded; a fixture that lacked nothing is not rewritten.
#[gpui::test]
#[ignore = "talks to GitHub through gh; LYCORIS_RECORD_T3CODE=1 fills the T3 Code fixtures"]
fn fill_t3code_fixtures(cx: &mut TestAppContext) {
    assert!(recording_asked(), "set LYCORIS_RECORD_T3CODE=1 to fill");
    let only = only_sessions("LYCORIS_RECORD_ONLY");
    let login = gh_login();
    for session in sessions() {
        if !only(&session.name) {
            continue;
        }
        let Some(text) = fixture_text(&session.name) else {
            continue;
        };
        let recorder = Arc::new(GhRecorder::new());
        let replay = ReplayTransport::from_json(&text).unwrap();
        replay.allow_unmatched(
            "a request the fixture lacks is what filling looks for: the filler sends it through \
             the recorder when it is one it may add, and the replay tests fail on any other",
        );
        let filler = Arc::new(Filler {
            replay,
            recorder: recorder.clone(),
            trying: Mutex::new(()),
        });
        let mut sub = cx.new_app();
        let (_app, vcx) = open_session_app(filler, &mut sub);
        run_steps(&session, vcx);
        let added: Vec<Value> = std::mem::take(&mut *recorder.exchanges.lock())
            .into_iter()
            .filter(names_only_this_repository)
            .collect();
        println!(
            "{}: {} exchanges added, refused {:?}; {} sent so far",
            session.name,
            added.len(),
            recorder.refused.lock(),
            SENT.load(Ordering::SeqCst)
        );
        if added.is_empty() {
            continue;
        }
        let mut fixture: Value = serde_json::from_str(&text).unwrap();
        if !fixture["filled"].is_array() {
            fixture["filled"] = json!([]);
        }
        let note = json!({
            "operations": FILLED_OPERATIONS,
            "reads": FILLED_READS,
            "exchanges": added.len(),
            "source": "Added after the first recording by \
                       bench_t3code_github::fill_t3code_fixtures: the requests of these \
                       GraphQL operations and REST reads the fixture lacked, recorded from the \
                       public pingdotgg/t3code repository through `gh api` (read-only) with \
                       the same scrubbing. The other exchanges are as first recorded.",
        });
        fixture["filled"].as_array_mut().unwrap().push(note);
        fixture["exchanges"].as_array_mut().unwrap().extend(added);
        let text = serde_json::to_string_pretty(&fixture)
            .unwrap()
            .replace(&login, SCRUBBED_LOGIN);
        write_fixture(&session.name, &text);
    }
}

// ---------------------------------------------------------------------------------------
// The visual survey

/// Every survey size: the minimum window, then 1280, 1920 and 2560 wide.
const SIZES: [(&str, (u16, u16)); 4] = [
    ("min", (800, 500)),
    ("1280", (1280, 800)),
    ("1920", (1920, 1080)),
    ("2560", (2560, 1440)),
];

const THEMES: [(&str, ThemeSetting); 2] =
    [("dark", ThemeSetting::Dark), ("light", ThemeSetting::Light)];

/// Starts the app headless on the GPU renderer at `size` in `theme`, over `repo`, with GitHub
/// answered by `transport` behind the scheduler (signed in when `signed_in`), runs `steps`
/// and saves a PNG at each screenshot point as `t3code-<point>-<size>-<theme>`.
fn render_session(
    theme: (&str, ThemeSetting),
    size_name: &str,
    (width, height): (u16, u16),
    repo: &TestRepo,
    transport: Option<Arc<dyn Transport>>,
    steps: &[Step],
) {
    let text_system = Arc::new(gpui_wgpu::CosmicTextSystem::new_without_system_fonts(
        lycoris_assets::UI_FONT_FAMILY,
    ));
    let mut cx =
        HeadlessAppContext::with_platform(text_system, Arc::new(lycoris_theme::Assets), || {
            gpui_platform::current_headless_renderer()
        });
    let root = tempfile::tempdir().unwrap();
    let paths = Paths::under(root.path());
    lycoris_store::save_settings(&paths, &quiet_settings(theme.1)).unwrap();
    identity(repo.home());
    let signed_in = transport.is_some();
    cx.update(|cx| {
        cx.set_global(ForceClientDecorations(true));
        cx.set_reduce_motion(true);
        let mut services = test_services(Some(paths), Some(repo.home()), cx);
        if let Some(transport) = transport {
            let clock = ManualClock::starting_at(chrono::Utc::now());
            services.transport = Arc::new(Scheduler::new(transport, clock));
        }
        let id = services
            .data
            .add_repo(repo.path(), chrono::Utc::now())
            .unwrap();
        services.data.mark_opened(id, chrono::Utc::now()).unwrap();
        lycoris_app::init(services, cx);
    });
    let window = cx
        .open_window(
            size(px(f32::from(width)), px(f32::from(height))),
            |window, cx| cx.new(|cx| Shell::new(window, cx)),
        )
        .unwrap();
    cx.simulate_window_scale_factor_change(window.into(), 1.0);
    cx.allow_parking();
    cx.run_until_parked();
    if signed_in {
        let task = cx.update(|cx| {
            let session = AppState::global(cx).session.clone();
            session.update(cx, |session, cx| {
                session.sign_in_with_token(
                    Host::new("github.com").unwrap(),
                    Secret::new(TOKEN.to_owned()),
                    cx,
                )
            })
        });
        // The task runs on the executor while its handle lives.
        cx.run_until_parked();
        drop(task);
    }
    for step in steps {
        match step {
            Step::Do(action) => {
                cx.update_window(window.into(), |_, window, cx| action(window, cx))
                    .unwrap();
                cx.run_until_parked();
            }
            Step::Shot(name) => {
                cx.update_window(window.into(), |_, window, _| window.refresh())
                    .unwrap();
                cx.run_until_parked();
                let image = cx
                    .capture_screenshot(window.into())
                    .expect("headless render");
                crate::screens::save(&format!("t3code-{name}-{size_name}-{}", theme.0), &image);
            }
        }
    }
}

/// Renders the GitHub sessions over their fixtures: the ones marked `every_size` at every
/// size and theme, the rest at 1280 in the dark theme. `LYCORIS_SURVEY_ONLY` (comma separated
/// session names) limits it to some sessions.
#[test]
#[ignore = "visual survey over the recorded T3 Code fixtures (cargo xtask bench-t3code --survey)"]
fn survey_github_screens() {
    if !crate::screens::can_render() {
        return;
    }
    let repo = local_repo();
    let only = only_sessions("LYCORIS_SURVEY_ONLY");
    let count = sessions().len();
    for index in 0..count {
        if !only(&sessions()[index].name) {
            continue;
        }
        let every_size = sessions()[index].every_size;
        for (size_name, size) in SIZES {
            for theme in THEMES {
                if !every_size && (size_name != "1280" || theme.0 != "dark") {
                    continue;
                }
                let sessions = sessions();
                let session = &sessions[index];
                let Some(replay) = fixture(&session.name) else {
                    continue;
                };
                render_session(
                    theme,
                    size_name,
                    size,
                    &repo,
                    Some(Arc::new(replay)),
                    &session.steps,
                );
            }
        }
    }
}

/// The local screens over a mirror of the clone (`LYCORIS_BENCH_REPO`): Changes, History in
/// each scope and at the largest commit, Branches, the switcher, Stashes.
#[test]
#[ignore = "visual survey over the T3 Code clone (cargo xtask bench-t3code --survey)"]
fn survey_local_screens() {
    if !crate::screens::can_render() {
        return;
    }
    let source = crate::bench_t3code::source().expect("LYCORIS_BENCH_REPO");
    let repo = crate::bench_t3code::shared_mirror(&source);
    let largest: lycoris_git::Oid = repo
        .git(&["log", "--format=%H", "-1", "--grep=sync Effect 4.1.2"])
        .trim()
        .parse()
        .unwrap_or_else(|_| repo.rev_parse("HEAD").parse().unwrap());
    let history = |scope: Option<Scope>, remote_only: bool, select: Option<lycoris_git::Oid>| {
        vec![
            go(Screen::History),
            Step::Do(Box::new(move |window, cx| {
                let screen = AppState::global(cx)
                    .shell()
                    .and_then(|shell| shell.read(cx).screen_view(Screen::History))
                    .and_then(|view| view.downcast::<HistoryScreen>().ok());
                if let Some(screen) = screen {
                    screen.update(cx, |screen, cx| {
                        if let Some(scope) = scope.clone() {
                            screen.set_scope(scope, cx);
                        }
                        if remote_only {
                            screen.set_remote_only(true, cx);
                        }
                        if let Some(oid) = select {
                            screen.select_commit(oid, window, cx);
                        }
                    });
                }
            })),
        ]
    };
    let scenes: Vec<(&str, bool, Vec<Step>)> = vec![
        ("changes", true, vec![go(Screen::Changes)]),
        ("history-current", true, history(None, false, None)),
        (
            "history-local",
            false,
            history(Some(Scope::Local), false, None),
        ),
        ("history-all", true, history(Some(Scope::All), false, None)),
        (
            "history-all-remote-only",
            false,
            history(Some(Scope::All), true, None),
        ),
        (
            "history-largest-commit",
            false,
            history(None, false, Some(largest)),
        ),
        ("branches", true, vec![go(Screen::Branches)]),
        (
            "switcher",
            true,
            vec![
                go(Screen::Branches),
                dispatch(lycoris_app::branches::Switch),
            ],
        ),
        ("stashes", true, vec![go(Screen::Stashes)]),
    ];
    for (name, every_size, mut steps) in scenes {
        steps.push(shot(name));
        for (size_name, size) in SIZES {
            for theme in THEMES {
                if !every_size && (size_name != "1280" || theme.0 != "dark") {
                    continue;
                }
                render_session(theme, size_name, size, repo, None, &steps);
            }
        }
    }
}
