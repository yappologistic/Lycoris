//! The Pull requests screen and the dashboard over the full app: Ctrl+3 and the sidebar row
//! (only with a GitHub remote and an account), rows from GitHub, the free probe that keeps the
//! list fresh (requests counted under `advance_clock`), the tabs and the filter asking
//! GitHub's search, the next page, Enter opening a pull request and clearing its unread dot,
//! Ctrl+Enter checking it out with git as the oracle, the states over cached and missing
//! rows, the dashboard's one search per section with the user's own pull requests grouped,
//! and saved queries edited from Settings.
//!
//! GitHub answers come from hand-written replay fixtures in the shapes of
//! `lycoris-github/tests/fixtures/pulls_list_*.json` and `search_pulls_*.json` (GraphQL
//! `PullRequestList` and `SearchPullRequests`; the REST probe of
//! <https://docs.github.com/en/rest/pulls/pulls#list-pull-requests>). Nothing goes to the
//! network.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use chrono::{DateTime, TimeZone as _, Utc};
use gpui::{Entity, Focusable as _, Modifiers, TestAppContext, VisualTestContext, WindowHandle};
use lycoris_app::Screen;
use lycoris_app::pull_request_list::{PullRequestList, PullRequestsScreen};
use lycoris_app::pull_requests::{Dashboard, OpenPullRequest, SavedQueryDialog};
use lycoris_app::settings_screen::{Page, SettingsScreen};
use lycoris_git::RemoteRepo;
use lycoris_github::ReplayTransport;
use lycoris_state::{
    DASHBOARD_INTERVAL, PULL_LIST_INTERVAL, PULL_SEARCH_INTERVAL, PullTab, RUN_LIST_IDLE_POLL,
    mark_pull_viewed, pull_views,
};
use lycoris_store::DataDb;
use lycoris_testkit::TestRepo;
use serde_json::{Value, json};

use crate::operations::dialog;
use crate::pull_requests::{ORIGIN, exchange, get, graphql, no_rules, repository};
use crate::repositories::{open_app, sign_in, viewer};
use crate::support::{TestApp, app_state};

/// The list's probe: the most recently updated pull request of any state.
pub(crate) const PROBE: &str = "https://api.github.com/repos/ada/widgets/pulls?state=all&sort=updated&direction=desc&per_page=1";
/// The ETag GitHub sends with the probe's answer.
const ETAG: &str = "W/\"5e1f0c\"";
/// The "Needs my review" tab's search (also the sidebar count's).
pub(crate) const REVIEW_SEARCH: &str =
    "is:pr repo:ada/widgets review-requested:@me is:open archived:false sort:updated-desc";
/// How long the filter waits for typing to pause.
const FILTER_PAUSE: Duration = Duration::from_millis(300);

// ---------------------------------------------------------------------------------------
// Fixtures

/// One row of `PullRowFields` in ada/widgets: open, by grace, review required, two passing
/// checks, updated on 2026-12-03.
pub(crate) fn node(number: u64, title: &str) -> Value {
    json!({
        "__typename": "PullRequest",
        "id": format!("PR_widgets{number}"),
        "number": number,
        "title": title,
        "state": "OPEN",
        "isDraft": false,
        "url": format!("https://github.com/ada/widgets/pull/{number}"),
        "createdAt": "2026-12-01T09:00:00Z",
        "updatedAt": "2026-12-03T10:00:00Z",
        "author": { "login": "grace", "avatarUrl": "https://avatars.example.com/u/2" },
        "repository": { "name": "widgets", "owner": { "login": "ada" } },
        "baseRefName": "main",
        "headRefName": format!("topic-{number}"),
        "headRefOid": "6dcb09b5b57875f334f61aebed695e2e4193db5e",
        "headRepository": { "name": "widgets", "owner": { "login": "ada" } },
        "maintainerCanModify": false,
        "reviewDecision": "REVIEW_REQUIRED",
        "totalCommentsCount": 3,
        "additions": 46,
        "deletions": 15,
        "changedFiles": 2,
        "labels": { "totalCount": 0, "nodes": [] },
        "reviewRequests": { "nodes": [] },
        "latestOpinionatedReviews": { "nodes": [] },
        "commits": { "nodes": [{ "commit": { "statusCheckRollup": rollup("SUCCESS") } }] }
    })
}

/// A checks rollup in `state` with two check runs counted in it.
pub(crate) fn rollup(state: &str) -> Value {
    json!({
        "state": state,
        "contexts": {
            "checkRunCount": 2,
            "checkRunCountsByState": [{ "state": state, "count": 2 }],
            "statusContextCount": 0,
            "statusContextCountsByState": []
        }
    })
}

/// [`node`] with the label `bug`.
pub(crate) fn labelled(number: u64, title: &str) -> Value {
    let mut row = node(number, title);
    row["labels"] = json!({ "totalCount": 1, "nodes": [{ "name": "bug", "color": "d73a4a" }] });
    row
}

/// [`node`] marked as a draft.
pub(crate) fn draft(number: u64, title: &str) -> Value {
    let mut row = node(number, title);
    row["isDraft"] = json!(true);
    row
}

fn page_info(end: Option<&str>) -> Value {
    json!({ "endCursor": end, "hasNextPage": end.is_some() })
}

fn rate_limit() -> Value {
    json!({ "cost": 1, "remaining": 4990, "resetAt": "2026-12-04T20:00:00Z" })
}

/// A page of the open pull requests of ada/widgets after `after`, ending at `end` when more
/// follow.
pub(crate) fn open_page(
    nodes: Vec<Value>,
    total: usize,
    after: Option<&str>,
    end: Option<&str>,
) -> String {
    graphql(
        "PullRequestList",
        json!({ "owner": "ada", "name": "widgets", "states": ["OPEN"], "after": after }),
        json!({
            "rateLimit": rate_limit(),
            "repository": { "pullRequests": {
                "totalCount": total, "pageInfo": page_info(end), "nodes": Value::Array(nodes)
            } }
        }),
    )
}

/// GitHub's search for `query`, answering `nodes`.
pub(crate) fn search(query: &str, nodes: Vec<Value>) -> String {
    let count = nodes.len();
    graphql(
        "SearchPullRequests",
        json!({ "search": query, "after": null }),
        json!({
            "rateLimit": rate_limit(),
            "search": {
                "issueCount": count, "pageInfo": page_info(None), "nodes": Value::Array(nodes)
            }
        }),
    )
}

/// GitHub's search for the filter `filter` on the Open tab of ada/widgets, answering
/// `nodes` with how many match open and closed (the list's one request for a filter).
pub(crate) fn filtered(filter: &str, nodes: Vec<Value>, open: usize, closed: usize) -> String {
    let query = |state: &str| {
        format!("is:pr repo:ada/widgets is:{state} {filter} archived:false sort:updated-desc")
    };
    graphql(
        "FilteredPullRequests",
        json!({ "search": query("open"), "open": query("open"), "closed": query("closed") }),
        json!({
            "rateLimit": rate_limit(),
            "search": {
                "issueCount": open, "pageInfo": page_info(None), "nodes": Value::Array(nodes)
            },
            "open": { "issueCount": open },
            "closed": { "issueCount": closed },
        }),
    )
}

/// The probe sent without a validator, answered with [`ETAG`].
pub(crate) fn probe() -> String {
    let mut answer = json!({
        "response": {
            "status": 200,
            "headers": { "etag": ETAG },
            "body": [{ "number": 12, "state": "open", "updated_at": "2026-12-03T10:00:00Z" }]
        }
    });
    answer["request"] = json!({ "method": "GET", "url": PROBE });
    answer.to_string()
}

/// The probe revalidated with [`ETAG`]: nothing changed (304, free of rate limit).
pub(crate) fn probe_unchanged() -> String {
    let mut answer = json!({ "response": { "status": 304, "headers": { "etag": ETAG } } });
    answer["request"] =
        json!({ "method": "GET", "url": PROBE, "headers": { "if-none-match": ETAG } });
    answer.to_string()
}

/// The probe sent without a validator, answered with `status` and `headers`.
fn probe_failing(status: u16, headers: Value, body: Value) -> String {
    let mut answer = exchange(json!({ "method": "GET", "url": PROBE }), status, body);
    let mut value: Value = serde_json::from_str(&answer).unwrap();
    value["response"]["headers"] = headers;
    answer = value.to_string();
    answer
}

