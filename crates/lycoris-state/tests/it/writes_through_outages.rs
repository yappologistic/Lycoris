//! Regression tests for GitHub writes through outages and refusals; they failed before the
//! fix.
//!
//! Exchanges follow docs.github.com (API version 2026-03-10): "Create an issue comment" and
//! "List issue comments". Repositories and people are fictional.

use std::sync::Arc;

use futures::future::BoxFuture;
use gpui::{AppContext as _, Entity, TestAppContext};
use lycoris_github::{
    Host, ReplayTransport, RepoRef, Request, Response, Secret, Transport, TransportError,
    WriteRequest,
};
use lycoris_state::{GitHubWrites, NewWrite, WriteEntry, WriteState};
use lycoris_store::{AccountKey, DataDb, MemoryStore};
use parking_lot::Mutex;
use serde_json::{Value, json};

use crate::support::{FakeGh, session, temp_paths};

const TOKEN: &str = "ghp_FAKEtestreviewtoken";
const COMMENT: &str = "A long review comment the user typed once and never kept elsewhere.";

/// How GitHub answers a write.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Writes {
    /// Never answers (the app quits before it does).
    Stall,
    /// `503 Service Unavailable`, a transient outage.
    Unavailable,
}

/// The viewer, an empty comment list, and writes answered as `writes` says.
struct GitHub {
    writes: Mutex<Writes>,
    posts: Mutex<usize>,
}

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
        if request.url().path() == "/user" {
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
        if request.method().as_str() == "GET" {
            return answer_with(request, &json!({ "status": 200, "body": [] }));
        }
        *self.posts.lock() += 1;
        match *self.writes.lock() {
            Writes::Stall => Box::pin(futures::future::pending()),
            Writes::Unavailable => answer_with(
                request,
                &json!({ "status": 503, "body": { "message": "Service Unavailable" } }),
            ),
        }
    }
}

fn account() -> AccountKey {
    AccountKey {
        host: "github.com".to_owned(),
        login: "octocat".to_owned(),
    }
}

/// Signs in, then runs a first session that queues the comment and quits before GitHub
/// answers. Returns GitHub, the session and the data database.
fn quit_with_a_comment_queued(
    cx: &mut TestAppContext,
) -> (
    Arc<GitHub>,
    Entity<lycoris_state::Session>,
    Arc<DataDb>,
    tempfile::TempDir,
) {
    let github = Arc::new(GitHub {
        writes: Mutex::new(Writes::Stall),
        posts: Mutex::new(0),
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

    let first_run = cx.new(|_| GitHubWrites::new(session.clone(), data.clone()));
    first_run.update(cx, |queue, cx| {
        queue.submit(
            NewWrite::new(
                account(),
                "Comment on #7",
                WriteRequest::add_comment(&RepoRef::new("octo", "widgets"), 7, COMMENT),
            ),
            cx,
        );
    });
    cx.run_until_parked();
    (github, session, data, root)
}

/// A new start: the queue loaded from the data database.
fn start(
    session: &Entity<lycoris_state::Session>,
    data: &Arc<DataDb>,
    cx: &mut TestAppContext,
) -> (Entity<GitHubWrites>, Vec<WriteEntry>) {
    let queue = cx.new(|cx| {
        let mut queue = GitHubWrites::new(session.clone(), data.clone());
        queue.load(cx);
        queue
    });
    cx.run_until_parked();
    let entries = queue.read_with(cx, |queue, _| queue.entries());
    (queue, entries)
}

/// A restored write whose retry fails transiently keeps its only record.
#[gpui::test]
fn a_restored_write_whose_retry_meets_an_outage_is_kept(cx: &mut TestAppContext) {
    let (github, session, data, _root) = quit_with_a_comment_queued(cx);
    *github.writes.lock() = Writes::Unavailable;

    let (queue, entries) = start(&session, &data, cx);
    assert_eq!(entries.len(), 1, "the comment left at quit is listed");
    assert_eq!(entries[0].state, WriteState::NotSent);
    let id = entries[0].id;
    let before = *github.posts.lock();
    assert!(queue.update(cx, |queue, cx| queue.retry(id, cx)));
    cx.run_until_parked();
    assert_eq!(*github.posts.lock(), before + 1, "the retry reached GitHub");

    let listed = queue.read_with(cx, |queue, _| queue.entries());
    assert_eq!(
        listed.len(),
        1,
        "the comment is still listed after a 503, so it can be retried again"
    );
    let (_, after) = start(&session, &data, cx);
    assert_eq!(after.len(), 1, "and its record survives the next start");
}

/// 3.1, the other write nobody watches: its view closed (the submitter dropped the result)
/// before GitHub answered 503. The comment stays listed as not sent instead of vanishing,
/// marked as maybe sent (GitHub may have read it before failing).
#[gpui::test]
fn a_write_whose_view_closed_is_kept_through_an_outage(cx: &mut TestAppContext) {
    let (github, session, data, _root) = quit_with_a_comment_queued(cx);
    *github.writes.lock() = Writes::Unavailable;
    let queue = cx.new(|_| GitHubWrites::new(session.clone(), data.clone()));
    let submitted = queue.update(cx, |queue, cx| {
        queue.submit(
            NewWrite::new(
                account(),
                "Comment on #8",
                WriteRequest::add_comment(&RepoRef::new("octo", "widgets"), 8, COMMENT),
            ),
            cx,
        )
    });
    drop(submitted.result);
    cx.run_until_parked();
    let listed = queue.read_with(cx, |queue, _| queue.entries());
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(listed[0].state, WriteState::NotSent);
    assert!(listed[0].may_have_been_sent);
}
