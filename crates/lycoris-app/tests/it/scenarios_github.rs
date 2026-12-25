//! User stories of the GitHub screens, end to end through the real UI:
//! a maintainer triages the Inbox in the morning, a contributor fixes the failing CI run of
//! their pull request, someone files an issue from a form template, branches from it and
//! opens the pull request that closes it, a user on a flaky network goes offline mid-session,
//! and a user hits GitHub's rate limit.
//!
//! Every story presses the keys (or clicks the elements) a user would, then checks what the
//! user sees: the screen, the rows, the toasts and the requests GitHub got. Where a story
//! has to step around a bug, the step says so and asserts
//! what the app does today, so the fix turns the workaround into the plain key press. Steps
//! marked "fixed" say what the bug used to be.
//!
//! GitHub answers are hand-written replay exchanges in the shapes of docs.github.com (API
//! version 2026-03-10, read 2026-12-04): "REST API endpoints for notifications",
//! "workflow runs", "workflow jobs", "issues", "pulls", and the GraphQL objects `Issue` and
//! `PullRequest`; repositories, people and titles are fictional. Nothing goes to the network.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures::FutureExt as _;
use futures::future::BoxFuture;

use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext};
use lycoris_app::actions_screen::{ActionsScreen, RerunDialog, RunDetailView};
use lycoris_app::inbox::InboxScreen;
use lycoris_app::issues::{IssueBranchDialog, IssuesScreen};
use lycoris_app::pull_requests::CreatePullRequestDialog;
use lycoris_app::{AppState, Screen, Shell};
use lycoris_github::{
    ManualClock, ReplayTransport, Request, Response, RunState, Scheduler, ThreadId, Transport,
    TransportError,
};
use lycoris_state::{Connectivity, InboxProblem, InboxView, ScopeProblem, ThreadKey};
use lycoris_testkit::TestRepo;
use serde_json::{Value, json};

use crate::operations::{dialog, last_toast};
use crate::repositories::{open_app, sign_in, viewer};
use crate::support::{Dirs, TestApp, app_state, reads_after_writes, test_services};

const NOTIFICATIONS: &str =
    "https://api.github.com/notifications?all=true&is_done=false&per_page=50";

// ---------------------------------------------------------------------------------------
// What the user does and sees.
// ---------------------------------------------------------------------------------------

fn redraw(cx: &mut VisualTestContext) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

/// Presses `keys` and lets the work they start finish.
fn keys(cx: &mut VisualTestContext, keys: &str) {
    cx.simulate_keystrokes(keys);
    redraw(cx);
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

fn wait(cx: &mut VisualTestContext, seconds: u64) {
    cx.executor().advance_clock(Duration::from_secs(seconds));
    cx.run_until_parked();
}

fn shell(cx: &mut VisualTestContext) -> Entity<Shell> {
    cx.update(|_, cx| AppState::global(cx).shell())
        .expect("the main window's shell")
}

fn screen(cx: &mut VisualTestContext) -> Screen {
    shell(cx).read_with(cx, |shell, _| shell.screen())
}

fn badge(screen: Screen, cx: &mut VisualTestContext) -> Option<usize> {
    cx.update(|_, cx| screen.sidebar_badge(cx))
        .map(|badge| badge.count)
}

/// Runs the palette command whose label is `label`, typed into the palette.
fn palette(cx: &mut VisualTestContext, label: &str) {
    keys(cx, "ctrl-k");
    cx.simulate_input(label);
    redraw(cx);
    keys(cx, "enter");
}

/// The `METHOD path` of every request other than a `GET` or a GraphQL query, in order.
fn writes(transport: &ReplayTransport) -> Vec<String> {
    transport
        .requests()
        .iter()
        .filter(|request| request.method().as_str() != "GET")
        .filter(|request| request.url().path() != "/graphql")
        .map(|request| format!("{} {}", request.method(), request.url().path()))
        .collect()
}

/// The JSON body of the last request sent with `method` to `path`.
fn body_of(transport: &ReplayTransport, method: &str, path: &str) -> Option<Value> {
    transport
        .requests()
        .iter()
        .rev()
        .find(|request| request.method().as_str() == method && request.url().path() == path)
        .map(|request| serde_json::from_slice(request.body_bytes()).unwrap_or(Value::Null))
}

// ---------------------------------------------------------------------------------------
// GitHub's answers.
// ---------------------------------------------------------------------------------------

fn exchange(method: &str, url: &str, status: u16) -> String {
    json!({ "request": { "method": method, "url": url }, "response": { "status": status } })
        .to_string()
}

// ---------------------------------------------------------------------------------------
// Story (a): a maintainer triages the Inbox in the morning.
// ---------------------------------------------------------------------------------------

/// A notification thread of `repo` (`owner/name`) updated `minutes` before 09:00 on
/// 2026-12-04, whose subject is `kind` number `number`.
fn thread(
    id: &str,
    repo: &str,
    kind: &str,
    number: u64,
    title: &str,
    reason: &str,
    minutes: i64,
) -> Value {
    let path = match kind {
        "PullRequest" => format!("pulls/{number}"),
        "Issue" => format!("issues/{number}"),
        _ => format!("releases/{number}"),
    };
    let (owner, name) = repo.split_once('/').unwrap();
    let updated = chrono::DateTime::parse_from_rfc3339("2026-12-04T09:00:00Z").unwrap()
        - chrono::Duration::minutes(minutes);
    json!({
        "id": id,
        "repository": { "name": name, "full_name": repo, "owner": { "login": owner } },
        "subject": {
            "title": title,
            "url": format!("https://api.github.com/repos/{repo}/{path}"),
            "latest_comment_url": null,
            "type": kind
        },
        "reason": reason,
        "unread": true,
        "updated_at": updated.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        "last_read_at": null
    })
}

/// The first listing of the morning.
fn morning_listing(threads: &[Value]) -> String {
    json!({
        "request": { "method": "GET", "url": NOTIFICATIONS },
        "response": {
            "status": 200,
            "headers": { "etag": "W/\"morning\"", "x-poll-interval": "60" },
            "body": threads
        }
    })
    .to_string()
}

/// The listing asked again (after a write, or on the poll): unchanged.
fn unchanged() -> String {
    json!({
        "request": {
            "method": "GET",
            "url": NOTIFICATIONS,
            "headers": { "if-none-match": "W/\"morning\"" }
        },
        "response": { "status": 304, "headers": { "x-poll-interval": "60" } }
    })
    .to_string()
}

/// The subjects' states, matched by operation only (the aliases follow the rows on screen).
fn subjects(answers: &[Value]) -> String {
    let mut data = json!({
        "rateLimit": { "cost": 1, "remaining": 4990, "resetAt": "2026-12-04T10:00:00Z" }
    });
    for (index, answer) in answers.iter().enumerate() {
        data[format!("subject{index}")] = json!({ "issueOrPullRequest": answer });
    }
    json!({
        "request": {
            "method": "POST",
            "url": "https://api.github.com/graphql",
            "body": { "operationName": "NotificationSubjects" }
        },
        "response": { "status": 200, "body": { "data": data } }
    })
    .to_string()
}

fn open_pull() -> Value {
    json!({ "__typename": "PullRequest", "pullState": "OPEN", "isDraft": false, "reviewDecision": null })
}

fn open_issue() -> Value {
    json!({ "__typename": "Issue", "issueState": "OPEN", "stateReason": null })
}

fn key(id: &str) -> ThreadKey {
    ThreadKey {
        host: "github.com".to_owned(),
        id: ThreadId::new(id),
    }
}

fn inbox_screen(cx: &mut VisualTestContext) -> Entity<InboxScreen> {
    shell(cx)
        .read_with(cx, |shell, _| shell.screen_view(Screen::Inbox))
        .expect("the Inbox was visited")
        .downcast::<InboxScreen>()
        .unwrap()
}

/// The ids of the rows the Inbox shows, in order.
fn inbox_rows(cx: &mut VisualTestContext) -> Vec<String> {
    let screen = inbox_screen(cx);
    screen.read_with(cx, |screen, cx| {
        screen
            .shown_keys(cx)
            .into_iter()
            .map(|key| key.id.to_string())
            .collect()
    })
}

fn cursor(cx: &mut VisualTestContext) -> Option<String> {
    let screen = inbox_screen(cx);
    screen.read_with(cx, |screen, _| {
        screen.cursor().map(|key| key.id.to_string())
    })
}

fn view(cx: &mut VisualTestContext) -> InboxView {
    let screen = inbox_screen(cx);
    screen.read_with(cx, |screen, _| screen.filter().view)
}

/// The app with no repository, its window active as a launched app's is, signed in.
fn signed_in_app<'a>(
    exchanges: &[String],
    cx: &'a mut TestAppContext,
) -> (TestApp, Arc<ReplayTransport>, &'a mut VisualTestContext) {
    // The first-run screen lists the account's repositories the first time it is drawn
    // signed in (`screens/first_run.rs`): none.
    let mut all = vec![viewer(), crate::inbox::no_repositories()];
    all.extend_from_slice(exchanges);
    let (app, transport, cx) = open_app(None, &all, None, cx);
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    sign_in(cx);
    cx.run_until_parked();
    (app, transport, cx)
}