/// What showing the screen asks: whether the repository is a fork, the probe, the first page
/// and the sidebar count's search.
fn first_show(rows: Vec<Value>, review: Vec<Value>) -> Vec<String> {
    let total = rows.len();
    vec![
        repository(),
        probe(),
        open_page(rows, total, None, None),
        search(REVIEW_SEARCH, review),
    ]
}

/// The sidebar's Actions count over `main` ([`BRANCH_RUNS`]) after `seconds` on the clock: it
/// first reads the runs [`RUN_LIST_IDLE_POLL`] after the branch is followed (at the sign-in),
/// then every [`RUN_LIST_IDLE_POLL`] while nothing runs (`screens/actions/badge.rs`). No runs.
fn badge_runs(seconds: u64) -> Vec<String> {
    let reads = seconds / RUN_LIST_IDLE_POLL.as_secs();
    (0..reads)
        .map(|_| crate::actions::runs_on_main(&[]))
        .collect()
}

/// #12 (labelled `bug`) and #11 (a draft), newest first.
fn two_rows() -> Vec<Value> {
    vec![
        labelled(12, "Add the widget"),
        draft(11, "Spin the widget faster"),
    ]
}

// ---------------------------------------------------------------------------------------
// Helpers

pub(crate) fn github_repo() -> RemoteRepo {
    RemoteRepo {
        host: "github.com".to_owned(),
        owner: "ada".to_owned(),
        name: "widgets".to_owned(),
    }
}

/// A repository with one commit whose `origin` names ada/widgets on GitHub.
pub(crate) fn widgets() -> TestRepo {
    let repo = TestRepo::script("write a.txt one\ncommit First");
    repo.git(&["remote", "add", "origin", ORIGIN]);
    repo
}

/// The app over `repo`, signed in to github.com, serving `exchanges` after the sign-in.
fn signed_in(
    repo: Option<TestRepo>,
    exchanges: Vec<String>,
    cx: &mut TestAppContext,
) -> (
    TestApp,
    std::sync::Arc<ReplayTransport>,
    &mut VisualTestContext,
) {
    let mut all = vec![viewer()];
    all.extend(exchanges);
    let (app, transport, cx) = open_app(repo, &all, None, cx);
    sign_in(cx);
    cx.run_until_parked();
    (app, transport, cx)
}

/// Draws the window again and waits for everything it started.
fn redraw(cx: &mut VisualTestContext) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

fn drawn(selector: &'static str, cx: &mut VisualTestContext) -> bool {
    redraw(cx);
    cx.debug_bounds(selector).is_some()
}

fn click(selector: &'static str, cx: &mut VisualTestContext) {
    let bounds = {
        redraw(cx);
        cx.debug_bounds(selector)
    };
    assert!(bounds.is_some(), "`{selector}` is drawn");
    if let Some(bounds) = bounds {
        cx.simulate_click(bounds.center(), Modifiers::none());
        cx.run_until_parked();
    }
}

fn press(keys: &str, cx: &mut VisualTestContext) {
    cx.simulate_keystrokes(keys);
    redraw(cx);
}

/// Ctrl+3, then a frame so the rows draw (and ask for the next page when they end).
fn show_screen(cx: &mut VisualTestContext) {
    press("ctrl-3", cx);
    redraw(cx);
}

fn current_screen(app: &TestApp, cx: &mut VisualTestContext) -> Screen {
    app.shell.read_with(cx, |shell, _| shell.screen())
}

fn list(app: &TestApp, cx: &mut VisualTestContext) -> Entity<PullRequestList> {
    app.shell.read_with(cx, |shell, cx| {
        shell
            .screen_view(Screen::PullRequests)
            .and_then(|view| view.downcast::<PullRequestsScreen>().ok())
            .expect("the Pull requests screen was built")
            .read(cx)
            .list()
            .clone()
    })
}

/// The numbers of the rows drawn, in order.
fn numbers(app: &TestApp, cx: &mut VisualTestContext) -> Vec<u64> {
    let list = list(app, cx);
    list.read_with(cx, |list, cx| {
        list.visible_rows(cx).iter().map(|row| row.number).collect()
    })
}

fn tab(app: &TestApp, cx: &mut VisualTestContext) -> PullTab {
    let list = list(app, cx);
    list.read_with(cx, |list, _| list.tab())
}

/// The notifications the Inbox polls for once an account exists; not this screen's traffic.
const NOTIFICATIONS: &str = "https://api.github.com/notifications";
/// The account's repositories, which the app lists once an account exists; not this
/// screen's traffic either.
const ACCOUNT_REPOS: &str = "https://api.github.com/user/repos";
/// The current branch's runs, which the Actions row's count reads in the background; not
/// this screen's traffic either.
const BRANCH_RUNS: &str = "/actions/runs?";

/// Whether `url` is background traffic of other features rather than this screen's.
fn elsewhere(url: &str) -> bool {
    url.contains(NOTIFICATIONS) || url.contains(ACCOUNT_REPOS) || url.contains(BRANCH_RUNS)
}

/// The requests that matched no exchange, other than [`elsewhere`].
fn unmatched(transport: &ReplayTransport) -> Vec<String> {
    transport
        .unmatched()
        .into_iter()
        .filter(|line| !elsewhere(line))
        .collect()
}

/// The exchanges not served yet, other than [`elsewhere`]: for a check in the middle of a
/// test, while background reads served for later are still to come (the end-of-test check
/// counts every exchange).
fn unused(transport: &ReplayTransport) -> Vec<String> {
    transport
        .unused()
        .into_iter()
        .filter(|line| !elsewhere(line))
        .collect()
}

/// How many requests were sent, other than [`elsewhere`].
fn asked(transport: &ReplayTransport) -> usize {
    transport
        .requests()
        .iter()
        .filter(|request| !elsewhere(request.url().as_str()))
        .count()
}

/// Requests whose URL contains `path`.
fn requests_to(transport: &ReplayTransport, path: &str) -> usize {
    transport
        .requests()
        .iter()
        .filter(|request| request.url().as_str().contains(path))
        .count()
}

/// GraphQL requests running `operation`, optionally with `search` as the search text.
fn graphql_requests(transport: &ReplayTransport, operation: &str, search: Option<&str>) -> usize {
    transport
        .requests()
        .iter()
        .filter(|request| request.url().path() == "/graphql")
        .filter_map(|request| serde_json::from_slice::<Value>(request.body_bytes()).ok())
        .filter(|body| body["operationName"] == operation)
        .filter(|body| search.is_none_or(|search| body["variables"]["search"] == search))
        .count()
}

fn data_db(cx: &mut VisualTestContext) -> std::sync::Arc<DataDb> {
    app_state(cx, |state, cx| {
        state.workspace.read(cx).services().db.clone()
    })
}

fn at(text: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(text).unwrap().to_utc()
}

/// Records every [`OpenPullRequest`] dispatched, in place of the detail opening.
fn record_opened(cx: &mut VisualTestContext) -> Rc<RefCell<Vec<OpenPullRequest>>> {
    let opened = Rc::new(RefCell::new(Vec::new()));
    let sink = opened.clone();
    cx.update(|_, cx| {
        cx.on_action(move |action: &OpenPullRequest, _| sink.borrow_mut().push(action.clone()));
    });
    opened
}

// ---------------------------------------------------------------------------------------
// The screen, its rows and refreshing

#[gpui::test]
fn the_screen_and_its_sidebar_row_need_a_github_remote_and_an_account(cx: &mut TestAppContext) {
    let mut exchanges = vec![viewer()];
    exchanges.extend(first_show(two_rows(), Vec::new()));
    let (app, transport, cx) = open_app(Some(widgets()), &exchanges, None, cx);
    let start = current_screen(&app, cx);
    assert!(!drawn("sidebar-group-GitHub", cx), "no account yet");
    assert!(!drawn("nav-PullRequests", cx));
    press("ctrl-3", cx);
    assert_eq!(current_screen(&app, cx), start, "Ctrl+3 does nothing yet");
    assert!(
        asked(&transport) == 0,
        "nothing is asked before the sign-in"
    );

    sign_in(cx);
    cx.run_until_parked();
    assert!(drawn("sidebar-group-GitHub", cx));
    click("nav-PullRequests", cx);
    redraw(cx);
    assert_eq!(current_screen(&app, cx), Screen::PullRequests);
    assert_eq!(numbers(&app, cx), [12, 11]);
    assert_eq!(unmatched(&transport), Vec::<String>::new());
}

