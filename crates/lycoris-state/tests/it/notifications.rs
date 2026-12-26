//! The notifications inbox over the replay transport: the first listing is a baseline, later
//! activity is announced with its subject state, writes show at once and roll back when
//! GitHub refuses, a held "done" waits for its Undo, and a fine-grained token never polls.
//!
//! Exchanges are hand-written from docs.github.com "REST API endpoints for notifications"
//! (API version 2026-03-10, read 2026-12-04): `GET /notifications` with `X-Poll-Interval`,
//! `PATCH` and `DELETE /notifications/threads/{thread_id}`. Repositories, people and titles
//! are fictional.

use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use gpui::{AppContext as _, Entity, TestAppContext};
use lycoris_github::{
    Host, ReplayTransport, Request, Response, Secret, SubjectState, ThreadId, Transport,
    TransportError,
};
use lycoris_state::{
    GitHubContext, Inbox, InboxEvent, InboxProblem, Session, ThreadKey, WindowActivity,
};
use lycoris_store::{CacheDb, DataDb, MemoryStore};
use parking_lot::Mutex;
use serde_json::{Value, json};

use crate::support::{FakeGh, advance, record_events, replay, session, temp_paths};

const TOKEN: &str = "ghp_FAKEinboxtoken";
const LISTING: &str = "https://api.github.com/notifications?all=true&is_done=false&per_page=50";

/// One thread as the listing returns it, on `octo-org/scheduler`.
fn thread(id: &str, kind: &str, number: u64, reason: &str, unread: bool, at: &str) -> Value {
    let path = if kind == "PullRequest" {
        "pulls"
    } else {
        "issues"
    };
    json!({
        "id": id,
        "repository": { "name": "scheduler", "full_name": "octo-org/scheduler" },
        "subject": {
            "title": format!("Thread {id}"),
            "url": format!("https://api.github.com/repos/octo-org/scheduler/{path}/{number}"),
            "latest_comment_url": null,
            "type": kind
        },
        "reason": reason,
        "unread": unread,
        "updated_at": at,
        "last_read_at": null,
        "url": format!("https://api.github.com/notifications/threads/{id}")
    })
}

/// A listing answered with `threads` and `etag`, asked with `if_none_match` when given.
fn listing(if_none_match: Option<&str>, etag: &str, threads: &[Value]) -> Value {
    let mut request = json!({ "method": "GET", "url": LISTING });
    if let Some(tag) = if_none_match {
        request["headers"] = json!({ "if-none-match": tag });
    }
    json!({
        "request": request,
        "response": {
            "status": 200,
            "headers": {
                "etag": etag,
                "last-modified": "Fri, 04 Dec 2026 15:20:36 GMT",
                "x-poll-interval": "60"
            },
            "body": threads
        }
    })
}

/// A thread write answered with `status`.
fn thread_write(method: &str, id: &str, status: u16) -> Value {
    let mut response = json!({ "status": status });
    if status >= 400 {
        response["body"] = json!({ "message": "Forbidden" });
    }
    json!({
        "request": {
            "method": method,
            "url": format!("https://api.github.com/notifications/threads/{id}")
        },
        "response": response
    })
}

/// `GET /user` for a token: classic (`scopes` listed) or fine-grained (no scopes header).
fn viewer(scopes: Option<&str>) -> Value {
    let mut response = json!({
        "status": 200,
        "body": {
            "login": "octocat",
            "id": 1,
            "name": null,
            "avatar_url": "https://avatars.githubusercontent.com/u/1?v=4"
        }
    });
    if let Some(scopes) = scopes {
        response["headers"] = json!({ "x-oauth-scopes": scopes });
    }
    json!({
        "request": {
            "method": "GET",
            "url": "https://api.github.com/user",
            "headers": { "authorization": format!("Bearer {TOKEN}") }
        },
        "response": response
    })
}

/// The replay transport behind a plug: unplugged, every request fails to connect. Counts
/// every request sent, answered or not (the replay records only those that reach it), and
/// stalls after [`Cable::MAX_SENT`] so a request loop parks the test instead of spinning.
#[derive(Clone)]
struct Cable {
    replay: Arc<ReplayTransport>,
    plugged: Arc<Mutex<bool>>,
    sent: Arc<Mutex<Vec<String>>>,
}

impl Cable {
    const MAX_SENT: usize = 200;

    /// Requests sent so far whose `METHOD path` is `route`.
    fn sent(&self, route: &str) -> usize {
        self.sent
            .lock()
            .iter()
            .filter(|sent| *sent == route)
            .count()
    }
}

