//! Writes left over from a run that quit: one that was still queued certainly was not sent,
//! one that was on its way may have reached GitHub. Retrying the latter never makes the change
//! twice unnoticed: a comment is looked up first, and a write GitHub cannot be asked about
//! waits for the user's confirmation.
//!
//! Exchanges follow docs.github.com (API version 2026-03-10): "Create an issue comment"
//! (`POST /repos/{owner}/{repo}/issues/{issue_number}/comments`, 201) and "List issue comments"
//! (`GET …/issues/{issue_number}/comments?since=…`). Repositories and people are fictional.

use std::sync::Arc;

use futures::future::BoxFuture;
use gpui::{AppContext as _, Entity, TestAppContext};
use lycoris_github::{
    Host, ReplayTransport, RepoRef, Request, Resend, Response, Secret, Transport, TransportError,
    WriteRequest,
};
use lycoris_state::{GitHubWrites, NewWrite, WriteEntry, WriteError, WriteEvent, WriteState};
use lycoris_store::{AccountKey, DataDb, MemoryStore};
use parking_lot::Mutex;
use serde_json::{Value, json};

use crate::support::{FakeGh, record_events, session, temp_paths};

const TOKEN: &str = "ghp_FAKEinflighttoken";
const COMMENT: &str = "Fixed in 4f2a, thanks for the report.";

/// GitHub as these tests need it: the viewer, the comments of `octo/widgets#7`, and writes that
/// hang (the app quits before GitHub answers) or succeed.
struct GitHub {
    stall_writes: Mutex<bool>,
    /// Whether writes fail to connect (no network): GitHub certainly receives nothing.
    offline: Mutex<bool>,
    /// The comments `GET …/comments` lists.
    comments: Mutex<Value>,
    /// Whether every comments page links to a next one (more comments than a lookup reads).
    endless_comments: Mutex<bool>,
    /// Every request but the sign-in, as `METHOD path?query`.
    seen: Mutex<Vec<String>>,
    /// The bodies of the writes that reached GitHub.
    sent: Mutex<Vec<Value>>,
}

/// Serves `request` with `response` (a recorded exchange's response object).
fn answer_with(
    request: Request,
    response: &Value,
) -> BoxFuture<'static, Result<Response, TransportError>> {
    let exchange = json!({ "exchanges": [{
        "request": { "method": request.method().as_str(), "url": request.url().as_str() },
        "response": response,
    }]});
    ReplayTransport::from_json(&exchange.to_string())
        .unwrap()
        .send(request)
}

impl Transport for GitHub {
    fn send(&self, request: Request) -> BoxFuture<'static, Result<Response, TransportError>> {
        let url = request.url();
        if url.path() == "/user" {
            let viewer = json!({
                "status": 200,
                "headers": { "x-oauth-scopes": "repo" },
                "body": {
                    "login": "octocat",
                    "id": 1,
                    "name": null,
                    "avatar_url": "https://avatars.githubusercontent.com/u/1"
                }
            });
            return answer_with(request, &viewer);
        }
        let line = format!(
            "{} {}{}",
            request.method(),
            url.path(),
            url.query()
                .map_or_else(String::new, |query| format!("?{query}"))
        );
        self.seen.lock().push(line);
        if request.method().as_str() == "GET" {
            let comments = self.comments.lock().clone();
            let mut response = json!({ "status": 200, "body": comments });
            if *self.endless_comments.lock() {
                let mut next = url.clone();
                let page = url
                    .query_pairs()
                    .find(|(key, _)| key == "page")
                    .and_then(|(_, value)| value.parse::<u32>().ok())
                    .unwrap_or(1);
                next.query_pairs_mut()
                    .append_pair("page", &(page + 1).to_string());
                response["headers"] = json!({ "link": format!("<{next}>; rel=\"next\"") });
            }
            return answer_with(request, &response);
        }
        if *self.stall_writes.lock() {
            return Box::pin(futures::future::pending());
        }
        if *self.offline.lock() {
            return Box::pin(futures::future::ready(Err(TransportError::Connect(
                "network is unreachable".into(),
            ))));
        }
        let body: Value = serde_json::from_slice(request.body_bytes()).unwrap_or(Value::Null);
        self.sent.lock().push(body);
        answer_with(
            request,
            &json!({ "status": 201, "body": comment_json(9, "octocat", COMMENT) }),
        )
    }
}

