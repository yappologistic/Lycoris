//! The Inbox in the running app: keys act on the cursor row or the selection, Done and "Mark
//! all as read" wait for their Undo before telling GitHub, one click opens a row (Ctrl+click
//! on GitHub) and a right click its menu, Enter opens a release on GitHub, desktop
//! notifications go
//! through the test platform (never the real notification service) only while the window is
//! in the background, a fine-grained token gets the classic-token explanation, and the Pull
//! requests segment's searches stop when the Inbox is left.
//!
//! Exchanges are hand-written from docs.github.com "REST API endpoints for notifications"
//! (API version 2026-03-10, read 2026-12-04); repositories, people and titles are fictional.

use gpui::{Entity, Modifiers, SystemNotificationResponse, TestAppContext, VisualTestContext};
use lycoris_app::inbox::{InboxScreen, Segment};
use lycoris_app::{AppState, Screen, Shell};
use lycoris_github::ThreadId;
use lycoris_state::{InboxView, NoticeAction, ThreadKey};
use serde_json::{Value, json};

use crate::operations::{last_toast, press as press_notice};
use crate::pull_request_list::{MINE, search};
use crate::repositories::{TOKEN, open_app, quiet_inbox, sign_in, viewer};
use crate::support::reads_after_writes;

const LISTING: &str = "https://api.github.com/notifications?all=true&is_done=false&per_page=50";

/// A thread on `octo-org/scheduler` updated at 15:`minute` on 2026-12-04.
pub(crate) fn thread(
    id: &str,
    kind: &str,
    number: u64,
    reason: &str,
    unread: bool,
    minute: u32,
) -> Value {
    let url = match kind {
        "PullRequest" => json!(format!(
            "https://api.github.com/repos/octo-org/scheduler/pulls/{number}"
        )),
        "Issue" => json!(format!(
            "https://api.github.com/repos/octo-org/scheduler/issues/{number}"
        )),
        _ => json!(format!(
            "https://api.github.com/repos/octo-org/scheduler/releases/{number}"
        )),
    };
    json!({
        "id": id,
        "repository": { "name": "scheduler", "full_name": "octo-org/scheduler" },
        "subject": {
            "title": format!("Thread {id}"),
            "url": url,
            "latest_comment_url": null,
            "type": kind
        },
        "reason": reason,
        "unread": unread,
        "updated_at": format!("2026-12-04T15:{minute:02}:00Z"),
        "last_read_at": null
    })
}

/// The listing: `threads` with `etag`, asked conditionally on `if_none_match` when given.
pub(crate) fn listing(if_none_match: Option<&str>, etag: &str, threads: &[Value]) -> String {
    let mut request = json!({ "method": "GET", "url": LISTING });
    if let Some(tag) = if_none_match {
        request["headers"] = json!({ "if-none-match": tag });
    }
    json!({
        "request": request,
        "response": {
            "status": 200,
            "headers": { "etag": etag, "x-poll-interval": "60" },
            "body": threads
        }
    })
    .to_string()
}

/// The listing unchanged since `etag`.
fn not_modified(etag: &str) -> String {
    json!({
        "request": {
            "method": "GET",
            "url": LISTING,
            "headers": { "if-none-match": etag }
        },
        "response": { "status": 304, "headers": { "x-poll-interval": "60" } }
    })
    .to_string()
}

fn thread_write(method: &str, id: &str, status: u16) -> String {
    json!({
        "request": {
            "method": method,
            "url": format!("https://api.github.com/notifications/threads/{id}")
        },
        "response": { "status": status }
    })
    .to_string()
}

/// The subject-state query for `subjects` (pull request or issue numbers, with each answer).
pub(crate) fn subjects(answers: &[(u64, Value)]) -> String {
    let mut variables = json!({});
    let mut data = json!({
        "rateLimit": { "cost": 1, "remaining": 4990, "resetAt": "2026-12-04T16:00:00Z" }
    });
    for (index, (number, answer)) in answers.iter().enumerate() {
        variables[format!("owner{index}")] = json!("octo-org");
        variables[format!("name{index}")] = json!("scheduler");
        variables[format!("number{index}")] = json!(number);
        data[format!("subject{index}")] = json!({ "issueOrPullRequest": answer });
    }
    json!({
        "request": {
            "method": "POST",
            "url": "https://api.github.com/graphql",
            "body": { "operationName": "NotificationSubjects", "variables": variables }
        },
        "response": { "status": 200, "body": { "data": data } }
    })
    .to_string()
}