#[gpui::test]
fn ctrl_3_lists_the_open_pull_requests_and_a_free_probe_keeps_them_fresh(cx: &mut TestAppContext) {
    let mut exchanges = first_show(two_rows(), vec![draft(11, "Spin the widget faster")]);
    // Two minutes later: the probe says nothing changed; the count's search waits for its
    // five minutes.
    exchanges.push(probe_unchanged());
    // The sidebar's Actions count reads in the background over the eight minutes below.
    exchanges.extend(badge_runs(
        (PULL_LIST_INTERVAL + PULL_LIST_INTERVAL * 3).as_secs(),
    ));
    let (app, transport, cx) = signed_in(Some(widgets()), exchanges, cx);

    show_screen(cx);
    assert_eq!(current_screen(&app, cx), Screen::PullRequests);
    assert!(drawn("pull-requests", cx));
    assert_eq!(numbers(&app, cx), [12, 11], "newest first, as GitHub sorts");
    assert!(
        !drawn("pull-unread-12", cx),
        "never opened in Lycoris: no unread dot"
    );
    assert_eq!(requests_to(&transport, PROBE), 1);
    assert_eq!(graphql_requests(&transport, "PullRequestList", None), 1);
    assert_eq!(
        graphql_requests(&transport, "SearchPullRequests", Some(REVIEW_SEARCH)),
        1,
        "the sidebar count"
    );

    cx.executor().advance_clock(PULL_LIST_INTERVAL);
    redraw(cx);
    assert_eq!(
        requests_to(&transport, PROBE),
        2,
        "revalidated after two minutes"
    );
    assert_eq!(
        graphql_requests(&transport, "PullRequestList", None),
        1,
        "a 304 from the probe spares the GraphQL query"
    );
    assert_eq!(
        graphql_requests(&transport, "SearchPullRequests", Some(REVIEW_SEARCH)),
        1,
        "the count's search runs every five minutes, not every two"
    );
    assert_eq!(numbers(&app, cx), [12, 11]);
    assert_eq!(unmatched(&transport), Vec::<String>::new());
    assert_eq!(unused(&transport), Vec::<String>::new());

    // Another screen stops the polling.
    press("ctrl-1", cx);
    let before = asked(&transport);
    cx.executor().advance_clock(PULL_LIST_INTERVAL * 3);
    redraw(cx);
    assert_ne!(current_screen(&app, cx), Screen::PullRequests);
    assert_eq!(
        asked(&transport),
        before,
        "nothing is asked while the screen is not current"
    );
}

/// Every relative age shows the full date and time on hover: here a row's
/// "updated" age, with the clock pinned so the zone is UTC.
#[gpui::test]
fn hovering_a_rows_age_shows_the_full_time(cx: &mut TestAppContext) {
    lycoris_app::clock::pin(Some(at("2026-12-04T12:00:00Z").timestamp()));
    let (_app, _transport, cx) = signed_in(Some(widgets()), first_show(two_rows(), vec![]), cx);
    show_screen(cx);
    let tooltip = "tooltip Thu, Dec 3, 2026 at 10:00 UTC";
    assert!(!drawn(tooltip, cx));

    let age = cx
        .debug_bounds("pull-updated-12")
        .expect("the age is drawn");
    cx.simulate_mouse_move(age.center(), None, Modifiers::none());
    cx.executor().advance_clock(Duration::from_secs(1));
    assert!(drawn(tooltip, cx), "the full time, after the hover delay");
    lycoris_app::clock::pin(None);
}