#[gpui::test]
fn a_maintainer_triages_the_inbox_in_the_morning(cx: &mut TestAppContext) {
    /// Unpins the wall clock when the test ends, pass or fail (step 9 pins it).
    struct ResetClock;
    impl Drop for ResetClock {
        fn drop(&mut self) {
            lycoris_state::wall_clock::pin(None);
        }
    }

    // Overnight: a review request, a mention in an issue, a release, a comment on an issue
    // the maintainer opened, and a second review request.
    let review = thread(
        "1",
        "octo-org/scheduler",
        "PullRequest",
        418,
        "Retry flaky artifact uploads",
        "review_requested",
        20,
    );
    let mention = thread(
        "2",
        "octo-org/scheduler",
        "Issue",
        77,
        "Cron expressions skip the last day of February",
        "mention",
        60,
    );
    let release = thread(
        "3",
        "octo-org/runner",
        "Release",
        12,
        "v2.4.0",
        "subscribed",
        120,
    );
    let comment = thread(
        "4",
        "octo-org/runner",
        "Issue",
        301,
        "Logs lose colour after a reconnect",
        "author",
        240,
    );
    let second_review = thread(
        "5",
        "octo-org/runner",
        "PullRequest",
        305,
        "Drop the legacy YAML loader",
        "review_requested",
        300,
    );
    let mut exchanges = vec![
        morning_listing(&[review, mention, release, comment, second_review]),
        subjects(&[open_pull(), open_issue(), open_issue(), open_pull()]),
        exchange(
            "PATCH",
            "https://api.github.com/notifications/threads/2",
            205,
        ),
        exchange(
            "PUT",
            "https://api.github.com/notifications/threads/4/subscription",
            200,
        ),
        exchange(
            "DELETE",
            "https://api.github.com/notifications/threads/1",
            204,
        ),
        exchange(
            "DELETE",
            "https://api.github.com/notifications/threads/5",
            204,
        ),
        exchange(
            "PATCH",
            "https://api.github.com/notifications/threads/3",
            205,
        ),
        exchange("PUT", "https://api.github.com/notifications", 205),
    ];
    // The listing asked again after the writes: five times in this story, or four when the two
    // that mark a thread done share a read.
    exchanges.extend((0..5).map(|_| unchanged()));
    let (_app, transport, cx) = signed_in_app(&exchanges, cx);

    // 1. The sidebar already counts what came in overnight.
    assert_eq!(badge(Screen::Inbox, cx), Some(5), "five unread threads");

    // 2. Ctrl+6: the Unread view, newest first, the cursor on the newest.
    keys(cx, "ctrl-6");
    assert_eq!(screen(cx), Screen::Inbox);
    assert_eq!(view(cx), InboxView::Unread);
    assert_eq!(inbox_rows(cx), ["1", "2", "3", "4", "5"]);
    assert_eq!(cursor(cx).as_deref(), Some("1"));

    // 3. ↓ to the mention; Shift+I marks it read. It leaves the Unread view at once and
    //    GitHub hears of it.
    keys(cx, "down");
    assert_eq!(cursor(cx).as_deref(), Some("2"));
    keys(cx, "shift-i");
    assert_eq!(inbox_rows(cx), ["1", "3", "4", "5"]);
    assert!(writes(&transport).contains(&"PATCH /notifications/threads/2".to_owned()));
    assert_eq!(badge(Screen::Inbox, cx), Some(4));
    // The cursor moves on to the row that took the mention's place (fixed: it
    // used to jump back to the top after every Shift+I).
    assert_eq!(cursor(cx).as_deref(), Some("3"), "on to the release");

    // 4. S on the release keeps it for later.
    keys(cx, "s");

    // 5. M on the issue comment: no more notifications from that thread.
    keys(cx, "down");
    assert_eq!(cursor(cx).as_deref(), Some("4"));
    keys(cx, "m");
    assert!(writes(&transport).contains(&"PUT /notifications/threads/4/subscription".to_owned()));
    assert_eq!(
        body_of(&transport, "PUT", "/notifications/threads/4/subscription"),
        Some(json!({ "ignored": true }))
    );

    // 6. Both review requests are done for now: X on the first, then the last, E. They
    //    leave the list at once; the toast offers Undo; GitHub hears when it is gone.
    keys(cx, "up up up");
    assert_eq!(cursor(cx).as_deref(), Some("1"));
    keys(cx, "x");
    keys(cx, "down down down x");
    let screen_view = inbox_screen(cx);
    assert_eq!(
        screen_view.read_with(cx, InboxScreen::selected),
        [key("1"), key("5")]
    );
    keys(cx, "e");
    assert_eq!(inbox_rows(cx), ["3", "4"]);
    let toast = last_toast(cx).expect("Done posts a toast");
    assert_eq!(toast.title.as_ref(), "Marked 2 as done");
    assert!(
        !writes(&transport)
            .iter()
            .any(|write| write.starts_with("DELETE")),
        "nothing is sent while Undo is offered"
    );
    wait(cx, 9);
    let sent = writes(&transport);
    assert!(sent.contains(&"DELETE /notifications/threads/1".to_owned()));
    assert!(sent.contains(&"DELETE /notifications/threads/5".to_owned()));

    // 7. Alt+4: the Saved view holds the release (fixed: the views had no keys).
    keys(cx, "alt-4");
    assert_eq!(view(cx), InboxView::Saved);
    assert_eq!(inbox_rows(cx), ["3"]);

    // 8. Enter on a release opens it on GitHub (Lycoris has no release page yet) and marks
    //    it read.
    keys(cx, "enter");
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://github.com/octo-org/runner/releases")
    );

    // 9. Alt+1, back to Unread; "Mark all as read" from the palette clears the rest at once
    //    and offers Undo, as Done does; GitHub hears of it, with the documented body, once
    //    the toast's time is up. Pin the wall clock so `last_read_at` is proven to be the
    //    listing's timestamp rather than the later send clock.
    let _reset = ResetClock;
    let listed_at = chrono::DateTime::parse_from_rfc3339("2026-12-04T15:25:00Z")
        .unwrap()
        .to_utc();
    let send_at = listed_at + chrono::TimeDelta::seconds(90);
    lycoris_state::wall_clock::pin(Some(listed_at));

    keys(cx, "alt-1");
    assert_eq!(inbox_rows(cx), ["4"]);
    palette(cx, "Mark all notifications as read");
    assert!(
        drawn("inbox-no-unread", cx),
        "the empty Unread view says so"
    );
    let toast = last_toast(cx).expect("Mark all as read posts a toast");
    assert_eq!(toast.title.as_ref(), "Marked 1 as read");
    assert!(
        !writes(&transport).contains(&"PUT /notifications".to_owned()),
        "nothing is sent while Undo is offered"
    );
    lycoris_state::wall_clock::pin(Some(send_at));
    wait(cx, 9);
    assert!(writes(&transport).contains(&"PUT /notifications".to_owned()));
    let body = body_of(&transport, "PUT", "/notifications").expect("a body");
    assert_eq!(body["read"], json!(true));
    assert_ne!(
        body["last_read_at"],
        json!("2026-12-04T15:26:30Z"),
        "last_read_at must come from the listing, not the later send clock: {body}"
    );
    assert!(body["last_read_at"].is_string(), "{body}");
    assert_eq!(
        badge(Screen::Inbox, cx),
        Some(0),
        "nothing to count (the sidebar row hides a zero)"
    );

    let unexpected: Vec<String> = transport
        .unmatched()
        .into_iter()
        .filter(|line| line.contains("/notifications"))
        .collect();
    assert!(unexpected.is_empty(), "{unexpected:?}");

    // The listing was read after every write that changes it, but for the first of the two that
    // were confirmed close together (a muted thread stays as it is in the listing).
    let writes = reads_after_writes(&transport, "/notifications");
    let reads: Vec<usize> = writes.iter().map(|(_, reads)| *reads).collect();
    assert!(
        matches!(reads[..], [1, 0, 0, 1 | 2, 1, 1] | [1, 0, 1, 1, 1, 1]),
        "{writes:?}"
    );
    let left = transport.unused();
    assert!(
        left.iter()
            .all(|line| *line == format!("GET {NOTIFICATIONS}")),
        "{left:?}"
    );
    transport.allow_unused("the two threads done may share one read, checked above");
}