pub(crate) fn open_pull() -> Value {
    json!({ "__typename": "PullRequest", "pullState": "OPEN", "isDraft": false, "reviewDecision": null })
}

pub(crate) fn open_issue() -> Value {
    json!({ "__typename": "Issue", "issueState": "OPEN", "stateReason": null })
}

pub(crate) fn key(id: &str) -> ThreadKey {
    ThreadKey {
        host: "github.com".to_owned(),
        id: ThreadId::new(id),
    }
}

fn shell(cx: &mut VisualTestContext) -> Entity<Shell> {
    cx.update(|_, cx| AppState::global(cx).shell())
        .expect("the main window's shell")
}

fn inbox_screen(cx: &mut VisualTestContext) -> Entity<InboxScreen> {
    let shell = shell(cx);
    shell
        .read_with(cx, |shell, _| shell.screen_view(Screen::Inbox))
        .expect("the Inbox was visited")
        .downcast::<InboxScreen>()
        .unwrap()
}

fn shown(cx: &mut VisualTestContext) -> Vec<String> {
    let screen = inbox_screen(cx);
    screen.read_with(cx, |screen, cx| {
        screen
            .shown_keys(cx)
            .into_iter()
            .map(|key| key.id.to_string())
            .collect()
    })
}

fn unread(id: &str, cx: &mut VisualTestContext) -> bool {
    let inbox = cx.update(|_, cx| lycoris_app::inbox::model(cx)).unwrap();
    inbox.read_with(cx, |inbox, _| {
        inbox
            .thread(&key(id))
            .is_some_and(|thread| thread.thread.unread)
    })
}

fn drawn(selector: &'static str, cx: &mut VisualTestContext) -> bool {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    cx.debug_bounds(selector).is_some()
}

fn click(selector: &'static str, cx: &mut VisualTestContext) {
    assert!(drawn(selector, cx), "`{selector}` is drawn");
    if let Some(bounds) = cx.debug_bounds(selector) {
        cx.simulate_click(bounds.center(), Modifiers::none());
        cx.run_until_parked();
    }
}

fn sent(transport: &lycoris_github::ReplayTransport) -> Vec<String> {
    transport
        .requests()
        .iter()
        .filter(|request| request.method().as_str() != "GET")
        .map(|request| format!("{} {}", request.method(), request.url().path()))
        .filter(|request| !request.ends_with("/graphql"))
        .collect()
}

fn advance(cx: &mut VisualTestContext, seconds: u64) {
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(seconds));
    cx.run_until_parked();
}

/// `GET /user/repos`: the account has no repositories. An app opened on no repository shows
/// the first-run screen, whose step 3 lists the signed-in account's repositories the first
/// time it is drawn (`screens/first_run.rs`), so every test that signs in there is asked it.
pub(crate) fn no_repositories() -> String {
    json!({
        "request": {
            "method": "GET",
            "url": "https://api.github.com/user/repos?per_page=100&sort=pushed"
        },
        "response": { "status": 200, "body": [] }
    })
    .to_string()
}

/// The app over `exchanges` plus [`no_repositories`] (every Inbox test signs in on the
/// first-run screen), its window active as a launched app's is (the test platform opens
/// windows inactive, and an inactive window sends no focus events).
fn open_inbox_app<'a>(
    exchanges: &[String],
    cx: &'a mut TestAppContext,
) -> (
    Entity<Shell>,
    std::sync::Arc<lycoris_github::ReplayTransport>,
    &'a mut VisualTestContext,
) {
    let mut exchanges = exchanges.to_vec();
    exchanges.push(no_repositories());
    let (_app, transport, cx) = open_app(None, &exchanges, None, cx);
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    let shell = shell(cx);
    (shell, transport, cx)
}