/// Right-clicking a row selects it and opens its menu: "Copy link" copies the
/// pull request's page; Shift+F10 opens the same menu for the selection.
#[gpui::test]
fn a_rows_menu_copies_its_link_and_opens_it_on_github(cx: &mut TestAppContext) {
    let (_app, _transport, cx) = signed_in(Some(widgets()), first_show(two_rows(), vec![]), cx);
    show_screen(cx);
    let row = cx.debug_bounds("pull-row-1").expect("#11 is drawn");
    cx.simulate_mouse_down(row.center(), gpui::MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(row.center(), gpui::MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    press("c o p enter", cx);
    assert_eq!(
        cx.read_from_clipboard()
            .and_then(|item| item.text())
            .as_deref(),
        Some("https://github.com/ada/widgets/pull/11")
    );

    press("shift-f10", cx);
    // From the keyboard the menu starts on Open; "o" moves on to Open on GitHub.
    press("o enter", cx);
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://github.com/ada/widgets/pull/11"),
        "the menu acts on the row right-clicked last"
    );
}

#[gpui::test]
fn the_next_page_loads_when_the_last_row_comes_into_view(cx: &mut TestAppContext) {
    let exchanges = vec![
        repository(),
        probe(),
        open_page(two_rows(), 3, None, Some("Y3Vyc29yOjI=")),
        open_page(
            vec![node(10, "Paint the widget")],
            3,
            Some("Y3Vyc29yOjI="),
            None,
        ),
        search(REVIEW_SEARCH, Vec::new()),
    ];
    let (app, transport, cx) = signed_in(Some(widgets()), exchanges, cx);

    show_screen(cx);
    redraw(cx);
    assert_eq!(numbers(&app, cx), [12, 11, 10]);
    assert_eq!(
        graphql_requests(&transport, "PullRequestList", None),
        2,
        "one request per page"
    );
    assert!(!drawn("pull-list-more", cx), "no more pages: no footer row");
    assert_eq!(unmatched(&transport), Vec::<String>::new());
}

// ---------------------------------------------------------------------------------------
// Tabs and the filter

#[gpui::test]
fn ctrl_tab_and_the_filter_ask_github_search(cx: &mut TestAppContext) {
    let asked = "is:pr repo:ada/widgets is:open label:bug widget archived:false sort:updated-desc";
    let mut exchanges = first_show(two_rows(), vec![draft(11, "Spin the widget faster")]);
    exchanges.extend([
        // The tab's own scope revalidates the search the count made.
        search(REVIEW_SEARCH, vec![draft(11, "Spin the widget faster")]),
        // Back on Open: the cached list, revalidated by the probe.
        probe_unchanged(),
        // Closed (nothing closed yet), then Open again.
        probe(),
        graphql(
            "PullRequestList",
            json!({ "owner": "ada", "name": "widgets", "states": ["CLOSED", "MERGED"], "after": null }),
            json!({
                "rateLimit": rate_limit(),
                "repository": { "pullRequests": {
                    "totalCount": 0, "pageInfo": page_info(None), "nodes": []
                } }
            }),
        ),
        probe_unchanged(),
        // The filter: GitHub also matches #9 by its body, which the rows here cannot.
        filtered(
            "label:bug widget",
            vec![labelled(12, "Add the widget"), labelled(9, "Fix the crash")],
            2,
            7,
        ),
    ]);
    let (app, transport, cx) = signed_in(Some(widgets()), exchanges, cx);
    show_screen(cx);
    assert_eq!(numbers(&app, cx), [12, 11]);

    press("ctrl-tab", cx);
    assert_eq!(tab(&app, cx), PullTab::NeedsMyReview);
    assert_eq!(numbers(&app, cx), [11]);
    press("ctrl-shift-tab", cx);
    assert_eq!(tab(&app, cx), PullTab::Open);
    assert_eq!(numbers(&app, cx), [12, 11]);
    press("ctrl-shift-tab", cx);
    assert_eq!(tab(&app, cx), PullTab::Closed, "wraps around");
    press("ctrl-tab", cx);
    assert_eq!(tab(&app, cx), PullTab::Open);

    // `/` goes to the filter; Tab takes the completion GitHub's labels offer.
    press("/", cx);
    cx.simulate_input("label:b");
    redraw(cx);
    assert!(drawn("pull-filter-completions", cx));
    press("tab", cx);
    let filter_text = list(&app, cx).read_with(cx, PullRequestList::filter_text);
    assert_eq!(filter_text, "label:bug");
    assert!(!drawn("pull-filter-completions", cx));
    assert_eq!(
        numbers(&app, cx),
        [12],
        "the whole list is here and carries its labels: it answers at once"
    );

    // A word could be in a body, which only GitHub reads.
    cx.simulate_input(" widget");
    redraw(cx);
    assert_eq!(
        numbers(&app, cx),
        [12],
        "the loaded rows narrow at once while GitHub is asked"
    );
    assert_eq!(
        graphql_requests(&transport, "FilteredPullRequests", None),
        0,
        "not before typing pauses"
    );

    cx.executor().advance_clock(FILTER_PAUSE);
    redraw(cx);
    assert_eq!(
        graphql_requests(&transport, "FilteredPullRequests", Some(asked)),
        1
    );
    assert_eq!(
        numbers(&app, cx),
        [12, 9],
        "GitHub's answer replaces the narrowing"
    );
    let counts = list(&app, cx).read_with(cx, PullRequestList::tab_counts);
    assert_eq!(
        counts,
        [Some(2), Some(7)],
        "one request brought the counts too"
    );
    assert_eq!(unmatched(&transport), Vec::<String>::new());
    assert_eq!(transport.unused(), Vec::<String>::new());
}

// ---------------------------------------------------------------------------------------
// Opening and checking out

#[gpui::test]
fn enter_opens_the_selected_pull_request_and_clears_its_unread_dot(cx: &mut TestAppContext) {
    let (_app, transport, cx) = signed_in(Some(widgets()), first_show(two_rows(), Vec::new()), cx);
    let db = data_db(cx);
    // #12 was opened before its last update; #11 never was.
    mark_pull_viewed(&db, &github_repo(), 12, at("2026-12-02T08:00:00Z")).unwrap();
    let opened = record_opened(cx);

    show_screen(cx);
    assert!(drawn("pull-unread-12", cx), "updated since it was opened");
    assert!(!drawn("pull-unread-11", cx), "never opened: no dot");

    press("down", cx);
    press("enter", cx);
    assert_eq!(
        *opened.borrow(),
        [OpenPullRequest {
            repo: github_repo(),
            number: 12
        }]
    );
    assert!(!drawn("pull-unread-12", cx), "opening it marks it read");
    let viewed = pull_views(&db, &github_repo()).unwrap();
    assert!(
        viewed
            .get(&12)
            .is_some_and(|at| *at > Utc.with_ymd_and_hms(2026, 12, 3, 10, 0, 0).unwrap()),
        "the view is stored for the next run: {viewed:?}"
    );

    press("down", cx);
    press("enter", cx);
    assert_eq!(opened.borrow().last().map(|open| open.number), Some(11));
    assert_eq!(unmatched(&transport), Vec::<String>::new());
}

/// A remote on which alice pushed `fix-login`, and my clone on `main` without it. My `origin`
/// names GitHub; fetches reach the bare remote through `insteadOf`.
fn alice_pushed_a_branch() -> (TestRepo, TestRepo) {
    let origin = TestRepo::new_bare();
    let alice = TestRepo::clone_of(&origin);
    alice.run(
        "write a.txt base
         commit Start the project
         git push -q origin HEAD
         switch -c fix-login
         write login.txt redirect fixed
         commit Fix the login redirect
         git push -q origin fix-login",
    );
    let repo = TestRepo::clone_of(&origin);
    repo.git(&["remote", "set-url", "origin", ORIGIN]);
    let rewrite = format!("url.{}.insteadOf", origin.path().display());
    repo.git(&["config", "--global", &rewrite, ORIGIN]);
    (origin, repo)
}

/// What following `branch` of ada/widgets, its tip `tip`, asks GitHub (the branch's pull
/// request indicator and its checks, and the branch's rules): the pull requests from
/// that head are `pulls`; no checks, no rules.
fn followed(branch: &str, tip: &str, pulls: Value) -> Vec<String> {
    let commit = format!("https://api.github.com/repos/ada/widgets/commits/{tip}");
    vec![
        get(
            &format!(
                "https://api.github.com/repos/ada/widgets/pulls?head=ada%3A{branch}&state=all&sort=updated&direction=desc&per_page=10"
            ),
            pulls,
        ),
        get(
            &format!("{commit}/check-runs?per_page=100"),
            json!({ "total_count": 0, "check_runs": [] }),
        ),
        get(
            &format!("{commit}/status?per_page=100"),
            json!({ "state": "pending", "statuses": [] }),
        ),
        no_rules(branch),
    ]
}

#[gpui::test]
fn ctrl_enter_checks_out_the_selected_pull_request(cx: &mut TestAppContext) {
    let (origin, repo) = alice_pushed_a_branch();
    let head = origin.rev_parse("fix-login");
    let mut fix = node(31, "Fix the login redirect");
    fix["headRefName"] = json!("fix-login");
    fix["headRefOid"] = json!(head);
    let mut exchanges = first_show(vec![fix, node(30, "Tidy the README")], Vec::new());
    // The clone's `main` is followed from the start, `fix-login` once checked out.
    exchanges.extend(followed("main", &origin.rev_parse("main"), json!([])));
    exchanges.extend(followed(
        "fix-login",
        &head,
        json!([{
            "number": 31, "title": "Fix the login redirect", "state": "open", "draft": false,
            "html_url": "https://github.com/ada/widgets/pull/31", "user": { "login": "alice" },
            "base": { "ref": "main" },
            "head": { "ref": "fix-login", "sha": head,
                "repo": { "name": "widgets", "owner": { "login": "ada" } } },
            "updated_at": "2026-12-04T09:00:00Z", "merged_at": null
        }]),
    ));
    let (app, transport, cx) = signed_in(Some(repo), exchanges, cx);
    show_screen(cx);

    press("ctrl-enter", cx);
    assert_eq!(
        app.repo().git(&["branch", "--show-current"]).trim(),
        "main",
        "nothing selected: nothing checked out"
    );
    press("down", cx);
    press("ctrl-enter", cx);
    assert_eq!(
        app.repo().git(&["branch", "--show-current"]).trim(),
        "fix-login"
    );
    assert_eq!(app.repo().rev_parse("HEAD"), head);
    assert_eq!(app.repo().read("login.txt"), b"redirect fixed\n");
    // The checkout goes through git alone (the branch's pull request indicator asks GitHub
    // about the new branch on its own).
    assert_eq!(graphql_requests(&transport, "PullRequestList", None), 1);
}

// ---------------------------------------------------------------------------------------
// States

/// Each row shows its line counts beside the title, as History's commit rows do; a row read
/// back from a cache written before the counts were asked for shows none rather than "+0 −0".
#[gpui::test]
fn a_row_shows_its_diffstat_when_github_sent_one(cx: &mut TestAppContext) {
    let mut cached = draft(11, "Spin the widget faster");
    for field in ["additions", "deletions", "changedFiles"] {
        cached.as_object_mut().map(|row| row.remove(field));
    }
    let rows = vec![labelled(12, "Add the widget"), cached];
    let (_app, _transport, cx) = signed_in(Some(widgets()), first_show(rows, Vec::new()), cx);
    show_screen(cx);
    assert!(drawn("pull-diffstat-12", cx), "#12 came with +46 −15");
    assert!(!drawn("pull-diffstat-11", cx), "#11 has no counts to show");
}

#[gpui::test]
fn an_empty_list_says_so(cx: &mut TestAppContext) {
    let (app, _transport, cx) = signed_in(Some(widgets()), first_show(Vec::new(), Vec::new()), cx);
    show_screen(cx);
    assert_eq!(numbers(&app, cx), Vec::<u64>::new());
    assert!(drawn("pull-list-empty", cx));
    assert!(!drawn("pull-list-loading", cx));
}

#[gpui::test]
fn a_failed_first_load_fills_the_list_and_retry_now_asks_again(cx: &mut TestAppContext) {
    let server_error = || probe_failing(502, json!({}), json!({ "message": "Server Error" }));
    let exchanges = vec![
        repository(),
        server_error(),
        server_error(),
        server_error(),
        search(REVIEW_SEARCH, Vec::new()),
        probe(),
        open_page(two_rows(), 2, None, None),
    ];
    let (app, transport, cx) = signed_in(Some(widgets()), exchanges, cx);
    show_screen(cx);
    // GitHub failing on its side is retried quietly twice (2 s, 8 s) before it is named.
    assert!(!drawn("pull-list-problem", cx));
    cx.executor().advance_clock(Duration::from_secs(2));
    redraw(cx);
    assert!(!drawn("pull-list-problem", cx));
    cx.executor().advance_clock(Duration::from_secs(8));
    redraw(cx);
    assert!(drawn("pull-list-problem", cx));
    assert_eq!(numbers(&app, cx), Vec::<u64>::new());

    click("pull-list-retry", cx);
    redraw(cx);
    assert_eq!(numbers(&app, cx), [12, 11]);
    assert!(!drawn("pull-list-problem", cx));
    assert_eq!(unmatched(&transport), Vec::<String>::new());
}

#[gpui::test]
fn the_rate_limit_keeps_the_rows_under_a_banner_and_stops_asking(cx: &mut TestAppContext) {
    let reset = Utc::now().timestamp() + 3600;
    let mut exchanges = first_show(two_rows(), Vec::new());
    exchanges.push(search(REVIEW_SEARCH, Vec::new()));
    let mut limited: Value = serde_json::from_str(&probe_failing(
        403,
        json!({
            "x-ratelimit-limit": "5000",
            "x-ratelimit-remaining": "0",
            "x-ratelimit-reset": reset.to_string(),
            "x-ratelimit-resource": "core"
        }),
        json!({ "message": "API rate limit exceeded for user ID 1." }),
    ))
    .unwrap();
    limited["request"]["headers"] = json!({ "if-none-match": ETAG });
    exchanges.push(limited.to_string());
    // The count's search (GraphQL, another budget than the probe's) runs every five minutes.
    exchanges.push(search(REVIEW_SEARCH, Vec::new()));
    // The sidebar's Actions count reads in the background over the twelve minutes below.
    exchanges.extend(badge_runs(
        (PULL_LIST_INTERVAL + PULL_LIST_INTERVAL * 5).as_secs(),
    ));
    let (app, transport, cx) = signed_in(Some(widgets()), exchanges, cx);
    show_screen(cx);
    assert!(!drawn("pull-list-banner", cx));

    cx.executor().advance_clock(PULL_LIST_INTERVAL);
    redraw(cx);
    assert!(drawn("pull-list-banner", cx), "the limit is reported");
    assert_eq!(numbers(&app, cx), [12, 11], "the cached rows stay");
    let probes = requests_to(&transport, PROBE);

    cx.executor().advance_clock(PULL_LIST_INTERVAL * 5);
    redraw(cx);
    assert_eq!(
        requests_to(&transport, PROBE),
        probes,
        "nothing more is asked before the limit resets"
    );
}

#[gpui::test]
fn a_repository_the_account_cannot_see_says_so(cx: &mut TestAppContext) {
    let exchanges = vec![
        repository(),
        probe_failing(404, json!({}), json!({ "message": "Not Found" })),
        search(REVIEW_SEARCH, Vec::new()),
        // The sidebar count's search, five minutes later.
        search(REVIEW_SEARCH, Vec::new()),
        // The sidebar's Actions count, two minutes after the sign-in: the account cannot see
        // the runs either, so they are not asked again.
        exchange(
            json!({ "method": "GET",
                    "url": "https://api.github.com/repos/ada/widgets/actions/runs?branch=main&per_page=50&page=1" }),
            404,
            json!({ "message": "Not Found" }),
        ),
    ];
    let (app, transport, cx) = signed_in(Some(widgets()), exchanges, cx);
    show_screen(cx);
    assert!(drawn("pull-list-no-access", cx));
    assert_eq!(numbers(&app, cx), Vec::<u64>::new());

    let before = requests_to(&transport, PROBE);
    cx.executor().advance_clock(PULL_LIST_INTERVAL * 3);
    redraw(cx);
    assert_eq!(
        requests_to(&transport, PROBE),
        before,
        "no access is not polled again (the sidebar count's search still is)"
    );
}

// ---------------------------------------------------------------------------------------
// The dashboard

pub(crate) const MINE: &str = "is:pr is:open author:@me archived:false sort:updated-desc";

/// The four fixed sections' searches: one review request in octo-org/runner, four pull
/// requests of mine in mixed states, nothing assigned or mentioning me.
pub(crate) fn dashboard_searches() -> Vec<String> {
    let mut runner = node(77, "Parse SGR colours in logs");
    runner["repository"] = json!({ "name": "runner", "owner": { "login": "octo-org" } });
    let mut waiting = node(4, "Waiting for review");
    waiting["commits"] =
        json!({ "nodes": [{ "commit": { "statusCheckRollup": rollup("PENDING") } }] });
    let mut ready = node(1, "Ready to go");
    ready["reviewDecision"] = json!("APPROVED");
    let mut changes = node(2, "Asked for changes");
    changes["reviewDecision"] = json!("CHANGES_REQUESTED");
    let mut failing = node(3, "Red checks");
    failing["commits"] =
        json!({ "nodes": [{ "commit": { "statusCheckRollup": rollup("FAILURE") } }] });
    vec![
        search(
            "is:pr is:open review-requested:@me archived:false sort:updated-desc",
            vec![runner],
        ),
        search(MINE, vec![waiting, ready, changes, failing]),
        search(
            "is:pr is:open assignee:@me archived:false sort:updated-desc",
            Vec::new(),
        ),
        search(
            "is:pr is:open mentions:@me archived:false sort:updated-desc",
            Vec::new(),
        ),
    ]
}

/// The dashboard in a window of its own, focused, after its first frame.
fn open_dashboard(cx: &mut VisualTestContext) -> (Entity<Dashboard>, VisualTestContext) {
    let window: WindowHandle<Dashboard> = cx.add_window(Dashboard::new);
    let dashboard = window.root(cx).unwrap();
    let mut dcx = VisualTestContext::from_window(window.into(), cx);
    dcx.update(|window, cx| dashboard.read(cx).focus_handle(cx).focus(window, cx));
    redraw(&mut dcx);
    redraw(&mut dcx);
    (dashboard, dcx)
}

fn dashboard_numbers(dashboard: &Entity<Dashboard>, cx: &mut VisualTestContext) -> Vec<u64> {
    dashboard.read_with(cx, |dashboard, cx| {
        dashboard
            .visible_rows(cx)
            .iter()
            .map(|row| row.number)
            .collect()
    })
}

#[gpui::test]
fn the_dashboard_runs_one_search_per_section_and_groups_my_pull_requests(cx: &mut TestAppContext) {
    let mut exchanges = dashboard_searches();
    exchanges.extend(dashboard_searches());
    // No repository: the first-run screen lists the account's repositories.
    exchanges.push(crate::inbox::no_repositories());
    let (_app, transport, cx) = signed_in(None, exchanges, cx);
    let opened = record_opened(cx);
    let (dashboard, mut dcx) = open_dashboard(cx);

    assert_eq!(
        dashboard.read_with(&dcx, |dashboard, _| dashboard.section_labels()),
        ["Needs your review", "Yours", "Assigned to you", "Mentioned"]
    );
    assert_eq!(graphql_requests(&transport, "SearchPullRequests", None), 4);
    assert_eq!(dashboard_numbers(&dashboard, &mut dcx), [77]);

    press("ctrl-tab", &mut dcx);
    assert_eq!(
        dashboard_numbers(&dashboard, &mut dcx),
        [1, 2, 3, 4],
        "ready to merge, changes requested, checks failing, then the rest"
    );
    press("ctrl-shift-tab", &mut dcx);
    press("ctrl-shift-tab", &mut dcx);
    assert!(
        dashboard_numbers(&dashboard, &mut dcx).is_empty(),
        "wrapped around to Mentioned"
    );
    assert!(drawn("pull-list-empty", &mut dcx));

    press("ctrl-tab", &mut dcx);
    press("down", &mut dcx);
    press("enter", &mut dcx);
    assert_eq!(
        *opened.borrow(),
        [OpenPullRequest {
            repo: RemoteRepo {
                host: "github.com".to_owned(),
                owner: "octo-org".to_owned(),
                name: "runner".to_owned(),
            },
            number: 77,
        }]
    );

    // Every five minutes while shown, not every two.
    dcx.executor().advance_clock(PULL_LIST_INTERVAL);
    redraw(&mut dcx);
    assert_eq!(graphql_requests(&transport, "SearchPullRequests", None), 4);
    dcx.executor()
        .advance_clock(DASHBOARD_INTERVAL.saturating_sub(PULL_LIST_INTERVAL));
    redraw(&mut dcx);
    assert_eq!(graphql_requests(&transport, "SearchPullRequests", None), 8);
    assert_eq!(unmatched(&transport), Vec::<String>::new());
}

/// Opens Settings on Accounts.
fn open_accounts(app: &TestApp, cx: &mut VisualTestContext) {
    cx.simulate_keystrokes("ctrl-,");
    cx.run_until_parked();
    let screen = app.shell.read_with(cx, |shell, _| {
        shell
            .screen_view(Screen::Settings)
            .and_then(|view| view.downcast::<SettingsScreen>().ok())
            .expect("the settings screen is shown")
    });
    screen.update_in(cx, |screen, window, cx| {
        screen.show_page(Page::Accounts, window, cx);
    });
    redraw(cx);
}

fn saved_queries(cx: &mut VisualTestContext) -> Vec<(String, String)> {
    app_state(cx, |state, cx| {
        state
            .settings
            .read(cx)
            .settings()
            .github
            .saved_queries
            .iter()
            .map(|query| (query.name.clone(), query.query.clone()))
            .collect()
    })
}

#[gpui::test]
fn saved_queries_are_added_edited_and_deleted_from_settings(cx: &mut TestAppContext) {
    let bugs = "is:pr label:bug archived:false sort:updated-desc";
    let mut exchanges = dashboard_searches();
    exchanges.push(search(bugs, vec![labelled(12, "Add the widget")]));
    // No repository: the first-run screen lists the account's repositories.
    exchanges.push(crate::inbox::no_repositories());
    let (app, transport, cx) = signed_in(None, exchanges, cx);
    let (dashboard, mut dcx) = open_dashboard(cx);

    open_accounts(&app, cx);
    click("saved-query-add", cx);
    // An empty search is refused in place.
    click("saved-query-save", cx);
    assert_eq!(saved_queries(cx), Vec::<(String, String)>::new());
    cx.simulate_input("Bugs");
    redraw(cx);
    let dialog_query = dialog::<SavedQueryDialog>(&app, cx)
        .expect("the dialog stays open")
        .read_with(cx, |dialog, _| dialog.query_field().clone());
    dialog_query.update_in(cx, |field, window, cx| {
        field.focus_handle(cx).focus(window, cx);
    });
    cx.simulate_input("label:bug");
    press("enter", cx);
    assert_eq!(
        saved_queries(cx),
        [("Bugs".to_owned(), "label:bug".to_owned())]
    );
    let settings = std::fs::read_to_string(app.dirs.paths.config.join("settings.toml")).unwrap();
    assert!(
        settings.contains("[[github.saved_queries]]") && settings.contains("label:bug"),
        "written to settings.toml:\n{settings}"
    );

    redraw(&mut dcx);
    assert_eq!(
        dashboard
            .read_with(&dcx, |dashboard, _| dashboard.section_labels())
            .last()
            .cloned(),
        Some("Bugs".to_owned()),
        "a section of its own"
    );
    dashboard.update(&mut dcx, |dashboard, cx| dashboard.select_section(4, cx));
    redraw(&mut dcx);
    assert_eq!(dashboard_numbers(&dashboard, &mut dcx), [12]);

    // Rename it from its Edit button, then delete it.
    redraw(cx);
    click("saved-query-edit-0", cx);
    let name = dialog::<SavedQueryDialog>(&app, cx)
        .expect("the edit dialog opened")
        .read_with(cx, |dialog, _| dialog.name_field().clone());
    name.update_in(cx, |field, _, cx| field.set_text("Open bugs", cx));
    click("saved-query-save", cx);
    assert_eq!(
        saved_queries(cx),
        [("Open bugs".to_owned(), "label:bug".to_owned())]
    );
    redraw(&mut dcx);
    assert_eq!(
        graphql_requests(&transport, "SearchPullRequests", Some(bugs)),
        1,
        "a new name keeps the section's search"
    );

    click("saved-query-edit-0", cx);
    click("saved-query-delete", cx);
    assert_eq!(saved_queries(cx), Vec::<(String, String)>::new());
    redraw(&mut dcx);
    assert_eq!(
        dashboard.read_with(&dcx, |dashboard, _| dashboard.section_labels().len()),
        4
    );
    assert_eq!(unmatched(&transport), Vec::<String>::new());
}

// ---------------------------------------------------------------------------------------
// Loading

/// A list built while its screen was hidden (a repository switch elsewhere) asks GitHub
/// quietly when the screen shows: no event comes from the feed, yet the skeleton follows the
/// loading delay, because the loading state is read while drawing; the rows replace it.
#[gpui::test]
fn a_list_switched_while_hidden_shows_its_skeleton_while_github_is_slow(cx: &mut TestAppContext) {
    let gadgets = |exchanges: Vec<String>| -> Vec<String> {
        exchanges
            .into_iter()
            .map(|exchange| exchange.replace("widgets", "gadgets"))
            .collect()
    };
    let mut exchanges = first_show(two_rows(), vec![]);
    exchanges.extend(gadgets(first_show(two_rows(), vec![])));
    let (app, gate, cx) = crate::pull_request_detail::gated_over(exchanges, cx);
    show_screen(cx);
    assert_eq!(numbers(&app, cx), vec![12, 11]);

    // Elsewhere, the user opens ada/gadgets: the hidden list follows it, cold.
    press("ctrl-1", cx);
    let other = TestRepo::script("write a.txt one\ncommit First");
    other.git(&[
        "remote",
        "add",
        "origin",
        "https://github.com/ada/gadgets.git",
    ]);
    cx.update(|_, cx| lycoris_app::repositories::add_folder(other.path().to_owned(), cx));
    cx.run_until_parked();
    let followed = list(&app, cx).read_with(cx, |list, _| list.repository().cloned());
    assert_eq!(followed.map(|repo| repo.name).as_deref(), Some("gadgets"));

    gate.hold();
    show_screen(cx);
    assert!(gate.waiting() > 0, "the list asked GitHub");
    assert!(
        !drawn("pull-list-loading", cx),
        "no skeleton in the first moment"
    );
    cx.executor()
        .advance_clock(lycoris_theme::motion::LOADING_DELAY + Duration::from_millis(10));
    assert!(
        drawn("pull-list-loading", cx),
        "the skeleton shows once the delay is over"
    );

    gate.release();
    cx.run_until_parked();
    assert!(!drawn("pull-list-loading", cx));
    assert_eq!(numbers(&app, cx), vec![12, 11]);
}

/// Going back to a repository within a few minutes does not ask GitHub again
/// whether it is a fork: the first answer is kept (`REPOSITORY_ANSWER_TTL`).
#[gpui::test]
fn switching_back_to_a_repository_does_not_ask_whether_it_is_a_fork_again(cx: &mut TestAppContext) {
    let mut exchanges = first_show(two_rows(), vec![]);
    exchanges.push(repository().replace("widgets", "gadgets"));
    let (app, transport, cx) = signed_in(Some(widgets()), exchanges, cx);
    show_screen(cx);
    let widgets_id = crate::support::active_model(cx)
        .expect("a repository is active")
        .read_with(cx, |model, _| model.id);
    let lookups = |name: &str, transport: &ReplayTransport| {
        let path = format!("/repos/ada/{name}");
        transport
            .requests()
            .iter()
            .filter(|request| request.method().as_str() == "GET" && request.url().path() == path)
            .count()
    };
    assert_eq!(lookups("widgets", &transport), 1);

    // Elsewhere, the user opens ada/gadgets, then goes back to ada/widgets.
    press("ctrl-1", cx);
    let other = TestRepo::script("write a.txt one\ncommit First");
    other.git(&[
        "remote",
        "add",
        "origin",
        "https://github.com/ada/gadgets.git",
    ]);
    cx.update(|_, cx| lycoris_app::repositories::add_folder(other.path().to_owned(), cx));
    cx.run_until_parked();
    let followed = list(&app, cx).read_with(cx, |list, _| list.repository().cloned());
    assert_eq!(followed.map(|repo| repo.name).as_deref(), Some("gadgets"));
    let workspace = app_state(cx, |state, _| state.workspace.clone());
    workspace.update(cx, |workspace, cx| workspace.activate(widgets_id, cx));
    cx.run_until_parked();
    let followed = list(&app, cx).read_with(cx, |list, _| list.repository().cloned());
    assert_eq!(followed.map(|repo| repo.name).as_deref(), Some("widgets"));

    assert_eq!(lookups("gadgets", &transport), 1);
    assert_eq!(
        lookups("widgets", &transport),
        1,
        "asked once, not on the way back"
    );
}

// ---------------------------------------------------------------------------------------
// Switching without blanks

/// A tab visited before keeps its feed: going back draws its rows in the same turn, before
/// any cache read or request could finish, and only the other tab's feed is kept aside.
#[gpui::test]
fn going_back_to_a_tab_draws_its_rows_at_once(cx: &mut TestAppContext) {
    let mut exchanges = first_show(two_rows(), vec![draft(11, "Spin the widget faster")]);
    exchanges.extend([
        search(REVIEW_SEARCH, vec![draft(11, "Spin the widget faster")]),
        probe_unchanged(),
    ]);
    let (app, transport, cx) = signed_in(Some(widgets()), exchanges, cx);
    show_screen(cx);
    press("ctrl-tab", cx);
    assert_eq!(numbers(&app, cx), [11]);

    cx.dispatch_action(lycoris_app::pull_request_list::PreviousTab);
    // Nothing has run on the executors since the switch.
    assert_eq!(tab(&app, cx), PullTab::Open);
    assert_eq!(
        numbers(&app, cx),
        [12, 11],
        "the kept rows, in the same turn"
    );
    let kept = list(&app, cx).read_with(cx, |list, _| list.kept_feeds());
    assert_eq!(kept, 1, "the review tab's feed waits aside");
    cx.run_until_parked();
    assert_eq!(unmatched(&transport), Vec::<String>::new());
}

/// Once start-up is done, the GitHub list screens' cached first pages of the active
/// repository are read ahead, and again for a repository opened
/// later, once its remotes are known.
#[gpui::test]
fn the_list_screens_are_warmed_once_start_up_is_done(cx: &mut TestAppContext) {
    let (_app, _transport, cx) = signed_in(Some(widgets()), vec![], cx);
    let warmed = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| lycoris_app::pull_request_list::warmed_repository(cx))
            .map(|repo| repo.name)
    };
    assert_eq!(warmed(cx), None, "nothing during start-up");
    cx.executor()
        .advance_clock(lycoris_app::pull_request_list::WARM_DELAY);
    cx.run_until_parked();
    assert_eq!(warmed(cx).as_deref(), Some("widgets"));

    let other = TestRepo::script("write a.txt one\ncommit First");
    other.git(&[
        "remote",
        "add",
        "origin",
        "https://github.com/ada/gadgets.git",
    ]);
    cx.update(|_, cx| lycoris_app::repositories::add_folder(other.path().to_owned(), cx));
    cx.run_until_parked();
    assert_eq!(warmed(cx).as_deref(), Some("gadgets"));
}