impl Transport for Cable {
    fn send(&self, request: Request) -> BoxFuture<'static, Result<Response, TransportError>> {
        let mut sent = self.sent.lock();
        sent.push(format!("{} {}", request.method(), request.url().path()));
        if sent.len() > Cable::MAX_SENT {
            return Box::pin(futures::future::pending());
        }
        if *self.plugged.lock() {
            self.replay.send(request)
        } else {
            Box::pin(async { Err(TransportError::Connect("network is unreachable".into())) })
        }
    }
}

struct Fixture {
    inbox: Entity<Inbox>,
    transport: Arc<ReplayTransport>,
    cable: Cable,
    session: Entity<Session>,
    activity: Entity<WindowActivity>,
    context: GitHubContext,
    data: Arc<DataDb>,
    _root: tempfile::TempDir,
}

/// A session signed in to github.com (the profile answered by `viewer`), then an inbox over
/// a fresh cache whose requests are answered by `exchanges`.
fn fixture(cx: &mut TestAppContext, viewer: Value, exchanges: Vec<Value>) -> Fixture {
    let mut all = vec![viewer];
    all.extend(exchanges);
    let transport = replay(Value::Array(all));
    let cable = Cable {
        replay: transport.clone(),
        plugged: Arc::new(Mutex::new(true)),
        sent: Arc::new(Mutex::new(Vec::new())),
    };
    let (_, session) = session(
        cx,
        Arc::new(MemoryStore::new()),
        Arc::new(cable.clone()),
        Arc::new(FakeGh::default()),
    );
    let task = session.update(cx, |session, cx| {
        session.sign_in_with_token(
            Host::new("github.com").unwrap(),
            Secret::new(TOKEN.to_owned()),
            cx,
        )
    });
    cx.run_until_parked();
    cx.foreground_executor().block_test(task).unwrap();
    let (root, paths) = temp_paths();
    let cache = Arc::new(CacheDb::open(&paths).unwrap());
    let data = Arc::new(DataDb::open(&paths).unwrap());
    let activity = cx.new(|_| WindowActivity::new());
    let context = cx.update(|cx| GitHubContext {
        session: session.clone(),
        cache,
        writes: cx.new(|_| lycoris_state::GitHubWrites::new(session.clone(), data.clone())),
        activity: activity.clone(),
        capabilities: cx.new(|_| lycoris_state::Capabilities::new()),
    });
    let inbox = cx.new(|cx| Inbox::new(context.clone(), data.clone(), cx));
    cx.run_until_parked();
    Fixture {
        inbox,
        transport,
        cable,
        session,
        activity,
        context,
        data,
        _root: root,
    }
}

fn key(id: &str) -> ThreadKey {
    ThreadKey {
        host: "github.com".to_owned(),
        id: ThreadId::new(id),
    }
}

fn ids(inbox: &Entity<Inbox>, cx: &mut TestAppContext) -> Vec<String> {
    inbox.read_with(cx, |inbox, _| {
        inbox
            .threads()
            .iter()
            .map(|thread| thread.thread.id.to_string())
            .collect()
    })
}

fn unread(inbox: &Entity<Inbox>, id: &str, cx: &mut TestAppContext) -> bool {
    inbox.read_with(cx, |inbox, _| {
        inbox
            .thread(&key(id))
            .is_some_and(|thread| thread.thread.unread)
    })
}

fn requests(transport: &ReplayTransport) -> Vec<String> {
    transport
        .requests()
        .iter()
        .map(|request| format!("{} {}", request.method(), request.url().path()))
        .collect()
}