#[gpui::test]
fn keys_act_on_the_selection_and_done_waits_for_undo(cx: &mut TestAppContext) {
    let review = thread("41", "PullRequest", 418, "review_requested", true, 20);
    let mention = thread("42", "Issue", 77, "mention", true, 10);
    let release = thread("43", "Release", 12, "subscribed", false, 0);
    let exchanges = vec![
        viewer(),
        listing(None, "W/\"e1\"", &[review, mention, release]),
        subjects(&[(418, open_pull()), (77, open_issue())]),
        thread_write("PATCH", "41", 205),
        thread_write("PATCH", "42", 205),
        thread_write("DELETE", "41", 204),
        // After the writes the listing is asked again; it has not changed. The two marks,
        // confirmed close together, share one read or have one each, the Done has its own.
        not_modified("W/\"e1\""),
        not_modified("W/\"e1\""),
        not_modified("W/\"e1\""),
    ];
    let (_shell, transport, cx) = open_inbox_app(&exchanges, cx);
    sign_in(cx);
    cx.simulate_keystrokes("ctrl-6");
    cx.run_until_parked();
    assert_eq!(
        shell(cx).read_with(cx, |shell, _| shell.screen()),
        Screen::Inbox
    );
    assert_eq!(shown(cx), ["41", "42"], "Unread is the first view");
    assert_eq!(
        cx.update(|_, cx| Screen::Inbox.sidebar_badge(cx))
            .map(|badge| badge.count),
        Some(2)
    );
    assert!(drawn("inbox-unread-0", cx), "unread rows carry the dot");

    // X picks the cursor row, Shift+↓ extends to the next; Shift+I marks both read.
    cx.simulate_keystrokes("x shift-down");
    let screen = inbox_screen(cx);
    assert_eq!(
        screen.read_with(cx, InboxScreen::selected),
        [key("41"), key("42")]
    );
    cx.simulate_keystrokes("shift-i");
    assert!(!unread("41", cx) && !unread("42", cx), "read at once");
    cx.run_until_parked();
    assert_eq!(
        sent(&transport),
        [
            "PATCH /notifications/threads/41",
            "PATCH /notifications/threads/42"
        ]
    );
    assert!(drawn("inbox-no-unread", cx));

    click("inbox-view-all", cx);
    assert_eq!(
        screen.read_with(cx, |screen, _| screen.filter().view),
        InboxView::All
    );
    assert_eq!(shown(cx), ["41", "42", "43"]);

    // E hides the row at once; GitHub hears of it only when Undo's time is up.
    cx.simulate_keystrokes("e");
    assert_eq!(shown(cx), ["42", "43"]);
    assert!(drawn("toast", cx), "the done toast offers Undo");
    advance(cx, 7);
    assert!(!sent(&transport).contains(&"DELETE /notifications/threads/41".to_owned()));
    advance(cx, 1);
    assert!(sent(&transport).contains(&"DELETE /notifications/threads/41".to_owned()));
    assert_eq!(shown(cx), ["42", "43"]);

    // A release opens on GitHub.
    cx.simulate_keystrokes("down enter");
    cx.run_until_parked();
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://github.com/octo-org/scheduler/releases")
    );
    // Every notifications request was expected (other features may ask for more).
    let unexpected: Vec<String> = transport
        .unmatched()
        .into_iter()
        .filter(|line| line.contains("/notifications") || line.contains("/graphql"))
        .collect();
    assert!(unexpected.is_empty(), "{unexpected:?}");
    // The listing was read after the last mark and after the Done.
    let reads: Vec<usize> = reads_after_writes(&transport, "/notifications")
        .into_iter()
        .map(|(_, reads)| reads)
        .collect();
    assert!(
        matches!(reads[..], [0, 1 | 2, 1] | [1, 1, 1]),
        "reads after PATCH 41, PATCH 42 and DELETE 41: {reads:?}"
    );
    let left = transport.unused();
    assert!(
        left.iter().all(|line| *line == format!("GET {LISTING}")),
        "{left:?}"
    );
    transport.allow_unused("the two marks may share one read, checked above");
}