/// Listing pull requests reads the repository once (to find a fork's parent); Actions takes
/// what the account may do there from that answer instead of reading it again.
#[gpui::test]
fn actions_take_the_accounts_access_from_the_lists_read_of_the_repository(cx: &mut TestAppContext) {
    use crate::actions::{failed_job_log, failed_run, run, runs_on_main, workflows};
    let runs = [run(30, 5, "completed", Some("failure"))];
    let mut exchanges = first_show(two_rows(), Vec::new());
    // The screen's list and the sidebar badge share one poller: one read of the runs.
    exchanges.extend([runs_on_main(&runs), workflows()]);
    exchanges.extend(failed_run());
    exchanges.extend(failed_job_log());
    let (_app, transport, cx) = signed_in(Some(widgets()), exchanges, cx);
    show_screen(cx);
    press("ctrl-5", cx);
    assert!(
        drawn("actions-rerun-failed", cx),
        "the account may push, as the list's read said"
    );
    let reads = transport
        .requests()
        .iter()
        .filter(|request| request.url().as_str() == "https://api.github.com/repos/ada/widgets")
        .count();
    assert_eq!(reads, 1, "the repository is read once");
}

/// A refresh of the sidebar's review count that changes no count draws nothing:
/// here the search finds the same pull request, retitled.
#[gpui::test]
fn a_review_count_refresh_that_changes_no_count_draws_nothing(cx: &mut TestAppContext) {
    let mut exchanges = first_show(two_rows(), vec![draft(11, "Spin the widget faster")]);
    // The list's probe every two minutes: unchanged.
    exchanges.push(probe_unchanged());
    exchanges.push(probe_unchanged());
    exchanges.push(search(
        REVIEW_SEARCH,
        vec![draft(11, "Spin the widget faster, please")],
    ));
    exchanges.extend(badge_runs(PULL_SEARCH_INTERVAL.as_secs()));
    let (app, transport, cx) = signed_in(Some(widgets()), exchanges, cx);
    show_screen(cx);
    // The sidebar's Actions count first answers two minutes after the sign-in, and its first
    // answer is drawn (a new badge): counted from after it.
    cx.executor().advance_clock(RUN_LIST_IDLE_POLL);
    cx.run_until_parked();
    let redraws = Rc::new(std::cell::Cell::new(0));
    let counter = Rc::clone(&redraws);
    let _watch =
        cx.update(|_, cx| cx.observe(&app.shell, move |_, _| counter.set(counter.get() + 1)));
    cx.executor()
        .advance_clock(PULL_SEARCH_INTERVAL.saturating_sub(RUN_LIST_IDLE_POLL));
    cx.run_until_parked();
    assert_eq!(
        graphql_requests(&transport, "SearchPullRequests", Some(REVIEW_SEARCH)),
        2,
        "the count was searched again"
    );
    assert_eq!(
        redraws.get(),
        0,
        "still one to review: the window isn't drawn"
    );
}