#[gpui::test]
fn new_activity_is_announced_after_the_first_listing(cx: &mut TestAppContext) {
    let review = thread(
        "31",
        "PullRequest",
        418,
        "review_requested",
        true,
        "2026-12-04T15:10:00Z",
    );
    let comment = thread("32", "Issue", 77, "comment", false, "2026-12-04T15:00:00Z");
    let mention = thread(
        "33",
        "PullRequest",
        420,
        "mention",
        true,
        "2026-12-04T15:20:00Z",
    );
    let subjects = json!({
        "request": {
            "method": "POST",
            "url": "https://api.github.com/graphql",
            "body": {
                "operationName": "NotificationSubjects",
                "variables": { "owner0": "octo-org", "name0": "scheduler", "number0": 420 }
            }
        },
        "response": {
            "status": 200,
            "body": { "data": {
                "rateLimit": { "cost": 1, "remaining": 4990, "resetAt": "2026-12-04T16:00:00Z" },
                "subject0": { "issueOrPullRequest": {
                    "__typename": "PullRequest",
                    "pullState": "OPEN",
                    "isDraft": false,
                    "reviewDecision": null
                } }
            } }
        }
    });
    let fixture = fixture(
        cx,
        viewer(Some("notifications, repo")),
        vec![
            listing(None, "W/\"e1\"", &[review.clone(), comment.clone()]),
            listing(Some("W/\"e1\""), "W/\"e2\"", &[mention, review, comment]),
            subjects,
        ],
    );
    let events = record_events::<_, InboxEvent>(&fixture.inbox, cx);
    assert_eq!(ids(&fixture.inbox, cx), ["31", "32"]);
    assert_eq!(
        fixture.inbox.read_with(cx, |inbox, _| inbox.unread_count()),
        1
    );

    // The first listing is the baseline: nothing in it is announced.
    advance(cx, 59_000);
    assert!(
        !events
            .lock()
            .iter()
            .any(|event| matches!(event, InboxEvent::Arrived(_))),
        "the baseline announces nothing"
    );

    // `X-Poll-Interval: 60` brings the next poll; the mention is new.
    advance(cx, 1_000);
    assert_eq!(ids(&fixture.inbox, cx), ["33", "31", "32"]);
    let arrived: Vec<_> = events
        .lock()
        .iter()
        .filter_map(|event| match event {
            InboxEvent::Arrived(arrivals) => Some(arrivals.clone()),
            _ => None,
        })
        .collect();
    let [arrivals] = arrived.as_slice() else {
        panic!("one announcement, got {arrived:?}");
    };
    let [arrival] = arrivals.as_slice() else {
        panic!("only the mention arrived, got {arrivals:?}");
    };
    assert_eq!(arrival.thread.thread.id, ThreadId::new("33"));
    assert_eq!(
        arrival.thread.status.map(|status| status.state),
        Some(SubjectState::Open),
        "announced with the state read after the activity"
    );
    assert_eq!(arrival.previous_status, None);
    assert_eq!(fixture.transport.unused(), Vec::<String>::new());
    assert_eq!(fixture.transport.unmatched(), Vec::<String>::new());
}

#[gpui::test]
fn writes_show_at_once_and_done_waits_for_its_undo(cx: &mut TestAppContext) {
    let review = thread(
        "31",
        "PullRequest",
        418,
        "review_requested",
        true,
        "2026-12-04T15:10:00Z",
    );
    let read_review = thread(
        "31",
        "PullRequest",
        418,
        "review_requested",
        false,
        "2026-12-04T15:10:00Z",
    );
    let comment = thread("32", "Issue", 77, "comment", true, "2026-12-04T15:00:00Z");
    let fixture = fixture(
        cx,
        viewer(Some("notifications, repo")),
        vec![
            listing(None, "W/\"e1\"", &[review, comment.clone()]),
            thread_write("PATCH", "31", 205),
            // After a write the scope reads the listing again to confirm it.
            listing(
                Some("W/\"e1\""),
                "W/\"e2\"",
                &[read_review.clone(), comment],
            ),
            thread_write("DELETE", "32", 204),
            listing(Some("W/\"e2\""), "W/\"e3\"", &[read_review]),
        ],
    );
    let inbox = fixture.inbox.clone();

    inbox.update(cx, |inbox, cx| inbox.mark_read(&[key("31")], cx));
    assert!(
        !unread(&inbox, "31", cx),
        "mark read shows before GitHub answers"
    );
    cx.run_until_parked();
    assert!(!unread(&inbox, "31", cx));

    // Held, the thread disappears at once; Undo before the delay sends nothing.
    inbox.update(cx, |inbox, cx| {
        inbox.hold_done(&[key("31")], Duration::from_secs(8), cx);
    });
    assert_eq!(ids(&inbox, cx), ["32"]);
    inbox.update(cx, |inbox, cx| inbox.release_done(&[key("31")], cx));
    assert_eq!(ids(&inbox, cx), ["31", "32"]);

    inbox.update(cx, |inbox, cx| {
        inbox.hold_done(&[key("32")], Duration::from_secs(8), cx);
    });
    advance(cx, 7_000);
    assert!(
        !requests(&fixture.transport).contains(&"DELETE /notifications/threads/32".to_owned()),
        "done waits while Undo is offered"
    );
    advance(cx, 1_000);
    assert_eq!(ids(&inbox, cx), ["31"]);
    assert_eq!(
        requests(&fixture.transport)
            .iter()
            .filter(|request| !request.starts_with("GET"))
            .collect::<Vec<_>>(),
        [
            "PATCH /notifications/threads/31",
            "DELETE /notifications/threads/32"
        ],
        "the released thread was never marked done"
    );
    assert_eq!(fixture.transport.unmatched(), Vec::<String>::new());
}