#[gpui::test]
fn desktop_notifications_wait_for_the_background_and_reveal_the_thread(cx: &mut TestAppContext) {
    let first = thread("51", "PullRequest", 418, "review_requested", true, 20);
    let mention = thread("52", "PullRequest", 420, "mention", true, 30);
    let review = thread("53", "Issue", 78, "review_requested", true, 40);
    let exchanges = vec![
        viewer(),
        listing(None, "W/\"e1\"", std::slice::from_ref(&first)),
        listing(
            Some("W/\"e1\""),
            "W/\"e2\"",
            &[mention.clone(), first.clone()],
        ),
        subjects(&[(420, open_pull())]),
        listing(Some("W/\"e2\""), "W/\"e3\"", &[review, mention, first]),
        subjects(&[(78, open_issue())]),
        subjects(&[(418, open_pull())]),
    ];
    let (_shell, _transport, cx) = open_inbox_app(&exchanges, cx);
    sign_in(cx);
    assert!(
        cx.shown_system_notifications().is_empty(),
        "the first listing is a baseline"
    );

    // The window has focus: the mention arrives silently.
    advance(cx, 60);
    let shown = cx.shown_system_notifications();
    assert!(shown.is_empty(), "{shown:?}");

    cx.deactivate_window();
    advance(cx, 60);
    let shown = cx.shown_system_notifications();
    let [notification] = shown.as_slice() else {
        panic!("one notification, got {shown:?}");
    };
    assert_eq!(notification.title, "Review requested: Thread 53");
    assert_eq!(notification.body, "octo-org/scheduler #78");

    cx.simulate_system_notification_response(SystemNotificationResponse {
        tag: notification.tag.clone(),
        action_id: None,
    });
    cx.run_until_parked();
    assert_eq!(
        shell(cx).read_with(cx, |shell, _| shell.screen()),
        Screen::Inbox
    );
    let screen = inbox_screen(cx);
    assert_eq!(
        screen.read_with(cx, |screen, _| screen.cursor().cloned()),
        Some(key("53"))
    );
}

#[gpui::test]
fn a_fine_grained_token_explains_the_classic_token(cx: &mut TestAppContext) {
    let fine_grained = json!({
        "request": {
            "method": "GET",
            "url": "https://api.github.com/user",
            "headers": { "authorization": format!("Bearer {TOKEN}") }
        },
        "response": {
            "status": 200,
            "body": { "login": "ada", "id": 1, "name": null, "avatar_url": "https://avatars.example.com/u/1" }
        }
    })
    .to_string();
    let (_shell, transport, cx) = open_inbox_app(&[fine_grained], cx);
    sign_in(cx);
    cx.simulate_keystrokes("ctrl-6");
    cx.run_until_parked();
    assert!(drawn("inbox-classic-token", cx));
    assert!(drawn("inbox-sign-in", cx));
    let notifications: Vec<String> = transport
        .requests()
        .iter()
        .map(|request| request.url().path().to_owned())
        .filter(|path| path.starts_with("/notifications"))
        .collect();
    assert_eq!(
        notifications,
        [] as [String; 0],
        "no notification request is sent"
    );
}

/// The dashboard's "Needs your review" search.
const REVIEW_REQUESTED: &str =
    "is:pr is:open review-requested:@me archived:false sort:updated-desc";
/// The dashboard's "Assigned to you" search.
const ASSIGNED: &str = "is:pr is:open assignee:@me archived:false sort:updated-desc";
/// The dashboard's "Mentioned" search.
const MENTIONED: &str = "is:pr is:open mentions:@me archived:false sort:updated-desc";

/// The `POST /graphql` requests so far: with no pull requests or issues listed, only the
/// dashboard's searches.
fn searches(transport: &lycoris_github::ReplayTransport) -> usize {
    transport
        .requests()
        .iter()
        .filter(|request| request.url().path() == "/graphql")
        .count()
}

#[gpui::test]
fn leaving_the_inbox_stops_the_dashboards_searches(cx: &mut TestAppContext) {
    // A quiet inbox polls again only in a day, so the only polls in these fifteen minutes are
    // the dashboard's: its four searches when shown and once more five minutes later.
    let mut exchanges = vec![viewer(), quiet_inbox()];
    for _ in 0..2 {
        exchanges.extend(
            [REVIEW_REQUESTED, MINE, ASSIGNED, MENTIONED].map(|query| search(query, Vec::new())),
        );
    }
    let (_shell, transport, cx) = open_inbox_app(&exchanges, cx);
    sign_in(cx);
    cx.simulate_keystrokes("ctrl-6");
    cx.run_until_parked();
    let screen = inbox_screen(cx);
    cx.update(|window, cx| {
        screen.update(cx, |screen, cx| {
            screen.set_segment(Segment::PullRequests, window, cx);
        });
    });
    assert!(drawn("pr-dashboard", cx));
    let first = searches(&transport);
    assert!(first > 0, "showing the dashboard searches");

    // While shown, the searches poll every five minutes.
    advance(cx, 301);
    let polled = searches(&transport);
    assert!(polled > first, "the dashboard polls while shown");

    let shell = shell(cx);
    cx.update(|window, cx| {
        shell.update(cx, |shell, cx| shell.navigate(Screen::Settings, window, cx));
    });
    cx.run_until_parked();
    advance(cx, 601);
    assert_eq!(searches(&transport), polled, "no searches off the Inbox");
}

