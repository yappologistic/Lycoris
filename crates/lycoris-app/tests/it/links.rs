//! Links in a conversation: a link to a pull request, an issue or a number on a host with an
//! account opens in the app, and everything else in the browser.
//!
//! An address under `/issues/` does not say whether its number is an issue or a pull request
//! (GitHub answers either way), so the app asks at most once, and not at all when a list or
//! an open detail already knows the item.
//!
//! GitHub answers are the fixtures of `pull_request_detail` and `issues`, with the pull
//! request's description replaced by one of links; nothing goes to the network.

use std::sync::Arc;

use gpui::{Entity, Modifiers, Pixels, Point, TestAppContext, VisualTestContext, point, px};
use lycoris_app::Screen;
use lycoris_app::issues::IssuesScreen;
use lycoris_app::pull_request_list::PullRequestsScreen;
use lycoris_github::ReplayTransport;
use lycoris_testkit::TestRepo;
use serde_json::{Value, json};

use crate::issues;
use crate::pull_request_detail::{conversation, open, signed_in};
use crate::pull_request_list::{PROBE, widgets};
use crate::pull_requests::{exchange, graphql};
use crate::repositories::{open_app, sign_in, viewer};
use crate::support::TestApp;

/// The node id of the description of octocat/Hello-World#1347, which names its Markdown.
pub(crate) const DESCRIPTION: &str = "PR_kwDOAAABmc5xyz01";

/// Each link starts a task item, so its place is known from the item's checkbox.
pub(crate) const BODY: &str = "- [ ] https://github.com/ada/widgets/issues/12 is the report\n\
                                - [ ] #1340 came first\n\
                                - [ ] https://example.com/x explains it\n\
                                - [ ] @grace wrote it\n";

pub(crate) const ISSUE: &str = "- [ ] https://github.com/ada";
pub(crate) const MENTION: &str = "- [ ] @grace";
const NUMBER: &str = "- [ ] #1340";
const WEB: &str = "- [ ] https://example.com";

/// The conversation of #1347 with [`BODY`] as its description.
pub(crate) fn described() -> Vec<String> {
    conversation()
        .into_iter()
        .map(|text| {
            let mut exchange: Value = serde_json::from_str(&text).unwrap();
            if exchange["request"]["body"]["operationName"] == "PullDetail" {
                exchange["response"]["body"]["data"]["repository"]["pullRequest"]["body"] =
                    BODY.into();
            }
            exchange.to_string()
        })
        .collect()
}

/// GitHub's answer to "what is `number` of `owner/name`"
/// (<https://docs.github.com/en/graphql/reference/objects#repository>, `issueOrPullRequest`).
pub(crate) fn kind_of(owner: &str, name: &str, number: u64, item: &Value) -> String {
    graphql(
        "HovercardItem",
        json!({ "owner": owner, "name": name, "number": number }),
        json!({
            "rateLimit": issues::rate_limit(),
            "repository": { "issueOrPullRequest": item },
        }),
    )
}

pub(crate) fn an_issue(number: u64) -> Value {
    json!({
        "__typename": "Issue", "number": number, "title": "The widget stops spinning",
        "issueState": "OPEN", "stateReason": null, "author": issues::person("grace"),
    })
}

fn a_pull_request(number: u64) -> Value {
    json!({
        "__typename": "PullRequest", "number": number, "title": "Wait for retry-after",
        "pullState": "MERGED", "isDraft": false, "author": issues::person("grace"),
    })
}

/// What the Issues screen reads to list ada/widgets and to show its issue 12.
pub(crate) fn issue_12() -> Vec<String> {
    vec![
        issues::probe(),
        issues::open_page(&[issues::row(12, "The widget stops spinning")], true),
        issues::detail_probe(12),
        issues::detail(12, "The widget stops spinning", "OPEN", None),
    ]
}

/// What the Issues screen reads to show issue 12 of ada/widgets opened from elsewhere (a
/// link, a search result): the detail alone, since the list it replaces is not drawn and so
/// not read.
pub(crate) fn issue_12_detail() -> Vec<String> {
    vec![
        issues::detail_probe(12),
        issues::detail(12, "The widget stops spinning", "OPEN", None),
    ]
}

/// The validator issue 12's probe answers with in [`issue_12_probe_tagged`].
const ISSUE_12_ETAG: &str = "W/\"issue-12\"";

/// The detail's probe of issue 12, answered with [`ISSUE_12_ETAG`] so the next is
/// conditional.
fn issue_12_probe_tagged() -> String {
    let mut answer: Value = serde_json::from_str(&issues::detail_probe(12)).unwrap();
    answer["response"]["headers"] = json!({ "etag": ISSUE_12_ETAG });
    answer.to_string()
}

/// Issue 12's probe sent again with [`ISSUE_12_ETAG`]: nothing changed (304).
fn issue_12_unchanged() -> String {
    let url = "https://api.github.com/repos/ada/widgets/issues/12";
    let mut answer = json!({ "response": { "status": 304, "headers": { "etag": ISSUE_12_ETAG } } });
    answer["request"] =
        json!({ "method": "GET", "url": url, "headers": { "if-none-match": ISSUE_12_ETAG } });
    answer.to_string()
}