/// "Mark all as read" is held like Done, because GitHub cannot mark a thread
/// unread again: its threads read at once, nothing is sent while it can be undone, an Undo
/// sends nothing ever, and a thread that arrives while it is held stays unread, before and
/// after the request goes out with the time of the listing the user saw.
#[gpui::test]
fn mark_all_read_waits_for_its_undo_and_leaves_later_arrivals_unread(cx: &mut TestAppContext) {
    let at = "2026-12-04T15:10:00Z";
    let review = thread("31", "Release", 4, "subscribed", true, at);
    let comment = thread(
        "32",
        "Release",
        3,
        "subscribed",
        true,
        "2026-12-04T15:00:00Z",
    );
    // Newer than any listing this test reads: it arrives after the click.
    let late = thread(
        "33",
        "Release",
        5,
        "subscribed",
        true,
        "2099-01-01T00:00:00Z",
    );
    let read =
        |id: &str, number: u64, at: &str| thread(id, "Release", number, "subscribed", false, at);
    let mark_all = json!({
        "request": { "method": "PUT", "url": "https://api.github.com/notifications" },
        "response": { "status": 205 }
    });
    // The arriving thread's subject URL points at issue #5; Inbox queries its subject state
    // when it announces the arrival.
    let late_subject = json!({
        "request": {
            "method": "POST",
            "url": "https://api.github.com/graphql",
            "body": {
                "operationName": "NotificationSubjects",
                "variables": { "owner0": "octo-org", "name0": "scheduler", "number0": 5 }
            }
        },
        "response": {
            "status": 200,
            "body": { "data": {
                "rateLimit": { "cost": 1, "remaining": 4990, "resetAt": "2026-12-04T16:00:00Z" },
                "subject0": { "issueOrPullRequest": {
                    "__typename": "Issue",
                    "issueState": "OPEN",
                    "stateReason": null
                } }
            } }
        }
    });
    let fixture = fixture(
        cx,
        viewer(Some("notifications, repo")),
        vec![
            listing(None, "W/\"e1\"", &[review.clone(), comment.clone()]),
            // The poll a minute later: a thread arrived.
            listing(
                Some("W/\"e1\""),
                "W/\"e2\"",
                &[late.clone(), review, comment],
            ),
            late_subject,
            mark_all,
            // After a write the scope reads the listing again to confirm it.
            listing(
                Some("W/\"e2\""),
                "W/\"e3\"",
                &[
                    late,
                    read("31", 4, at),
                    read("32", 3, "2026-12-04T15:00:00Z"),
                ],
            ),
        ],
    );
    let inbox = fixture.inbox.clone();
    let writes = |transport: &ReplayTransport| -> Vec<String> {
        requests(transport)
            .into_iter()
            // The arriving thread's subject state is asked for too; that is not a write.
            .filter(|request| !request.starts_with("GET") && !request.ends_with("/graphql"))
            .collect()
    };

    let hold = inbox
        .update(cx, |inbox, cx| {
            inbox.hold_all_read(Duration::from_secs(8), cx)
        })
        .expect("two threads are unread");
    assert_eq!(hold.marked, 2);
    assert!(
        !unread(&inbox, "31", cx) && !unread(&inbox, "32", cx),
        "read at once"
    );
    inbox.update(cx, |inbox, cx| inbox.release_all_read(hold, cx));
    assert!(
        unread(&inbox, "31", cx) && unread(&inbox, "32", cx),
        "Undo: unread again"
    );
    advance(cx, 20_000);
    assert_eq!(
        writes(&fixture.transport),
        Vec::<String>::new(),
        "an undone hold is never sent"
    );

    // Held long enough for a poll to land inside the hold.
    let hold = inbox.update(cx, |inbox, cx| {
        inbox.hold_all_read(Duration::from_secs(90), cx)
    });
    assert_eq!(hold.map(|hold| hold.marked), Some(2));
    advance(cx, 61_000);
    assert_eq!(
        ids(&inbox, cx),
        ["33", "31", "32"],
        "the poll brought a thread"
    );
    assert!(
        unread(&inbox, "33", cx),
        "what arrived after the click stays unread"
    );
    assert!(!unread(&inbox, "31", cx) && !unread(&inbox, "32", cx));
    assert_eq!(
        writes(&fixture.transport),
        Vec::<String>::new(),
        "still held"
    );

    advance(cx, 30_000);
    assert_eq!(writes(&fixture.transport), ["PUT /notifications"]);
    let body: Value = fixture
        .transport
        .requests()
        .iter()
        .find(|request| request.method().as_str() == "PUT")
        .map(|request| serde_json::from_slice(request.body_bytes()).unwrap())
        .expect("the request was sent");
    assert_eq!(body["read"], json!(true));
    assert!(
        body["last_read_at"].as_str().is_some_and(|at| at < "2099"),
        "read up to the listing the user saw, not up to the late thread: {body}"
    );
    assert!(unread(&inbox, "33", cx), "the late thread is still unread");
    assert!(!unread(&inbox, "31", cx) && !unread(&inbox, "32", cx));
    assert_eq!(fixture.transport.unmatched(), Vec::<String>::new());
    assert_eq!(fixture.transport.unused(), Vec::<String>::new());
}