// ---------------------------------------------------------------------------------------
// Story (b): a contributor fixes the failing CI run of their pull request.
// ---------------------------------------------------------------------------------------

/// Run 30 of CI after "Re-run failed jobs": attempt 2, `status`, with job 40 likewise.
fn rerun_attempt(status: &str, conclusion: Option<&str>) -> Vec<String> {
    use crate::actions::{API, job, run, step};
    let mut run = run(30, 5, status, conclusion);
    run["run_attempt"] = json!(2);
    let mut test = job(
        40,
        30,
        "test",
        status,
        conclusion,
        &[
            step(1, "Set up job", "completed", Some("success")),
            step(2, "Run cargo test", status, conclusion),
        ],
    );
    test["run_attempt"] = json!(2);
    let build = job(
        41,
        30,
        "build",
        "completed",
        Some("success"),
        &[step(1, "Set up job", "completed", Some("success"))],
    );
    vec![
        crate::pull_requests::get(&format!("{API}/actions/runs/30"), run),
        crate::pull_requests::get(
            &format!("{API}/actions/runs/30/jobs?filter=latest&per_page=100"),
            json!({ "total_count": 2, "jobs": [build, test] }),
        ),
    ]
}

fn actions_screen(app: &TestApp, cx: &mut VisualTestContext) -> Entity<ActionsScreen> {
    app.shell.read_with(cx, |shell, _| {
        shell
            .screen_view(Screen::Actions)
            .and_then(|view| view.downcast::<ActionsScreen>().ok())
            .expect("the Actions screen was built")
    })
}

fn run_detail(app: &TestApp, cx: &mut VisualTestContext) -> Entity<RunDetailView> {
    actions_screen(app, cx)
        .read_with(cx, |screen, _| screen.detail().cloned())
        .expect("a run is shown")
}

fn run_state(app: &TestApp, cx: &mut VisualTestContext) -> Option<RunState> {
    let detail = run_detail(app, cx);
    detail.read_with(cx, |detail, cx| {
        detail.detail(cx).map(|detail| detail.run.state)
    })
}

fn focused(handle: &gpui::FocusHandle, cx: &mut VisualTestContext) -> bool {
    let handle = handle.clone();
    cx.update(|window, cx| handle.contains_focused(window, cx))
}

