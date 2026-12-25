//! Over the full app: issue types and pinned issues in the list, the
//! detail's sub-issues, dependencies, fields and linked branches,
//! a comment's edit history and locking a conversation.
//! Also: an issue or a pull request on a server whose schema refuses the full detail
//! draws from the basic document, the issue without the extras' sections.
//!
//! GitHub answers are hand-written replay fixtures in the shapes of
//! `lycoris-github/tests/fixtures/{issues_list_pinned,issues_extras,comment_edits_history,
//! lock_round_trip,issues_linked_branch}.json`, whose `source` names the documentation each
//! follows. Git is the oracle for the linked branch, fetched from a testkit bare repository.
//! Nothing goes to the network.

use std::sync::Arc;
use std::time::Duration;

use gpui::{Modifiers, TestAppContext, VisualTestContext};
use lycoris_app::issues::{IssueBranchDialog, IssuesScreen};
use lycoris_app::pull_request_list::PullRequestsScreen;
use lycoris_app::{Screen, Shell};
use lycoris_github::{ApiError, ReplayTransport, TransportError};
use lycoris_store::AccountKey;
use lycoris_testkit::TestRepo;
use serde_json::{Value, json};

use crate::issues::{detail, detail_probe, open_page, probe, rate_limit, row, widgets};
use crate::operations::{all_notices, dialog};
use crate::pull_requests::{ORIGIN, exchange, graphql};
use crate::repositories::{open_app, quiet_inbox, sign_in, viewer};
use crate::support::TestApp;

const LOCK: &str = "https://api.github.com/repos/ada/widgets/issues/12/lock";
/// How long the filter waits for typing to pause.
const FILTER_PAUSE: Duration = Duration::from_millis(300);
/// The default branch's head as the detail reports it.
const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";
const BRANCH: &str = "12-the-widget-stops-spinning";

// ---------------------------------------------------------------------------------------
// Fixtures

/// `row` with an issue type.
fn typed(mut row: Value, name: &str, color: &str) -> Value {
    row["issueType"] = json!({ "name": name, "color": color });
    row
}

/// The open issues #12 (a Bug) and #11, with #7 pinned, in one `IssueList` answer.
fn list_with_pinned() -> String {
    let mut page: Value = serde_json::from_str(&open_page(
        &[
            typed(row(12, "The widget stops spinning"), "Bug", "RED"),
            row(11, "Document the spin rate"),
        ],
        true,
    ))
    .unwrap();
    page["response"]["body"]["data"]["repository"]["pinnedIssues"] = json!({
        "nodes": [{ "issue": typed(row(7, "Roadmap"), "Epic", "PURPLE") }]
    });
    page.to_string()
}

/// `row` as a search result, which names its type.
fn searched(mut row: Value) -> Value {
    row["__typename"] = json!("Issue");
    row
}

/// `exchange` (a recorded answer) with its GraphQL `data` changed by `edit`.
fn edited(exchange: &str, edit: impl FnOnce(&mut Value)) -> String {
    let mut value: Value = serde_json::from_str(exchange).unwrap();
    edit(&mut value["response"]["body"]["data"]);
    value.to_string()
}

/// One related issue in ada/widgets.
fn related(number: u64, title: &str, state: &str, progress: Option<(u64, u64)>) -> Value {
    json!({
        "number": number,
        "title": title,
        "url": format!("https://github.com/ada/widgets/issues/{number}"),
        "issueState": state,
        "stateReason": null,
        "repository": { "nameWithOwner": "ada/widgets" },
        "subIssuesSummary": progress.map_or(
            json!({ "total": 0, "completed": 0 }),
            |(completed, total)| json!({ "total": total, "completed": completed }),
        )
    })
}

/// Issue #12 with every extra: typed, two sub-issues, blocked by #9, a priority field,
/// a linked branch, and the default branch's head.
fn detail_with_extras() -> String {
    edited(
        &detail(12, "The widget stops spinning", "OPEN", None),
        |data| {
            let repository = &mut data["repository"];
            repository["defaultBranchRef"] = json!({ "name": "main", "target": { "oid": HEAD } });
            let issue = &mut repository["issue"];
            issue["issueType"] = json!({ "name": "Bug", "color": "RED" });
            issue["subIssuesSummary"] = json!({ "total": 2, "completed": 1 });
            issue["subIssues"] = json!({ "totalCount": 2, "nodes": [
                related(13, "Measure the spin", "CLOSED", None),
                related(14, "Slow the motor", "OPEN", Some((1, 3))),
            ] });
            issue["blockedBy"] = json!({ "totalCount": 1, "nodes": [
                related(9, "Motor driver", "OPEN", None),
            ] });
            issue["blocking"] = json!({ "totalCount": 0, "nodes": [] });
            issue["issueFieldValues"] = json!({ "nodes": [{
                "__typename": "IssueFieldSingleSelectValue",
                "field": { "name": "Priority" },
                "option": "P1"
            }] });
            issue["linkedBranches"] = json!({ "nodes": [{
                "ref": { "name": "12-spin", "repository": { "nameWithOwner": "ada/widgets" } }
            }] });
        },
    )
}

/// Issue #12, locked (`reason`, GitHub's enum) or not, its comment edited when `edited`.
fn detail_12(locked: Option<&str>, edited_comment: bool) -> String {
    edited(
        &detail(12, "The widget stops spinning", "OPEN", None),
        |data| {
            let issue = &mut data["repository"]["issue"];
            issue["locked"] = json!(locked.is_some());
            issue["activeLockReason"] = json!(locked);
            if edited_comment {
                issue["timelineItems"]["nodes"][0]["lastEditedAt"] = json!("2026-12-02T11:00:00Z");
            }
        },
    )
}

/// A REST write to `url` answered with `status` and no body.
fn rest(method: &str, url: &str, body: Option<Value>, status: u16) -> String {
    let mut request = json!({ "method": method, "url": url });
    if let Some(body) = body {
        request["body"] = body;
    }
    let mut answer: Value = serde_json::from_str(&exchange(request, status, Value::Null)).unwrap();
    if let Some(response) = answer["response"].as_object_mut() {
        response.remove("body");
    }
    answer.to_string()
}

// ---------------------------------------------------------------------------------------
// Helpers