#[gpui::test]
fn a_refused_write_rolls_back_with_its_message(cx: &mut TestAppContext) {
    let review = thread(
        "31",
        "PullRequest",
        418,
        "review_requested",
        true,
        "2026-12-04T15:10:00Z",
    );
    let fixture = fixture(
        cx,
        viewer(Some("notifications, repo")),
        vec![
            listing(None, "W/\"e1\"", &[review]),
            thread_write("PATCH", "31", 403),
        ],
    );
    let events = record_events::<_, InboxEvent>(&fixture.inbox, cx);
    let inbox = fixture.inbox.clone();
    inbox.update(cx, |inbox, cx| inbox.mark_read(&[key("31")], cx));
    assert!(!unread(&inbox, "31", cx));
    cx.run_until_parked();
    assert!(unread(&inbox, "31", cx), "the refusal puts the thread back");
    assert!(
        events
            .lock()
            .iter()
            .any(|event| matches!(event, InboxEvent::WriteFailed(_))),
        "the screen hears about the refusal"
    );
}

#[gpui::test]
fn a_fine_grained_token_never_polls(cx: &mut TestAppContext) {
    let fixture = fixture(cx, viewer(None), Vec::new());
    advance(cx, 120_000);
    let problem = fixture.inbox.read_with(cx, Inbox::problem);
    assert_eq!(
        problem,
        Some(InboxProblem::ClassicTokenNeeded {
            host: "github.com".to_owned()
        })
    );
    assert_eq!(requests(&fixture.transport), ["GET /user"]);
}

const GRAPHQL: &str = "POST /graphql";
const POLL: &str = "GET /notifications";

/// The first listing of a pull request and an issue thread, polled again only after an hour
/// (so the tests below see subject queries alone).
fn quiet_listing() -> Value {
    let mut first = listing(
        None,
        "W/\"e1\"",
        &[
            thread(
                "31",
                "PullRequest",
                418,
                "review_requested",
                true,
                "2026-12-04T15:10:00Z",
            ),
            thread("32", "Issue", 77, "comment", true, "2026-12-04T15:00:00Z"),
        ],
    );
    first["response"]["headers"]["x-poll-interval"] = "3600".into();
    first
}

/// The subject query for both threads of [`quiet_listing`], answered.
fn both_subjects() -> Value {
    json!({
        "request": {
            "method": "POST",
            "url": "https://api.github.com/graphql",
            "body": { "operationName": "NotificationSubjects", "variables": {
                "owner0": "octo-org", "name0": "scheduler", "number0": 418,
                "owner1": "octo-org", "name1": "scheduler", "number1": 77
            } }
        },
        "response": { "status": 200, "body": { "data": {
            "rateLimit": { "cost": 1, "remaining": 4990, "resetAt": "2026-12-04T16:00:00Z" },
            "subject0": { "issueOrPullRequest": {
                "__typename": "PullRequest", "pullState": "OPEN", "isDraft": false,
                "reviewDecision": null
            } },
            "subject1": { "issueOrPullRequest": {
                "__typename": "Issue", "issueState": "OPEN", "stateReason": null
            } }
        } } }
    })
}

/// Asks for the states of the listed rows the way the Inbox screen does: at once, and again
/// every time the inbox changes.
fn show_like_the_screen(inbox: &Entity<Inbox>, cx: &mut TestAppContext) {
    let keys = vec![key("31"), key("32")];
    let shown = keys.clone();
    cx.update(|cx| {
        cx.subscribe(inbox, move |inbox, event: &InboxEvent, cx| {
            if matches!(event, InboxEvent::Changed) {
                inbox.update(cx, |inbox, cx| inbox.show(&shown, cx));
            }
        })
        .detach();
    });
    inbox.update(cx, |inbox, cx| inbox.show(&keys, cx));
    cx.run_until_parked();
}

#[gpui::test]
fn a_failed_subject_query_is_asked_again_only_after_a_growing_wait(cx: &mut TestAppContext) {
    // No answer for the subject query: the replay refuses it, as a server error would.
    let fixture = fixture(
        cx,
        viewer(Some("notifications, repo")),
        vec![quiet_listing()],
    );
    // Intentional: omitted GraphQL exchange simulates failing subject queries to test backoff.
    fixture
        .transport
        .allow_unmatched("omitted GraphQL exchange simulates failing subject queries");

    show_like_the_screen(&fixture.inbox, cx);
    assert_eq!(fixture.cable.sent(GRAPHQL), 1, "one query, not a loop");

    advance(cx, 29_000);
    assert_eq!(fixture.cable.sent(GRAPHQL), 1, "the first wait is 30 s");
    advance(cx, 1_000);
    assert_eq!(
        fixture.cable.sent(GRAPHQL),
        2,
        "asked again when the wait ends"
    );
    advance(cx, 59_000);
    assert_eq!(
        fixture.cable.sent(GRAPHQL),
        2,
        "the second wait is twice as long"
    );
    advance(cx, 1_000);
    assert_eq!(fixture.cable.sent(GRAPHQL), 3);
}