#[gpui::test]
fn a_contributor_fixes_the_failing_ci_run_of_their_pull_request(cx: &mut TestAppContext) {
    use crate::actions::{
        API, failed_job_log, failed_run, repository_access, run, runs_on_main, workflows,
    };
    let failed = [run(30, 5, "completed", Some("failure"))];
    // The sidebar count and the screen's list share one read of the runs.
    let mut exchanges = vec![
        viewer(),
        runs_on_main(&failed),
        workflows(),
        repository_access(true),
    ];
    exchanges.extend(failed_run());
    exchanges.extend(failed_job_log());
    exchanges.push(
        json!({
            "request": {
                "method": "POST",
                "url": format!("{API}/actions/runs/30/rerun-failed-jobs"),
                "body": { "enable_debug_logging": false }
            },
            "response": { "status": 201, "body": {} }
        })
        .to_string(),
    );
    exchanges.extend(rerun_attempt("queued", None));
    exchanges.extend(rerun_attempt("in_progress", None));
    exchanges.push(
        json!({
            "request": { "method": "GET", "url": format!("{API}/actions/jobs/40/steps/1/logs") },
            "response": { "status": 200, "body_text": "2026-12-03T14:30:10.0000000Z Set up job\n" }
        })
        .to_string(),
    );
    exchanges.extend(rerun_attempt("completed", Some("success")));
    exchanges.push(crate::pull_requests::get(
        &format!("{API}/actions/runs/30/artifacts?per_page=100"),
        json!({ "total_count": 0, "artifacts": [] }),
    ));
    exchanges.push(crate::pull_requests::get(
        &format!(
            "{API}/commits/6dcb09b5b57875f334f61aebed695e2e4193db5e/check-runs?filter=latest&per_page=100"
        ),
        json!({ "total_count": 0, "check_runs": [] }),
    ));
    // The runs are read again once the re-run is confirmed (in progress), then on the list's
    // refresh (passed).
    let running = [run(30, 5, "in_progress", None)];
    let passed = [run(30, 5, "completed", Some("success"))];
    exchanges.push(runs_on_main(&running));
    exchanges.push(runs_on_main(&passed));
    exchanges.push(
        json!({
            "request": { "method": "GET", "url": format!("{API}/actions/jobs/41/logs") },
            "response": { "status": 200, "body_text": "2026-12-03T14:30:10.0000000Z Set up job\n" }
        })
        .to_string(),
    );
    let (app, transport, cx) = open_app(Some(crate::issues::widgets()), &exchanges, None, cx);
    sign_in(cx);
    cx.run_until_parked();

    // 1. Within one refresh interval the sidebar flags the failing workflow, though the
    //    Actions screen was never opened (fixed: the count used to be read only
    //    while the screen was current, so a contributor who never opened it was never told).
    let alert = cx.update(|_, cx| Screen::Actions.sidebar_badge(cx));
    assert_eq!(
        alert, None,
        "opening the repository spends nothing on the badge"
    );
    wait(cx, 121);
    let alert = cx.update(|_, cx| Screen::Actions.sidebar_badge(cx));
    assert_eq!(
        alert.map(|badge| (badge.count, badge.alert)),
        Some((1, true))
    );

    // 2. Ctrl+5: the failed run is shown, its failed job picked, its log loaded with the
    //    error found.
    keys(cx, "ctrl-5");
    assert_eq!(screen(cx), Screen::Actions);
    let alert = cx.update(|_, cx| Screen::Actions.sidebar_badge(cx));
    assert_eq!(
        alert.map(|badge| (badge.count, badge.alert)),
        Some((1, true))
    );
    assert_eq!(run_state(&app, cx), Some(RunState::Failure));
    let detail = run_detail(&app, cx);
    assert_eq!(
        detail.read_with(cx, |detail, cx| detail.job(cx).map(|job| job.id)),
        Some(40),
        "the failed job, not the first"
    );
    let log = detail.read_with(cx, |detail, _| detail.log().clone());
    assert_eq!(log.read_with(cx, |log, _| log.errors().to_vec()), [3]);
    assert!(
        drawn("actions-annotations", cx),
        "the annotations are listed"
    );

    // 3. Enter on the run moves into its jobs; F6 goes on to the log (fixed: the
    //    log used to be reachable only with the mouse).
    let log_focus = log.read_with(cx, gpui::Focusable::focus_handle);
    keys(cx, "enter");
    assert!(!focused(&log_focus, cx), "the jobs first");
    keys(cx, "f6");
    assert!(focused(&log_focus, cx), "F6 reaches the log");

    // 4. Ctrl+E marks the first error.
    keys(cx, "ctrl-e");
    assert_eq!(log.read_with(cx, |log, _| log.marked()), Some(3));

    // 5. Ctrl+F finds the failing test by name.
    keys(cx, "ctrl-f");
    cx.simulate_input("FAILED");
    // Find runs once typing pauses.
    cx.executor()
        .advance_clock(lycoris_ui::log_view::FIND_DELAY);
    redraw(cx);
    assert_eq!(log.read_with(cx, |log, _| log.find_status()), Some((1, 1)));

    // 6. It is a flaky test: "Re-run failed jobs" from the palette asks first; Enter
    //    re-runs without debug logging, in one request.
    keys(cx, "escape");
    palette(cx, "Re-run failed jobs");
    assert!(
        dialog::<RerunDialog>(&app, cx).is_some(),
        "the palette opens the question"
    );
    keys(cx, "enter");
    assert!(dialog::<RerunDialog>(&app, cx).is_none(), "Enter confirmed");
    let rerun = format!("{API}/actions/runs/30/rerun-failed-jobs");
    let posted: Vec<Value> = transport
        .requests()
        .iter()
        .filter(|request| request.method().as_str() == "POST" && request.url().as_str() == rerun)
        .map(|request| serde_json::from_slice(request.body_bytes()).unwrap_or(Value::Null))
        .collect();
    assert_eq!(posted, [json!({ "enable_debug_logging": false })]);

    // 7. The run is queued again: Cancel is offered instead of the re-runs.
    assert!(
        matches!(
            run_state(&app, cx),
            Some(RunState::Queued | RunState::InProgress)
        ),
        "{:?}",
        run_state(&app, cx)
    );
    assert!(drawn("actions-cancel", cx));
    assert!(!drawn("actions-rerun-failed", cx));
    let alert = cx.update(|_, cx| Screen::Actions.sidebar_badge(cx));
    assert!(
        alert.is_none_or(|badge| !badge.alert),
        "a re-run in progress is no longer flagged as failing"
    );

    // 8. Every 5 s the run is asked again until it passes.
    wait(cx, 5);
    wait(cx, 5);
    assert_eq!(run_state(&app, cx), Some(RunState::Success));
    assert!(
        !drawn("actions-cancel", cx),
        "a finished run cannot be cancelled"
    );

    // 9. The list catches up within its 2-minute refresh and the sidebar alert clears.
    wait(cx, 121);
    let alert = cx.update(|_, cx| Screen::Actions.sidebar_badge(cx));
    assert!(
        alert.is_none_or(|badge| !badge.alert),
        "no failing workflow is flagged: {:?}",
        alert.map(|badge| (badge.count, badge.alert))
    );
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

// ---------------------------------------------------------------------------------------
// Story (c): an issue from a form template, a branch for it, the pull request that closes it.
// ---------------------------------------------------------------------------------------

const ISSUES: &str = "https://api.github.com/repos/ada/widgets/issues";

/// ada/widgets with `main` pushed (so `origin/main` exists) to a bare repository that stands
/// in for GitHub's, and that bare repository.
fn widgets_with_remote() -> (TestRepo, TestRepo) {
    let bare = TestRepo::new_bare();
    let repo = TestRepo::script("write a.txt one\ncommit First");
    repo.git(&["remote", "add", "origin", crate::pull_requests::ORIGIN]);
    let rewrite = format!("url.{}.pushInsteadOf", bare.path().display());
    repo.git(&["config", &rewrite, crate::pull_requests::ORIGIN]);
    repo.git(&["push", "-q", "-u", "origin", "main"]);
    (repo, bare)
}

fn issues_screen(app: &TestApp, cx: &mut VisualTestContext) -> Entity<IssuesScreen> {
    app.shell.read_with(cx, |shell, _| {
        shell
            .screen_view(Screen::Issues)
            .and_then(|view| view.downcast::<IssuesScreen>().ok())
            .expect("the Issues screen was built")
    })
}

#[gpui::test]
fn an_issue_from_a_form_becomes_a_branch_and_a_pull_request_that_closes_it(
    cx: &mut TestAppContext,
) {
    use crate::issues::{
        detail, detail_probe, list_after_creating_13, open_page, probe, row, templates,
    };
    use crate::pull_requests::{
        exchange as rest, get, no_collaborators, no_rules, no_templates, repository,
    };
    let (repo, bare) = widgets_with_remote();
    let path = repo.path().to_owned();
    // The current branch's pull request (none), the checks of its tip (none) and its rules
    // (none), read when the branch is followed: `main` at first, then `13-crash-on-start`,
    // pushed with the commit made in step 6 (its id is stable: the test's git runs with fixed
    // dates).
    let main_tip = repo.rev_parse("HEAD");
    let fix = "319ae3651c1b7566b21eb134ff15e30a1f03dc7f";
    let no_pull = |branch: &str| {
        get(
            &format!(
                "https://api.github.com/repos/ada/widgets/pulls?head=ada%3A{branch}\
                 &state=all&sort=updated&direction=desc&per_page=10"
            ),
            json!([]),
        )
    };
    let no_checks = |commit: &str| {
        let base = format!("https://api.github.com/repos/ada/widgets/commits/{commit}");
        [
            get(
                &format!("{base}/check-runs?per_page=100"),
                json!({ "total_count": 0, "check_runs": [] }),
            ),
            get(
                &format!("{base}/status?per_page=100"),
                json!({ "state": "pending", "statuses": [] }),
            ),
        ]
    };
    let mut current_branch = vec![no_pull("main"), no_rules("main")];
    current_branch.extend(no_checks(&main_tip));
    current_branch.extend([no_pull("13-crash-on-start"), no_rules("13-crash-on-start")]);
    current_branch.extend(no_checks(fix));
    let rows = vec![
        row(12, "The widget stops spinning"),
        row(11, "Document the spin rate"),
    ];
    let mut exchanges = vec![viewer(), probe(), open_page(&rows, true)];
    exchanges.extend(templates());
    exchanges.push(rest(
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
    // Creating the issue refreshes the list, which now has #13 on top.
    exchanges.extend(list_after_creating_13());
    exchanges.push(detail_probe(13));
    exchanges.push(detail(13, "Crash on start", "OPEN", None));
    // Who can be mentioned or asked to review in ada/widgets, read once for the run.
    exchanges.push(no_collaborators());
    exchanges.extend([repository(), no_templates()]);
    exchanges.extend(current_branch);
    exchanges.push(rest(
        json!({ "method": "POST", "url": "https://api.github.com/repos/ada/widgets/pulls" }),
        201,
        json!({
            "number": 14, "title": "Stop the crash on start", "state": "open", "draft": false,
            "html_url": "https://github.com/ada/widgets/pull/14", "user": { "login": "ada" },
            "base": { "ref": "main" },
            "head": { "ref": "13-crash-on-start", "sha": fix,
                      "repo": { "name": "widgets", "owner": { "login": "ada" } } },
            "updated_at": "2026-12-04T09:10:00Z", "merged_at": null
        }),
    ));
    let (app, transport, cx) = open_app(Some(repo), &exchanges, None, cx);
    sign_in(cx);
    cx.run_until_parked();
    let issue_posts = |transport: &ReplayTransport| {
        transport
            .requests()
            .iter()
            .filter(|request| {
                request.method().as_str() == "POST" && request.url().as_str() == ISSUES
            })
            .map(|request| serde_json::from_slice::<Value>(request.body_bytes()).unwrap())
            .collect::<Vec<_>>()
    };

    // 1. Ctrl+4 lists the open issues.
    keys(cx, "ctrl-4");
    assert_eq!(screen(cx), Screen::Issues);
    assert!(drawn("issue-row-0", cx));
    assert!(drawn("status-hint-New issue", cx));

    // 2. Ctrl+I opens the sheet on the repository's form; blank issues are off, so the form
    //    is the only choice.
    keys(cx, "ctrl-i");
    let sheet = issues_screen(&app, cx)
        .read_with(cx, |screen, _| screen.create_sheet().cloned())
        .expect("Ctrl+I opened the new-issue sheet");
    let names = sheet.read_with(cx, |sheet, _| {
        sheet.templates().map(|templates| templates.templates.len())
    });
    assert_eq!(names, Some(1));
    // The status bar has the sheet's keys, not the list's (fixed). Esc Cancel
    // shows outside the text fields; in the title, Esc belongs to the field.
    assert!(drawn("status-hint-Create", cx));
    assert!(!drawn("status-hint-New issue", cx));

    // 3. Ctrl+Enter too early: the sheet says what is missing and sends nothing.
    keys(cx, "ctrl-enter");
    assert_eq!(
        sheet.read_with(cx, |sheet, _| sheet.error().map(ToString::to_string)),
        Some("Enter a title.".to_owned())
    );
    cx.simulate_input("Crash on start");
    keys(cx, "ctrl-enter");
    assert_eq!(
        sheet.read_with(cx, |sheet, _| sheet.error().map(ToString::to_string)),
        Some("Fill in the required fields: What happened?".to_owned()),
        "no full stop after the label's own question mark"
    );
    assert!(issue_posts(&transport).is_empty(), "nothing was sent");

    // 4. Enter moves from the title to the form's field; Ctrl+Enter creates the issue the
    //    way GitHub serializes forms, and the new issue opens.
    keys(cx, "enter");
    cx.simulate_input("It crashes when the config is empty");
    keys(cx, "ctrl-enter");
    let posted = issue_posts(&transport);
    assert_eq!(posted.len(), 1);
    assert_eq!(
        posted[0]["body"],
        "### What happened?\n\nIt crashes when the config is empty"
    );
    assert_eq!(posted[0]["labels"], json!(["bug"]));
    assert!(drawn("issue-detail-title", cx), "the new issue opens");
    assert!(drawn("status-hint-Back", cx));
    assert!(drawn("status-hint-Comment", cx));

    // 5. "Create branch for issue" from the palette proposes `<n>-<slug>`; Enter creates
    //    it from the fetched `main` and switches to it.
    palette(cx, "Create branch for issue");
    let branch_dialog =
        dialog::<IssueBranchDialog>(&app, cx).expect("the palette opens the branch dialog");
    assert_eq!(
        branch_dialog.read_with(cx, |dialog, cx| dialog
            .name_field()
            .read(cx)
            .text()
            .to_owned()),
        "13-crash-on-start"
    );
    keys(cx, "enter");
    let git = |args: &[&str]| lycoris_testkit::git_in(&path, args).trim().to_owned();
    assert_eq!(
        git(&["symbolic-ref", "--short", "HEAD"]),
        "13-crash-on-start"
    );
    assert_eq!(
        git(&["rev-parse", "HEAD"]),
        git(&["rev-parse", "origin/main"])
    );
    let toast = last_toast(cx).expect("the switch is confirmed");
    assert_eq!(
        toast.title.as_ref(),
        "Switched to 13-crash-on-start, for #13"
    );

    // 6. The fix is made in an editor; Ctrl+1, Ctrl+G, a summary and Ctrl+Enter commit it.
    // (fixed: the keyboard used to be dead here until a click.)
    assert!(
        !cx.update(|window, _| window.context_stack()).is_empty(),
        "a key context applies after the branch dialog"
    );
    let issues_focus = issues_screen(&app, cx).read_with(cx, gpui::Focusable::focus_handle);
    assert!(
        focused(&issues_focus, cx),
        "focus is back on the issue, where the screen's own keys work"
    );
    keys(cx, "ctrl-1");
    assert_eq!(screen(cx), Screen::Changes);
    cx.deactivate_window();
    std::fs::write(path.join("a.txt"), "one\nno crash\n").unwrap();
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    assert!(
        drawn("changes-row-a.txt", cx),
        "back in the window, the edit shows"
    );
    keys(cx, "ctrl-alt-a ctrl-g");
    cx.simulate_input("Stop the crash on start");
    keys(cx, "ctrl-enter");
    assert_eq!(
        git(&["log", "-1", "--format=%s"]),
        "Stop the crash on start"
    );

    // 7. Ctrl+R: the pull request is prefilled from the commit and closes the issue.
    keys(cx, "ctrl-r");
    let form = dialog::<CreatePullRequestDialog>(&app, cx).expect("Ctrl+R opens the dialog");
    assert_eq!(
        form.read_with(cx, |form, cx| form.title_field().read(cx).text().to_owned()),
        "Stop the crash on start"
    );
    let body = form.read_with(cx, |form, cx| form.body_field().read(cx).text().to_owned());
    assert!(body.ends_with("Closes #13"), "{body:?}");
    assert!(drawn("pr-create", cx));

    // 8. The branch is not on GitHub yet: creating pushes it first, then asks GitHub.
    click("pr-create", cx);
    assert_eq!(
        lycoris_testkit::git_in(bare.path(), &["rev-parse", "13-crash-on-start"]).trim(),
        git(&["rev-parse", "HEAD"]),
        "pushed before the pull request was created"
    );
    assert_eq!(
        git(&["rev-parse", "HEAD"]),
        fix,
        "the commit GitHub answers for"
    );
    let pulls: Vec<Value> = transport
        .requests()
        .iter()
        .filter(|request| {
            request.method().as_str() == "POST"
                && request.url().path() == "/repos/ada/widgets/pulls"
        })
        .map(|request| serde_json::from_slice(request.body_bytes()).unwrap())
        .collect();
    assert_eq!(pulls.len(), 1, "one pull request");
    assert_eq!(pulls[0]["head"], "13-crash-on-start");
    assert_eq!(pulls[0]["base"], "main");
    assert!(
        pulls[0]["body"]
            .as_str()
            .is_some_and(|body| body.ends_with("Closes #13"))
    );
    let unexpected: Vec<String> = transport
        .unmatched()
        .into_iter()
        .filter(|line| line.starts_with("POST") && !line.ends_with("/graphql"))
        .collect();
    assert!(unexpected.is_empty(), "{unexpected:?}");
}

// ---------------------------------------------------------------------------------------
// Story (d): a flaky network drops mid-session.
// ---------------------------------------------------------------------------------------

/// The replay exchanges behind a cable that can be pulled: while `down`, every request fails
/// to connect, as it does when the network is gone, and is not served from the exchanges.
#[derive(Debug)]
struct Cable {
    replay: Arc<ReplayTransport>,
    down: AtomicBool,
    refused: parking_lot::Mutex<Vec<String>>,
}

impl Cable {
    fn pull(&self) {
        self.down.store(true, Ordering::SeqCst);
    }

    fn plug_in(&self) {
        self.down.store(false, Ordering::SeqCst);
    }

    /// The requests refused while the cable was out, as `METHOD url`.
    fn refused(&self) -> Vec<String> {
        self.refused.lock().clone()
    }
}

impl Transport for Cable {
    fn send(&self, request: Request) -> BoxFuture<'static, Result<Response, TransportError>> {
        if self.down.load(Ordering::SeqCst) {
            let mut refused = self.refused.lock();
            let operation = serde_json::from_slice::<Value>(request.body_bytes())
                .ok()
                .and_then(|body| body["operationName"].as_str().map(str::to_owned))
                .unwrap_or_default();
            refused.push(format!(
                "{} {} {operation}",
                request.method(),
                request.url()
            ));
            // A loop that retries at once would spin here forever; fail it with its name.
            let storm = refused.len() > 200;
            assert!(
                !storm,
                "a request storm while offline: {:?}",
                refused.iter().rev().take(3).collect::<Vec<_>>()
            );
            drop(refused);
            return futures::future::ready(Err(TransportError::Connect(
                "network is unreachable".into(),
            )))
            .boxed();
        }
        self.replay.send(request)
    }
}

/// The app over `repo` behind a [`Cable`], its window active, signed in.
fn behind_cable<'a>(
    repo: TestRepo,
    exchanges: &[String],
    cx: &'a mut TestAppContext,
) -> (TestApp, Arc<Cable>, &'a mut VisualTestContext) {
    let dirs = Dirs::new();
    let home = repo.home().to_owned();
    crate::repositories::identity(&home);
    let mut all = vec![viewer()];
    all.extend_from_slice(exchanges);
    let replay = Arc::new(
        ReplayTransport::from_json(&format!(r#"{{ "exchanges": [{}] }}"#, all.join(","))).unwrap(),
    );
    let cable = Arc::new(Cable {
        replay,
        down: AtomicBool::new(false),
        refused: parking_lot::Mutex::new(Vec::new()),
    });
    let (app, cx) = open_behind(repo, dirs, cable.clone(), cx);
    (app, cable, cx)
}

/// The app over `repo`, its requests going through `transport`, the window active and
/// github.com signed in (the viewer is the transport's first answer).
fn open_behind(
    repo: TestRepo,
    dirs: Dirs,
    transport: Arc<dyn Transport>,
    cx: &mut TestAppContext,
) -> (TestApp, &mut VisualTestContext) {
    let home = repo.home().to_owned();
    let paths = dirs.paths.clone();
    let path = repo.path().to_owned();
    cx.update(|cx| {
        let mut services = test_services(Some(paths), Some(&home), cx);
        services.transport = transport;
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

fn connectivity(cx: &mut VisualTestContext) -> Connectivity {
    app_state(cx, |state, cx| state.session.read(cx).connectivity())
}

fn issue_numbers(app: &TestApp, cx: &mut VisualTestContext) -> Vec<u64> {
    let screen = issues_screen(app, cx);
    screen.read_with(cx, |screen, cx| {
        screen.list().map_or_else(Vec::new, |list| {
            list.read(cx).rows(cx).map(|row| row.number).collect()
        })
    })
}

fn inbox_problem(cx: &mut VisualTestContext) -> Option<InboxProblem> {
    cx.update(|_, cx| lycoris_app::inbox::model(cx).and_then(|inbox| inbox.read(cx).problem(cx)))
}

fn listing_with(etag: &str, threads: &[Value]) -> String {
    json!({
        "request": { "method": "GET", "url": NOTIFICATIONS },
        "response": {
            "status": 200,
            "headers": { "etag": etag, "x-poll-interval": "60" },
            "body": threads
        }
    })
    .to_string()
}

#[gpui::test]
fn a_flaky_network_drops_mid_session_and_comes_back(cx: &mut TestAppContext) {
    use crate::issues::{open_page, probe, row, widgets};
    let mention = thread(
        "7",
        "ada/widgets",
        "Issue",
        12,
        "The widget stops spinning",
        "mention",
        30,
    );
    let rows = vec![
        row(12, "The widget stops spinning"),
        row(11, "Document the spin rate"),
    ];
    let mut exchanges = vec![
        listing_with("W/\"n1\"", std::slice::from_ref(&mention)),
        subjects(&[open_issue()]),
        probe(),
        open_page(&rows, true),
    ];
    // Back online (the Inbox's retry at 525 s is the first success, and every offline scope
    // revalidates then): the listing (unchanged) on each poll and after the mark-read, seven
    // times by the end; the issues list when it shows again and on its poll after two
    // minutes; the sidebar's Actions badge, whose runs on main (none) are read at 525 s and
    // on each 2-minute poll after it (645 s, 765 s); then the mark-read.
    exchanges.extend((0..7).map(|_| {
        json!({
            "request": { "method": "GET", "url": NOTIFICATIONS,
                         "headers": { "if-none-match": "W/\"n1\"" } },
            "response": { "status": 304, "headers": { "x-poll-interval": "60" } }
        })
        .to_string()
    }));
    exchanges.extend((0..2).map(|_| probe()));
    exchanges.extend((0..2).map(|_| open_page(&rows, true)));
    exchanges.extend((0..3).map(|_| crate::actions::runs_on_main(&[])));
    exchanges.push(exchange(
        "PATCH",
        "https://api.github.com/notifications/threads/7",
        205,
    ));
    let (app, cable, cx) = behind_cable(widgets(), &exchanges, cx);

    // 1. Online: the Inbox has the mention, and Ctrl+4 lists the issues. (had
    //    the Inbox first been opened while offline, its subject-state query would retry in
    //    a tight loop, which the cable reports as a request storm.)
    keys(cx, "ctrl-6");
    assert_eq!(inbox_rows(cx), ["7"]);
    keys(cx, "ctrl-4");
    assert_eq!(issue_numbers(&app, cx), [12, 11]);
    assert_eq!(badge(Screen::Inbox, cx), Some(1));
    assert_eq!(connectivity(cx), Connectivity::Online);

    // 2. The network goes. F5 asks GitHub for the issues at once (fixed: it used
    //    to wait for the list's next two-minute probe), which fails to connect: the app
    //    knows it is offline, keeps showing what it has and says so above it.
    cable.pull();
    keys(cx, "f5");
    assert!(
        cable
            .refused()
            .iter()
            .any(|request| request.contains("/repos/ada/widgets/issues?")),
        "F5 asked GitHub"
    );
    assert!(
        matches!(connectivity(cx), Connectivity::Offline { .. }),
        "{:?}",
        connectivity(cx)
    );
    assert_eq!(issue_numbers(&app, cx), [12, 11], "cached rows stay");
    // The status bar says so, and so does the list ("Offline. Showing data from …";
    // fixed: a banner is found by its id).
    assert!(drawn("offline", cx), "the status bar's Offline item");
    assert!(drawn("issues-banner", cx), "the list's offline banner");
    wait(cx, 121);
    assert_eq!(
        inbox_problem(cx),
        Some(InboxProblem::Scope(ScopeProblem::Offline))
    );

    // 3. An issue never opened before has nothing cached: the detail says why, with Retry.
    keys(cx, "enter");
    assert!(drawn("issue-detail-problem", cx));
    assert!(drawn("issue-detail-retry", cx));
    keys(cx, "escape");

    // 4. The Inbox keeps its threads and says it is offline, above them.
    keys(cx, "ctrl-6");
    assert_eq!(inbox_rows(cx), ["7"]);
    assert!(drawn("inbox-banner", cx));
    assert_eq!(
        inbox_problem(cx),
        Some(InboxProblem::Scope(ScopeProblem::Offline))
    );

    // 5. Polling backs off while offline instead of hammering a dead network.
    let before = cable.refused().len();
    wait(cx, 300);
    let tries = cable.refused().len() - before;
    assert!(tries <= 6, "{tries} requests in five offline minutes");

    // 6. Shift+I while offline: the thread reads as read at once, the write fails, the
    //    change is rolled back and the Inbox says what happened.
    keys(cx, "shift-i");
    assert!(
        cable
            .refused()
            .iter()
            .any(|request| request.starts_with("PATCH ") && request.contains("/threads/7")),
        "the write was tried"
    );
    assert_eq!(inbox_rows(cx), ["7"], "rolled back: still unread");

    // 7. The network comes back while the window keeps focus. An offline scope tries again
    //    on its own (fixed: it used to wait for a focus change), the answers
    //    come, and the Offline item and the problem go. The failed write was not retried
    //    on its own.
    cable.plug_in();
    wait(cx, 300);
    assert_eq!(connectivity(cx), Connectivity::Online);
    assert!(!drawn("offline", cx), "the status bar's Offline item goes");
    assert_eq!(inbox_problem(cx), None, "no offline banner once back");
    assert_eq!(inbox_rows(cx), ["7"], "never retried silently");

    // 8. Shift+I again goes through.
    keys(cx, "shift-i");
    assert_eq!(inbox_rows(cx), Vec::<String>::new());
    assert!(
        writes(&cable.replay).contains(&"PATCH /notifications/threads/7".to_owned()),
        "{:?}",
        writes(&cable.replay)
    );

    // 9. Back on the issues, the next probe gets an answer and the rows are still there.
    keys(cx, "ctrl-4");
    wait(cx, 121);
    assert_eq!(issue_numbers(&app, cx), [12, 11]);
    assert_eq!(connectivity(cx), Connectivity::Online);
}

// ---------------------------------------------------------------------------------------
// (e) The rate limit

/// The replay behind the real [`Scheduler`] on a manual clock, so a spent budget holds
/// requests back the way it does in the app.
fn behind_scheduler<'a>(
    repo: TestRepo,
    exchanges: &[String],
    cx: &'a mut TestAppContext,
) -> (
    TestApp,
    Arc<ReplayTransport>,
    Arc<ManualClock>,
    &'a mut VisualTestContext,
) {
    let dirs = Dirs::new();
    crate::repositories::identity(repo.home());
    let mut all = vec![viewer()];
    all.extend_from_slice(exchanges);
    let replay = Arc::new(
        ReplayTransport::from_json(&format!(r#"{{ "exchanges": [{}] }}"#, all.join(","))).unwrap(),
    );
    let clock = ManualClock::starting_at(chrono::Utc::now());
    let scheduler = Arc::new(Scheduler::new(replay.clone(), clock.clone()));
    let (app, cx) = open_behind(repo, dirs, scheduler, cx);
    (app, replay, clock, cx)
}

/// Lets `seconds` pass on both the app's timers and the scheduler's clock.
fn wait_both(cx: &mut VisualTestContext, clock: &ManualClock, seconds: u64) {
    clock.advance(Duration::from_secs(seconds));
    wait(cx, seconds);
}

/// Every request that reached GitHub, as `METHOD url`.
fn reached(replay: &ReplayTransport) -> Vec<String> {
    replay
        .requests()
        .iter()
        .map(|request| format!("{} {}", request.method(), request.url()))
        .collect()
}

#[gpui::test]
fn the_rate_limit_holds_requests_back_and_the_app_picks_up_after_the_reset(
    cx: &mut TestAppContext,
) {
    use crate::issues::{open_page, probe, row, widgets};
    let reset = chrono::Utc::now().timestamp() + 600;
    let mention = thread(
        "7",
        "ada/widgets",
        "Issue",
        12,
        "The widget stops spinning",
        "mention",
        30,
    );
    let rows = vec![
        row(12, "The widget stops spinning"),
        row(11, "Document the spin rate"),
    ];
    let unchanged_listing = || {
        json!({
            "request": { "method": "GET", "url": NOTIFICATIONS,
                         "headers": { "if-none-match": "W/\"n1\"" } },
            "response": { "status": 304, "headers": { "x-poll-interval": "60" } }
        })
        .to_string()
    };
    let mut exchanges = vec![
        listing_with("W/\"n1\"", std::slice::from_ref(&mention)),
        subjects(&[open_issue()]),
        // The next poll spends the last request of the hour.
        json!({
            "request": { "method": "GET", "url": NOTIFICATIONS,
                         "headers": { "if-none-match": "W/\"n1\"" } },
            "response": {
                "status": 403,
                "headers": {
                    "x-ratelimit-limit": "5000",
                    "x-ratelimit-remaining": "0",
                    "x-ratelimit-reset": reset.to_string(),
                    "x-ratelimit-resource": "core"
                },
                "body": { "message": "API rate limit exceeded for user ID 1." }
            }
        })
        .to_string(),
        // After the reset.
        probe(),
        open_page(&rows, true),
    ];
    exchanges.extend((0..2).map(|_| unchanged_listing()));
    exchanges.push(exchange(
        "PATCH",
        "https://api.github.com/notifications/threads/7",
        205,
    ));
    let (app, replay, clock, cx) = behind_scheduler(widgets(), &exchanges, cx);

    // 1. The Inbox has the mention.
    keys(cx, "ctrl-6");
    assert_eq!(inbox_rows(cx), ["7"]);
    assert_eq!(inbox_problem(cx), None);

    // 2. A minute later the poll is refused: the budget is spent until the reset. The rows
    //    stay under a "GitHub rate limit reached. Resets at HH:MM." banner, the status bar
    //    says "GitHub limit · resets HH:MM" (fixed: it used to say nothing), and
    //    the app does not mistake it for being offline.
    wait_both(cx, &clock, 61);
    assert!(
        matches!(
            inbox_problem(cx),
            Some(InboxProblem::Scope(ScopeProblem::RateLimited { until }))
                if until.timestamp() == reset
        ),
        "{:?}",
        inbox_problem(cx)
    );
    assert_eq!(inbox_rows(cx), ["7"], "cached rows stay");
    assert_eq!(connectivity(cx), Connectivity::Online);
    assert!(!drawn("offline", cx));
    assert!(drawn("rate-limit", cx), "the status bar's rate-limit note");
    let asked = reached(&replay).len();

    // 3. Shift+I while limited: the write is held back before it is sent, so the row comes
    //    back as unread.
    keys(cx, "shift-i");
    assert_eq!(inbox_rows(cx), ["7"], "rolled back");
    assert_eq!(reached(&replay).len(), asked, "nothing reached GitHub");

    // 4. The Issues screen, never opened before, has nothing cached: its probe is held back
    //    and the body says why ("GitHub rate limit reached. Resets at HH:MM."), with Retry.
    keys(cx, "ctrl-4");
    assert!(drawn("issues-problem", cx));
    assert!(drawn("issues-retry", cx));
    assert_eq!(issue_numbers(&app, cx), Vec::<u64>::new());

    // 5. Retry, and F5 (which refreshes this screen; fixed), ask nothing of GitHub
    //    before the reset: the scheduler holds them back.
    click("issues-retry", cx);
    keys(cx, "f5");
    assert!(drawn("issues-problem", cx));
    assert_eq!(reached(&replay).len(), asked, "nothing reached GitHub");

    // 6. Five quiet minutes: polling waits for the reset instead of trying again.
    wait_both(cx, &clock, 300);
    assert_eq!(reached(&replay).len(), asked, "{:?}", reached(&replay));
    assert!(drawn("issues-problem", cx));

    // 7. The budget refills: the screen asks again on its own and the issues appear.
    wait_both(cx, &clock, 300);
    assert_eq!(issue_numbers(&app, cx), [12, 11]);
    assert!(!drawn("issues-problem", cx));
    assert!(!drawn("rate-limit", cx), "the note goes with the limit");

    // 8. The Inbox's limit is over too.
    keys(cx, "ctrl-6");
    assert_eq!(inbox_problem(cx), None);
    assert_eq!(inbox_rows(cx), ["7"]);

    // 9. Shift+I now goes through.
    keys(cx, "shift-i");
    assert_eq!(inbox_rows(cx), Vec::<String>::new());
    assert!(
        writes(&replay).contains(&"PATCH /notifications/threads/7".to_owned()),
        "{:?}",
        writes(&replay)
    );
}