/// A long inbox builds only the rows in view: the first row, not the
/// last; moving the cursor to the end scrolls the last row in.
#[gpui::test]
fn a_long_inbox_draws_only_the_rows_in_view(cx: &mut TestAppContext) {
    let threads: Vec<Value> = (0..150u32)
        .map(|index| {
            let id = (1000 + index).to_string();
            thread(
                &id,
                "Release",
                u64::from(index),
                "subscribed",
                true,
                59 - index % 60,
            )
        })
        .collect();
    let exchanges = vec![viewer(), listing(None, "W/\"e1\"", &threads)];
    let (_shell, _transport, cx) = open_inbox_app(&exchanges, cx);
    sign_in(cx);
    cx.simulate_keystrokes("ctrl-6");
    cx.run_until_parked();
    assert_eq!(shown(cx).len(), 150);
    assert!(drawn("inbox-row-0", cx));
    assert!(
        !drawn("inbox-row-149", cx),
        "rows far below the view are not built"
    );

    cx.simulate_keystrokes(&"down ".repeat(149));
    cx.run_until_parked();
    assert!(
        drawn("inbox-row-149", cx),
        "the cursor's row is scrolled into view"
    );
    assert!(!drawn("inbox-row-0", cx));
}

/// The filter column heads its reasons with "Reasons" only when there are reasons: an empty
/// inbox shows its views and no heading over nothing.
#[gpui::test]
fn the_reasons_heading_shows_only_over_reasons(cx: &mut TestAppContext) {
    let exchanges = vec![viewer(), listing(None, "W/\"e1\"", &[])];
    let (_shell, _transport, cx) = open_inbox_app(&exchanges, cx);
    sign_in(cx);
    cx.simulate_keystrokes("ctrl-6");
    cx.run_until_parked();
    assert_eq!(shown(cx), Vec::<String>::new());
    assert!(drawn("inbox-view-unread", cx), "the views are listed");
    assert!(!drawn("inbox-reasons-header", cx));
}

#[gpui::test]
fn a_reason_is_listed_under_its_heading(cx: &mut TestAppContext) {
    let mention = thread("42", "Issue", 77, "mention", true, 10);
    let exchanges = vec![
        viewer(),
        listing(None, "W/\"e1\"", &[mention]),
        subjects(&[(77, open_issue())]),
    ];
    let (_shell, _transport, cx) = open_inbox_app(&exchanges, cx);
    sign_in(cx);
    cx.simulate_keystrokes("ctrl-6");
    cx.run_until_parked();
    assert_eq!(shown(cx), ["42"]);
    assert!(drawn("inbox-reasons-header", cx));
}

/// `PUT /notifications` ("Mark all as read"), answered 205.
fn mark_all() -> String {
    json!({
        "request": { "method": "PUT", "url": "https://api.github.com/notifications" },
        "response": { "status": 205 }
    })
    .to_string()
}

/// The bodies of the "Mark all as read" requests sent so far.
fn mark_all_bodies(transport: &lycoris_github::ReplayTransport) -> Vec<Value> {
    transport
        .requests()
        .iter()
        .filter(|request| request.method().as_str() == "PUT")
        .filter(|request| request.url().path() == "/notifications")
        .map(|request| serde_json::from_slice(request.body_bytes()).unwrap_or(Value::Null))
        .collect()
}

/// Presses the Undo of the toast showing.
fn undo(cx: &mut VisualTestContext) {
    let toast = last_toast(cx).expect("a toast shows");
    let undo = toast
        .actions
        .iter()
        .find(|action| matches!(action, NoticeAction::Custom(name) if name.as_ref() == "Undo"))
        .expect("the toast offers Undo")
        .clone();
    press_notice(&toast, &undo, cx);
    cx.run_until_parked();
}