/// The Pull requests list's probe of ada/widgets revalidated with the ETag its first answer
/// gave (`pull_request_list::probe`): nothing changed (304, free of rate limit). The list
/// probes each time its screen becomes current again.
fn pulls_probe_unchanged() -> String {
    let etag = "W/\"5e1f0c\"";
    let mut answer = json!({ "response": { "status": 304, "headers": { "etag": etag } } });
    answer["request"] =
        json!({ "method": "GET", "url": PROBE, "headers": { "if-none-match": etag } });
    answer.to_string()
}

/// The app over `repo`, signed in to github.com as `ada` (the Inbox quiet), serving `rest`
/// after the sign-in and nothing else.
pub(crate) fn signed_in_over(
    repo: TestRepo,
    rest: Vec<String>,
    cx: &mut TestAppContext,
) -> (TestApp, Arc<ReplayTransport>, &mut VisualTestContext) {
    let mut all = vec![viewer()];
    all.extend(rest);
    let (app, transport, cx) = open_app(Some(repo), &all, None, cx);
    sign_in(cx);
    cx.run_until_parked();
    (app, transport, cx)
}

/// [`signed_in_over`] ada/widgets, for tests that never show the Pull requests screen (and
/// so need none of what it reads).
pub(crate) fn signed_in_over_widgets(
    rest: Vec<String>,
    cx: &mut TestAppContext,
) -> (TestApp, Arc<ReplayTransport>, &mut VisualTestContext) {
    signed_in_over(widgets(), rest, cx)
}

pub(crate) fn redraw(cx: &mut VisualTestContext) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

/// A point inside the first characters of the link that starts the task item beginning
/// with `item`.
pub(crate) fn link_position(item: &str, cx: &mut VisualTestContext) -> Point<Pixels> {
    redraw(cx);
    let offset = BODY.find(item).expect("the item is in the body") + 3;
    let selector: &'static str =
        Box::leak(format!("md-{DESCRIPTION}-task-{offset}").into_boxed_str());
    let checkbox = cx
        .debug_bounds(selector)
        .expect("the description's task is drawn");
    // The text starts a gap right of the checkbox.
    point(checkbox.right() + px(14.), checkbox.center().y)
}

/// Clicks the link that starts the task item beginning with `item`.
fn click_link(item: &str, cx: &mut VisualTestContext) {
    let inside = link_position(item, cx);
    cx.simulate_click(inside, Modifiers::none());
    cx.run_until_parked();
    redraw(cx);
}

fn screen_shown(app: &TestApp, cx: &mut VisualTestContext) -> Screen {
    app.shell.read_with(cx, |shell, _| shell.screen())
}

fn view<V: 'static>(app: &TestApp, screen: Screen, cx: &mut VisualTestContext) -> Entity<V> {
    app.shell
        .read_with(cx, |shell, _| shell.screen_view(screen))
        .expect("the screen was built")
        .downcast::<V>()
        .expect("the screen's view")
}

/// The number of the pull request the Pull requests screen shows.
fn pull_shown(app: &TestApp, cx: &mut VisualTestContext) -> Option<u64> {
    let screen = view::<PullRequestsScreen>(app, Screen::PullRequests, cx);
    screen.read_with(cx, |screen, cx| {
        screen.detail().map(|detail| detail.read(cx).number())
    })
}

/// The number of the issue the Issues screen shows.
fn issue_shown(app: &TestApp, cx: &mut VisualTestContext) -> Option<u64> {
    let screen = view::<IssuesScreen>(app, Screen::Issues, cx);
    screen.read_with(cx, |screen, cx| {
        screen.detail().map(|detail| detail.read(cx).number())
    })
}

/// How often GitHub was asked what a number is.
pub(crate) fn kind_reads(transport: &Arc<ReplayTransport>) -> usize {
    transport
        .requests()
        .iter()
        .filter(|request| request.url().path() == "/graphql")
        .filter_map(|request| serde_json::from_slice::<Value>(request.body_bytes()).ok())
        .filter(|body| body["operationName"] == "HovercardItem")
        .count()
}