/// The app over `repo`, signed in to github.com, serving `exchanges` after the sign-in.
fn signed_in(
    repo: TestRepo,
    exchanges: Vec<String>,
    cx: &mut TestAppContext,
) -> (TestApp, Arc<ReplayTransport>, &mut VisualTestContext) {
    let mut all = vec![viewer(), quiet_inbox()];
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

/// The GraphQL bodies sent for `operation`, in order.
fn operations(transport: &ReplayTransport, operation: &str) -> Vec<Value> {
    transport
        .requests()
        .iter()
        .filter(|request| request.url().path() == "/graphql")
        .filter_map(|request| serde_json::from_slice::<Value>(request.body_bytes()).ok())
        .filter(|body| body["operationName"] == operation)
        .collect()
}

/// `(method, body)` of every request to `url`, in order; an empty body reads as `None`.
fn writes(transport: &ReplayTransport, url: &str) -> Vec<(String, Option<Value>)> {
    transport
        .requests()
        .iter()
        .filter(|request| request.url().as_str() == url)
        .map(|request| {
            let body = (!request.body_bytes().is_empty())
                .then(|| serde_json::from_slice(request.body_bytes()).unwrap_or(Value::Null));
            (request.method().as_str().to_owned(), body)
        })
        .collect()
}

/// The numbers of the list's rows, in order.
fn numbers(app: &TestApp, cx: &mut VisualTestContext) -> Vec<u64> {
    let screen = app.shell.read_with(cx, |shell, _| {
        shell
            .screen_view(Screen::Issues)
            .and_then(|view| view.downcast::<IssuesScreen>().ok())
            .expect("the Issues screen was built")
    });
    screen.read_with(cx, |screen, cx| {
        screen.list().map_or_else(Vec::new, |list| {
            list.read(cx).rows(cx).map(|row| row.number).collect()
        })
    })
}

/// The number of the issue whose detail is shown.
fn shown_issue_number(app: &TestApp, cx: &mut VisualTestContext) -> Option<u64> {
    let screen = app.shell.read_with(cx, |shell, _| {
        shell
            .screen_view(Screen::Issues)
            .and_then(|view| view.downcast::<IssuesScreen>().ok())
            .expect("the Issues screen was built")
    });
    screen.read_with(cx, |screen, cx| {
        screen.detail().map(|detail| detail.read(cx).number())
    })
}

/// Whether the composer of the issue shown is disabled.
fn issue_composer_locked(app: &TestApp, cx: &mut VisualTestContext) -> bool {
    let screen = app.shell.read_with(cx, |shell, _| {
        shell
            .screen_view(Screen::Issues)
            .and_then(|view| view.downcast::<IssuesScreen>().ok())
            .expect("the Issues screen was built")
    });
    let detail = screen
        .read_with(cx, |screen, _| screen.detail().cloned())
        .expect("an issue is shown");
    detail.read_with(cx, |detail, cx| detail.composer().read(cx).is_locked())
}

/// Whether the pull request shown is locked, and whether its composer is disabled.
fn pull_lock_state(app: &TestApp, cx: &mut VisualTestContext) -> (bool, bool) {
    let screen = app.shell.read_with(cx, |shell, _| {
        shell
            .screen_view(Screen::PullRequests)
            .and_then(|view| view.downcast::<PullRequestsScreen>().ok())
            .expect("the Pull requests screen was built")
    });
    let detail = screen
        .read_with(cx, |screen, _| screen.detail().cloned())
        .expect("a pull request is shown");
    detail.read_with(cx, |detail, cx| {
        (
            detail
                .conversation(cx)
                .is_some_and(|conversation| conversation.pull.locked.is_some()),
            detail.composer().read(cx).is_locked(),
        )
    })
}

/// Puts the session offline, as a failed connection to GitHub does.
fn go_offline(cx: &mut VisualTestContext) {
    let session = crate::support::app_state(cx, |state, _| state.session.clone());
    session.update(cx, |session, cx| {
        session.report_error(
            &AccountKey::new("github.com", "ada"),
            &ApiError::Transport(TransportError::Connect("no route".into())),
            cx,
        );
    });
    cx.run_until_parked();
}

/// Ctrl+4, then Enter on the first row: the detail of #12.
fn open_12(cx: &mut VisualTestContext) {
    press("ctrl-4", cx);
    press("enter", cx);
    assert!(drawn("issue-detail-title", cx), "#12 is open");
}

// ---------------------------------------------------------------------------------------
// Types and pinned issues

#[gpui::test]
fn the_list_shows_types_and_pinned_issues_and_type_narrows_at_once(cx: &mut TestAppContext) {
    let filter = "type:bug stops";
    let (app, transport, cx) = signed_in(
        widgets(),
        vec![
            probe(),
            list_with_pinned(),
            graphql(
                "FilteredIssues",
                json!({
                    "query": format!("repo:ada/widgets is:issue is:open {filter} sort:updated-desc"),
                    "open": format!("repo:ada/widgets is:issue is:open {filter}"),
                    "closed": format!("repo:ada/widgets is:issue is:closed {filter}"),
                }),
                json!({
                    "rateLimit": rate_limit(),
                    "search": {
                        "issueCount": 1,
                        "pageInfo": { "endCursor": null, "hasNextPage": false },
                        "nodes": [searched(typed(row(12, "The widget stops spinning"), "Bug", "RED"))]
                    },
                    "open": { "issueCount": 1 },
                    "closed": { "issueCount": 0 }
                }),
            ),
        ],
        cx,
    );
    press("ctrl-4", cx);
    assert_eq!(numbers(&app, cx), [12, 11]);
    assert!(drawn("issue-type-chip", cx), "#12 shows its type");
    assert!(
        drawn("issue-pinned-7", cx),
        "the pinned issue sits above the list"
    );
    assert_eq!(
        operations(&transport, "IssueList").len(),
        1,
        "the pinned issues came with the list"
    );
    let asked: Vec<Value> = transport
        .requests()
        .iter()
        .filter(|request| request.url().path() == "/graphql")
        .filter_map(|request| serde_json::from_slice::<Value>(request.body_bytes()).ok())
        .map(|body| body["operationName"].clone())
        .collect();
    assert_eq!(
        asked,
        [json!("IssueList")],
        "and nothing else asked for them"
    );

    // Rows carry their type: `type:bug` is answered by the rows, in this frame.
    press("/", cx);
    cx.simulate_input("type:bug");
    redraw(cx);
    assert_eq!(
        numbers(&app, cx),
        [12],
        "the untyped #11 is filtered out at once"
    );
    assert!(
        !drawn("issue-pinned", cx),
        "pinned issues stay with the unfiltered list"
    );
    cx.executor().advance_clock(FILTER_PAUSE);
    redraw(cx);
    assert_eq!(
        operations(&transport, "FilteredIssues"),
        Vec::<Value>::new(),
        "a type filter alone is judged locally"
    );

    // A word GitHub reads in bodies asks GitHub, with the type in the query verbatim.
    cx.simulate_input(" stops");
    cx.executor().advance_clock(FILTER_PAUSE);
    redraw(cx);
    let sent = operations(&transport, "FilteredIssues");
    assert_eq!(sent.len(), 1);
    assert_eq!(numbers(&app, cx), [12]);
    assert_eq!(
        sent[0]["variables"],
        json!({
            "query": format!("repo:ada/widgets is:issue is:open {filter} sort:updated-desc"),
            "open": format!("repo:ada/widgets is:issue is:open {filter}"),
            "closed": format!("repo:ada/widgets is:issue is:closed {filter}"),
        }),
        "exactly the documented search"
    );
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

// ---------------------------------------------------------------------------------------
// The sidebar

#[gpui::test]
fn the_sidebar_lists_sub_issues_dependencies_fields_and_linked_branches(cx: &mut TestAppContext) {
    let (app, transport, cx) = signed_in(
        widgets(),
        vec![
            probe(),
            open_page(&[row(12, "The widget stops spinning")], true),
            detail_probe(12),
            detail_with_extras(),
            // The sub-issue #13 opened from the sidebar: its probe and its detail.
            exchange(
                json!({ "method": "GET",
                        "url": "https://api.github.com/repos/ada/widgets/issues/13" }),
                200,
                json!({ "number": 13, "state": "closed", "updated_at": "2026-12-03T10:00:00Z" }),
            ),
            detail(13, "Measure the spin", "CLOSED", None),
        ],
        cx,
    );
    open_12(cx);
    for selector in [
        "issue-sub-issue-0",
        "issue-sub-issue-1",
        "issue-blocked-by-0",
        "issue-field-0",
        "linked-branch-0",
    ] {
        assert!(drawn(selector, cx), "`{selector}` is drawn");
    }
    assert!(
        !drawn("issue-blocking-0", cx),
        "no Blocking section when it blocks nothing"
    );
    assert_eq!(
        operations(&transport, "IssueDetail").len(),
        1,
        "every extra came in the detail's one request"
    );

    // A related issue opens in the app, not in the browser ("rows open in-app").
    click("issue-sub-issue-0", cx);
    assert_eq!(shown_issue_number(&app, cx), Some(13), "the sub-issue #13");
    assert_eq!(cx.opened_url(), None, "and nothing went to the browser");
}

#[gpui::test]
fn a_reopened_issue_draws_its_extras_before_github_answers(cx: &mut TestAppContext) {
    let (_app, gate, cx) = crate::pull_request_detail::gated_over(
        vec![
            probe(),
            open_page(&[row(12, "The widget stops spinning")], true),
            detail_probe(12),
            detail_with_extras(),
            // Esc shows the list again, which probes and, the fixture's probe having no ETag,
            // reads its page again.
            probe(),
            open_page(&[row(12, "The widget stops spinning")], true),
            // Enter is the user opening #12 again: it asks GitHub once; without
            // an ETag the probe reads the issue again. Held until the end.
            detail_probe(12),
            detail_with_extras(),
        ],
        cx,
    );
    open_12(cx);
    assert!(drawn("issue-sub-issue-0", cx));
    press("escape", cx);
    assert!(!drawn("issue-detail-title", cx), "back on the list");

    // Nothing GitHub says reaches the app from here on.
    gate.hold();
    press("enter", cx);
    assert!(drawn("issue-detail-title", cx), "#12 is open again");
    for selector in [
        "issue-sub-issue-0",
        "issue-blocked-by-0",
        "issue-field-0",
        "linked-branch-0",
    ] {
        assert!(
            drawn(selector, cx),
            "`{selector}` is drawn from what the app kept, before GitHub answers"
        );
    }
    gate.release();
    cx.run_until_parked();
}

// ---------------------------------------------------------------------------------------
// Lock and unlock

#[gpui::test]
fn a_lock_is_drawn_before_github_answers(cx: &mut TestAppContext) {
    let (_app, gate, cx) = crate::pull_request_detail::gated_over(
        vec![
            probe(),
            open_page(&[row(12, "The widget stops spinning")], true),
            detail_probe(12),
            detail_12(None, false),
            rest("PUT", LOCK, None, 204),
            // The confirmed lock refreshes the detail: locked, without a reason.
            detail_probe(12),
            edited(&detail_12(None, false), |data| {
                data["repository"]["issue"]["locked"] = json!(true);
            }),
        ],
        cx,
    );
    open_12(cx);
    assert!(!drawn("issue-detail-locked", cx));
    click("issue-more", cx);
    press("end up enter", cx);
    gate.hold();
    click("lock-confirm", cx);
    assert!(
        gate.waiting() > 0,
        "the lock was sent and GitHub hasn't answered"
    );
    assert!(
        drawn("issue-detail-locked", cx),
        "drawn in the click's frame"
    );
    gate.release();
    cx.run_until_parked();
}

#[gpui::test]
fn lock_and_unlock_send_the_documented_requests(cx: &mut TestAppContext) {
    let (app, transport, cx) = signed_in(
        widgets(),
        vec![
            probe(),
            open_page(&[row(12, "The widget stops spinning")], true),
            detail_probe(12),
            detail_12(None, false),
            rest(
                "PUT",
                LOCK,
                Some(json!({ "lock_reason": "too heated" })),
                204,
            ),
            detail_probe(12),
            detail_12(Some("TOO_HEATED"), false),
            rest("DELETE", LOCK, None, 204),
            detail_probe(12),
            detail_12(None, false),
        ],
        cx,
    );
    open_12(cx);
    click("issue-more", cx);
    press("end up enter", cx);
    click("lock-reason-2", cx);
    click("lock-confirm", cx);
    assert!(drawn("issue-detail-locked", cx));
    assert!(!drawn("issue-detail-error", cx));
    assert!(
        !issue_composer_locked(&app, cx),
        "whoever may lock has write access, and keeps commenting on a locked conversation"
    );

    click("issue-more", cx);
    press("end up enter", cx);
    assert!(!drawn("issue-detail-locked", cx), "Unlock clears it");
    assert_eq!(
        writes(&transport, LOCK),
        [
            (
                "PUT".to_owned(),
                Some(json!({ "lock_reason": "too heated" }))
            ),
            ("DELETE".to_owned(), None),
        ],
        "exactly the documented requests"
    );
}

#[gpui::test]
fn a_refused_lock_rolls_back_and_says_why(cx: &mut TestAppContext) {
    let refused = exchange(
        json!({ "method": "PUT", "url": LOCK }),
        403,
        json!({ "message": "Must have push access to repository" }),
    );
    let (_app, transport, cx) = signed_in(
        widgets(),
        vec![
            probe(),
            open_page(&[row(12, "The widget stops spinning")], true),
            detail_probe(12),
            detail_12(None, false),
            refused,
        ],
        cx,
    );
    open_12(cx);
    click("issue-more", cx);
    press("end up enter", cx);
    click("lock-reason-1", cx);
    click("lock-confirm", cx);
    redraw(cx);
    assert!(!drawn("issue-detail-locked", cx), "rolled back");
    assert!(
        drawn("issue-detail-error", cx),
        "GitHub's refusal shows under the title"
    );
    assert_eq!(
        writes(&transport, LOCK),
        [(
            "PUT".to_owned(),
            Some(json!({ "lock_reason": "off-topic" }))
        )],
        "the reason picked, in GitHub's words"
    );
}

// ---------------------------------------------------------------------------------------
// Pinning

/// Issue #12, pinned or not as `isPinned` says.
fn detail_12_pinned(pinned: bool) -> String {
    edited(&detail_12(None, false), |data| {
        data["repository"]["issue"]["isPinned"] = json!(pinned);
    })
}

/// The answer to one of the two pin mutations about #12.
fn pin_write(operation: &str, field: &str, pinned: bool) -> String {
    let answer: Value = serde_json::from_str(&detail_12(None, false)).unwrap();
    let id = &answer["response"]["body"]["data"]["repository"]["issue"]["id"];
    graphql(
        operation,
        json!({ "id": id }),
        json!({ field: { "issue": { "isPinned": pinned } } }),
    )
}

#[gpui::test]
fn an_issue_is_pinned_from_its_menu_and_unpinned_from_the_palette(cx: &mut TestAppContext) {
    let (_app, transport, cx) = signed_in(
        widgets(),
        vec![
            probe(),
            open_page(&[row(12, "The widget stops spinning")], true),
            detail_probe(12),
            detail_12_pinned(false),
            pin_write("PinIssue", "pinIssue", true),
            detail_probe(12),
            detail_12_pinned(true),
            // The list's pinned section is read again.
            probe(),
            list_with_pinned(),
            pin_write("UnpinIssue", "unpinIssue", false),
            detail_probe(12),
            detail_12_pinned(false),
            probe(),
            open_page(&[row(12, "The widget stops spinning")], true),
        ],
        cx,
    );
    open_12(cx);
    click("issue-more", cx);
    // Pin, Lock, Close as duplicate.
    press("end up up enter", cx);
    assert_eq!(operations(&transport, "PinIssue").len(), 1);
    assert_eq!(operations(&transport, "IssueList").len(), 2);
    assert!(!drawn("issue-detail-error", cx));

    cx.simulate_keystrokes("ctrl-k");
    cx.simulate_input("Unpin issue");
    press("enter", cx);
    assert_eq!(operations(&transport, "UnpinIssue").len(), 1);
    assert_eq!(operations(&transport, "IssueList").len(), 3);
    assert!(!drawn("issue-detail-error", cx));
}

/// The list's probe answered with `etag`, or 304 when it is asked with that ETag.
fn list_probe(etag: &str, unchanged: bool) -> String {
    let mut probe: Value = serde_json::from_str(&probe()).unwrap();
    if unchanged {
        probe["request"]["headers"] = json!({ "if-none-match": etag });
        probe["response"] = json!({ "status": 304, "headers": { "etag": etag } });
    } else {
        probe["response"]["headers"]["etag"] = json!(etag);
    }
    probe.to_string()
}

/// Pinning, then back to the list before GitHub answered: the list shows the pin, although
/// GitHub says that no issue changed.
#[gpui::test]
fn a_pin_answered_after_going_back_shows_in_the_list(cx: &mut TestAppContext) {
    let (_app, gate, cx) = crate::pull_request_detail::gated_over(
        vec![
            list_probe("W/\"l1\"", false),
            open_page(&[row(12, "The widget stops spinning")], true),
            detail_probe(12),
            detail_12_pinned(false),
            pin_write("PinIssue", "pinIssue", true),
            list_probe("W/\"l1\"", true),
            detail_probe(12),
            detail_12_pinned(true),
            list_probe("W/\"l1\"", false),
            list_with_pinned(),
        ],
        cx,
    );
    open_12(cx);
    click("issue-more", cx);
    gate.hold();
    press("end up up enter", cx);
    press("escape", cx);
    assert!(!drawn("issue-detail-title", cx), "back on the list");
    assert!(!drawn("issue-pinned-7", cx));
    gate.release();
    cx.run_until_parked();
    assert!(drawn("issue-pinned-7", cx), "the pinned issue shows");
}

/// A pin GitHub refuses is taken back, says why, and the issue is read again: a refusal can
/// mean that it is pinned already.
#[gpui::test]
fn a_refused_pin_says_why_and_reads_the_issue_again(cx: &mut TestAppContext) {
    let mut refused: Value =
        serde_json::from_str(&pin_write("PinIssue", "pinIssue", true)).unwrap();
    refused["response"]["body"] = json!({
        "data": { "pinIssue": null },
        "errors": [{ "path": ["pinIssue"], "message": "Not this one" }]
    });
    let (app, transport, cx) = signed_in(
        widgets(),
        vec![
            probe(),
            open_page(&[row(12, "The widget stops spinning")], true),
            detail_probe(12),
            detail_12_pinned(false),
            refused.to_string(),
            detail_probe(12),
            detail_12_pinned(true),
        ],
        cx,
    );
    open_12(cx);
    click("issue-more", cx);
    press("end up up enter", cx);
    assert!(drawn("issue-detail-error", cx), "the refusal is shown");
    assert_eq!(operations(&transport, "IssueDetail").len(), 2);
    cx.simulate_keystrokes("ctrl-k");
    cx.simulate_input("Unpin issue");
    cx.run_until_parked();
    let titles = app.shell.update(cx, |shell, cx| {
        let palette = shell.palette().expect("the palette is open");
        palette.read(cx).titles(cx)
    });
    assert!(
        titles.contains(&"Unpin issue".into()),
        "the issue is pinned, as GitHub says now: {titles:?}"
    );
}

// ---------------------------------------------------------------------------------------
// The sidebar: notifications, assigning oneself

/// Issue #12 that nobody is assigned to, its notifications as `state` says.
fn detail_12_unassigned(state: &str, assigned: bool) -> String {
    edited(&detail_12(None, false), |data| {
        let issue = &mut data["repository"]["issue"];
        issue["viewerCanSubscribe"] = json!(true);
        issue["viewerSubscription"] = json!(state);
        if !assigned {
            issue["assignees"] = json!({ "nodes": [] });
        }
    })
}

#[gpui::test]
fn the_sidebar_subscribes_to_an_issue_and_unsubscribes(cx: &mut TestAppContext) {
    let answer: Value = serde_json::from_str(&detail_12(None, false)).unwrap();
    let id = answer["response"]["body"]["data"]["repository"]["issue"]["id"].clone();
    let write = |state: &str| {
        graphql(
            "UpdateSubscription",
            json!({ "id": id, "state": state }),
            json!({ "updateSubscription": { "subscribable": { "viewerSubscription": state } } }),
        )
    };
    let (_app, transport, cx) = signed_in(
        widgets(),
        vec![
            probe(),
            open_page(&[row(12, "The widget stops spinning")], true),
            detail_probe(12),
            detail_12_unassigned("SUBSCRIBED", true),
            write("UNSUBSCRIBED"),
            detail_probe(12),
            detail_12_unassigned("UNSUBSCRIBED", true),
            write("SUBSCRIBED"),
            detail_probe(12),
            detail_12_unassigned("SUBSCRIBED", true),
        ],
        cx,
    );
    open_12(cx);
    click("meta-subscribe", cx);
    click("meta-subscribe", cx);
    assert_eq!(transport.unmatched(), Vec::<String>::new());
    let states: Vec<Value> = operations(&transport, "UpdateSubscription")
        .into_iter()
        .map(|request| request["variables"]["state"].clone())
        .collect();
    assert_eq!(states, ["UNSUBSCRIBED", "SUBSCRIBED"]);
}

#[gpui::test]
fn assign_yourself_is_offered_while_nobody_is_assigned(cx: &mut TestAppContext) {
    let (_app, transport, cx) = signed_in(
        widgets(),
        vec![
            probe(),
            open_page(&[row(12, "The widget stops spinning")], true),
            detail_probe(12),
            detail_12_unassigned("SUBSCRIBED", false),
            exchange(
                json!({
                    "method": "POST",
                    "url": "https://api.github.com/repos/ada/widgets/issues/12/assignees",
                    "body": { "assignees": ["ada"] }
                }),
                201,
                json!({ "number": 12, "assignees": [{ "login": "ada" }] }),
            ),
            detail_probe(12),
            detail_12_unassigned("SUBSCRIBED", true),
        ],
        cx,
    );
    open_12(cx);
    click("meta-assign-self", cx);
    assert_eq!(transport.unmatched(), Vec::<String>::new());
    assert!(!drawn("meta-assign-self", cx), "somebody is assigned now");
    assert!(!drawn("issue-detail-error", cx));
}

// ---------------------------------------------------------------------------------------
// Edit history

#[gpui::test]
fn an_edit_history_is_read_on_the_first_click_only(cx: &mut TestAppContext) {
    let history = graphql(
        "CommentEdits",
        json!({ "id": "IC_widgets1" }),
        json!({
            "rateLimit": rate_limit(),
            "node": {
                "__typename": "IssueComment",
                "includesCreatedEdit": true,
                "userContentEdits": { "totalCount": 2, "nodes": [
                    {
                        "editedAt": "2026-12-02T11:00:00Z",
                        "editor": { "__typename": "User", "login": "grace", "avatarUrl": "" },
                        "diff": "It happens on every second start.",
                        "deletedAt": null
                    },
                    {
                        "editedAt": "2026-12-02T10:00:00Z",
                        "editor": { "__typename": "User", "login": "grace", "avatarUrl": "" },
                        "diff": "It happens on every start.",
                        "deletedAt": null
                    }
                ] }
            }
        }),
    );
    let (_app, transport, cx) = signed_in(
        widgets(),
        vec![
            probe(),
            open_page(&[row(12, "The widget stops spinning")], true),
            detail_probe(12),
            detail_12(None, true),
            history,
        ],
        cx,
    );
    open_12(cx);
    assert!(
        operations(&transport, "CommentEdits").is_empty(),
        "nothing is read before the marker is clicked"
    );

    click("edited-IC_widgets1", cx);
    assert!(drawn("edit-history", cx));
    assert!(drawn("edit-version-0", cx) && drawn("edit-version-1", cx));
    assert_eq!(operations(&transport, "CommentEdits").len(), 1);

    click("issue-detail-title", cx);
    assert!(!drawn("edit-history", cx), "a click elsewhere closes it");
    click("edited-IC_widgets1", cx);
    assert!(drawn("edit-version-1", cx));
    assert_eq!(
        operations(&transport, "CommentEdits").len(),
        1,
        "the history is kept for the run"
    );
}

#[gpui::test]
fn an_edit_history_github_did_not_keep_says_so(cx: &mut TestAppContext) {
    // A comment edited before GitHub kept histories: marked edited, with no versions.
    let history = graphql(
        "CommentEdits",
        json!({ "id": "IC_widgets1" }),
        json!({
            "rateLimit": rate_limit(),
            "node": {
                "__typename": "IssueComment",
                "includesCreatedEdit": false,
                "userContentEdits": { "totalCount": 0, "nodes": [] }
            }
        }),
    );
    let (_app, _transport, cx) = signed_in(
        widgets(),
        vec![
            probe(),
            open_page(&[row(12, "The widget stops spinning")], true),
            detail_probe(12),
            detail_12(None, true),
            history,
        ],
        cx,
    );
    open_12(cx);
    click("edited-IC_widgets1", cx);
    assert!(drawn("edit-history", cx));
    assert!(
        drawn("edit-history-empty", cx),
        "the popover says there is no history instead of opening empty"
    );
}

// ---------------------------------------------------------------------------------------
// The linked branch

/// ada/widgets as a clone whose `origin` fetches from a testkit bare repository (pushes name
/// GitHub, so the issue's repository is found) on which GitHub "made" `BRANCH` at `main`;
/// `upstream` names ada/widgets for the app. Returns the clone, the bare repository and
/// `main`'s commit.
fn linked_clone() -> (TestRepo, TestRepo, String) {
    let bare = TestRepo::new_bare();
    let repo = TestRepo::script("write a.txt one\ncommit First");
    let bare_path = bare.path().display().to_string();
    repo.git(&["remote", "add", "origin", &bare_path]);
    repo.git(&["push", "-q", "origin", "main"]);
    repo.git(&["push", "-q", "origin", &format!("main:refs/heads/{BRANCH}")]);
    repo.git(&["config", "remote.origin.pushurl", ORIGIN]);
    repo.git(&["remote", "add", "upstream", ORIGIN]);
    let head = repo.rev_parse("HEAD");
    (repo, bare, head)
}

/// The detail of #12 that lets the viewer push, with the default branch's head.
fn linkable_detail() -> String {
    edited(&detail_12(None, false), |data| {
        data["repository"]["defaultBranchRef"] =
            json!({ "name": "main", "target": { "oid": HEAD } });
    })
}

fn linked_branch_write(status: u16) -> String {
    let request = json!({
        "method": "POST",
        "url": "https://api.github.com/graphql",
        "body": {
            "operationName": "CreateLinkedBranch",
            "variables": { "issueId": "I_widgets12", "oid": HEAD, "name": BRANCH }
        }
    });
    let body = if status == 200 {
        json!({ "data": { "createLinkedBranch": { "linkedBranch": { "ref": {
            "name": BRANCH, "repository": { "nameWithOwner": "ada/widgets" }
        } } } } })
    } else {
        json!({ "message": "Resource not accessible by integration" })
    };
    exchange(request, status, body)
}

#[gpui::test]
fn github_makes_the_linked_branch_and_the_clone_tracks_it(cx: &mut TestAppContext) {
    let (repo, _bare, head) = linked_clone();
    let path = repo.path().to_owned();
    let (app, transport, cx) = signed_in(
        repo,
        vec![
            probe(),
            open_page(&[row(12, "The widget stops spinning")], true),
            detail_probe(12),
            linkable_detail(),
            linked_branch_write(200),
        ],
        cx,
    );
    open_12(cx);
    cx.dispatch_action(lycoris_app::issues::CreateBranch);
    redraw(cx);
    assert!(dialog::<IssueBranchDialog>(&app, cx).is_some());
    press("enter", cx);
    redraw(cx);

    let sent = operations(&transport, "CreateLinkedBranch");
    assert_eq!(sent.len(), 1);
    assert_eq!(
        sent[0]["variables"],
        json!({ "issueId": "I_widgets12", "oid": HEAD, "name": BRANCH }),
        "exactly the documented input"
    );
    let git = |args: &[&str]| lycoris_testkit::git_in(&path, args).trim().to_owned();
    assert_eq!(git(&["symbolic-ref", "--short", "HEAD"]), BRANCH);
    assert_eq!(git(&["rev-parse", BRANCH]), head);
    assert_eq!(
        git(&[
            "rev-parse",
            "--abbrev-ref",
            &format!("{BRANCH}@{{upstream}}")
        ]),
        format!("origin/{BRANCH}"),
        "the branch tracks GitHub's"
    );
    assert_eq!(
        git(&["config", &format!("branch.{BRANCH}.lycorisIssue")]),
        "12"
    );
    assert!(
        all_notices(cx)
            .iter()
            .all(|notice| notice.detail.as_deref() != Some(LOCAL_NOTE)),
        "no local-only note"
    );
}

#[gpui::test]
fn closing_the_dialog_while_github_makes_the_branch_still_brings_it_here(cx: &mut TestAppContext) {
    let (repo, _bare, _head) = linked_clone();
    let path = repo.path().to_owned();
    let (app, transport, cx) = signed_in(
        repo,
        vec![
            probe(),
            open_page(&[row(12, "The widget stops spinning")], true),
            detail_probe(12),
            linkable_detail(),
            linked_branch_write(200),
        ],
        cx,
    );
    open_12(cx);
    cx.dispatch_action(lycoris_app::issues::CreateBranch);
    redraw(cx);
    let open = dialog::<IssueBranchDialog>(&app, cx).expect("the branch dialog");
    // Closed before GitHub's answer arrives.
    open.update_in(cx, IssueBranchDialog::create);
    drop(open);
    app.shell.update_in(cx, Shell::close_dialog);
    redraw(cx);

    assert_eq!(operations(&transport, "CreateLinkedBranch").len(), 1);
    let git = |args: &[&str]| lycoris_testkit::git_in(&path, args).trim().to_owned();
    assert_eq!(git(&["symbolic-ref", "--short", "HEAD"]), BRANCH);
    let switched = format!("Switched to {BRANCH}, for #12");
    assert!(
        all_notices(cx)
            .iter()
            .any(|notice| notice.title.as_ref() == switched),
        "a notice says so"
    );
}

/// GitHub refusing after the dialog closed leaves the clone alone: the user has left, and
/// no branch exists anywhere to bring here.
#[gpui::test]
fn a_refusal_after_the_dialog_closed_switches_nothing(cx: &mut TestAppContext) {
    let (repo, _bare, _head) = linked_clone();
    let path = repo.path().to_owned();
    let (app, transport, cx) = signed_in(
        repo,
        vec![
            probe(),
            open_page(&[row(12, "The widget stops spinning")], true),
            detail_probe(12),
            linkable_detail(),
            linked_branch_write(403),
        ],
        cx,
    );
    open_12(cx);
    cx.dispatch_action(lycoris_app::issues::CreateBranch);
    redraw(cx);
    let open = dialog::<IssueBranchDialog>(&app, cx).expect("the branch dialog");
    open.update_in(cx, IssueBranchDialog::create);
    drop(open);
    app.shell.update_in(cx, Shell::close_dialog);
    redraw(cx);

    assert_eq!(operations(&transport, "CreateLinkedBranch").len(), 1);
    let git = |args: &[&str]| lycoris_testkit::git_in(&path, args).trim().to_owned();
    assert_eq!(git(&["symbolic-ref", "--short", "HEAD"]), "main");
    assert_eq!(git(&["branch", "--list", BRANCH]), "");
    assert!(
        all_notices(cx)
            .iter()
            .any(|notice| notice.title.as_ref() == "Couldn't create the branch for #12"),
        "a notice says so"
    );
}

/// When the fetch fails after the dialog closed, the notice says how to get the branch GitHub
/// made without the dialog: a new one would ask GitHub for a second branch.
#[gpui::test]
fn a_fetch_that_fails_after_the_dialog_closed_says_to_fetch(cx: &mut TestAppContext) {
    let (repo, bare, _head) = linked_clone();
    bare.git(&["branch", "-q", "-D", BRANCH]);
    repo.git(&["update-ref", "-d", &format!("refs/remotes/origin/{BRANCH}")]);
    let (app, _transport, cx) = signed_in(
        repo,
        vec![
            probe(),
            open_page(&[row(12, "The widget stops spinning")], true),
            detail_probe(12),
            linkable_detail(),
            linked_branch_write(200),
        ],
        cx,
    );
    open_12(cx);
    cx.dispatch_action(lycoris_app::issues::CreateBranch);
    redraw(cx);
    let open = dialog::<IssueBranchDialog>(&app, cx).expect("the branch dialog");
    open.update_in(cx, IssueBranchDialog::create);
    drop(open);
    app.shell.update_in(cx, Shell::close_dialog);
    redraw(cx);

    let notice = all_notices(cx)
        .into_iter()
        .find(|notice| notice.title.as_ref() == "Couldn't create the branch for #12")
        .expect("the failure is announced");
    let text = format!("{notice:?}");
    assert!(text.contains("Fetch, then switch to it."), "{text}");
    assert!(!text.contains("Create branch again"), "{text}");
}

/// The note a branch made only here carries (`screens/issues/branch.rs`).
const LOCAL_NOTE: &str = "Created locally; GitHub won't show it on the issue";

#[gpui::test]
fn a_refused_linked_branch_is_made_locally_with_a_note(cx: &mut TestAppContext) {
    let (repo, _bare, _head) = linked_clone();
    let path = repo.path().to_owned();
    let (_app, transport, cx) = signed_in(
        repo,
        vec![
            probe(),
            open_page(&[row(12, "The widget stops spinning")], true),
            detail_probe(12),
            linkable_detail(),
            linked_branch_write(403),
        ],
        cx,
    );
    open_12(cx);
    cx.dispatch_action(lycoris_app::issues::CreateBranch);
    redraw(cx);
    press("enter", cx);
    redraw(cx);

    assert_eq!(operations(&transport, "CreateLinkedBranch").len(), 1);
    let git = |args: &[&str]| lycoris_testkit::git_in(&path, args).trim().to_owned();
    assert_eq!(
        git(&["symbolic-ref", "--short", "HEAD"]),
        BRANCH,
        "made here instead"
    );
    assert_eq!(
        git(&["config", &format!("branch.{BRANCH}.lycorisIssue")]),
        "12"
    );
    assert!(
        all_notices(cx)
            .iter()
            .any(|notice| notice.detail.as_deref() == Some(LOCAL_NOTE)),
        "the notice says GitHub won't show it"
    );
}

/// `CreateLinkedBranch` refused the way GraphQL refuses: 200 with `errors` and no branch.
fn linked_branch_refusal() -> String {
    let request = json!({
        "method": "POST",
        "url": "https://api.github.com/graphql",
        "body": {
            "operationName": "CreateLinkedBranch",
            "variables": { "issueId": "I_widgets12", "oid": HEAD, "name": BRANCH }
        }
    });
    exchange(
        request,
        200,
        json!({
            "data": { "createLinkedBranch": null },
            "errors": [{
                "type": "UNPROCESSABLE",
                "path": ["createLinkedBranch"],
                "message": "Reference already exists"
            }]
        }),
    )
}

/// Opens #12 of `repo` for a viewer who can push, served `answers` for the branch, and
/// confirms "Create branch" with the proposed name.
fn create_branch_for_12(
    repo: TestRepo,
    answers: Vec<String>,
    before_create: impl FnOnce(&mut VisualTestContext),
    cx: &mut TestAppContext,
) -> (TestApp, Arc<ReplayTransport>, &mut VisualTestContext) {
    let mut exchanges = vec![
        probe(),
        open_page(&[row(12, "The widget stops spinning")], true),
        detail_probe(12),
        linkable_detail(),
    ];
    exchanges.extend(answers);
    let (app, transport, cx) = signed_in(repo, exchanges, cx);
    open_12(cx);
    before_create(cx);
    cx.dispatch_action(lycoris_app::issues::CreateBranch);
    redraw(cx);
    assert!(dialog::<IssueBranchDialog>(&app, cx).is_some());
    press("enter", cx);
    redraw(cx);
    (app, transport, cx)
}

/// The message under the branch dialog's field, when the dialog is still open with one.
fn branch_dialog_error(app: &TestApp, cx: &mut VisualTestContext) -> Option<String> {
    dialog::<IssueBranchDialog>(app, cx)
        .and_then(|dialog| dialog.read_with(cx, |dialog, _| dialog.error().cloned()))
        .map(|error| error.to_string())
}

fn has_local_note(cx: &mut VisualTestContext) -> bool {
    all_notices(cx)
        .iter()
        .any(|notice| notice.detail.as_deref() == Some(LOCAL_NOTE))
}

#[gpui::test]
fn a_linked_branch_github_refuses_with_422_is_made_locally_with_a_note(cx: &mut TestAppContext) {
    let (repo, _bare, _head) = linked_clone();
    let path = repo.path().to_owned();
    let (_app, transport, cx) =
        create_branch_for_12(repo, vec![linked_branch_write(422)], |_| {}, cx);
    assert_eq!(operations(&transport, "CreateLinkedBranch").len(), 1);
    let git = |args: &[&str]| lycoris_testkit::git_in(&path, args).trim().to_owned();
    assert_eq!(git(&["symbolic-ref", "--short", "HEAD"]), BRANCH);
    assert!(has_local_note(cx), "the notice says GitHub won't show it");
}

#[gpui::test]
fn a_linked_branch_graphql_refuses_is_made_locally_with_a_note(cx: &mut TestAppContext) {
    let (repo, _bare, _head) = linked_clone();
    let path = repo.path().to_owned();
    let (_app, transport, cx) =
        create_branch_for_12(repo, vec![linked_branch_refusal()], |_| {}, cx);
    assert_eq!(operations(&transport, "CreateLinkedBranch").len(), 1);
    let git = |args: &[&str]| lycoris_testkit::git_in(&path, args).trim().to_owned();
    assert_eq!(git(&["symbolic-ref", "--short", "HEAD"]), BRANCH);
    assert_eq!(
        git(&[
            "for-each-ref",
            "--format=%(upstream)",
            &format!("refs/heads/{BRANCH}")
        ]),
        "",
        "a branch made here tracks nothing"
    );
    assert!(has_local_note(cx), "the notice says GitHub won't show it");
}

#[gpui::test]
fn offline_the_branch_is_made_locally_and_github_is_not_asked(cx: &mut TestAppContext) {
    let (repo, _bare, _head) = linked_clone();
    let path = repo.path().to_owned();
    let (_app, transport, cx) = create_branch_for_12(repo, Vec::new(), go_offline, cx);
    assert_eq!(
        operations(&transport, "CreateLinkedBranch"),
        Vec::<Value>::new(),
        "nothing is sent while GitHub can't be reached"
    );
    let git = |args: &[&str]| lycoris_testkit::git_in(&path, args).trim().to_owned();
    assert_eq!(git(&["symbolic-ref", "--short", "HEAD"]), BRANCH);
    assert_eq!(
        git(&["config", &format!("branch.{BRANCH}.lycorisIssue")]),
        "12"
    );
    assert!(has_local_note(cx), "the notice says GitHub won't show it");
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

#[gpui::test]
fn a_name_this_clone_already_has_is_refused_before_github_makes_a_branch(cx: &mut TestAppContext) {
    let (repo, _bare, head) = linked_clone();
    // The clone already has a branch of the proposed name.
    repo.git(&["branch", BRANCH]);
    let path = repo.path().to_owned();
    // No answer for `CreateLinkedBranch`: asking GitHub would be an unmatched request.
    let (app, transport, cx) = create_branch_for_12(repo, Vec::new(), |_| {}, cx);
    assert_eq!(
        operations(&transport, "CreateLinkedBranch"),
        Vec::<Value>::new(),
        "GitHub would have made and linked a branch nothing here could track"
    );
    assert_eq!(
        branch_dialog_error(&app, cx).as_deref(),
        Some(format!("A branch named “{BRANCH}” already exists.").as_str())
    );
    let git = |args: &[&str]| lycoris_testkit::git_in(&path, args).trim().to_owned();
    assert_eq!(git(&["symbolic-ref", "--short", "HEAD"]), "main");
    assert_eq!(git(&["rev-parse", BRANCH]), head, "the branch is as it was");
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

#[gpui::test]
fn a_linked_branch_whose_fetch_failed_is_fetched_again_not_made_twice(cx: &mut TestAppContext) {
    // GitHub answers that it made the branch, but the fetch doesn't bring it yet.
    let bare = TestRepo::new_bare();
    let repo = TestRepo::script("write a.txt one\ncommit First");
    let bare_path = bare.path().display().to_string();
    repo.git(&["remote", "add", "origin", &bare_path]);
    repo.git(&["push", "-q", "origin", "main"]);
    repo.git(&["config", "remote.origin.pushurl", ORIGIN]);
    repo.git(&["remote", "add", "upstream", ORIGIN]);
    let path = repo.path().to_owned();
    // One answer only: a second `CreateLinkedBranch` would be an unmatched request.
    let (app, transport, cx) =
        create_branch_for_12(repo, vec![linked_branch_write(200)], |_| {}, cx);
    let error = branch_dialog_error(&app, cx).unwrap_or_default();
    assert!(
        error.starts_with(&format!(
            "GitHub made “{BRANCH}” and linked it to the issue"
        )),
        "the dialog says the branch exists on GitHub: {error:?}"
    );
    assert_eq!(operations(&transport, "CreateLinkedBranch").len(), 1);

    // The branch arrives; creating again fetches it without asking GitHub for another.
    lycoris_testkit::git_in(
        &path,
        &[
            "push",
            "-q",
            &bare_path,
            &format!("main:refs/heads/{BRANCH}"),
        ],
    );
    press("enter", cx);
    redraw(cx);
    assert_eq!(
        operations(&transport, "CreateLinkedBranch").len(),
        1,
        "GitHub is not asked for a second branch"
    );
    let git = |args: &[&str]| lycoris_testkit::git_in(&path, args).trim().to_owned();
    assert_eq!(git(&["symbolic-ref", "--short", "HEAD"]), BRANCH);
    assert_eq!(
        git(&[
            "rev-parse",
            "--abbrev-ref",
            &format!("{BRANCH}@{{upstream}}")
        ]),
        format!("origin/{BRANCH}"),
        "the branch tracks GitHub's"
    );
    assert!(!has_local_note(cx), "it is the branch GitHub shows");
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

// ---------------------------------------------------------------------------------------
// On a pull request: the header's lock button

const PULL_LOCK: &str = "https://api.github.com/repos/octocat/Hello-World/issues/1347/lock";

/// #1347's conversation (`pull_conversation.json`) for a viewer with write access, locked
/// without a reason when `locked`.
fn writable_conversation(locked: bool) -> Vec<String> {
    crate::pull_request_detail::conversation()
        .into_iter()
        .map(|exchange| {
            let mut value: Value = serde_json::from_str(&exchange).unwrap();
            if value["request"]["body"]["operationName"] == "PullDetail" {
                let repository = &mut value["response"]["body"]["data"]["repository"];
                repository["viewerPermission"] = json!("WRITE");
                repository["pullRequest"]["locked"] = json!(locked);
            }
            value.to_string()
        })
        .collect()
}

#[gpui::test]
fn the_pull_request_header_locks_and_unlocks(cx: &mut TestAppContext) {
    let mut exchanges = writable_conversation(false);
    exchanges.push(rest("PUT", PULL_LOCK, None, 204));
    exchanges.extend(writable_conversation(true));
    exchanges.push(rest("DELETE", PULL_LOCK, None, 204));
    exchanges.extend(writable_conversation(false));
    let (app, transport, cx) = crate::pull_request_detail::signed_in(exchanges, cx);
    crate::pull_request_detail::open(cx);
    assert_eq!(pull_lock_state(&app, cx), (false, false));

    click("pull-lock", cx);
    click("lock-confirm", cx);
    redraw(cx);
    assert_eq!(
        pull_lock_state(&app, cx),
        (true, false),
        "locked, and whoever locked it (write access) keeps the composer"
    );
    // Locked now, so the same button unlocks at once.
    click("pull-lock", cx);
    assert_eq!(
        writes(&transport, PULL_LOCK),
        [("PUT".to_owned(), None), ("DELETE".to_owned(), None)],
        "lock without a reason, then unlock"
    );
    assert!(!drawn("pull-detail-error", cx));
}

// ---------------------------------------------------------------------------------------
// A server whose schema lacks the extras

/// The answer of a server whose schema has no issue field values (an Enterprise Server
/// before 3.21) to the full detail of issue `number`: a validation error and no data, in the
/// shape `lycoris-github`'s `issues_ghes_detail` fixture documents.
fn detail_refusal(number: u64) -> String {
    exchange(
        json!({
            "method": "POST",
            "url": "https://api.github.com/graphql",
            "body": {
                "operationName": "IssueDetail",
                "variables": { "owner": "ada", "name": "widgets", "number": number }
            }
        }),
        200,
        json!({ "errors": [{
            "path": ["query IssueDetail", "repository", "issue", "issueFieldValues"],
            "extensions": {
                "code": "undefinedField",
                "typeName": "Issue",
                "fieldName": "issueFieldValues"
            },
            "locations": [{ "line": 37, "column": 7 }],
            "message": "Field 'issueFieldValues' doesn't exist on type 'Issue'"
        }] }),
    )
}

/// `detail` as the basic document reads it: asked as `IssueDetailBasic`.
fn basic_detail(number: u64, title: &str) -> String {
    let mut answer: Value = serde_json::from_str(&detail(number, title, "OPEN", None)).unwrap();
    answer["request"]["body"]["operationName"] = json!("IssueDetailBasic");
    answer.to_string()
}

#[gpui::test]
fn an_issue_on_an_older_server_draws_without_the_extras_sections(cx: &mut TestAppContext) {
    let (_app, transport, cx) = signed_in(
        widgets(),
        vec![
            probe(),
            open_page(&[row(12, "The widget stops spinning")], true),
            detail_probe(12),
            detail_refusal(12),
            basic_detail(12, "The widget stops spinning"),
        ],
        cx,
    );
    open_12(cx);

    // The issue is read, from the basic document, after the one refusal.
    assert_eq!(operations(&transport, "IssueDetail").len(), 1);
    assert_eq!(operations(&transport, "IssueDetailBasic").len(), 1);
    assert!(
        !drawn("issue-detail-error", cx),
        "a schema refusal is not an error on the page"
    );
    // What the basic document reads is drawn: the sidebar, and the sub-issue progress.
    assert!(drawn("meta-sidebar", cx), "the metadata column");
    assert!(drawn("issue-sub-issues", cx), "the sub-issue progress");
    // The extras' sections are left out, not drawn empty.
    for selector in [
        "issue-sub-issue-0",
        "issue-blocked-by-0",
        "issue-blocking-0",
        "issue-field-0",
        "linked-branch-0",
    ] {
        assert!(!drawn(selector, cx), "`{selector}` is not drawn");
    }
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// #1347's conversation (`pull_conversation.json`) as a server answers it whose schema has no
/// `PullRequest.viewerCanAssign` (every Enterprise Server before 3.23): the full detail is
/// refused with a validation error and no data, and the basic one answers without that field.
fn older_server_conversation() -> Vec<String> {
    let refusal = exchange(
        json!({
            "method": "POST",
            "url": "https://api.github.com/graphql",
            "body": { "operationName": "PullDetail" }
        }),
        200,
        json!({ "errors": [{
            "path": ["query PullDetail", "repository", "pullRequest", "viewerCanAssign"],
            "extensions": {
                "code": "undefinedField",
                "typeName": "PullRequest",
                "fieldName": "viewerCanAssign"
            },
            "locations": [{ "line": 79, "column": 7 }],
            "message": "Field 'viewerCanAssign' doesn't exist on type 'PullRequest'"
        }] }),
    );
    let answers = crate::pull_request_detail::conversation()
        .into_iter()
        .map(|exchange| {
            let mut value: Value = serde_json::from_str(&exchange).unwrap();
            if value["request"]["body"]["operationName"] == "PullDetail" {
                value["request"]["body"]["operationName"] = json!("PullDetailBasic");
                value["response"]["body"]["data"]["repository"]["pullRequest"]
                    .as_object_mut()
                    .expect("the detail has a pull request")
                    .remove("viewerCanAssign");
            }
            value.to_string()
        });
    std::iter::once(refusal).chain(answers).collect()
}

#[gpui::test]
fn a_pull_request_on_an_older_server_draws_after_one_refusal(cx: &mut TestAppContext) {
    let (_app, transport, cx) =
        crate::pull_request_detail::signed_in(older_server_conversation(), cx);
    crate::pull_request_detail::open(cx);

    // The pull request is read, from the basic document, after the one refusal.
    assert_eq!(operations(&transport, "PullDetail").len(), 1);
    assert_eq!(operations(&transport, "PullDetailBasic").len(), 1);
    assert!(
        !drawn("pull-detail-error", cx),
        "a schema refusal is not an error on the page"
    );
    // The header and the sidebar are drawn as on github.com.
    for selector in ["pull-detail-state", "pull-detail-diffstat", "pull-sidebar"] {
        assert!(drawn(selector, cx), "`{selector}` is drawn");
    }
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

// ---------------------------------------------------------------------------------------
// Leftovers

/// The first page of open issues `rows`, with the closed #7 pinned.
fn list_with_closed_pin(rows: &[Value]) -> String {
    let mut pinned = row(7, "Roadmap");
    pinned["state"] = json!("CLOSED");
    pinned["stateReason"] = json!("COMPLETED");
    edited(&open_page(rows, true), |data| {
        data["repository"]["pinnedIssues"] = json!({ "nodes": [{ "issue": pinned }] });
    })
}

/// A repository whose pinned issues are all closed still shows them above an Open
/// list with nothing in it, and the arrows reach them there.
#[gpui::test]
fn pinned_issues_show_above_an_empty_open_list(cx: &mut TestAppContext) {
    let (app, _transport, cx) = signed_in(
        widgets(),
        vec![
            probe(),
            list_with_closed_pin(&[]),
            detail_probe(7),
            detail(7, "Roadmap", "CLOSED", Some("COMPLETED")),
        ],
        cx,
    );
    press("ctrl-4", cx);
    assert_eq!(numbers(&app, cx), Vec::<u64>::new());
    assert!(drawn("issues-empty", cx), "the list says it is empty");
    assert!(
        drawn("issue-pinned-7", cx),
        "the pinned issue stays above it"
    );

    press("down", cx);
    press("enter", cx);
    assert_eq!(shown_issue_number(&app, cx), Some(7));
}

/// The pinned rows are part of the order the arrows walk (above the first row), and
/// each leads with its issue's state.
#[gpui::test]
fn pinned_rows_are_reached_with_the_arrows_and_show_their_state(cx: &mut TestAppContext) {
    let (app, _transport, cx) = signed_in(
        widgets(),
        vec![
            probe(),
            list_with_closed_pin(&[
                row(12, "The widget stops spinning"),
                row(11, "Document the spin rate"),
            ]),
            detail_probe(7),
            detail(7, "Roadmap", "CLOSED", Some("COMPLETED")),
        ],
        cx,
    );
    press("ctrl-4", cx);
    assert_eq!(numbers(&app, cx), [12, 11]);
    assert!(
        drawn("issue-pinned-7-closed", cx),
        "a closed pinned issue shows as closed"
    );
    assert!(!drawn("issue-pinned-7-open", cx));

    // The cursor starts on the first row of the list; ↑ steps up into the pinned rows, and
    // ↓ comes back.
    press("up", cx);
    press("down", cx);
    press("up", cx);
    press("enter", cx);
    assert_eq!(
        shown_issue_number(&app, cx),
        Some(7),
        "Enter opens the pinned issue under the cursor"
    );
}

/// A linked branch whose name holds `#` opens its own page, not the page of the name
/// before the `#`; and "and N more on GitHub" under the sub-issues is a link to the issue.
#[gpui::test]
fn a_linked_branch_named_with_a_hash_opens_its_own_page(cx: &mut TestAppContext) {
    let detail = edited(&detail_with_extras(), |data| {
        let issue = &mut data["repository"]["issue"];
        issue["linkedBranches"]["nodes"][0]["ref"]["name"] = json!("fix/12#spin");
        issue["subIssues"]["totalCount"] = json!(5);
    });
    let (_app, _transport, cx) = signed_in(
        widgets(),
        vec![
            probe(),
            open_page(&[row(12, "The widget stops spinning")], true),
            detail_probe(12),
            detail,
        ],
        cx,
    );
    open_12(cx);
    click("linked-branch-0", cx);
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://github.com/ada/widgets/tree/fix/12%23spin")
    );

    click("issue-sub-issue-more", cx);
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://github.com/ada/widgets/issues/12"),
        "the rest of the sub-issues are on the issue's page"
    );
}