fn cursor(cx: &mut VisualTestContext) -> Option<String> {
    let screen = inbox_screen(cx);
    screen.read_with(cx, |screen, _| {
        screen.cursor().map(|key| key.id.to_string())
    })
}

fn right_click(selector: &'static str, cx: &mut VisualTestContext) {
    assert!(drawn(selector, cx), "`{selector}` is drawn");
    if let Some(bounds) = cx.debug_bounds(selector) {
        cx.simulate_mouse_down(bounds.center(), gpui::MouseButton::Right, Modifiers::none());
        cx.simulate_mouse_up(bounds.center(), gpui::MouseButton::Right, Modifiers::none());
        cx.run_until_parked();
    }
}

/// GitHub cannot mark a thread unread again, so "Mark all as read" is held like Done:
/// the rows read at once, Undo takes it back with nothing ever sent, and the one
/// request goes out only when the toast's time is up.
#[gpui::test]
fn mark_all_as_read_waits_for_undo_and_undo_sends_nothing(cx: &mut TestAppContext) {
    struct ResetClock;
    impl Drop for ResetClock {
        fn drop(&mut self) {
            lycoris_state::wall_clock::pin(None);
        }
    }
    let _reset = ResetClock;
    let listed_at = chrono::DateTime::parse_from_rfc3339("2026-12-04T15:20:00Z")
        .unwrap()
        .to_utc();
    let send_at = listed_at + chrono::TimeDelta::seconds(90);
    lycoris_state::wall_clock::pin(Some(listed_at));

    let first = thread("61", "Release", 1, "subscribed", true, 20);
    let second = thread("62", "Release", 2, "subscribed", true, 10);
    let exchanges = vec![
        viewer(),
        listing(None, "W/\"e1\"", &[first, second]),
        mark_all(),
        // After the write the listing is asked again; it has not changed.
        not_modified("W/\"e1\""),
    ];
    let (_shell, transport, cx) = open_inbox_app(&exchanges, cx);
    sign_in(cx);
    cx.simulate_keystrokes("ctrl-6");
    cx.run_until_parked();
    assert_eq!(shown(cx), ["61", "62"]);

    click("inbox-mark-all-read", cx);
    assert!(!unread("61", cx) && !unread("62", cx), "read at once");
    assert_eq!(shown(cx), Vec::<String>::new(), "Unread is empty");
    assert_eq!(
        last_toast(cx).map(|toast| toast.title.to_string()),
        Some("Marked 2 as read".to_owned())
    );
    advance(cx, 3);
    undo(cx);
    assert!(unread("61", cx) && unread("62", cx), "Undo: unread again");
    assert_eq!(shown(cx), ["61", "62"]);
    // Well past the toast's time: an undone "Mark all as read" never reaches GitHub.
    advance(cx, 20);
    assert_eq!(sent(&transport), Vec::<String>::new());

    click("inbox-mark-all-read", cx);
    advance(cx, 7);
    assert_eq!(
        sent(&transport),
        Vec::<String>::new(),
        "nothing is sent while Undo can still be pressed"
    );
    // Move the wall clock forward before sending: `last_read_at` must stay the listing time.
    lycoris_state::wall_clock::pin(Some(send_at));
    advance(cx, 1);
    assert_eq!(sent(&transport), ["PUT /notifications"]);
    let bodies = mark_all_bodies(&transport);
    let [body] = bodies.as_slice() else {
        panic!("one request, got {bodies:?}");
    };
    assert_eq!(body["read"], json!(true));
    assert_eq!(
        body["last_read_at"],
        json!("2026-12-04T15:20:00Z"),
        "must send the listing's timestamp, not the later send clock: {body}"
    );
    assert!(!unread("61", cx) && !unread("62", cx));
    let unexpected: Vec<String> = transport
        .unmatched()
        .into_iter()
        .filter(|line| line.contains("/notifications"))
        .collect();
    assert!(unexpected.is_empty(), "{unexpected:?}");
}