/// A comment made just now.
fn comment_json(id: u64, login: &str, body: &str) -> Value {
    comment_made(id, login, body, chrono::Utc::now())
}

fn comment_made(id: u64, login: &str, body: &str, at: chrono::DateTime<chrono::Utc>) -> Value {
    json!({
        "id": id,
        "node_id": format!("IC_{id}"),
        "user": { "login": login, "avatar_url": "https://avatars.githubusercontent.com/u/1" },
        "body": body,
        "created_at": at.to_rfc3339(),
        "html_url": format!("https://github.com/octo/widgets/issues/7#issuecomment-{id}"),
    })
}

struct Fixture {
    github: Arc<GitHub>,
    session: Entity<lycoris_state::Session>,
    data: Arc<DataDb>,
    _root: tempfile::TempDir,
}

fn account() -> AccountKey {
    AccountKey {
        host: "github.com".to_owned(),
        login: "octocat".to_owned(),
    }
}

fn comment_write() -> NewWrite {
    let repo = RepoRef::new("octo", "widgets");
    NewWrite::new(
        account(),
        "Comment on #7",
        WriteRequest::add_comment(&repo, 7, COMMENT),
    )
}

fn new_issue_write() -> NewWrite {
    NewWrite::new(
        account(),
        "New issue “Crash on start”",
        WriteRequest::post(
            &["repos", "octo", "widgets", "issues"],
            Some(json!({ "title": "Crash on start" })),
        ),
    )
}