#[gpui::test]
fn an_issue_link_opens_the_issue_in_the_app_after_one_read(cx: &mut TestAppContext) {
    let mut rest = described();
    rest.push(kind_of("ada", "widgets", 12, &an_issue(12)));
    rest.push(issue_12_probe_tagged());
    rest.push(issues::detail(
        12,
        "The widget stops spinning",
        "OPEN",
        None,
    ));
    // Back on the Pull requests screen: its list revalidates; the pull request Back brings
    // back asks nothing within a minute.
    rest.push(pulls_probe_unchanged());
    // The link clicked again opens the kept issue: the user opened it, so it asks once,
    // conditionally, and nothing changed.
    rest.push(issue_12_unchanged());
    let (app, transport, cx) = signed_in(rest, cx);
    open(cx);
    assert_eq!(pull_shown(&app, cx), Some(1347));

    click_link(ISSUE, cx);
    assert_eq!(screen_shown(&app, cx), Screen::Issues);
    assert_eq!(issue_shown(&app, cx), Some(12));
    assert_eq!(cx.opened_url(), None, "the browser stays out of it");
    assert_eq!(kind_reads(&transport), 1);

    // Back is the pull request the link was in; the same link again asks nothing.
    cx.simulate_keystrokes("alt-left");
    cx.run_until_parked();
    assert_eq!(screen_shown(&app, cx), Screen::PullRequests);
    assert_eq!(pull_shown(&app, cx), Some(1347));
    click_link(ISSUE, cx);
    assert_eq!(screen_shown(&app, cx), Screen::Issues);
    assert_eq!(issue_shown(&app, cx), Some(12));
    assert_eq!(kind_reads(&transport), 1, "its kind is remembered");
    assert_eq!(cx.opened_url(), None);
    let probes: Vec<Option<String>> = transport
        .requests()
        .iter()
        .filter(|request| request.url().path() == "/repos/ada/widgets/issues/12")
        .map(|request| {
            request
                .headers()
                .get("if-none-match")
                .and_then(|value| value.to_str().ok())
                .map(str::to_string)
        })
        .collect();
    assert_eq!(
        probes,
        vec![None, Some(ISSUE_12_ETAG.to_string())],
        "opened again from the link: one conditional probe, answered 304, and no new read"
    );
}

#[gpui::test]
fn an_issue_the_list_already_shows_opens_without_asking(cx: &mut TestAppContext) {
    let mut rest = issue_12();
    rest.extend(described());
    let (app, transport, cx) = signed_in(rest, cx);
    // The Issues list has read its rows, issue 12 among them.
    cx.simulate_keystrokes("ctrl-4");
    cx.run_until_parked();
    assert_eq!(screen_shown(&app, cx), Screen::Issues);
    open(cx);
    assert_eq!(screen_shown(&app, cx), Screen::PullRequests);

    click_link(ISSUE, cx);
    assert_eq!(screen_shown(&app, cx), Screen::Issues);
    assert_eq!(issue_shown(&app, cx), Some(12));
    assert_eq!(kind_reads(&transport), 0, "the row says it is an issue");
    assert_eq!(cx.opened_url(), None);
}

#[gpui::test]
fn a_number_that_is_a_pull_request_opens_in_the_pull_requests_screen(cx: &mut TestAppContext) {
    let mut rest = described();
    rest.push(kind_of(
        "octocat",
        "Hello-World",
        1340,
        &a_pull_request(1340),
    ));
    // The detail's probe of #1340; what it shows is not this test's subject.
    rest.push(exchange(
        json!({ "method": "GET",
                "url": "https://api.github.com/repos/octocat/Hello-World/pulls/1340" }),
        404,
        json!({ "message": "Not Found",
                "documentation_url": "https://docs.github.com/rest/pulls/pulls#get-a-pull-request" }),
    ));
    let (app, transport, cx) = signed_in(rest, cx);
    open(cx);

    click_link(NUMBER, cx);
    assert_eq!(screen_shown(&app, cx), Screen::PullRequests);
    assert_eq!(pull_shown(&app, cx), Some(1340));
    assert_eq!(kind_reads(&transport), 1);
    assert_eq!(cx.opened_url(), None, "the browser stays out of it");
}

#[gpui::test]
fn a_number_github_does_not_know_and_a_web_link_open_in_the_browser(cx: &mut TestAppContext) {
    let mut rest = described();
    // <https://docs.github.com/en/graphql/guides/forming-calls-with-graphql>: a number that
    // is neither answers null with a NOT_FOUND error.
    let mut missing: Value =
        serde_json::from_str(&kind_of("octocat", "Hello-World", 1340, &Value::Null)).unwrap();
    missing["response"]["body"]["errors"] = json!([{
        "type": "NOT_FOUND",
        "path": ["repository", "issueOrPullRequest"],
        "locations": [{ "line": 7, "column": 5 }],
        "message": "Could not resolve to an issue or pull request with the number of 1340.",
    }]);
    rest.push(missing.to_string());
    let (app, transport, cx) = signed_in(rest, cx);
    open(cx);

    click_link(WEB, cx);
    assert_eq!(cx.opened_url().as_deref(), Some("https://example.com/x"));
    assert_eq!(pull_shown(&app, cx), Some(1347), "the pull request stays");
    assert_eq!(kind_reads(&transport), 0, "a web link asks GitHub nothing");

    click_link(NUMBER, cx);
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://github.com/octocat/Hello-World/issues/1340"),
        "GitHub's own page says what is wrong with it"
    );
    assert_eq!(pull_shown(&app, cx), Some(1347));
    assert_eq!(kind_reads(&transport), 1);
    // What is not there is remembered too.
    click_link(NUMBER, cx);
    assert_eq!(kind_reads(&transport), 1);
}