/// One click opens a row, as in the pull request and issue lists; the arrows move
/// the cursor without opening, and a row's button acts without opening the row under it.
#[gpui::test]
fn one_click_opens_the_thread(cx: &mut TestAppContext) {
    let first = thread("71", "Release", 12, "subscribed", true, 20);
    let second = thread("72", "Release", 13, "subscribed", true, 10);
    let exchanges = vec![
        viewer(),
        listing(None, "W/\"e1\"", &[first, second]),
        thread_write("PATCH", "71", 205),
        not_modified("W/\"e1\""),
    ];
    let (_shell, transport, cx) = open_inbox_app(&exchanges, cx);
    sign_in(cx);
    cx.simulate_keystrokes("ctrl-6");
    cx.run_until_parked();
    assert_eq!(shown(cx), ["71", "72"]);

    cx.simulate_keystrokes("down");
    cx.run_until_parked();
    assert_eq!(cursor(cx).as_deref(), Some("72"), "the arrows move");
    assert_eq!(cx.opened_url(), None, "and open nothing");
    assert_eq!(sent(&transport), Vec::<String>::new());

    click("inbox-row-0", cx);
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://github.com/octo-org/scheduler/releases"),
        "one click opens the thread"
    );
    assert_eq!(
        sent(&transport),
        ["PATCH /notifications/threads/71"],
        "opening marks it read"
    );

    // #72 is the only unread row now. Its Save button saves it and does not open it.
    assert_eq!(shown(cx), ["72"]);
    click("inbox-row-0-save", cx);
    let saved = cx
        .update(|_, cx| lycoris_app::inbox::model(cx))
        .unwrap()
        .read_with(cx, |inbox, _| {
            inbox
                .thread(&key("72"))
                .is_some_and(|thread| thread.saved_at.is_some())
        });
    assert!(saved, "the button acted");
    assert!(unread("72", cx), "the row under the button was not opened");
    assert_eq!(sent(&transport), ["PATCH /notifications/threads/71"]);
}

/// Ctrl+click opens the thread's page on GitHub and leaves the inbox as it was:
/// still on the list, the thread still unread, nothing sent.
#[gpui::test]
fn ctrl_click_opens_a_row_on_github_and_stays_on_the_list(cx: &mut TestAppContext) {
    let mention = thread("81", "Issue", 77, "mention", true, 10);
    let exchanges = vec![
        viewer(),
        listing(None, "W/\"e1\"", &[mention]),
        subjects(&[(77, open_issue())]),
    ];
    let (_shell, transport, cx) = open_inbox_app(&exchanges, cx);
    sign_in(cx);
    cx.simulate_keystrokes("ctrl-6");
    cx.run_until_parked();
    assert!(drawn("inbox-row-0", cx));
    let row = cx.debug_bounds("inbox-row-0").expect("the row is drawn");
    let ctrl = cx.update(|_, cx| Modifiers::secondary_key(cx));
    cx.simulate_click(row.center(), ctrl);
    cx.run_until_parked();
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://github.com/octo-org/scheduler/issues/77")
    );
    assert_eq!(
        shell(cx).read_with(cx, |shell, _| shell.screen()),
        Screen::Inbox,
        "the list stays"
    );
    assert!(unread("81", cx), "the thread was not opened here");
    assert_eq!(sent(&transport), Vec::<String>::new());
}

/// The row menu shows Ctrl+Shift+G beside "Open on GitHub", as the pull request
/// list's menu does.
#[gpui::test]
fn a_rows_menu_shows_the_key_of_open_on_github(cx: &mut TestAppContext) {
    let first = thread("91", "Release", 12, "subscribed", true, 20);
    let exchanges = vec![viewer(), listing(None, "W/\"e1\"", &[first])];
    let (_shell, _transport, cx) = open_inbox_app(&exchanges, cx);
    sign_in(cx);
    cx.simulate_keystrokes("ctrl-6");
    cx.run_until_parked();
    cx.simulate_keystrokes("shift-f10");
    cx.run_until_parked();
    let menu = inbox_screen(cx)
        .read_with(cx, |screen, _| screen.row_menu().cloned())
        .expect("the row menu is open");
    assert_eq!(
        crate::pull_request_list::menu_shortcut(&menu, "Open on GitHub", cx).as_deref(),
        Some("Ctrl+Shift+G")
    );
}