/// In a narrow window a row's title keeps the room: its labels collapse to
/// their count, and a long head branch gives way before "→ base", which stays readable.
#[gpui::test]
fn a_narrow_row_keeps_its_title_and_where_it_merges(cx: &mut TestAppContext) {
    let mut row = node(12, "fix(server): confine the widget to its own process");
    row["labels"] = json!({ "totalCount": 2, "nodes": [
        { "name": "bug", "color": "d73a4a" }, { "name": "needs-review", "color": "0e8a16" }
    ] });
    row["headRefName"] = json!("monalisa/a-very-long-branch-name-that-goes-on-and-on-and-on");
    let (_app, _transport, cx) = signed_in(Some(widgets()), first_show(vec![row], Vec::new()), cx);
    cx.simulate_resize(gpui::size(gpui::px(1920.), gpui::px(900.)));
    show_screen(cx);
    let bounds = |selector: &'static str, cx: &mut VisualTestContext| {
        redraw(cx);
        cx.debug_bounds(selector)
            .unwrap_or_else(|| panic!("`{selector}` is drawn"))
    };
    let wide_labels = bounds("pull-labels-12", cx).size.width;

    cx.simulate_resize(lycoris_theme::metrics::WINDOW_MIN_SIZE);
    let labels = bounds("pull-labels-12", cx);
    assert!(
        labels.size.width < wide_labels / 2.,
        "two chips ({wide_labels:?}) collapse to \"2 labels\" ({:?})",
        labels.size.width
    );
    let base = bounds("pull-base-12", cx);
    let row = bounds("pull-row-0", cx);
    assert!(
        base.right() <= row.right() && base.size.width > gpui::px(0.),
        "\"→ main\" stays inside the row: {base:?} in {row:?}"
    );
}