#[gpui::test]
fn nothing_is_asked_offline_and_the_states_load_when_the_connection_is_back(
    cx: &mut TestAppContext,
) {
    let fixture = fixture(
        cx,
        viewer(Some("notifications, repo")),
        vec![quiet_listing(), both_subjects()],
    );
    *fixture.cable.plugged.lock() = false;

    show_like_the_screen(&fixture.inbox, cx);
    assert_eq!(
        fixture.cable.sent(GRAPHQL),
        1,
        "the failed query puts the session offline"
    );
    advance(cx, 600_000);
    assert_eq!(
        fixture.cable.sent(GRAPHQL),
        1,
        "nothing is asked while offline"
    );

    // Any answer from GitHub puts the session back online.
    *fixture.cable.plugged.lock() = true;
    fixture.session.update(cx, Session::report_success);
    cx.run_until_parked();
    assert_eq!(fixture.cable.sent(GRAPHQL), 2);
    let states: Vec<Option<SubjectState>> = fixture.inbox.read_with(cx, |inbox, _| {
        inbox
            .threads()
            .iter()
            .map(|thread| thread.status.map(|status| status.state))
            .collect()
    });
    assert_eq!(states, [Some(SubjectState::Open), Some(SubjectState::Open)]);
    assert_eq!(fixture.transport.unused(), Vec::<String>::new());
}

#[gpui::test]
fn focusing_the_window_does_not_poll_before_github_s_poll_interval(cx: &mut TestAppContext) {
    let unchanged = json!({
        "request": {
            "method": "GET",
            "url": LISTING,
            "headers": { "if-none-match": "W/\"e1\"" }
        },
        "response": { "status": 304, "headers": { "x-poll-interval": "60" } }
    });
    let fixture = fixture(
        cx,
        viewer(Some("notifications, repo")),
        vec![
            listing(
                None,
                "W/\"e1\"",
                &[thread(
                    "40",
                    "Release",
                    1,
                    "subscribed",
                    false,
                    "2026-12-04T15:00:00Z",
                )],
            ),
            unchanged,
        ],
    );
    assert_eq!(fixture.cable.sent(POLL), 1);

    advance(cx, 30_000);
    fixture.activity.update(cx, WindowActivity::focused);
    cx.run_until_parked();
    assert_eq!(
        fixture.cable.sent(POLL),
        1,
        "focus inside the interval waits"
    );

    advance(cx, 30_000);
    assert_eq!(
        fixture.cable.sent(POLL),
        2,
        "and does not push the poll back either"
    );
    assert_eq!(fixture.transport.unused(), Vec::<String>::new());
}

#[gpui::test]
fn quitting_while_done_waits_for_its_undo_marks_the_thread_done_at_the_next_start(
    cx: &mut TestAppContext,
) {
    let review = thread(
        "31",
        "PullRequest",
        418,
        "review_requested",
        false,
        "2026-12-04T15:10:00Z",
    );
    let comment = thread("32", "Issue", 77, "comment", true, "2026-12-04T15:00:00Z");
    let fixture = fixture(
        cx,
        viewer(Some("notifications, repo")),
        vec![
            listing(None, "W/\"e1\"", &[review.clone(), comment]),
            // The next start revalidates the cached listing, sends the done, then confirms.
            json!({
                "request": {
                    "method": "GET",
                    "url": LISTING,
                    "headers": { "if-none-match": "W/\"e1\"" }
                },
                "response": { "status": 304, "headers": { "x-poll-interval": "60" } }
            }),
            thread_write("DELETE", "32", 204),
            listing(Some("W/\"e1\""), "W/\"e2\"", &[review]),
        ],
    );
    let Fixture {
        inbox,
        cable,
        context,
        data,
        ..
    } = fixture;
    // #31 is held and taken back (Undo); #32 is still held when the user quits.
    inbox.update(cx, |inbox, cx| {
        inbox.hold_done(&[key("31")], Duration::from_secs(8), cx);
        inbox.release_done(&[key("31")], cx);
        inbox.hold_done(&[key("32")], Duration::from_secs(8), cx);
    });
    advance(cx, 2_000);
    drop(inbox);
    // GPUI releases dropped entities when effects flush at the end of an update.
    cx.update(|_| {});
    cx.run_until_parked();
    advance(cx, 60_000);
    assert_eq!(
        cable.sent("DELETE /notifications/threads/32"),
        0,
        "nothing is sent once the app is gone"
    );

    // The next start.
    let inbox = cx.new(|cx| Inbox::new(context, data.clone(), cx));
    cx.run_until_parked();

    assert_eq!(cable.sent("DELETE /notifications/threads/32"), 1);
    assert_eq!(
        cable.sent("DELETE /notifications/threads/31"),
        0,
        "the undone thread stays"
    );
    assert_eq!(ids(&inbox, cx), ["31"]);
    let left = data.pending_writes().unwrap();
    assert!(
        left.is_empty(),
        "the held record is gone once sent: {left:?}"
    );
}