/// A right click opens the row's menu: "Copy link" copies the thread's page,
/// which had no path before. Shift+F10 opens the same menu for the cursor row, and its
/// Done is the held Done the E key runs.
#[gpui::test]
fn a_rows_menu_copies_its_link_and_marks_it_done(cx: &mut TestAppContext) {
    let first = thread("91", "Release", 12, "subscribed", true, 20);
    let second = thread("92", "Release", 13, "subscribed", true, 10);
    let exchanges = vec![
        viewer(),
        listing(None, "W/\"e1\"", &[first, second]),
        thread_write("DELETE", "92", 204),
        not_modified("W/\"e1\""),
    ];
    let (_shell, transport, cx) = open_inbox_app(&exchanges, cx);
    sign_in(cx);
    cx.simulate_keystrokes("ctrl-6");
    cx.run_until_parked();
    assert_eq!(cursor(cx).as_deref(), Some("91"));

    right_click("inbox-row-1", cx);
    assert_eq!(cursor(cx).as_deref(), Some("92"), "the menu's row");
    // Type-ahead: "cop" is "Copy link".
    cx.simulate_keystrokes("c o p enter");
    cx.run_until_parked();
    assert_eq!(
        cx.read_from_clipboard()
            .and_then(|item| item.text())
            .as_deref(),
        Some("https://github.com/octo-org/scheduler/releases")
    );
    assert_eq!(cx.opened_url(), None, "copying opens nothing");

    cx.simulate_keystrokes("shift-f10");
    cx.run_until_parked();
    // "d" is Done.
    cx.simulate_keystrokes("d enter");
    cx.run_until_parked();
    assert_eq!(shown(cx), ["91"], "the menu's Done hides the row");
    assert_eq!(sent(&transport), Vec::<String>::new(), "and waits for Undo");
    advance(cx, 8);
    assert_eq!(sent(&transport), ["DELETE /notifications/threads/92"]);
}

/// A row's menu belongs to the thread it was opened on. When that thread leaves the listing
/// while the menu is open (done on github.com, seen by the next poll), the cursor moves to
/// the row that took its place; the menu closes with its thread rather than run its entries
/// on that other row.
#[gpui::test]
fn a_rows_menu_closes_when_its_thread_leaves_the_listing(cx: &mut TestAppContext) {
    let first = thread("91", "Release", 12, "subscribed", true, 20);
    let second = thread("92", "Release", 13, "subscribed", true, 10);
    let third = thread("93", "Release", 14, "subscribed", true, 5);
    let exchanges = vec![
        viewer(),
        listing(None, "W/\"e1\"", &[first.clone(), second, third.clone()]),
        // Thread 92 was marked done elsewhere: the next poll no longer lists it.
        listing(Some("W/\"e1\""), "W/\"e2\"", &[first, third]),
    ];
    let (_shell, transport, cx) = open_inbox_app(&exchanges, cx);
    sign_in(cx);
    cx.simulate_keystrokes("ctrl-6");
    cx.run_until_parked();
    assert_eq!(shown(cx), ["91", "92", "93"]);

    right_click("inbox-row-1", cx);
    assert_eq!(cursor(cx).as_deref(), Some("92"), "the menu's row");
    let menu_open = |cx: &mut VisualTestContext| {
        let screen = inbox_screen(cx);
        screen.read_with(cx, |screen, _| screen.row_menu().is_some())
    };
    assert!(menu_open(cx));

    advance(cx, 60);
    assert_eq!(
        shown(cx),
        ["91", "93"],
        "the poll dropped the menu's thread"
    );
    assert!(!menu_open(cx), "the menu went with its thread");
    assert_eq!(
        cursor(cx).as_deref(),
        Some("93"),
        "the row that took its place"
    );
    assert_eq!(
        sent(&transport),
        Vec::<String>::new(),
        "nothing was written"
    );
}

/// The next row moves up to where the first one was; it stays.
#[gpui::test]
fn a_double_click_on_done_takes_one_thread(cx: &mut TestAppContext) {
    let first = thread("91", "Release", 12, "subscribed", true, 20);
    let second = thread("92", "Release", 13, "subscribed", true, 10);
    let exchanges = vec![
        viewer(),
        listing(None, "W/\"e1\"", &[first, second]),
        thread_write("DELETE", "91", 204),
        not_modified("W/\"e1\""),
    ];
    let (_shell, transport, cx) = open_inbox_app(&exchanges, cx);
    sign_in(cx);
    cx.simulate_keystrokes("ctrl-6");
    cx.run_until_parked();

    crate::support::double_click("inbox-row-0-done", cx);
    assert_eq!(shown(cx), ["92"]);
    advance(cx, 8);
    assert_eq!(sent(&transport), ["DELETE /notifications/threads/91"]);
}