/// A long base (a stacked pull request's) takes at most half the branch line, so a long head
/// beside it is still readable instead of shrinking to one letter.
#[gpui::test]
fn a_long_base_leaves_the_head_half_the_branch_line(cx: &mut TestAppContext) {
    let mut row = node(12, "feat: manage servers in Settings");
    row["headRefName"] = json!("monalisa/a-very-long-branch-name-that-goes-on-and-on-and-on");
    row["baseRefName"] = json!("monalisa/a-stacked-base-branch-that-is-long-as-well");
    let (_app, _transport, cx) = signed_in(Some(widgets()), first_show(vec![row], Vec::new()), cx);
    cx.simulate_resize(lycoris_theme::metrics::WINDOW_MIN_SIZE);
    show_screen(cx);
    redraw(cx);
    let head = cx.debug_bounds("pull-head-12").expect("the head is drawn");
    let base = cx.debug_bounds("pull-base-12").expect("the base is drawn");
    assert!(
        head.size.width + gpui::px(1.) >= base.size.width,
        "the head ({:?}) keeps as much room as the base ({:?})",
        head.size.width,
        base.size.width
    );
    assert!(base.size.width > gpui::px(0.), "\"→ base\" is still shown");
}

/// On a very wide window the list keeps to the page width, centred, so a row's diffstat and
/// branch stay near its title instead of at the far edge.
#[gpui::test]
fn a_wide_window_keeps_the_list_to_the_page_width(cx: &mut TestAppContext) {
    let (_app, _transport, cx) = signed_in(Some(widgets()), first_show(two_rows(), Vec::new()), cx);
    cx.simulate_resize(gpui::size(gpui::px(2560.), gpui::px(1080.)));
    show_screen(cx);
    redraw(cx);
    let area = cx
        .debug_bounds("pull-list-area")
        .expect("the list is drawn");
    let screen = cx
        .debug_bounds("pull-requests")
        .expect("the screen is drawn");
    assert!(
        area.size.width <= lycoris_theme::metrics::CONVERSATION_PAGE_MAX_WIDTH,
        "the list is {:?} wide",
        area.size.width
    );
    let (left, right) = (area.left() - screen.left(), screen.right() - area.right());
    assert!(
        (left - right).abs() <= gpui::px(1.),
        "centred: {left:?} and {right:?}"
    );
    let diffstat = cx
        .debug_bounds("pull-diffstat-12")
        .expect("the diffstat is drawn");
    assert!(diffstat.right() <= area.right());
}