fn fixture(cx: &mut TestAppContext) -> Fixture {
    let github = Arc::new(GitHub {
        stall_writes: Mutex::new(true),
        offline: Mutex::new(false),
        comments: Mutex::new(json!([])),
        endless_comments: Mutex::new(false),
        seen: Mutex::new(Vec::new()),
        sent: Mutex::new(Vec::new()),
    });
    let (_, session) = session(
        cx,
        Arc::new(MemoryStore::new()),
        github.clone(),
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
    let data = Arc::new(DataDb::open(&paths).unwrap());
    Fixture {
        github,
        session,
        data,
        _root: root,
    }
}

impl Fixture {
    /// A run that submits `writes` and quits while the first is on its way (the rest queued).
    fn quit_with(&self, writes: Vec<NewWrite>, cx: &mut TestAppContext) {
        let first_run = cx.new(|_| GitHubWrites::new(self.session.clone(), self.data.clone()));
        first_run.update(cx, |queue, cx| {
            for write in writes {
                queue.submit(write, cx);
            }
        });
        cx.run_until_parked();
        assert!(self.github.sent.lock().is_empty(), "nothing got an answer");
        // Only what the next run sends is of interest.
        self.github.seen.lock().clear();
    }

    /// The next start, with GitHub answering writes.
    fn next_run(&self, cx: &mut TestAppContext) -> (Entity<GitHubWrites>, Vec<WriteEntry>) {
        *self.github.stall_writes.lock() = false;
        let next_run = cx.new(|cx| {
            let mut queue = GitHubWrites::new(self.session.clone(), self.data.clone());
            queue.load(cx);
            queue
        });
        cx.run_until_parked();
        let entries = next_run.read_with(cx, |queue, _| queue.entries());
        (next_run, entries)
    }
}

#[gpui::test]
fn only_the_write_on_its_way_at_quit_may_have_been_sent(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    fixture.quit_with(vec![comment_write(), new_issue_write()], cx);

    let (_, entries) = fixture.next_run(cx);
    assert_eq!(entries.len(), 2);
    assert!(
        entries
            .iter()
            .all(|entry| entry.state == WriteState::NotSent)
    );
    let entry = |label: &str| entries.iter().find(|entry| entry.label == label).unwrap();
    let comment = entry("Comment on #7");
    assert!(comment.may_have_been_sent, "the comment was on its way");
    assert_eq!(comment.resend, Resend::Check);
    assert!(!comment.retry_needs_confirmation());
    let issue = entry("New issue “Crash on start”");
    assert!(!issue.may_have_been_sent, "the new issue was still queued");
    assert!(
        !issue.retry_needs_confirmation(),
        "a write that never left can simply be sent"
    );
}

#[gpui::test]
fn a_retried_comment_that_already_arrived_is_not_posted_again(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    fixture.quit_with(vec![comment_write()], cx);
    // GitHub did receive it: the viewer's identical comment is there, beside someone else's.
    *fixture.github.comments.lock() = json!([
        comment_json(8, "hubot", COMMENT),
        comment_json(9, "octocat", COMMENT),
    ]);

    let (next_run, entries) = fixture.next_run(cx);
    let events = record_events(&next_run, cx);
    let id = entries[0].id;
    assert!(next_run.update(cx, |queue, cx| queue.retry(id, cx)));
    cx.run_until_parked();

    assert_eq!(fixture.github.sent.lock().len(), 0, "no second comment");
    let seen = fixture.github.seen.lock().clone();
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert!(
        seen[0].starts_with("GET /repos/octo/widgets/issues/7/comments?since=2"),
        "{seen:?}"
    );
    assert!(next_run.read_with(cx, |queue, _| queue.entries().is_empty()));
    assert!(
        events.lock().iter().any(
            |event| matches!(event, WriteEvent::Confirmed { id: confirmed, .. } if *confirmed == id)
        ),
        "it counts as sent, so the scopes it changed refresh"
    );
    // Its record is gone: a third start lists nothing.
    let (_, after) = fixture.next_run(cx);
    assert_eq!(after, Vec::new());
}

#[gpui::test]
fn a_retried_comment_that_never_arrived_is_posted_once(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    fixture.quit_with(vec![comment_write()], cx);
    // Someone else said the same thing; the viewer's comment is not there.
    *fixture.github.comments.lock() = json!([comment_json(8, "hubot", COMMENT)]);

    let (next_run, entries) = fixture.next_run(cx);
    assert!(next_run.update(cx, |queue, cx| queue.retry(entries[0].id, cx)));
    cx.run_until_parked();

    assert_eq!(*fixture.github.sent.lock(), [json!({ "body": COMMENT })]);
    assert!(next_run.read_with(cx, |queue, _| queue.entries().is_empty()));
}

#[gpui::test]
fn a_write_github_cannot_be_asked_about_waits_for_confirmation(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    fixture.quit_with(vec![new_issue_write()], cx);

    let (next_run, entries) = fixture.next_run(cx);
    assert!(entries[0].may_have_been_sent);
    assert!(entries[0].retry_needs_confirmation());
    let id = entries[0].id;

    assert!(
        !next_run.update(cx, |queue, cx| queue.retry(id, cx)),
        "Retry alone does not send it"
    );
    cx.run_until_parked();
    assert!(fixture.github.seen.lock().is_empty(), "nothing was sent");

    // The user confirmed.
    assert!(next_run.update(cx, |queue, cx| queue.retry_anyway(id, cx)));
    cx.run_until_parked();
    assert_eq!(
        *fixture.github.sent.lock(),
        [json!({ "title": "Crash on start" })]
    );
}

/// GitHub's `since` filters comments by update time, so the viewer's
/// identical comment from yesterday, edited today, is listed too. It is not this write.
#[gpui::test]
fn an_older_identical_comment_edited_since_is_not_the_retried_one(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    fixture.quit_with(vec![comment_write()], cx);
    let yesterday = chrono::Utc::now() - chrono::TimeDelta::days(1);
    *fixture.github.comments.lock() = json!([comment_made(5, "octocat", COMMENT, yesterday)]);

    let (next_run, entries) = fixture.next_run(cx);
    assert!(next_run.update(cx, |queue, cx| queue.retry(entries[0].id, cx)));
    cx.run_until_parked();

    assert_eq!(
        *fixture.github.sent.lock(),
        [json!({ "body": COMMENT })],
        "posted once"
    );
}

/// Past the 300 comments a lookup reads, "not found" proves nothing. The
/// comment is not posted blindly; it stays, and sending it again asks first.
#[gpui::test]
fn a_comment_among_too_many_to_check_waits_for_confirmation(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    fixture.quit_with(vec![comment_write()], cx);
    *fixture.github.comments.lock() = json!([comment_json(8, "hubot", COMMENT)]);
    *fixture.github.endless_comments.lock() = true;

    let (next_run, entries) = fixture.next_run(cx);
    let events = record_events(&next_run, cx);
    let id = entries[0].id;
    assert!(
        !entries[0].retry_needs_confirmation(),
        "a comment is checked first"
    );
    assert!(next_run.update(cx, |queue, cx| queue.retry(id, cx)));
    cx.run_until_parked();

    assert!(fixture.github.sent.lock().is_empty(), "nothing was posted");
    assert_eq!(fixture.github.seen.lock().len(), 3, "three pages were read");
    let entries = next_run.read_with(cx, |queue, _| queue.entries());
    assert_eq!(entries.len(), 1, "it stays");
    assert_eq!(entries[0].state, WriteState::NotSent);
    assert!(entries[0].may_have_been_sent);
    assert!(entries[0].retry_needs_confirmation(), "from now on it asks");
    assert!(events.lock().iter().any(|event| matches!(
        event,
        WriteEvent::Failed {
            error: WriteError::Unconfirmed,
            ..
        }
    )));

    assert!(!next_run.update(cx, |queue, cx| queue.retry(id, cx)));
    // The user looked on GitHub and confirmed: sent, without another lookup.
    fixture.github.seen.lock().clear();
    assert!(next_run.update(cx, |queue, cx| queue.retry_anyway(id, cx)));
    cx.run_until_parked();
    assert_eq!(*fixture.github.sent.lock(), [json!({ "body": COMMENT })]);
    assert!(
        fixture
            .github
            .seen
            .lock()
            .iter()
            .all(|line| !line.starts_with("GET")),
        "no second lookup"
    );
}

/// A write that may have reached GitHub before the quit, retried while offline,
/// stays "may have been sent" across the next start. The failed retry certainly sent nothing,
/// but that says nothing about the attempt before the quit, so the next Retry still asks.
#[gpui::test]
fn a_retry_that_never_left_keeps_the_earlier_maybe_sent_mark(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    fixture.quit_with(vec![new_issue_write()], cx);

    let (next_run, entries) = fixture.next_run(cx);
    assert!(entries[0].retry_needs_confirmation());
    *fixture.github.offline.lock() = true;
    let id = entries[0].id;
    assert!(next_run.update(cx, |queue, cx| queue.retry_anyway(id, cx)));
    cx.run_until_parked();
    assert!(fixture.github.sent.lock().is_empty(), "nothing got through");
    let kept = next_run.read_with(cx, |queue, _| queue.entries());
    assert_eq!(kept.len(), 1, "kept to retry after the outage");
    assert_eq!(kept[0].state, WriteState::NotSent);
    assert!(kept[0].retry_needs_confirmation(), "{kept:?}");

    *fixture.github.offline.lock() = false;
    let (_, after) = fixture.next_run(cx);
    assert_eq!(after.len(), 1);
    assert!(
        after[0].may_have_been_sent && after[0].retry_needs_confirmation(),
        "the next start still asks first: {after:?}"
    );
}
