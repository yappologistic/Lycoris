//! The Issues screen over the full app: Ctrl+4 lists the repository's issues and Enter opens
//! one; closing as not planned sends its `state_reason` and the toast's Undo reopens it; a
//! comment from the composer goes out with its documented body; a task checkbox is ticked on
//! the text GitHub has now, keeping edits made there meanwhile, and not at all when its line
//! changed; `/` focuses the filter,
//! whose completion fills in a qualifier and whose text asks GitHub's search; Ctrl+I opens
//! the new-issue sheet with the repository's issue form, serialized the way GitHub does; a
//! branch for an issue starts at the fetched default branch (git is the oracle) and a pull
//! request from it says `Closes #n`; and a repository with issues turned off says so.
//!
//! GitHub answers come from hand-written replay fixtures in the shapes of
//! `lycoris-github/tests/fixtures/issues_*.json` (GraphQL `IssueList`, `IssueSearch` and
//! `IssueDetail`, <https://docs.github.com/en/graphql/reference/objects#issue>; the REST probe
//! of <https://docs.github.com/en/rest/issues/issues#list-repository-issues>; the writes of
//! <https://docs.github.com/en/rest/issues/issues#update-an-issue>,
//! <https://docs.github.com/en/rest/issues/issues#create-an-issue> and
//! <https://docs.github.com/en/rest/issues/comments#create-an-issue-comment>; the template
//! folder through <https://docs.github.com/en/rest/repos/contents#get-repository-content>).
//! Nothing goes to the network.

use std::sync::Arc;
use std::time::Duration;

use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext};
use lycoris_app::Screen;
use lycoris_app::issues::{IssueBranchDialog, IssuesScreen};
use lycoris_app::pull_requests::CreatePullRequestDialog;
use lycoris_github::{IssueState, ReplayTransport};
use lycoris_state::NoticeAction;
use lycoris_testkit::TestRepo;
use serde_json::{Value, json};

use crate::operations::{dialog, last_toast, press as press_notice};
use crate::pull_requests::{
    ORIGIN, exchange, fixture, get, graphql, no_collaborators, no_templates, repository,
};
use crate::repositories::{open_app, sign_in, viewer};
use crate::support::{TestApp, active_model, app_state};

/// The list's probe: the most recently updated issue of any state.
const PROBE: &str = "https://api.github.com/repos/ada/widgets/issues?state=all&sort=updated&direction=desc&per_page=1";
const ISSUES: &str = "https://api.github.com/repos/ada/widgets/issues";
const NOTIFICATIONS: &str =
    "https://api.github.com/notifications?all=true&is_done=false&per_page=50";
/// How long the filter waits for typing to pause.
const FILTER_PAUSE: Duration = Duration::from_millis(300);

// ---------------------------------------------------------------------------------------
// Fixtures

pub(crate) fn rate_limit() -> Value {
    json!({ "cost": 1, "remaining": 4990, "resetAt": "2026-12-04T20:00:00Z" })
}

/// A user without an avatar picture, so the initials draw the same on every machine.
pub(crate) fn person(login: &str) -> Value {
    json!({ "login": login, "avatarUrl": "" })
}

/// One row of the issue list in ada/widgets: open, by grace, labelled `bug`, updated on
/// 2026-12-03.
pub(crate) fn row(number: u64, title: &str) -> Value {
    json!({
        "number": number,
        "fullDatabaseId": format!("35000000{number}"),
        "title": title,
        "url": format!("https://github.com/ada/widgets/issues/{number}"),
        "state": "OPEN",
        "stateReason": null,
        "createdAt": "2026-12-01T09:00:00Z",
        "updatedAt": "2026-12-03T10:00:00Z",
        "author": person("grace"),
        "labels": { "nodes": [{ "name": "bug", "color": "d73a4a" }] },
        "assignees": { "nodes": [person("ada")] },
        "comments": { "totalCount": 1 },
        "milestone": null,
        "subIssuesSummary": { "total": 5, "completed": 2 }
    })
}

/// `row` as a search result, which names its type.
fn searched(mut row: Value) -> Value {
    row["__typename"] = json!("Issue");
    row
}

/// The first page of the open issues, `enabled` saying whether issues are turned on.
pub(crate) fn open_page(nodes: &[Value], enabled: bool) -> String {
    graphql(
        "IssueList",
        json!({ "owner": "ada", "name": "widgets", "states": ["OPEN"], "after": null }),
        json!({
            "rateLimit": rate_limit(),
            "repository": {
                "hasIssuesEnabled": enabled,
                "viewerPermission": "WRITE",
                "issues": {
                    "totalCount": nodes.len(),
                    "pageInfo": { "endCursor": null, "hasNextPage": false },
                    "nodes": nodes
                }
            }
        }),
    )
}

/// The probe, answered with the newest issue.
pub(crate) fn probe() -> String {
    get(
        PROBE,
        json!([{ "number": 12, "state": "open", "updated_at": "2026-12-03T10:00:00Z" }]),
    )
}

/// The detail's probe of issue `number` (`GET /repos/ada/widgets/issues/{number}`), answered
/// without an ETag, so every revalidation probes again and reads the detail.
pub(crate) fn detail_probe(number: u64) -> String {
    get(
        &format!("{ISSUES}/{number}"),
        json!({ "number": number, "state": "open", "updated_at": "2026-12-03T10:00:00Z" }),
    )
}

/// The detail of issue `number` in `state` (`OPEN` or `CLOSED`) with one comment by grace.
pub(crate) fn detail(number: u64, title: &str, state: &str, reason: Option<&str>) -> String {
    // Built in parts: one literal this deep passes `json!`'s recursion limit.
    let comment = json!({
        "__typename": "IssueComment",
        "id": "IC_widgets1",
        "fullDatabaseId": "2900000001",
        "author": person("grace"),
        "authorAssociation": "MEMBER",
        "body": "It happens on every second start.",
        "createdAt": "2026-12-02T10:00:00Z",
        "lastEditedAt": null,
        "url": format!("https://github.com/ada/widgets/issues/{number}#issuecomment-2900000001"),
        "isMinimized": false,
        "minimizedReason": null,
        "viewerCanUpdate": false,
        "viewerCanReact": true,
        "viewerDidAuthor": false,
        "reactionGroups": []
    });
    let timeline = json!({
        "totalCount": 1,
        "pageInfo": { "endCursor": "Y3Vyc29yOjE=", "hasNextPage": false },
        "nodes": [comment]
    });
    let labels = json!({ "nodes": [{ "name": "bug", "color": "d73a4a", "description": null }] });
    let issue = json!({
        "id": format!("I_widgets{number}"),
        "fullDatabaseId": format!("35000000{number}"),
        "number": number,
        "title": title,
        "body": "The widget stops spinning after a while.",
        "url": format!("https://github.com/ada/widgets/issues/{number}"),
        "state": state,
        "stateReason": reason,
        "author": person("grace"),
        "createdAt": "2026-12-01T09:00:00Z",
        "updatedAt": "2026-12-03T10:00:00Z",
        "lastEditedAt": null,
        "locked": false,
        "activeLockReason": null,
        "labels": labels,
        "assignees": { "nodes": [person("ada")] },
        "milestone": null,
        "issueType": null,
        "subIssuesSummary": { "total": 5, "completed": 2 },
        "parent": null,
        "closedByPullRequestsReferences": { "nodes": [] },
        "viewerCanUpdate": true,
        "viewerCanClose": true,
        "viewerCanReopen": true,
        "viewerCanLabel": true,
        "viewerCanAssign": true,
        "viewerCanReact": true,
        "reactionGroups": [],
        "timelineItems": timeline
    });
    let repository = json!({
        "hasIssuesEnabled": true,
        "viewerPermission": "WRITE",
        "defaultBranchRef": { "name": "main" },
        "issue": issue
    });
    graphql(
        "IssueDetail",
        json!({ "owner": "ada", "name": "widgets", "number": number }),
        json!({ "rateLimit": rate_limit(), "repository": repository }),
    )
}

/// The open issue #12.
fn detail_12() -> String {
    detail(12, "The widget stops spinning", "OPEN", None)
}

/// `PATCH /repos/ada/widgets/issues/12` with `body`, answered with the issue in `state`.
fn patch_12(body: &Value, state: &str, reason: &str) -> String {
    exchange(
        json!({ "method": "PATCH", "url": format!("{ISSUES}/12"), "body": body }),
        200,
        json!({
            "id": 3_500_000_012_u64, "node_id": "I_widgets12", "number": 12,
            "title": "The widget stops spinning", "state": state, "state_reason": reason,
            "html_url": "https://github.com/ada/widgets/issues/12",
            "updated_at": "2026-12-04T09:00:00Z", "user": { "login": "grace", "id": 2 },
            "labels": [], "assignees": []
        }),
    )
}

/// The template folder with one issue form (required "What happened?", label `bug`) and a
/// `config.yml` turning blank issues off.
pub(crate) fn templates() -> Vec<String> {
    let folder = format!(
        "{}/contents/.github/ISSUE_TEMPLATE",
        "https://api.github.com/repos/ada/widgets"
    );
    let entry = |name: &str| {
        json!({
            "name": name, "path": format!(".github/ISSUE_TEMPLATE/{name}"), "type": "file",
            "size": 200, "sha": "0000000000000000000000000000000000000000",
            "url": format!("{folder}/{name}?ref=main")
        })
    };
    let raw = |name: &str, text: &str| {
        let mut value: Value = serde_json::from_str(&exchange(
            json!({
                "method": "GET",
                "url": format!("{folder}/{name}"),
                "headers": { "accept": "application/vnd.github.raw+json" }
            }),
            200,
            Value::Null,
        ))
        .unwrap();
        value["response"].as_object_mut().unwrap().remove("body");
        value["response"]["body_text"] = json!(text);
        value.to_string()
    };
    vec![
        get(&folder, json!([entry("bug.yml"), entry("config.yml")])),
        raw(
            "bug.yml",
            "name: Bug report\ndescription: Something is broken\nlabels: [bug]\nbody:\n  - type: textarea\n    id: what\n    attributes:\n      label: What happened?\n    validations:\n      required: true\n",
        ),
        raw("config.yml", "blank_issues_enabled: false\n"),
    ]
}

// ---------------------------------------------------------------------------------------
// Helpers

/// A repository with one commit whose `origin` names ada/widgets on GitHub.
pub(crate) fn widgets() -> TestRepo {
    let repo = TestRepo::script("write a.txt one\ncommit First");
    repo.git(&["remote", "add", "origin", ORIGIN]);
    repo
}

/// The app over `repo`, signed in to github.com, serving `exchanges` after the sign-in.
fn signed_in(
    repo: TestRepo,
    exchanges: Vec<String>,
    cx: &mut TestAppContext,
) -> (TestApp, Arc<ReplayTransport>, &mut VisualTestContext) {
    // The Inbox's listing, asked for whenever an account signs in.
    let mut all = vec![viewer(), get(NOTIFICATIONS, json!([]))];
    all.extend(exchanges);
    let (app, transport, cx) = open_app(Some(repo), &all, None, cx);
    sign_in(cx);
    cx.run_until_parked();
    (app, transport, cx)
}