#[gpui::test]
fn a_done_held_by_an_instance_that_quit_is_sent_by_the_one_still_running(cx: &mut TestAppContext) {
    // The other way round: the second instance leaves the first's held
    // done alone while the first runs, and sends it once the first is gone without sending it.
    let comment = thread("32", "Issue", 77, "comment", true, "2026-12-04T15:00:00Z");
    let review = thread(
        "31",
        "PullRequest",
        418,
        "review_requested",
        false,
        "2026-12-04T15:10:00Z",
    );
    let fixture = fixture(
        cx,
        viewer(Some("notifications, repo")),
        vec![
            listing(None, "W/\"e1\"", &[review.clone(), comment]),
            json!({
                "request": {
                    "method": "GET",
                    "url": LISTING,
                    "headers": { "if-none-match": "W/\"e1\"" }
                },
                "response": { "status": 304, "headers": { "x-poll-interval": "60" } }
            }),
            thread_write("DELETE", "32", 204),
            listing(Some("W/\"e1\""), "W/\"e2\"", &[review]),
        ],
    );
    let Fixture {
        inbox: first,
        cable,
        context,
        data,
        ..
    } = fixture;
    first.update(cx, |inbox, cx| {
        inbox.hold_done(&[key("32")], Duration::from_secs(8), cx);
    });
    advance(cx, 2_000);
    let second = cx.new(|cx| Inbox::new(context, data.clone(), cx));
    cx.run_until_parked();
    advance(cx, 3_000);
    assert_eq!(
        cable.sent("DELETE /notifications/threads/32"),
        0,
        "held by a running instance: left alone"
    );

    // Quit without sending: GPUI releases the inbox (and its lease) lazily, so allow two
    // rechecks.
    drop(first);
    cx.run_until_parked();
    advance(cx, 11_000);
    advance(cx, 11_000);
    assert_eq!(
        cable.sent("DELETE /notifications/threads/32"),
        1,
        "its holder is gone: the running instance sends it"
    );
    assert_eq!(ids(&second, cx), ["31"]);
    let left = data.pending_writes().unwrap();
    assert!(left.is_empty(), "the record is gone once sent: {left:?}");
}