/// The filter menus, the local answer and the saved views (uses this module's helpers).
pub(crate) mod filters;

/// In a repository bound to the host's second account, the next page goes out with that
/// account's token, as the first page did.
#[gpui::test]
fn the_next_page_of_a_bound_repository_uses_the_bound_account(cx: &mut TestAppContext) {
    let exchanges = vec![
        crate::bound_account::bound_viewer(),
        // Only the host's default account (ada) has an Inbox: hubot, the second account,
        // polls nothing. Serving it turns off `open_app`'s own.
        crate::repositories::quiet_inbox(),
        repository(),
        probe(),
        open_page(two_rows(), 3, None, Some("Y3Vyc29yOjI=")),
        open_page(
            vec![node(10, "Paint the widget")],
            3,
            Some("Y3Vyc29yOjI="),
            None,
        ),
        search(REVIEW_SEARCH, Vec::new()),
    ];
    let (app, transport, cx) = signed_in(Some(widgets()), exchanges, cx);
    crate::bound_account::bind_active_to_second_account(cx);

    show_screen(cx);
    redraw(cx);
    assert_eq!(numbers(&app, cx), [12, 11, 10]);
    // Both pages, each with hubot's token.
    let list_tokens: Vec<String> = transport
        .requests()
        .iter()
        .filter(|request| {
            String::from_utf8_lossy(request.body_bytes()).contains("\"PullRequestList\"")
        })
        .filter_map(|request| {
            request
                .headers()
                .get("authorization")
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned)
        })
        .collect();
    let bound = format!("Bearer {}", crate::bound_account::BOUND_TOKEN);
    assert_eq!(list_tokens, [bound.clone(), bound]);
    assert_eq!(unmatched(&transport), Vec::<String>::new());
}

/// Ctrl+click opens the pull request's page on GitHub and stays on the list:
/// no detail is opened or asked for.
#[gpui::test]
fn ctrl_click_opens_the_page_on_github_and_stays_on_the_list(cx: &mut TestAppContext) {
    let (_app, transport, cx) = signed_in(Some(widgets()), first_show(two_rows(), vec![]), cx);
    show_screen(cx);
    let row = cx.debug_bounds("pull-row-1").expect("#11 is drawn");
    let ctrl = cx.update(|_, cx| Modifiers::secondary_key(cx));
    cx.simulate_click(row.center(), ctrl);
    cx.run_until_parked();
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://github.com/ada/widgets/pull/11")
    );
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("pull-row-1").is_some(),
        "the list is still shown"
    );
    assert_eq!(
        transport.unmatched(),
        Vec::<String>::new(),
        "no detail was asked for"
    );
}

/// Ctrl+Shift+G on the list opens the pull request under the cursor on GitHub, not the
/// repository's home or the checked-out branch's pull request, and the list stays.
#[gpui::test]
fn ctrl_shift_g_opens_the_selected_pull_request_on_github(cx: &mut TestAppContext) {
    let (app, transport, cx) = signed_in(Some(widgets()), first_show(two_rows(), vec![]), cx);
    show_screen(cx);
    press("down down", cx);
    press("ctrl-shift-g", cx);
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://github.com/ada/widgets/pull/11"),
        "the second row, under the cursor"
    );
    assert_eq!(current_screen(&app, cx), Screen::PullRequests);
    assert!(drawn("pull-row-1", cx), "the list is still shown");
    assert_eq!(unmatched(&transport), Vec::<String>::new());
}

/// The row menu shows Ctrl+Shift+G beside "Open on GitHub", as it shows the keys of Open and
/// Check out.
#[gpui::test]
fn a_rows_menu_shows_the_key_of_open_on_github(cx: &mut TestAppContext) {
    let (app, _transport, cx) = signed_in(Some(widgets()), first_show(two_rows(), vec![]), cx);
    show_screen(cx);
    let row = cx.debug_bounds("pull-row-1").expect("#11 is drawn");
    cx.simulate_mouse_down(row.center(), gpui::MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(row.center(), gpui::MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    let menu = list(&app, cx)
        .read_with(cx, |list, _| list.row_menu().cloned())
        .expect("the row menu is open");
    assert_eq!(
        menu_shortcut(&menu, "Open on GitHub", cx).as_deref(),
        Some("Ctrl+Shift+G")
    );
    assert_eq!(menu_shortcut(&menu, "Open", cx).as_deref(), Some("Enter"));
}

/// The shortcut `menu` shows beside its entry `label`, read from the menu's debug form (the
/// entries are private to the menu).
pub(crate) fn menu_shortcut(
    menu: &Entity<lycoris_ui::Menu>,
    label: &str,
    cx: &mut VisualTestContext,
) -> Option<String> {
    let text = menu.read_with(cx, |menu, _| format!("{menu:?}"));
    let entry = text
        .split("MenuEntry")
        .find(|entry| entry.contains(&format!("label: {label:?},")))?;
    let rest = entry.split_once("shortcut: Some(\"")?.1;
    Some(rest.split_once('"')?.0.to_owned())
}

/// A row's menu belongs to the pull request it was opened on. When that pull request leaves
/// the list while the menu is open (merged on github.com, seen by the next poll), the menu
/// closes with it rather than have "Open" open the first row instead.
#[gpui::test]
fn a_rows_menu_closes_when_its_pull_request_leaves_the_list(cx: &mut TestAppContext) {
    let mut exchanges = first_show(two_rows(), vec![]);
    // #11 was merged elsewhere: the poll's probe answers anew and the page, read again, no
    // longer lists it.
    let mut changed = json!({
        "response": {
            "status": 200,
            "headers": { "etag": "W/\"6f2a1d\"" },
            "body": [{ "number": 11, "state": "closed", "updated_at": "2026-12-04T08:00:00Z" }]
        }
    });
    changed["request"] =
        json!({ "method": "GET", "url": PROBE, "headers": { "if-none-match": ETAG } });
    exchanges.push(changed.to_string());
    exchanges.push(open_page(
        vec![labelled(12, "Add the widget")],
        1,
        None,
        None,
    ));
    exchanges.extend(badge_runs(PULL_LIST_INTERVAL.as_secs()));
    let (app, transport, cx) = signed_in(Some(widgets()), exchanges, cx);
    show_screen(cx);
    let row = cx.debug_bounds("pull-row-1").expect("#11 is drawn");
    cx.simulate_mouse_down(row.center(), gpui::MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(row.center(), gpui::MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    let menu_open = |cx: &mut VisualTestContext| {
        list(&app, cx).read_with(cx, |list, _| list.row_menu().is_some())
    };
    assert!(menu_open(cx), "the menu of #11");

    cx.executor().advance_clock(PULL_LIST_INTERVAL);
    redraw(cx);
    assert_eq!(
        numbers(&app, cx),
        [12],
        "the poll dropped the menu's pull request"
    );
    assert!(!menu_open(cx), "the menu went with its pull request");
    assert_eq!(unmatched(&transport), Vec::<String>::new());
}