fn redraw(cx: &mut VisualTestContext) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

fn drawn(selector: &'static str, cx: &mut VisualTestContext) -> bool {
    redraw(cx);
    cx.debug_bounds(selector).is_some()
}

fn click(selector: &'static str, cx: &mut VisualTestContext) {
    redraw(cx);
    let bounds = cx.debug_bounds(selector);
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

fn screen(app: &TestApp, cx: &mut VisualTestContext) -> Entity<IssuesScreen> {
    app.shell.read_with(cx, |shell, _| {
        shell
            .screen_view(Screen::Issues)
            .and_then(|view| view.downcast::<IssuesScreen>().ok())
            .expect("the Issues screen was built")
    })
}

/// The numbers of the list's rows, in order.
fn numbers(app: &TestApp, cx: &mut VisualTestContext) -> Vec<u64> {
    let screen = screen(app, cx);
    screen.read_with(cx, |screen, cx| {
        screen.list().map_or_else(Vec::new, |list| {
            list.read(cx).rows(cx).map(|row| row.number).collect()
        })
    })
}

/// The open issue's number and state, when the detail is shown.
fn shown_issue(app: &TestApp, cx: &mut VisualTestContext) -> Option<(u64, Option<IssueState>)> {
    let screen = screen(app, cx);
    screen.read_with(cx, |screen, cx| {
        screen.detail().map(|detail| {
            let detail = detail.read(cx);
            (
                detail.number(),
                detail.detail(cx).map(|detail| detail.summary.state),
            )
        })
    })
}

/// The JSON bodies sent with `method` to `url`, in order.
fn sent(transport: &ReplayTransport, method: &str, url: &str) -> Vec<Value> {
    transport
        .requests()
        .iter()
        .filter(|request| request.method().as_str() == method && request.url().as_str() == url)
        .map(|request| serde_json::from_slice(request.body_bytes()).unwrap_or(Value::Null))
        .collect()
}

/// The search text of every `IssueSearch` sent.
fn searches(transport: &ReplayTransport) -> Vec<String> {
    transport
        .requests()
        .iter()
        .filter(|request| request.url().path() == "/graphql")
        .filter_map(|request| serde_json::from_slice::<Value>(request.body_bytes()).ok())
        .filter(|body| body["operationName"] == "IssueSearch")
        .filter_map(|body| body["variables"]["query"].as_str().map(str::to_owned))
        .collect()
}

/// How many `FilteredIssues` (a filter's rows and counts) were sent.
fn filtered_searches(transport: &ReplayTransport) -> usize {
    transport
        .requests()
        .iter()
        .filter(|request| request.url().path() == "/graphql")
        .filter_map(|request| serde_json::from_slice::<Value>(request.body_bytes()).ok())
        .filter(|body| body["operationName"] == "FilteredIssues")
        .count()
}

/// Ctrl+4, then Enter on the first row: the detail of #12.
fn open_12(app: &TestApp, cx: &mut VisualTestContext) {
    press("ctrl-4", cx);
    assert_eq!(numbers(app, cx), [12, 11]);
    press("enter", cx);
    assert_eq!(
        shown_issue(app, cx),
        Some((12, Some(IssueState::Open))),
        "Enter opened the first row"
    );
}

fn rows() -> Vec<Value> {
    vec![
        row(12, "The widget stops spinning"),
        row(11, "Document the spin rate"),
    ]
}

/// What creating issue 13 ("Crash on start") makes the list ask: its probe, which now finds
/// #13 the most recently updated, so the first page is read again with #13 on top.
pub(crate) fn list_after_creating_13() -> Vec<String> {
    let mut first_page = vec![row(13, "Crash on start")];
    first_page.extend(rows());
    vec![
        get(
            PROBE,
            json!([{ "number": 13, "state": "open", "updated_at": "2026-12-04T09:00:00Z" }]),
        ),
        open_page(&first_page, true),
    ]
}

/// A second repository with one commit, whose `origin` names ada/gadgets.
fn gadgets() -> TestRepo {
    let repo = TestRepo::script("write a.txt one\ncommit First");
    repo.git(&[
        "remote",
        "add",
        "origin",
        "https://github.com/ada/gadgets.git",
    ]);
    repo
}

/// What ada/gadgets' list asks when shown: its probe and its first page, one issue.
fn gadgets_list() -> [String; 2] {
    let probe = get(
        "https://api.github.com/repos/ada/gadgets/issues?state=all&sort=updated&direction=desc&per_page=1",
        json!([{ "number": 3, "state": "open", "updated_at": "2026-12-03T10:00:00Z" }]),
    );
    let mut gadget = row(3, "The gadget hums");
    gadget["url"] = json!("https://github.com/ada/gadgets/issues/3");
    let page = graphql(
        "IssueList",
        json!({ "owner": "ada", "name": "gadgets", "states": ["OPEN"], "after": null }),
        json!({
            "rateLimit": rate_limit(),
            "repository": {
                "hasIssuesEnabled": true,
                "viewerPermission": "WRITE",
                "issues": {
                    "totalCount": 1,
                    "pageInfo": { "endCursor": null, "hasNextPage": false },
                    "nodes": [gadget]
                }
            }
        }),
    );
    [probe, page]
}

// ---------------------------------------------------------------------------------------
// Tests

#[gpui::test]
fn ctrl_4_lists_the_issues_and_enter_opens_one(cx: &mut TestAppContext) {
    let (app, transport, cx) = signed_in(
        widgets(),
        vec![
            probe(),
            open_page(&rows(), true),
            detail_probe(12),
            detail_12(),
            // Back on the list, which asks again (no ETag: the page is read again).
            probe(),
            open_page(&rows(), true),
        ],
        cx,
    );

    press("ctrl-4", cx);
    assert_eq!(
        app.shell.read_with(cx, |shell, _| shell.screen()),
        Screen::Issues
    );
    assert_eq!(numbers(&app, cx), [12, 11], "newest first, as GitHub sorts");
    assert!(drawn("issue-row-0", cx));
    assert!(
        drawn("issues-new", cx),
        "issues are on: New issue is offered"
    );

    press("enter", cx);
    assert_eq!(shown_issue(&app, cx), Some((12, Some(IssueState::Open))));
    assert!(drawn("issue-detail-title", cx));
    assert!(
        drawn("issue-sub-issues", cx),
        "the sub-issue progress shows"
    );
    assert!(
        drawn("composer-comment", cx),
        "the composer ends the conversation"
    );

    press("escape", cx);
    assert_eq!(shown_issue(&app, cx), None, "Esc goes back to the list");
    assert!(drawn("issue-row-0", cx));
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// One click opens an issue, as one click opens a pull request (same list, same
/// gesture); it used to take a double click.
#[gpui::test]
fn one_click_on_a_row_opens_the_issue(cx: &mut TestAppContext) {
    let (app, _transport, cx) = signed_in(
        widgets(),
        vec![
            probe(),
            open_page(&rows(), true),
            detail_probe(11),
            detail(11, "Document the spin rate", "OPEN", None),
        ],
        cx,
    );
    press("ctrl-4", cx);
    click("issue-row-1", cx);
    assert_eq!(shown_issue(&app, cx), Some((11, Some(IssueState::Open))));
}

/// Right-clicking a row selects it and opens its menu: "Copy link" copies the
/// issue's page. Shift+F10 opens the same menu for the selection from the keyboard.
#[gpui::test]
fn a_rows_menu_copies_its_link_and_opens_it_on_github(cx: &mut TestAppContext) {
    let (_app, transport, cx) = signed_in(widgets(), vec![probe(), open_page(&rows(), true)], cx);
    press("ctrl-4", cx);
    let row = cx.debug_bounds("issue-row-1").expect("#11 is drawn");
    cx.simulate_mouse_down(row.center(), gpui::MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(row.center(), gpui::MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    // Type-ahead: "cop" is "Copy link".
    press("c o p enter", cx);
    assert_eq!(
        cx.read_from_clipboard()
            .and_then(|item| item.text())
            .as_deref(),
        Some("https://github.com/ada/widgets/issues/11")
    );

    press("shift-f10", cx);
    // From the keyboard the menu starts on Open; "o" moves on to Open on GitHub.
    press("o enter", cx);
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://github.com/ada/widgets/issues/11"),
        "the menu acts on the row right-clicked last"
    );
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

#[gpui::test]
fn closing_as_not_planned_sends_the_reason_and_the_toast_reopens(cx: &mut TestAppContext) {
    let (app, transport, cx) = signed_in(
        widgets(),
        vec![
            probe(),
            open_page(&rows(), true),
            detail_probe(12),
            detail_12(),
            patch_12(
                &json!({ "state": "closed", "state_reason": "not_planned" }),
                "closed",
                "not_planned",
            ),
            detail_probe(12),
            detail(
                12,
                "The widget stops spinning",
                "CLOSED",
                Some("NOT_PLANNED"),
            ),
            patch_12(
                &json!({ "state": "open", "state_reason": "reopened" }),
                "open",
                "reopened",
            ),
            detail_probe(12),
            detail(12, "The widget stops spinning", "OPEN", Some("REOPENED")),
        ],
        cx,
    );
    open_12(&app, cx);

    // The composer's actions: Close issue, Close as not planned (one place each).
    click("composer-action-1", cx);
    assert_eq!(
        sent(&transport, "PATCH", &format!("{ISSUES}/12")),
        [json!({ "state": "closed", "state_reason": "not_planned" })],
        "exactly the documented body"
    );
    assert_eq!(
        shown_issue(&app, cx).and_then(|(_, state)| state),
        Some(IssueState::Closed(Some(
            lycoris_github::CloseReason::NotPlanned
        )))
    );
    assert!(
        drawn("composer-action-0", cx),
        "the composer now offers to reopen"
    );

    let toast = last_toast(cx).expect("closing posts a toast");
    assert_eq!(toast.title.as_ref(), "Closed #12 as not planned");
    // The app's undo offer, which reopens the issue.
    let reopen = toast
        .actions
        .iter()
        .find(|action| matches!(action, NoticeAction::Custom(name) if name.as_ref() == "Undo"))
        .expect("the toast offers to undo the close")
        .clone();
    press_notice(&toast, &reopen, cx);
    redraw(cx);
    assert_eq!(
        sent(&transport, "PATCH", &format!("{ISSUES}/12")),
        [
            json!({ "state": "closed", "state_reason": "not_planned" }),
            json!({ "state": "open", "state_reason": "reopened" }),
        ]
    );
    assert_eq!(
        shown_issue(&app, cx).and_then(|(_, state)| state),
        Some(IssueState::Open)
    );
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// The composer is the one place that closes an issue; the header keeps only the ⋯
/// menu, which still reaches "Close as duplicate of…" (it needs a number, so a dialog).
#[gpui::test]
fn the_header_has_no_close_button_and_its_menu_closes_as_a_duplicate(cx: &mut TestAppContext) {
    let (app, _transport, cx) = signed_in(
        widgets(),
        vec![
            probe(),
            open_page(&rows(), true),
            detail_probe(12),
            detail_12(),
        ],
        cx,
    );
    open_12(&app, cx);
    assert!(drawn("composer-action-0", cx), "the composer closes it");
    assert!(
        !drawn("issue-close-menu", cx),
        "no second close control in the header"
    );

    click("issue-more", cx);
    press("end enter", cx);
    assert!(
        drawn("issue-duplicate-confirm", cx),
        "the last entry asks which issue this duplicates"
    );
}

/// A link into another repository names that repository's issue, never the issue of the same
/// number in this one.
#[gpui::test]
fn a_duplicate_can_be_the_link_of_an_issue_in_another_repository(cx: &mut TestAppContext) {
    let mut original: Value =
        serde_json::from_str(&detail(98, "Gadgets stop too", "OPEN", None)).unwrap();
    original["request"]["body"]["variables"]["name"] = json!("gadgets");
    original["response"]["body"]["data"]["repository"]["issue"]["fullDatabaseId"] =
        json!("4400000098");
    let closing = json!({
        "state": "closed", "state_reason": "duplicate", "duplicate_issue_id": 4_400_000_098_u64
    });
    let (app, transport, cx) = signed_in(
        widgets(),
        vec![
            probe(),
            open_page(&rows(), true),
            detail_probe(12),
            detail_12(),
            original.to_string(),
            patch_12(&closing, "closed", "duplicate"),
            detail_probe(12),
            detail(12, "The widget stops spinning", "CLOSED", Some("DUPLICATE")),
        ],
        cx,
    );
    open_12(&app, cx);
    click("issue-more", cx);
    press("end enter", cx);
    cx.simulate_input("https://github.com/ada/gadgets/issues/98");
    click("issue-duplicate-confirm", cx);
    assert_eq!(transport.unmatched(), Vec::<String>::new());
    assert_eq!(
        sent(&transport, "PATCH", &format!("{ISSUES}/12")),
        [closing],
        "the id of the issue the link names"
    );
}

#[gpui::test]
fn a_comment_goes_out_with_its_documented_body(cx: &mut TestAppContext) {
    let comment_url = format!("{ISSUES}/12/comments");
    let (app, transport, cx) = signed_in(
        widgets(),
        vec![
            probe(),
            open_page(&rows(), true),
            detail_probe(12),
            detail_12(),
            exchange(
                json!({ "method": "POST", "url": comment_url, "body": { "body": "Still spinning down." } }),
                201,
                json!({ "id": 2_900_000_002_u64, "node_id": "IC_widgets2", "body": "Still spinning down." }),
            ),
            // Refetched once GitHub has the comment.
            detail_probe(12),
            detail_12(),
        ],
        cx,
    );
    open_12(&app, cx);

    let composer = screen(&app, cx).read_with(cx, |screen, cx| {
        screen
            .detail()
            .expect("the detail is shown")
            .read(cx)
            .composer()
            .clone()
    });
    composer.update(cx, |composer, cx| {
        composer.restore("Still spinning down.", cx);
    });
    click("composer-comment", cx);
    assert_eq!(
        sent(&transport, "POST", &comment_url),
        [json!({ "body": "Still spinning down." })]
    );
    assert_eq!(
        composer.read_with(cx, |composer, cx| composer.text(cx).to_owned()),
        "",
        "the composer cleared itself"
    );
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// What the unsure-write tests send: a comment GitHub answers with a server error.
const UNSURE_TEXT: &str = "Still spinning down.";

/// The POST of [`UNSURE_TEXT`] on #12, answered 502: it may or may not have been made.
fn comment_answered_502() -> String {
    exchange(
        json!({ "method": "POST", "url": format!("{ISSUES}/12/comments"), "body": { "body": UNSURE_TEXT } }),
        502,
        json!({ "message": "Server Error" }),
    )
}

/// #12 read again after the comment: a newer `updated_at`, and, when `landed`, the viewer's
/// comment made five seconds after the clock's pinned time.
fn reread_12(landed: bool) -> Vec<String> {
    reread_12_showing(if landed {
        &[("IC_widgets2", "2026-12-04T10:00:05Z")]
    } else {
        &[]
    })
}

/// Adds to `issue` the viewer's comments `mine` (id, made at), each saying [`UNSURE_TEXT`].
fn with_my_copies(issue: &mut Value, mine: &[(&str, &str)]) {
    let nodes = issue["timelineItems"]["nodes"].as_array_mut().unwrap();
    let grace = nodes[0].clone();
    for (index, (id, at)) in mine.iter().enumerate() {
        let mut copy = grace.clone();
        copy["id"] = json!(id);
        copy["fullDatabaseId"] = json!(format!("290000001{index}"));
        copy["author"] = person("ada");
        copy["body"] = json!(UNSURE_TEXT);
        copy["createdAt"] = json!(at);
        copy["viewerDidAuthor"] = json!(true);
        copy["viewerCanUpdate"] = json!(true);
        nodes.push(copy);
    }
    let total = nodes.len();
    issue["timelineItems"]["totalCount"] = json!(total);
}

/// #12 read again after the comment (a newer `updated_at`), showing the viewer's comments
/// `mine` (id, made at) saying [`UNSURE_TEXT`].
fn reread_12_showing(mine: &[(&str, &str)]) -> Vec<String> {
    let probe = get(
        &format!("{ISSUES}/12"),
        json!({ "number": 12, "state": "open", "updated_at": "2026-12-04T10:00:05Z" }),
    );
    let detail = detail_12_with(|issue| with_my_copies(issue, mine));
    vec![probe, detail]
}

/// Sends [`UNSURE_TEXT`] on #12 at 2026-12-04 10:00 UTC (GitHub answers 502 and #12 is read
/// again as `reread`), and returns the composer's text after.
fn send_unsure_comment(reread: Vec<String>, cx: &mut TestAppContext) -> String {
    send_unsure_comment_on(detail_probe(12), detail_12(), reread, cx).0
}

/// [`send_unsure_comment`] on #12 opened with `probe` and `opened`; also returns what
/// GitHub was asked.
fn send_unsure_comment_on(
    probe_12: String,
    opened: String,
    reread: Vec<String>,
    cx: &mut TestAppContext,
) -> (String, Arc<ReplayTransport>) {
    /// Lets the clock run again however the test ends.
    struct Release;
    impl Drop for Release {
        fn drop(&mut self) {
            lycoris_app::clock::pin(None);
        }
    }
    lycoris_app::clock::pin(Some(1_796_378_400)); // 2026-12-04T10:00:00Z
    let _release = Release;
    let mut exchanges = vec![
        probe(),
        open_page(&rows(), true),
        probe_12,
        opened,
        comment_answered_502(),
    ];
    exchanges.extend(reread);
    let (app, transport, cx) = signed_in(widgets(), exchanges, cx);
    open_12(&app, cx);
    let composer = screen(&app, cx).read_with(cx, |screen, cx| {
        screen
            .detail()
            .expect("the detail is shown")
            .read(cx)
            .composer()
            .clone()
    });
    composer.update(cx, |composer, cx| composer.restore(UNSURE_TEXT, cx));
    click("composer-comment", cx);
    cx.run_until_parked();
    let comment_url = format!("{ISSUES}/12/comments");
    assert_eq!(sent(&transport, "POST", &comment_url).len(), 1, "sent once");
    assert_eq!(
        transport.unused(),
        Vec::<String>::new(),
        "read again as given"
    );
    let text = composer.read_with(cx, |composer, cx| composer.text(cx).to_owned());
    (text, transport)
}

/// A comment GitHub answered with a server error may have been made: #12 is read
/// again first, and the comment it shows is not handed back to be posted twice.
#[gpui::test]
fn a_comment_without_a_clear_answer_that_landed_does_not_come_back(cx: &mut TestAppContext) {
    let text = send_unsure_comment(reread_12(true), cx);
    assert_eq!(text, "", "it is on GitHub: the box stays empty");
}

/// When #12, read again, does not show it, the comment was not made: the text
/// comes back to the box.
#[gpui::test]
fn a_comment_without_a_clear_answer_that_did_not_land_comes_back(cx: &mut TestAppContext) {
    let text = send_unsure_comment(reread_12(false), cx);
    assert_eq!(text, UNSURE_TEXT, "not on GitHub: the text comes back");
}

/// GitHub fails the read that looks for the comment too, and the read is tried again two
/// seconds later without a word on screen. Until one read answers, nothing is known: the
/// text stays held. Before, the first failed read handed it back with no warning, from a
/// timeline read before the comment went, and the comment was sent twice.
#[gpui::test]
fn a_comment_without_a_clear_answer_waits_for_a_read_tried_again(cx: &mut TestAppContext) {
    /// Lets the clock run again however the test ends.
    struct Release;
    impl Drop for Release {
        fn drop(&mut self) {
            lycoris_app::clock::pin(None);
        }
    }
    lycoris_app::clock::pin(Some(1_796_378_400)); // 2026-12-04T10:00:00Z
    let _release = Release;
    let mut read_fails: Value = serde_json::from_str(&detail_12()).unwrap();
    read_fails["response"] = json!({ "status": 502, "body_text": "<html>Bad Gateway</html>" });
    let mut exchanges = vec![
        probe(),
        open_page(&rows(), true),
        detail_probe(12),
        detail_12(),
        comment_answered_502(),
        detail_probe(12),
        read_fails.to_string(),
    ];
    exchanges.extend(reread_12(true));
    let (app, transport, cx) = signed_in(widgets(), exchanges, cx);
    open_12(&app, cx);
    let composer = screen(&app, cx).read_with(cx, |screen, cx| {
        screen
            .detail()
            .expect("the detail is shown")
            .read(cx)
            .composer()
            .clone()
    });
    composer.update(cx, |composer, cx| composer.restore(UNSURE_TEXT, cx));
    click("composer-comment", cx);
    cx.run_until_parked();
    let text = |cx: &mut VisualTestContext| {
        composer.read_with(cx, |composer, cx| composer.text(cx).to_owned())
    };
    assert_eq!(
        transport.unused().len(),
        2,
        "the read failed once; the next try is still to come"
    );
    assert_eq!(text(cx), "", "nothing is known yet: the text stays held");

    cx.executor()
        .advance_clock(lycoris_state::UNAVAILABLE_RETRIES[0]);
    cx.run_until_parked();
    assert_eq!(transport.unused(), Vec::<String>::new(), "read again");
    assert_eq!(text(cx), "", "it is on GitHub: the box stays empty");
    let comment_url = format!("{ISSUES}/12/comments");
    assert_eq!(sent(&transport, "POST", &comment_url).len(), 1, "sent once");
}

/// The viewer posted the same words two minutes earlier. That copy is not the
/// comment GitHub gave no answer to (before, anything from five minutes back counted), so
/// the text comes back rather than being lost.
#[gpui::test]
fn an_earlier_copy_of_a_comment_without_a_clear_answer_does_not_count(cx: &mut TestAppContext) {
    let text = send_unsure_comment(
        reread_12_showing(&[("IC_widgets2", "2026-12-04T09:58:00Z")]),
        cx,
    );
    assert_eq!(text, UNSURE_TEXT, "not this comment: the text comes back");
}

/// The copy the issue already showed when the comment went (made seconds
/// before, elsewhere) is not it either.
#[gpui::test]
fn a_copy_shown_before_a_comment_went_does_not_count(cx: &mut TestAppContext) {
    let mine = [("IC_widgets2", "2026-12-04T10:00:00Z")];
    let opened = detail_12_with(|issue| with_my_copies(issue, &mine));
    let (text, _) = send_unsure_comment_on(detail_probe(12), opened, reread_12_showing(&mine), cx);
    assert_eq!(
        text, UNSURE_TEXT,
        "only the copy seen before: the text comes back"
    );
}

/// The read that looks for the comment starts after it and is never answered
/// "unchanged": #12's probe went out with its ETag before, and goes without it now. Before,
/// a 304 to the old ETag kept the timeline read before the comment, which then never showed
/// it, and the text came back to be posted twice.
#[gpui::test]
fn a_comment_without_a_clear_answer_is_looked_for_in_a_fresh_read(cx: &mut TestAppContext) {
    const ETAG: &str = "W/\"issue-12\"";
    let mut tagged: Value = serde_json::from_str(&detail_probe(12)).unwrap();
    tagged["response"]["headers"] = json!({ "etag": ETAG });
    let (text, transport) =
        send_unsure_comment_on(tagged.to_string(), detail_12(), reread_12(true), cx);
    assert_eq!(text, "", "it is on GitHub: the box stays empty");
    let url = format!("{ISSUES}/12");
    let validators: Vec<Option<String>> = transport
        .requests()
        .iter()
        .filter(|request| request.method().as_str() == "GET" && request.url().as_str() == url)
        .map(|request| {
            request
                .headers()
                .get("if-none-match")
                .and_then(|value| value.to_str().ok())
                .map(str::to_string)
        })
        .collect();
    assert_eq!(
        validators,
        vec![None, None],
        "opened, then read again without the ETag"
    );
}

/// Text handed back never replaces what the box holds: something typed
/// meanwhile stays first, the text comes after it, and text already there is not added again.
#[gpui::test]
fn handed_back_text_never_replaces_what_the_box_holds(cx: &mut TestAppContext) {
    let (app, _transport, cx) = signed_in(
        widgets(),
        vec![
            probe(),
            open_page(&rows(), true),
            detail_probe(12),
            detail_12(),
        ],
        cx,
    );
    open_12(&app, cx);
    let composer = screen(&app, cx).read_with(cx, |screen, cx| {
        screen
            .detail()
            .expect("the detail is shown")
            .read(cx)
            .composer()
            .clone()
    });
    let text = |cx: &mut VisualTestContext| {
        composer.read_with(cx, |composer, cx| composer.text(cx).to_owned())
    };
    composer.update(cx, |composer, cx| composer.restore("Typed meanwhile", cx));
    composer.update(cx, |composer, cx| composer.restore("First comment", cx));
    composer.update(cx, |composer, cx| composer.restore("Second comment\n", cx));
    assert_eq!(
        text(cx),
        "Typed meanwhile\n\nFirst comment\n\nSecond comment\n",
        "nothing dropped"
    );
    composer.update(cx, |composer, cx| composer.restore("First comment", cx));
    assert_eq!(
        text(cx),
        "Typed meanwhile\n\nFirst comment\n\nSecond comment\n",
        "nothing twice"
    );
}

/// [`detail`] of the open issue #12 with `edit` applied to its GraphQL object.
fn detail_12_with(edit: impl Fn(&mut Value)) -> String {
    let mut exchange: Value = serde_json::from_str(&detail_12()).unwrap();
    edit(&mut exchange["response"]["body"]["data"]["repository"]["issue"]);
    exchange.to_string()
}

/// The comment grace wrote on #12, editable by the viewer and holding a task list.
const GRACE_TASKS: &str = "Steps:\n- [ ] Restart twice\n- [ ] Watch it stop";

fn with_grace_tasks(issue: &mut Value) {
    let comment = &mut issue["timelineItems"]["nodes"][0];
    comment["body"] = json!(GRACE_TASKS);
    comment["viewerCanUpdate"] = json!(true);
}

#[gpui::test]
fn a_task_in_a_comment_is_ticked_on_the_text_github_has_now(cx: &mut TestAppContext) {
    let comment_url = format!("{ISSUES}/comments/2900000001");
    // Grace added a step on GitHub after the issue was read.
    let current = GRACE_TASKS.replacen("- [ ] Watch", "- [ ] Wait a minute\n- [ ] Watch", 1);
    let sent_body = current.replacen("- [ ] Watch", "- [x] Watch", 1);
    let (app, transport, cx) = signed_in(
        widgets(),
        vec![
            probe(),
            open_page(&rows(), true),
            detail_probe(12),
            detail_12_with(with_grace_tasks),
            // https://docs.github.com/en/rest/issues/comments#get-an-issue-comment
            get(
                &comment_url,
                json!({ "id": 2_900_000_001_u64, "body": current }),
            ),
            exchange(
                json!({ "method": "PATCH", "url": comment_url, "body": { "body": sent_body } }),
                200,
                json!({ "id": 2_900_000_001_u64, "body": sent_body }),
            ),
            // Refetched once GitHub has the edit.
            detail_probe(12),
            detail_12_with(with_grace_tasks),
        ],
        cx,
    );
    open_12(&app, cx);
    let offset = GRACE_TASKS.find("- [ ] Watch").unwrap() + 3;
    click(
        Box::leak(format!("md-IC_widgets1-task-{offset}").into_boxed_str()),
        cx,
    );

    assert_eq!(
        sent(&transport, "PATCH", &comment_url),
        [json!({ "body": sent_body })],
        "the toggle lands on the current text; grace's new step stays"
    );
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

#[gpui::test]
fn a_task_whose_line_changed_on_github_is_not_ticked(cx: &mut TestAppContext) {
    let seen = "- [ ] Reproduce\n- [ ] Fix";
    let current = "- [ ] Reproduce on 1.2\n- [ ] Fix";
    let (app, transport, cx) = signed_in(
        widgets(),
        vec![
            probe(),
            open_page(&rows(), true),
            detail_probe(12),
            detail_12_with(|issue| issue["body"] = json!(seen)),
            // https://docs.github.com/en/rest/issues/issues#get-an-issue
            get(
                &format!("{ISSUES}/12"),
                json!({ "number": 12, "body": current }),
            ),
            // Read again so the current text shows.
            detail_probe(12),
            detail_12_with(|issue| issue["body"] = json!(current)),
        ],
        cx,
    );
    open_12(&app, cx);
    let offset = seen.find("- [ ] Reproduce").unwrap() + 3;
    click(
        Box::leak(format!("md-I_widgets12-task-{offset}").into_boxed_str()),
        cx,
    );

    assert_eq!(
        sent(&transport, "PATCH", &format!("{ISSUES}/12")),
        Vec::<Value>::new()
    );
    let detail = screen(&app, cx).read_with(cx, |screen, _| screen.detail().cloned());
    let detail = detail.expect("the detail is shown");
    assert_eq!(
        detail.read_with(cx, |detail, _| detail.error().cloned()),
        Some("This changed on GitHub; refresh and try again.".into())
    );
    assert_eq!(
        detail.read_with(cx, |detail, cx| detail.detail(cx).map(|d| d.body.clone())),
        Some(current.to_owned())
    );
    assert_eq!(transport.unmatched(), Vec::<String>::new());
    assert_eq!(transport.unused(), Vec::<String>::new());
}

#[gpui::test]
fn the_filter_completes_a_qualifier_and_asks_githubs_search(cx: &mut TestAppContext) {
    let filter_text = "label:bug stops";
    let (app, transport, cx) = signed_in(
        widgets(),
        vec![
            probe(),
            open_page(&rows(), true),
            // One request for a filter: its rows and how many match open and closed.
            graphql(
                "FilteredIssues",
                json!({
                    "query": format!("repo:ada/widgets is:issue is:open {filter_text} sort:updated-desc"),
                    "open": format!("repo:ada/widgets is:issue is:open {filter_text}"),
                    "closed": format!("repo:ada/widgets is:issue is:closed {filter_text}"),
                }),
                json!({
                    "rateLimit": rate_limit(),
                    "search": {
                        "issueCount": 1,
                        "pageInfo": { "endCursor": null, "hasNextPage": false },
                        "nodes": [searched(row(12, "The widget stops spinning"))]
                    },
                    "open": { "issueCount": 1 },
                    "closed": { "issueCount": 4 }
                }),
            ),
        ],
        cx,
    );
    press("ctrl-4", cx);
    assert_eq!(numbers(&app, cx), [12, 11]);

    press("/", cx);
    cx.simulate_input("lab");
    redraw(cx);
    assert!(
        drawn("issue-completions", cx),
        "typing a qualifier offers completions"
    );
    press("tab", cx);
    let filter = screen(&app, cx).read_with(cx, |screen, cx| {
        screen
            .list()
            .expect("the list is built")
            .read(cx)
            .filter_field()
            .clone()
    });
    assert_eq!(
        filter.read_with(cx, |field, _| field.text().to_owned()),
        "label:",
        "Tab accepted the qualifier"
    );
    cx.simulate_input("bug");
    redraw(cx);
    assert_eq!(
        numbers(&app, cx),
        [12, 11],
        "the whole list is here and carries its labels: it answers at once"
    );
    let local = screen(&app, cx).read_with(cx, |screen, cx| {
        screen
            .list()
            .expect("the list is built")
            .read(cx)
            .filters_locally()
    });
    assert!(local);
    cx.executor().advance_clock(FILTER_PAUSE);
    redraw(cx);
    assert_eq!(
        filtered_searches(&transport),
        0,
        "and GitHub's search is not asked"
    );

    // A word could be in a body, which only GitHub reads.
    cx.simulate_input(" stops");
    cx.executor().advance_clock(FILTER_PAUSE);
    redraw(cx);
    assert_eq!(filtered_searches(&transport), 1);
    assert_eq!(numbers(&app, cx), [12]);
    let counts = screen(&app, cx).read_with(cx, |screen, cx| {
        screen
            .list()
            .expect("the list is built")
            .read(cx)
            .tab_counts(cx)
    });
    assert_eq!(
        counts,
        [Some(1), Some(4)],
        "one request brought the counts too"
    );
    assert_eq!(searches(&transport), Vec::<String>::new());
}

#[gpui::test]
fn the_issue_form_serializes_like_github_and_ctrl_enter_creates_it(cx: &mut TestAppContext) {
    let mut exchanges = vec![probe(), open_page(&rows(), true)];
    exchanges.extend(templates());
    exchanges.push(exchange(
        json!({ "method": "POST", "url": ISSUES }),
        201,
        json!({
            "id": 3_500_000_013_u64, "node_id": "I_widgets13", "number": 13,
            "title": "Crash on start", "state": "open", "state_reason": null,
            "html_url": "https://github.com/ada/widgets/issues/13",
            "updated_at": "2026-12-04T09:00:00Z", "user": { "login": "ada", "id": 1 },
            "labels": [], "assignees": []
        }),
    ));
    exchanges.extend(list_after_creating_13());
    exchanges.push(detail_probe(13));
    exchanges.push(detail(13, "Crash on start", "OPEN", None));
    let (app, transport, cx) = signed_in(widgets(), exchanges, cx);
    press("ctrl-4", cx);
    assert_eq!(numbers(&app, cx), [12, 11]);

    press("ctrl-i", cx);
    let sheet = screen(&app, cx)
        .read_with(cx, |screen, _| screen.create_sheet().cloned())
        .expect("Ctrl+I opened the new-issue sheet");
    let names = sheet.read_with(cx, |sheet, _| {
        sheet.templates().map(|templates| {
            templates
                .templates
                .iter()
                .map(|template| template.name.clone())
                .collect::<Vec<_>>()
        })
    });
    assert_eq!(names, Some(vec!["Bug report".to_owned()]));

    // The title has focus; Enter moves to the form's first field.
    cx.simulate_input("Crash on start");
    press("enter", cx);
    cx.simulate_input("It crashes");
    press("ctrl-enter", cx);
    let posted = sent(&transport, "POST", ISSUES);
    assert_eq!(posted.len(), 1, "one issue was created");
    assert_eq!(posted[0]["title"], "Crash on start");
    assert_eq!(posted[0]["body"], "### What happened?\n\nIt crashes");
    assert_eq!(posted[0]["labels"], json!(["bug"]), "the form's labels");
    redraw(cx);
    assert_eq!(
        shown_issue(&app, cx).map(|(number, _)| number),
        Some(13),
        "the new issue opens"
    );
}

#[gpui::test]
fn a_branch_for_an_issue_starts_at_the_fetched_default_branch(cx: &mut TestAppContext) {
    let repo = widgets();
    // `origin/main` as last fetched: one commit behind the local `main`.
    repo.git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
    let fetched = repo.rev_parse("HEAD");
    repo.run("write b.txt two\ncommit Local only");
    let path = repo.path().to_owned();
    let (app, _transport, cx) = signed_in(
        repo,
        vec![
            probe(),
            open_page(&rows(), true),
            detail_probe(12),
            detail_12(),
        ],
        cx,
    );
    open_12(&app, cx);

    cx.dispatch_action(lycoris_app::issues::CreateBranch);
    redraw(cx);
    let dialog = dialog::<IssueBranchDialog>(&app, cx).expect("the branch dialog opened");
    assert_eq!(
        dialog.read_with(cx, |dialog, cx| dialog
            .name_field()
            .read(cx)
            .text()
            .to_owned()),
        "12-the-widget-stops-spinning"
    );
    press("enter", cx);
    redraw(cx);

    let git = |args: &[&str]| lycoris_testkit::git_in(&path, args).trim().to_owned();
    assert_eq!(git(&["rev-parse", "12-the-widget-stops-spinning"]), fetched);
    assert_eq!(
        git(&["symbolic-ref", "--short", "HEAD"]),
        "12-the-widget-stops-spinning",
        "switched to the new branch"
    );
    assert_eq!(
        git(&["config", "branch.12-the-widget-stops-spinning.lycorisIssue"]),
        "12",
        "the issue is remembered for the pull request's `Closes #12`"
    );

    // Recorded: Ctrl+Z switches back and removes the branch.
    cx.simulate_keystrokes("ctrl-z");
    cx.run_until_parked();
    assert_eq!(git(&["symbolic-ref", "--short", "HEAD"]), "main");
    assert_eq!(
        git(&["branch", "--list", "12-the-widget-stops-spinning"]),
        "",
        "the branch is gone"
    );
}

#[gpui::test]
fn a_repository_with_issues_turned_off_says_so(cx: &mut TestAppContext) {
    let (app, transport, cx) = signed_in(widgets(), vec![probe(), open_page(&[], false)], cx);
    press("ctrl-4", cx);
    assert_eq!(numbers(&app, cx), Vec::<u64>::new());
    assert!(drawn("issues-disabled", cx));
    assert!(!drawn("issues-new", cx), "no New issue without issues");
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

#[gpui::test]
fn a_pull_request_from_an_issue_branch_closes_the_issue(cx: &mut TestAppContext) {
    let (repo, _bare) = fixture(false);
    // What "Create branch for this issue" records for the branch.
    repo.git(&["config", "branch.feature.lycorisIssue", "12"]);
    let (app, _transport, cx) = signed_in(
        repo,
        vec![repository(), no_templates(), no_collaborators()],
        cx,
    );
    press("ctrl-r", cx);
    let form = dialog::<CreatePullRequestDialog>(&app, cx).expect("the create dialog opens");
    assert_eq!(
        form.read_with(cx, |form, cx| form.body_field().read(cx).text().to_owned()),
        "It spins.\n\nCloses #12",
        "the commit's body, then the closing reference"
    );
}

#[gpui::test]
fn the_keyboard_closes_reopens_and_comments_on_an_issue(cx: &mut TestAppContext) {
    // Closing, reopening and commenting were mouse-only.
    let (app, transport, cx) = signed_in(
        widgets(),
        vec![
            probe(),
            open_page(&rows(), true),
            detail_probe(12),
            detail_12(),
            patch_12(
                &json!({ "state": "closed", "state_reason": "not_planned" }),
                "closed",
                "not_planned",
            ),
            detail_probe(12),
            detail(
                12,
                "The widget stops spinning",
                "CLOSED",
                Some("NOT_PLANNED"),
            ),
            patch_12(
                &json!({ "state": "open", "state_reason": "reopened" }),
                "open",
                "reopened",
            ),
            detail_probe(12),
            detail(12, "The widget stops spinning", "OPEN", Some("REOPENED")),
        ],
        cx,
    );
    open_12(&app, cx);
    let command = |label: &str, cx: &mut VisualTestContext| {
        press("ctrl-k", cx);
        cx.simulate_input(label);
        redraw(cx);
        press("enter", cx);
    };

    command("Close issue as not planned", cx);
    assert_eq!(
        sent(&transport, "PATCH", &format!("{ISSUES}/12")),
        [json!({ "state": "closed", "state_reason": "not_planned" })]
    );
    assert_eq!(
        shown_issue(&app, cx).and_then(|(_, state)| state),
        Some(IssueState::Closed(Some(
            lycoris_github::CloseReason::NotPlanned
        )))
    );

    command("Reopen issue", cx);
    assert_eq!(
        sent(&transport, "PATCH", &format!("{ISSUES}/12")).last(),
        Some(&json!({ "state": "open", "state_reason": "reopened" }))
    );

    // C, from anywhere in the issue, puts the cursor in the composer.
    let composer = screen(&app, cx).read_with(cx, |screen, cx| {
        screen
            .detail()
            .map(|detail| gpui::Focusable::focus_handle(detail.read(cx).composer().read(cx), cx))
    });
    let composer = composer.expect("the issue is shown");
    let in_composer =
        |cx: &mut VisualTestContext| cx.update(|window, cx| composer.contains_focused(window, cx));
    // F6 moves from the issue to the composer and Shift+F6 back.
    press("f6", cx);
    assert!(in_composer(cx), "F6 reaches the composer");
    press("shift-f6", cx);
    assert!(!in_composer(cx), "Shift+F6 goes back to the issue");
    press("c", cx);
    assert!(in_composer(cx), "C reaches the composer");
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// As on a pull request: `C` on a long issue brings the composer at the end of the timeline
/// into view and the keyboard stays there. Below the fold the composer was never drawn, so
/// the shell took the focus back after two frames.
#[gpui::test]
fn c_on_a_long_issue_brings_the_composer_into_view_and_keeps_the_keyboard(cx: &mut TestAppContext) {
    let long: Vec<String> = (1..=300)
        .map(|step| format!("Step {step}: restart the widget and watch it."))
        .collect();
    let long = long.join("\n\n");
    let (app, _transport, cx) = signed_in(
        widgets(),
        vec![
            probe(),
            open_page(&rows(), true),
            detail_probe(12),
            detail_12_with(move |issue| {
                issue["timelineItems"]["nodes"][0]["body"] = json!(long.clone());
            }),
        ],
        cx,
    );
    open_12(&app, cx);
    assert!(!drawn("composer", cx), "the composer starts below the fold");

    press("c", cx);
    // The shell takes the focus back from an element still undrawn after two frames.
    for _ in 0..3 {
        cx.update(gpui::Window::simulate_next_frame);
        redraw(cx);
    }
    assert!(drawn("composer", cx), "scrolled into view");
    let detail = screen(&app, cx)
        .read_with(cx, |screen, _| screen.detail().cloned())
        .expect("the issue is shown");
    let composer = detail.read_with(cx, |detail, _| detail.composer().clone());
    let focus = cx.update(|_, cx| gpui::Focusable::focus_handle(composer.read(cx), cx));
    assert!(
        cx.update(|window, cx| focus.contains_focused(window, cx)),
        "the keyboard is in the composer"
    );
    press("o k", cx);
    assert_eq!(
        composer.read_with(cx, |composer, cx| composer.text(cx).to_owned()),
        "ok"
    );
}

/// F6 into the issue's "Comment" pane brings the composer into view as `C` does, and the
/// keyboard stays there.
#[gpui::test]
fn f6_into_the_comment_pane_of_a_long_issue_brings_the_composer_into_view(cx: &mut TestAppContext) {
    let long: Vec<String> = (1..=300)
        .map(|step| format!("Step {step}: restart the widget and watch it."))
        .collect();
    let long = long.join("\n\n");
    let (app, _transport, cx) = signed_in(
        widgets(),
        vec![
            probe(),
            open_page(&rows(), true),
            detail_probe(12),
            detail_12_with(move |issue| {
                issue["timelineItems"]["nodes"][0]["body"] = json!(long.clone());
            }),
        ],
        cx,
    );
    open_12(&app, cx);
    assert!(!drawn("composer", cx), "the composer starts below the fold");
    let detail = screen(&app, cx)
        .read_with(cx, |screen, _| screen.detail().cloned())
        .expect("the issue is shown");
    let composer = detail.read_with(cx, |detail, _| detail.composer().clone());
    let focus = cx.update(|_, cx| gpui::Focusable::focus_handle(composer.read(cx), cx));
    let in_composer =
        |cx: &mut VisualTestContext| cx.update(|window, cx| focus.contains_focused(window, cx));

    for _ in 0..5 {
        if in_composer(cx) {
            break;
        }
        press("f6", cx);
    }
    assert!(
        in_composer(cx),
        "F6 reached the Comment pane and kept it (an undrawn composer loses the focus)"
    );
    // The shell takes the focus back from an element still undrawn after two frames.
    for _ in 0..3 {
        cx.update(gpui::Window::simulate_next_frame);
        redraw(cx);
    }
    assert!(drawn("composer", cx), "scrolled into view");
    assert!(in_composer(cx), "the keyboard is in the composer");
    press("o k", cx);
    assert_eq!(
        composer.read_with(cx, |composer, cx| composer.text(cx).to_owned()),
        "ok"
    );
}

/// As on the pull request detail: the metadata column sits a fixed gap beside the timeline
/// at 2000 px (the page stops growing at `CONVERSATION_PAGE_MAX_WIDTH`) and at 1200 px (the
/// timeline narrows, the column keeps its width), and the header lines up with the timeline.
#[gpui::test]
fn the_issue_metadata_column_sits_beside_the_timeline_at_any_width(cx: &mut TestAppContext) {
    use lycoris_theme::metrics;

    let (app, _transport, cx) = signed_in(
        widgets(),
        vec![
            probe(),
            open_page(&rows(), true),
            detail_probe(12),
            detail_12_with(|_| {}),
        ],
        cx,
    );
    open_12(&app, cx);
    let bounds_of = |selector: &'static str, cx: &mut VisualTestContext| {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        cx.debug_bounds(selector)
            .unwrap_or_else(|| panic!("`{selector}` is drawn"))
    };
    let mut timeline_widths = Vec::new();
    for width in [2000., 1200.] {
        cx.simulate_resize(gpui::size(gpui::px(width), gpui::px(900.)));
        let timeline = bounds_of("issue-timeline", cx);
        // The description card: the timeline's rows fill it (they were once capped at a
        // reading width, which left the gap inside the timeline).
        let card = bounds_of("timeline-content-0", cx);
        let sidebar = bounds_of("issue-detail-meta", cx);
        let title = bounds_of("issue-detail-title", cx);
        let gap = sidebar.left() - card.right();
        assert!(
            (gap - metrics::CONVERSATION_SIDEBAR_GAP).abs() < gpui::px(1.),
            "at {width} px the column is {gap:?} from the timeline"
        );
        assert!(
            (sidebar.size.width - metrics::CONVERSATION_SIDEBAR_WIDTH).abs() < gpui::px(1.),
            "at {width} px the column keeps its width"
        );
        assert!(
            (title.left() - card.left()).abs() < gpui::px(1.),
            "at {width} px the header lines up with the timeline"
        );
        assert!(
            sidebar.right() - title.left() <= metrics::CONVERSATION_PAGE_MAX_WIDTH,
            "at {width} px the page stops at its widest"
        );
        timeline_widths.push(timeline.size.width);
    }
    assert!(
        timeline_widths[1] < timeline_widths[0],
        "the timeline narrows with the window: {timeline_widths:?}"
    );
}

/// A repository opened while Issues is hidden has no remotes for a moment; the screen
/// follows them when they arrive, so showing it lists the new repository's issues, not
/// nothing.
#[gpui::test]
fn issues_follow_a_repository_opened_while_hidden(cx: &mut TestAppContext) {
    // Shown again over ada/gadgets, the list probes and reads that repository's first page.
    let [gadgets_probe, gadgets_page] = gadgets_list();
    let (app, _transport, cx) = signed_in(
        widgets(),
        vec![
            probe(),
            open_page(&rows(), true),
            gadgets_probe,
            gadgets_page,
        ],
        cx,
    );
    press("ctrl-4", cx);
    press("ctrl-1", cx);
    let other = gadgets();
    cx.update(|_, cx| lycoris_app::repositories::add_folder(other.path().to_owned(), cx));
    cx.run_until_parked();
    press("ctrl-4", cx);
    let followed = screen(&app, cx).read_with(cx, |screen, cx| {
        screen.list().map(|list| list.read(cx).repo().name.clone())
    });
    assert_eq!(followed.as_deref(), Some("gadgets"));
}

/// Typing narrows the loaded issues at once; while GitHub's search is on its way the
/// narrowed rows stay (no blank list, no skeleton), and GitHub's answer replaces them.
#[gpui::test]
fn the_filter_narrows_at_once_and_keeps_rows_while_github_searches(cx: &mut TestAppContext) {
    // One request for a filter: its rows and how many match open and closed.
    let answer = graphql(
        "FilteredIssues",
        json!({
            "query": "repo:ada/widgets is:issue is:open rate sort:updated-desc",
            "open": "repo:ada/widgets is:issue is:open rate",
            "closed": "repo:ada/widgets is:issue is:closed rate",
        }),
        json!({
            "rateLimit": rate_limit(),
            "search": {
                "issueCount": 1,
                "pageInfo": { "endCursor": null, "hasNextPage": false },
                "nodes": [searched(row(11, "Document the spin rate"))]
            },
            "open": { "issueCount": 1 },
            "closed": { "issueCount": 0 }
        }),
    );
    let (app, gate, cx) =
        crate::pull_request_detail::gated_over(vec![probe(), open_page(&rows(), true), answer], cx);
    press("ctrl-4", cx);
    assert_eq!(numbers(&app, cx), [12, 11]);

    press("/", cx);
    cx.simulate_input("rate");
    redraw(cx);
    assert_eq!(
        numbers(&app, cx),
        [11],
        "narrowed at once, before GitHub is asked"
    );

    gate.hold();
    cx.executor().advance_clock(FILTER_PAUSE);
    redraw(cx);
    assert!(gate.waiting() > 0, "GitHub's search was asked");
    cx.executor().advance_clock(Duration::from_secs(1));
    redraw(cx);
    assert_eq!(
        numbers(&app, cx),
        [11],
        "the narrowed rows stay while GitHub searches"
    );
    assert!(!drawn("issues-loading", cx), "no skeleton over them");

    gate.release();
    cx.run_until_parked();
    redraw(cx);
    assert_eq!(numbers(&app, cx), [11]);
}

// ---------------------------------------------------------------------------------------
// A repository bound to the host's second account

/// The exchange's request must carry hubot's token, the account ada/widgets is bound to:
/// sent with ada's (the host's default) it does not match, and the test fails on it.
fn as_bound_account(exchange: &str) -> String {
    let mut exchange: Value = serde_json::from_str(exchange).unwrap();
    exchange["request"]["headers"] = json!({
        "authorization": format!("Bearer {}", crate::bound_account::BOUND_TOKEN)
    });
    exchange.to_string()
}

/// A repository bound to hubot while ada stays github.com's default: a comment and a new
/// issue go out as hubot, with exactly the documented bodies.
#[gpui::test]
fn a_bound_repositorys_comment_and_new_issue_go_out_as_the_bound_account(cx: &mut TestAppContext) {
    let comment_url = format!("{ISSUES}/12/comments");
    let mut exchanges = vec![
        crate::bound_account::bound_viewer(),
        // hubot, the second account, has no Inbox of its own: ada's polls.
        probe(),
        open_page(&rows(), true),
        detail_probe(12),
        detail_12(),
        as_bound_account(&exchange(
            json!({ "method": "POST", "url": comment_url, "body": { "body": "Still spinning down." } }),
            201,
            json!({ "id": 2_900_000_002_u64, "node_id": "IC_widgets2", "body": "Still spinning down." }),
        )),
        detail_probe(12),
        detail_12(),
    ];
    exchanges.extend(templates());
    exchanges.push(as_bound_account(&exchange(
        json!({
            "method": "POST",
            "url": ISSUES,
            "body": {
                "title": "Crash on start",
                "body": "### What happened?\n\nIt crashes",
                "labels": ["bug"]
            }
        }),
        201,
        json!({
            "id": 3_500_000_013_u64, "node_id": "I_widgets13", "number": 13,
            "title": "Crash on start", "state": "open", "state_reason": null,
            "html_url": "https://github.com/ada/widgets/issues/13",
            "updated_at": "2026-12-04T09:00:00Z", "user": { "login": "hubot", "id": 2 },
            "labels": [], "assignees": []
        }),
    )));
    exchanges.extend(list_after_creating_13());
    exchanges.push(detail_probe(13));
    exchanges.push(detail(13, "Crash on start", "OPEN", None));
    let (app, transport, cx) = signed_in(widgets(), exchanges, cx);
    crate::bound_account::bind_active_to_second_account(cx);
    open_12(&app, cx);

    let composer = screen(&app, cx).read_with(cx, |screen, cx| {
        screen
            .detail()
            .expect("the detail is shown")
            .read(cx)
            .composer()
            .clone()
    });
    composer.update(cx, |composer, cx| {
        composer.restore("Still spinning down.", cx);
    });
    click("composer-comment", cx);
    let bound = format!("Bearer {}", crate::bound_account::BOUND_TOKEN);
    assert_eq!(
        sent(&transport, "POST", &comment_url),
        [json!({ "body": "Still spinning down." })]
    );
    assert_eq!(
        crate::bound_account::tokens(&transport, |url| url == comment_url),
        std::slice::from_ref(&bound),
        "the comment is posted as hubot"
    );

    press("ctrl-i", cx);
    cx.simulate_input("Crash on start");
    press("enter", cx);
    cx.simulate_input("It crashes");
    press("ctrl-enter", cx);
    assert_eq!(
        sent(&transport, "POST", ISSUES).len(),
        1,
        "one issue was created"
    );
    let created: Vec<String> = transport
        .requests()
        .iter()
        .filter(|request| request.method() == "POST" && request.url().as_str() == ISSUES)
        .filter_map(|request| {
            request
                .headers()
                .get("authorization")
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned)
        })
        .collect();
    assert_eq!(created, [bound], "the issue is opened as hubot");
    // Background revalidations after the writes are not this test's subject; no write may
    // have gone out unmatched (with another token or body).
    let unmatched_writes: Vec<String> = transport
        .unmatched()
        .into_iter()
        .filter(|request| request.starts_with("POST https://api.github.com/repos/"))
        .collect();
    assert_eq!(unmatched_writes, Vec::<String>::new());
}

/// Ticking a task in a repository bound to hubot reads and edits the
/// comment as hubot, never as ada (the host's default). Each exchange matches only hubot's
/// token, so a request sent as ada stays unanswered and unmatched.
#[gpui::test]
fn a_task_ticked_in_a_bound_repository_goes_out_as_the_bound_account(cx: &mut TestAppContext) {
    let comment_url = format!("{ISSUES}/comments/2900000001");
    let sent_body = GRACE_TASKS.replacen("- [ ] Watch", "- [x] Watch", 1);
    let (app, transport, cx) = signed_in(
        widgets(),
        vec![
            crate::bound_account::bound_viewer(),
            probe(),
            open_page(&rows(), true),
            detail_probe(12),
            detail_12_with(with_grace_tasks),
            as_bound_account(&get(
                &comment_url,
                json!({ "id": 2_900_000_001_u64, "body": GRACE_TASKS }),
            )),
            as_bound_account(&exchange(
                json!({ "method": "PATCH", "url": comment_url, "body": { "body": sent_body } }),
                200,
                json!({ "id": 2_900_000_001_u64, "body": sent_body }),
            )),
            detail_probe(12),
            detail_12_with(with_grace_tasks),
        ],
        cx,
    );
    crate::bound_account::bind_active_to_second_account(cx);
    open_12(&app, cx);
    let offset = GRACE_TASKS.find("- [ ] Watch").unwrap() + 3;
    click(
        Box::leak(format!("md-IC_widgets1-task-{offset}").into_boxed_str()),
        cx,
    );

    assert_eq!(
        sent(&transport, "PATCH", &comment_url),
        [json!({ "body": sent_body })],
        "the task is ticked"
    );
    let bound = format!("Bearer {}", crate::bound_account::BOUND_TOKEN);
    assert_eq!(
        crate::bound_account::tokens(&transport, |url| url == comment_url),
        [bound.clone(), bound],
        "the comment is read and edited as hubot"
    );
    let unmatched: Vec<String> = transport
        .unmatched()
        .into_iter()
        .filter(|request| request.contains(&comment_url))
        .collect();
    assert_eq!(unmatched, Vec::<String>::new(), "nothing went out as ada");
}

/// Ctrl+click opens the issue's page on GitHub and stays on the list: no
/// detail is shown or asked for.
#[gpui::test]
fn ctrl_click_opens_the_issue_on_github_and_stays_on_the_list(cx: &mut TestAppContext) {
    let (app, transport, cx) = signed_in(widgets(), vec![probe(), open_page(&rows(), true)], cx);
    press("ctrl-4", cx);
    let row = cx.debug_bounds("issue-row-1").expect("#11 is drawn");
    let ctrl = cx.update(|_, cx| Modifiers::secondary_key(cx));
    cx.simulate_click(row.center(), ctrl);
    cx.run_until_parked();
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://github.com/ada/widgets/issues/11")
    );
    assert_eq!(shown_issue(&app, cx), None, "the list stays");
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// The pull requests that close an issue are listed under Development, each a link
/// to its page.
#[gpui::test]
fn the_sidebar_lists_the_pull_requests_that_close_the_issue(cx: &mut TestAppContext) {
    let mut with_pull: Value = serde_json::from_str(&detail_12()).unwrap();
    with_pull["response"]["body"]["data"]["repository"]["issue"]["closedByPullRequestsReferences"] = json!({ "nodes": [{
        "__typename": "PullRequest",
        "number": 31,
        "title": "Keep the widget spinning",
        "url": "https://github.com/ada/widgets/pull/31",
        "pullState": "OPEN",
        "repository": { "nameWithOwner": "ada/widgets" }
    }] });
    let (app, _transport, cx) = signed_in(
        widgets(),
        vec![
            probe(),
            open_page(&rows(), true),
            detail_probe(12),
            with_pull.to_string(),
        ],
        cx,
    );
    open_12(&app, cx);
    assert!(drawn("linked-0", cx), "the closing pull request is drawn");
    assert!(!drawn("linked-1", cx), "and only it");
    click("linked-0", cx);
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://github.com/ada/widgets/pull/31")
    );
}

/// The title of the issue shown, when its detail has been read.
fn shown_title(app: &TestApp, cx: &mut VisualTestContext) -> Option<String> {
    let screen = screen(app, cx);
    screen.read_with(cx, |screen, cx| {
        screen
            .detail()
            .and_then(|detail| detail.read(cx).detail(cx).map(|d| d.summary.title.clone()))
    })
}

/// `PATCH /repos/ada/widgets/issues/12` renaming it to `title`, answered with the issue.
fn rename_12(title: &str) -> String {
    exchange(
        json!({ "method": "PATCH", "url": format!("{ISSUES}/12"), "body": { "title": title } }),
        200,
        json!({
            "id": 3_500_000_012_u64, "node_id": "I_widgets12", "number": 12,
            "title": title, "state": "open", "state_reason": null,
            "html_url": "https://github.com/ada/widgets/issues/12",
            "updated_at": "2026-12-04T09:00:00Z", "user": { "login": "grace", "id": 2 },
            "labels": [], "assignees": []
        }),
    )
}

#[gpui::test]
fn the_title_of_an_issue_is_renamed_in_place_like_a_pull_requests(cx: &mut TestAppContext) {
    const RENAMED: &str = "The widget stops spinning after a restart";
    let (app, transport, cx) = signed_in(
        widgets(),
        vec![
            probe(),
            open_page(&rows(), true),
            detail_probe(12),
            detail_12(),
            rename_12(RENAMED),
            detail_probe(12),
            detail(12, RENAMED, "OPEN", None),
        ],
        cx,
    );
    open_12(&app, cx);

    // F2 opens the field; Escape keeps the title, sends nothing and stays on the issue.
    press("f2", cx);
    assert!(
        !drawn("issue-detail-title", cx),
        "the field replaces the title"
    );
    press("escape", cx);
    assert!(
        drawn("issue-detail-title", cx),
        "Escape gives the title back"
    );
    assert_eq!(shown_issue(&app, cx).map(|(number, _)| number), Some(12));
    // An unchanged title is not sent either.
    press("f2", cx);
    press("enter", cx);
    assert_eq!(
        sent(&transport, "PATCH", &format!("{ISSUES}/12")),
        Vec::<Value>::new()
    );

    // A click on the title opens it too; the old title is selected, so typing replaces it.
    click("issue-detail-title", cx);
    cx.simulate_input(RENAMED);
    press("enter", cx);
    assert_eq!(
        sent(&transport, "PATCH", &format!("{ISSUES}/12")),
        [json!({ "title": RENAMED })],
        "exactly the documented body"
    );
    assert_eq!(shown_title(&app, cx).as_deref(), Some(RENAMED));
    assert!(drawn("issue-detail-title", cx));
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

#[gpui::test]
fn an_issue_the_viewer_may_not_update_keeps_its_title(cx: &mut TestAppContext) {
    let (app, transport, cx) = signed_in(
        widgets(),
        vec![
            probe(),
            open_page(&rows(), true),
            detail_probe(12),
            detail_12_with(|issue| issue["viewerCanUpdate"] = json!(false)),
        ],
        cx,
    );
    open_12(&app, cx);
    click("issue-detail-title", cx);
    press("f2", cx);
    assert!(
        drawn("issue-detail-title", cx),
        "no field: neither the click nor F2 edits"
    );
    assert_eq!(
        shown_title(&app, cx).as_deref(),
        Some("The widget stops spinning")
    );
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// The avatars at the end of a row name the people and what they are to it on hover: a
/// lone initial read as stray.
#[gpui::test]
fn a_rows_avatars_name_the_assignees_on_hover(cx: &mut TestAppContext) {
    let (_app, transport, cx) = signed_in(widgets(), vec![probe(), open_page(&rows(), true)], cx);
    press("ctrl-4", cx);
    let tooltip = "tooltip Assignees: ada";
    assert!(!drawn(tooltip, cx));
    let people = cx
        .debug_bounds("issue-row-0-people")
        .expect("the first row's avatars are drawn");
    cx.simulate_mouse_move(people.center(), None, Modifiers::none());
    cx.executor().advance_clock(Duration::from_secs(1));
    assert!(drawn(tooltip, cx), "after the hover delay");
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// A row's menu belongs to the issue it was opened on. When that issue leaves the list while
/// the menu is open (closed on github.com, seen by the next poll), the selection falls back
/// to the first row; the menu closes with its issue rather than run its entries (Copy link,
/// Create branch for issue…) on that other row.
#[gpui::test]
fn a_rows_menu_closes_when_its_issue_leaves_the_list(cx: &mut TestAppContext) {
    let exchanges = vec![
        viewer(),
        probe(),
        open_page(&rows(), true),
        // #11 was closed elsewhere: the poll's probe finds it changed and the page, read
        // again, no longer lists it.
        get(
            PROBE,
            json!([{ "number": 11, "state": "closed", "updated_at": "2026-12-04T08:00:00Z" }]),
        ),
        open_page(&[row(12, "The widget stops spinning")], true),
        // The sidebar's Actions count reads the branch's runs once in the same two minutes.
        crate::actions::runs_on_main(&[]),
    ];
    // No Inbox listing of its own: the app is served the quiet one, which polls once a day,
    // so the two minutes below ask for nothing else.
    let (app, transport, cx) = open_app(Some(widgets()), &exchanges, None, cx);
    sign_in(cx);
    cx.run_until_parked();
    press("ctrl-4", cx);
    let row = cx.debug_bounds("issue-row-1").expect("#11 is drawn");
    cx.simulate_mouse_down(row.center(), gpui::MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(row.center(), gpui::MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    let menu_open = |cx: &mut VisualTestContext| {
        let list = screen(&app, cx)
            .read_with(cx, |screen, _| screen.list().cloned())
            .expect("the list is shown");
        list.read_with(cx, |list, _| list.row_menu().is_some())
    };
    assert!(menu_open(cx), "the menu of #11");

    cx.executor()
        .advance_clock(lycoris_state::ISSUE_LIST_INTERVAL);
    redraw(cx);
    assert_eq!(numbers(&app, cx), [12], "the poll dropped the menu's issue");
    assert!(!menu_open(cx), "the menu went with its issue");
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// Esc never throws away the answers typed into an issue form, which no draft keeps: the
/// sheet stays and says what discards them. With nothing answered it closes.
#[gpui::test]
fn escape_keeps_an_issue_form_with_answers_open(cx: &mut TestAppContext) {
    let mut exchanges = vec![probe(), open_page(&rows(), true)];
    // The sheet opens twice, and the list is read again each time it closes.
    for _ in 0..2 {
        exchanges.extend([probe(), open_page(&rows(), true)]);
    }
    exchanges.extend(templates());
    exchanges.extend(templates());
    let (app, _transport, cx) = signed_in(widgets(), exchanges, cx);
    let open = |cx: &mut VisualTestContext| {
        screen(&app, cx).read_with(cx, |screen, _| screen.create_sheet().is_some())
    };
    press("ctrl-4", cx);
    press("ctrl-i", cx);
    assert!(open(cx));
    press("escape", cx);
    assert!(!open(cx), "nothing was typed");

    press("ctrl-i", cx);
    press("enter", cx);
    cx.simulate_input("It crashes");
    press("escape", cx);
    assert!(open(cx), "the answer would be lost");
    assert!(drawn("issue-create-error", cx), "the sheet says so");
    // From the title too, where Esc means the same.
    let sheet = screen(&app, cx).read_with(cx, |screen, _| screen.create_sheet().cloned());
    let title = sheet.unwrap().read_with(cx, |sheet, cx| {
        gpui::Focusable::focus_handle(sheet.title_field().read(cx), cx)
    });
    cx.update(|window, cx| window.focus(&title, cx));
    cx.run_until_parked();
    press("escape", cx);
    assert!(open(cx));

    click("issue-create-cancel", cx);
    assert!(!open(cx), "Cancel discards them");
}

/// The title in the new-issue sheet shown and whether its form has answers.
fn sheet(app: &TestApp, cx: &mut VisualTestContext) -> Option<(String, bool)> {
    let sheet = screen(app, cx).read_with(cx, |screen, _| screen.create_sheet().cloned())?;
    Some(sheet.read_with(cx, |sheet, cx| {
        let title = sheet.title_field().read(cx).text().to_owned();
        (title, sheet.holds_answers(cx))
    }))
}

/// The answers of an issue form are in no draft: the sheet itself waits while another
/// repository is on screen, and is gone for good once cancelled.
#[gpui::test]
fn the_answers_of_an_issue_form_wait_for_a_switch_back(cx: &mut TestAppContext) {
    let mut exchanges = vec![probe(), open_page(&rows(), true)];
    exchanges.extend(templates());
    exchanges.extend(gadgets_list());
    let (app, transport, cx) = signed_in(widgets(), exchanges, cx);
    transport.allow_unmatched("how often a list is read again is not what this checks");
    transport.allow_unused("how often a list is read again is not what this checks");
    let here = active_model(cx).unwrap().read_with(cx, |model, _| model.id);
    let other = gadgets();
    cx.update(|_, cx| lycoris_app::repositories::add_folder(other.path().to_owned(), cx));
    cx.run_until_parked();
    let there = active_model(cx).unwrap().read_with(cx, |model, _| model.id);
    let workspace = app_state(cx, |state, _| state.workspace.clone());
    let activate = |id, cx: &mut VisualTestContext| {
        cx.update(|_, cx| workspace.update(cx, |workspace, cx| workspace.activate(id, cx)));
        cx.run_until_parked();
        redraw(cx);
    };
    activate(here, cx);
    press("ctrl-4", cx);
    press("ctrl-i", cx);
    cx.simulate_input("Crash on start");
    press("enter", cx);
    cx.simulate_input("It crashes");
    redraw(cx);
    let answered = sheet(&app, cx);
    let (title, answers) = answered.clone().expect("the sheet is open");
    assert!(title.starts_with("Crash on start") && answers, "{title}");

    activate(there, cx);
    assert_eq!(sheet(&app, cx), None, "no sheet of another repository");
    activate(here, cx);
    assert_eq!(sheet(&app, cx), answered, "the sheet is back");
    // Another issue opened over it keeps it as well.
    cx.update(|window, cx| {
        window.dispatch_action(
            Box::new(lycoris_app::issues::OpenIssue {
                repo: lycoris_git::RemoteRepo {
                    host: "github.com".to_owned(),
                    owner: "ada".to_owned(),
                    name: "widgets".to_owned(),
                },
                number: 12,
            }),
            cx,
        );
    });
    redraw(cx);
    assert_eq!(shown_issue(&app, cx).map(|(number, _)| number), Some(12));
    press("ctrl-i", cx);
    assert_eq!(sheet(&app, cx), answered, "and not a new one");

    click("issue-create-cancel", cx);
    assert_eq!(sheet(&app, cx), None);
    activate(there, cx);
    activate(here, cx);
    assert_eq!(sheet(&app, cx), None, "cancelled for good");
}

/// An issue opened while another repository was active, as the Inbox does, and kept since:
/// opened again from its own repository's list it offers what an issue there offers.
#[gpui::test]
fn an_issue_kept_from_another_repository_can_have_its_branch_here(cx: &mut TestAppContext) {
    let [gadgets_probe, gadgets_page] = gadgets_list();
    let (app, transport, cx) = signed_in(
        widgets(),
        vec![
            probe(),
            open_page(&rows(), true),
            detail_probe(12),
            detail_12(),
            // Opened again, it asks once more.
            detail_probe(12),
            detail_12(),
            gadgets_probe,
            gadgets_page,
        ],
        cx,
    );
    transport.allow_unused("how often a kept issue is read again is not what this checks");
    let here = active_model(cx).unwrap().read_with(cx, |model, _| model.id);
    let other = gadgets();
    cx.update(|_, cx| lycoris_app::repositories::add_folder(other.path().to_owned(), cx));
    cx.run_until_parked();
    cx.update(|window, cx| {
        window.dispatch_action(
            Box::new(lycoris_app::issues::OpenIssue {
                repo: lycoris_git::RemoteRepo {
                    host: "github.com".to_owned(),
                    owner: "ada".to_owned(),
                    name: "widgets".to_owned(),
                },
                number: 12,
            }),
            cx,
        );
    });
    redraw(cx);
    assert_eq!(shown_issue(&app, cx).map(|(number, _)| number), Some(12));

    let workspace = app_state(cx, |state, _| state.workspace.clone());
    workspace.update(cx, |workspace, cx| workspace.activate(here, cx));
    cx.run_until_parked();
    open_12(&app, cx);
    cx.dispatch_action(lycoris_app::issues::CreateBranch);
    redraw(cx);
    assert!(
        dialog::<IssueBranchDialog>(&app, cx).is_some(),
        "the branch dialog opened"
    );
}

/// Closing an issue of another repository, opened from the Inbox, leaves the active
/// repository's issue of the same number as its list has it.
#[gpui::test]
fn closing_another_repositorys_issue_leaves_the_row_of_that_number_alone(cx: &mut TestAppContext) {
    let page = |after: Option<&str>, next: Option<&str>, node: Value| {
        graphql(
            "IssueList",
            json!({ "owner": "ada", "name": "gadgets", "states": ["OPEN"], "after": after }),
            json!({
                "rateLimit": rate_limit(),
                "repository": {
                    "hasIssuesEnabled": true,
                    "viewerPermission": "WRITE",
                    "issues": {
                        "totalCount": 2,
                        "pageInfo": { "endCursor": next, "hasNextPage": next.is_some() },
                        "nodes": [node]
                    }
                }
            }),
        )
    };
    let [gadgets_probe, _] = gadgets_list();
    // Closed while the list was read: a refused close elsewhere must not reopen it either.
    let mut twelve = row(12, "The gadget rattles");
    twelve["state"] = json!("CLOSED");
    let (app, transport, cx) = signed_in(
        gadgets(),
        vec![
            gadgets_probe,
            page(None, Some("two"), row(3, "The gadget hums")),
            page(Some("two"), None, twelve),
            detail_probe(12),
            detail_12(),
            exchange(
                json!({ "method": "PATCH", "url": format!("{ISSUES}/12") }),
                403,
                json!({ "message": "You can't perform that action at this time." }),
            ),
        ],
        cx,
    );
    press("ctrl-4", cx);
    assert_eq!(numbers(&app, cx), [3, 12]);
    cx.update(|window, cx| {
        window.dispatch_action(
            Box::new(lycoris_app::issues::OpenIssue {
                repo: lycoris_git::RemoteRepo {
                    host: "github.com".to_owned(),
                    owner: "ada".to_owned(),
                    name: "widgets".to_owned(),
                },
                number: 12,
            }),
            cx,
        );
    });
    redraw(cx);
    assert_eq!(shown_issue(&app, cx), Some((12, Some(IssueState::Open))));

    click("composer-action-1", cx);
    assert_eq!(sent(&transport, "PATCH", &format!("{ISSUES}/12")).len(), 1);
    let state = screen(&app, cx).read_with(cx, |screen, cx| {
        let list = screen.list().unwrap().read(cx);
        list.rows(cx)
            .find(|row| row.number == 12)
            .map(|row| row.state)
    });
    assert_eq!(
        state,
        Some(IssueState::Closed(None)),
        "the gadget's own state"
    );
}

/// A close GitHub refuses is not announced as done, and leaves the row of a later page as it
/// was.
#[gpui::test]
fn a_refused_close_takes_back_its_toast_and_the_row_of_a_later_page(cx: &mut TestAppContext) {
    let page = |after: Option<&str>, next: Option<&str>, nodes: Value| {
        graphql(
            "IssueList",
            json!({ "owner": "ada", "name": "widgets", "states": ["OPEN"], "after": after }),
            json!({
                "rateLimit": rate_limit(),
                "repository": {
                    "hasIssuesEnabled": true,
                    "viewerPermission": "WRITE",
                    "issues": {
                        "totalCount": 2,
                        "pageInfo": { "endCursor": next, "hasNextPage": next.is_some() },
                        "nodes": nodes
                    }
                }
            }),
        )
    };
    let (app, transport, cx) = signed_in(
        widgets(),
        vec![
            probe(),
            page(
                None,
                Some("two"),
                json!([row(12, "The widget stops spinning")]),
            ),
            page(
                Some("two"),
                None,
                json!([row(11, "Document the spin rate")]),
            ),
            detail_probe(11),
            detail(11, "Document the spin rate", "OPEN", None),
            exchange(
                json!({ "method": "PATCH", "url": format!("{ISSUES}/11") }),
                403,
                json!({ "message": "You can't perform that action at this time." }),
            ),
        ],
        cx,
    );
    press("ctrl-4", cx);
    assert_eq!(numbers(&app, cx), [12, 11]);
    press("down enter", cx);
    assert_eq!(shown_issue(&app, cx), Some((11, Some(IssueState::Open))));

    click("composer-action-1", cx);
    assert_eq!(sent(&transport, "PATCH", &format!("{ISSUES}/11")).len(), 1);
    assert_eq!(shown_issue(&app, cx), Some((11, Some(IssueState::Open))));
    let toast = last_toast(cx).map(|toast| toast.title);
    assert!(
        toast.as_ref().is_none_or(|title| !title.contains("Closed")),
        "{toast:?}"
    );
    let state = screen(&app, cx).read_with(cx, |screen, cx| {
        let list = screen.list().unwrap().read(cx);
        list.rows(cx)
            .find(|row| row.number == 11)
            .map(|row| row.state)
    });
    assert_eq!(state, Some(IssueState::Open));
}

/// Close, reopen and close again before GitHub answered any of them, and GitHub refuses the
/// first: the row of a later page shows the state of the changes still on their way, not the
/// one from before the refused close.
#[gpui::test]
fn a_refused_close_leaves_the_row_to_the_changes_sent_after_it(cx: &mut TestAppContext) {
    let page = |after: Option<&str>, next: Option<&str>, nodes: Value| {
        graphql(
            "IssueList",
            json!({ "owner": "ada", "name": "widgets", "states": ["OPEN"], "after": after }),
            json!({
                "rateLimit": rate_limit(),
                "repository": {
                    "hasIssuesEnabled": true,
                    "viewerPermission": "WRITE",
                    "issues": {
                        "totalCount": 2,
                        "pageInfo": { "endCursor": next, "hasNextPage": next.is_some() },
                        "nodes": nodes
                    }
                }
            }),
        )
    };
    let (app, gate, cx) = crate::pull_request_detail::gated_over(
        vec![
            probe(),
            page(
                None,
                Some("two"),
                json!([row(12, "The widget stops spinning")]),
            ),
            page(
                Some("two"),
                None,
                json!([row(11, "Document the spin rate")]),
            ),
            detail_probe(11),
            detail(11, "Document the spin rate", "OPEN", None),
            exchange(
                json!({ "method": "PATCH", "url": format!("{ISSUES}/11") }),
                403,
                json!({ "message": "You can't perform that action at this time." }),
            ),
        ],
        cx,
    );
    press("ctrl-4", cx);
    press("down enter", cx);
    let detail = screen(&app, cx)
        .read_with(cx, |screen, _| screen.detail().cloned())
        .expect("#11 is open");
    let row_state = |cx: &mut VisualTestContext| {
        screen(&app, cx).read_with(cx, |screen, cx| {
            let list = screen.list().unwrap().read(cx);
            list.rows(cx)
                .find(|row| row.number == 11)
                .map(|row| row.state)
        })
    };
    gate.hold();
    click("composer-action-0", cx);
    let closed = row_state(cx);
    assert!(matches!(closed, Some(IssueState::Closed(_))), "{closed:?}");
    click("composer-action-0", cx);
    assert_eq!(row_state(cx), Some(IssueState::Open));
    click("composer-action-0", cx);
    assert_eq!(row_state(cx), closed);

    // Only the first answer comes: the other two wait for their turn.
    gate.release_one();
    cx.run_until_parked();
    assert_eq!(
        detail.read_with(cx, |detail, cx| detail
            .detail(cx)
            .map(|detail| detail.summary.state)),
        closed
    );
    assert_eq!(row_state(cx), closed, "as the issue itself shows");
}