/// "Mark all as read" sends exactly the time of the listing the user saw, not
/// the time of the click, of a later poll or of the send. The wall clock is pinned at each
/// step: listing at T0, a poll at T0 + 60 s brings a thread dated T0 + 30 s, the hold is sent
/// at T0 + 90 s; `last_read_at` must be T0 to the second.
#[gpui::test]
fn mark_all_read_sends_the_time_of_the_listing_the_user_saw_exactly(cx: &mut TestAppContext) {
    let t0 = chrono::DateTime::parse_from_rfc3339("2026-12-04T15:20:00Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    let at = |seconds: i64| t0 + chrono::Duration::seconds(seconds);
    let review = thread(
        "41",
        "Release",
        4,
        "subscribed",
        true,
        "2026-12-04T15:10:00Z",
    );
    let late = thread(
        "43",
        "Release",
        5,
        "subscribed",
        true,
        "2026-12-04T15:20:30Z",
    );
    let mark_all = json!({
        "request": { "method": "PUT", "url": "https://api.github.com/notifications" },
        "response": { "status": 205 }
    });
    lycoris_state::wall_clock::pin(Some(t0));
    let fixture = fixture(
        cx,
        viewer(Some("notifications, repo")),
        vec![
            listing(None, "W/\"e1\"", std::slice::from_ref(&review)),
            listing(
                Some("W/\"e1\""),
                "W/\"e2\"",
                &[late.clone(), review.clone()],
            ),
            mark_all,
            listing(Some("W/\"e2\""), "W/\"e3\"", &[late, review]),
        ],
    );
    // The arriving thread's subject state is asked for too; it is not this test's subject.
    fixture
        .transport
        .allow_unmatched("the arriving thread's subject state");
    fixture
        .transport
        .allow_unused("the confirming listing may come after the test ends");
    let inbox = fixture.inbox.clone();

    lycoris_state::wall_clock::pin(Some(at(10)));
    let hold = inbox.update(cx, |inbox, cx| {
        inbox.hold_all_read(Duration::from_secs(90), cx)
    });
    assert_eq!(hold.map(|hold| hold.marked), Some(1));
    lycoris_state::wall_clock::pin(Some(at(60)));
    advance(cx, 61_000);
    assert!(unread(&inbox, "43", cx), "the poll brought a thread");
    lycoris_state::wall_clock::pin(Some(at(90)));
    advance(cx, 30_000);
    lycoris_state::wall_clock::pin(None);

    let body: Value = fixture
        .transport
        .requests()
        .iter()
        .find(|request| request.method().as_str() == "PUT")
        .map(|request| serde_json::from_slice(request.body_bytes()).unwrap())
        .expect("the request was sent");
    assert_eq!(
        body["last_read_at"],
        json!("2026-12-04T15:20:00Z"),
        "the listing's time, not the click's, the poll's or the send's"
    );
    let stray: Vec<String> = fixture
        .transport
        .unmatched()
        .into_iter()
        .filter(|request| !request.ends_with("/graphql"))
        .collect();
    assert_eq!(stray, Vec::<String>::new());
}

/// Writes on many threads at once show what the same writes one by one show, send the same
/// requests in the same order, and roll back the same ones when GitHub refuses. However many
/// threads there are, the listing is rebuilt once.
#[gpui::test]
fn writes_on_many_threads_at_once_equal_the_same_writes_one_by_one(cx: &mut TestAppContext) {
    // A fixed generator (xorshift): the same listings, picks and refusals on every run.
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    let mut below = |limit: u64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state % limit
    };
    for round in 0..12 {
        let done = round % 2 == 0;
        let listed: Vec<Value> = (0..12)
            .map(|id| {
                let at = format!("2026-12-04T15:{:02}:00Z", below(6));
                let unread = below(3) > 0;
                thread(&id.to_string(), "Release", id, "subscribed", unread, &at)
            })
            .collect();
        // Any order; 12 to 14 are not listed.
        let mut picked: Vec<ThreadKey> = Vec::new();
        for _ in 0..8 {
            let key = key(&below(15).to_string());
            if !picked.contains(&key) {
                picked.push(key);
            }
        }
        let refused: Vec<bool> = (0..15).map(|_| below(3) == 0).collect();
        let method = if done { "DELETE" } else { "PATCH" };

        let run = |bulk: bool, cx: &mut TestAppContext| {
            let mut exchanges = vec![listing(None, "W/\"e1\"", &listed)];
            for key in &picked {
                let id = key.id.as_str();
                let refused = refused.get(id.parse::<usize>().unwrap()) == Some(&true);
                let accepted = if done { 204 } else { 205 };
                let status = if refused { 403 } else { accepted };
                exchanges.push(thread_write(method, id, status));
            }
            let fixture = fixture(cx, viewer(Some("notifications, repo")), exchanges);
            fixture
                .transport
                .allow_unused("writes on threads not listed");
            fixture.transport.allow_unmatched("listings after a write");
            let inbox = fixture.inbox.clone();
            inbox.update(cx, |inbox, cx| inbox.set_saved(&picked, true, cx));
            cx.run_until_parked();
            let events = record_events::<_, InboxEvent>(&inbox, cx);
            inbox.update(cx, |inbox, cx| {
                let batches: Vec<&[ThreadKey]> = if bulk {
                    vec![&picked]
                } else {
                    picked.chunks(1).collect()
                };
                for keys in batches {
                    if done {
                        inbox.mark_done(keys, cx);
                    } else {
                        inbox.mark_read(keys, cx);
                    }
                }
            });
            let threads = |cx: &mut TestAppContext| {
                inbox.read_with(cx, |inbox, _| {
                    let row = |thread: &lycoris_state::InboxThread| {
                        (thread.thread.clone(), thread.saved_at.is_some())
                    };
                    inbox.threads().iter().map(row).collect::<Vec<_>>()
                })
            };
            let rebuilt = events
                .lock()
                .iter()
                .filter(|event| **event == InboxEvent::Changed)
                .count();
            cx.run_until_parked();
            let shown = threads(cx);
            let queued: Vec<String> = fixture.context.writes.read_with(cx, |writes, _| {
                writes
                    .entries()
                    .into_iter()
                    .map(|entry| entry.label)
                    .collect()
            });
            // The writes go out at least a second apart.
            for _ in 0..12 {
                advance(cx, 1_000);
            }
            let sent: Vec<String> = requests(&fixture.transport)
                .into_iter()
                .filter(|request| request.starts_with(method))
                .collect();
            let failures = events
                .lock()
                .iter()
                .filter(|event| matches!(event, InboxEvent::WriteFailed(_)))
                .count();
            (rebuilt, (shown, queued, sent, failures, threads(cx)))
        };
        let (_, one_by_one) = run(false, cx);
        let (rebuilt, together) = run(true, cx);
        assert_eq!(together, one_by_one, "round {round}");
        // Marking done also takes the threads out of Saved, which is a change of its own.
        assert!(
            rebuilt <= 1 + usize::from(done),
            "round {round}: rebuilt {rebuilt} times"
        );
    }
}
