//! The pending review: comments show at once and wait for the review they start, a
//! review started earlier comes back after a restart (it lives on GitHub) and submits as one
//! review, approving without comments is one call, discarding removes it, and a failed start
//! rolls everything back.
//!
//! Exchanges follow docs.github.com/en/graphql/reference/mutations (addPullRequestReview,
//! addPullRequestReviewThread, submitPullRequestReview, deletePullRequestReview; read
//! 2026-12-05), as `lycoris-github`'s `reviews_*` fixtures do. Request bodies are compared
//! exactly as parsed JSON.

use std::sync::Arc;

use gpui::{AppContext as _, Entity, TestAppContext};
use lycoris_git::RemoteRepo;
use lycoris_github::{DiffSide, Host, NewReviewThread, ReviewEvent, Secret};
use lycoris_state::{
    Capabilities, GitHubContext, GitHubWrites, PendingReview, PendingReviewEvent, WindowActivity,
    WriteError, is_unconfirmed_comment,
};
use lycoris_store::{CacheDb, DataDb, MemoryStore};
use serde_json::{Value, json};

use crate::support::{
    FakeGh, advance, record_events, replay, session, temp_paths, viewer_exchange,
};

const TOKEN: &str = "ghp_FAKEreviewtoken";
const PULL: &str = "PR_kwDOAAABmc5xyz01";
const HEAD: &str = "6dcb09b5b57875f334f61aebed695e2e4193db5e";
const REVIEW: &str = "PRR_kwDOAAABmc000009";

fn graphql(operation: &str, variables: Value, status: u16, data: Value) -> Value {
    let mut exchange = json!({
        "request": { "method": "POST", "url": "https://api.github.com/graphql",
            "body": { "operationName": operation } },
        "response": { "status": status, "body": {} }
    });
    exchange["request"]["body"]["variables"] = variables;
    exchange["response"]["body"]["data"] = data;
    exchange
}

/// The pending-review read, with the review and its two comments or without one.
fn read(with_review: bool) -> Value {
    let reviews = if with_review {
        json!([{
            "id": REVIEW, "databaseId": 9009, "body": "", "createdAt": "2026-12-05T09:30:00Z",
            "commit": { "oid": HEAD },
            "comments": { "totalCount": 2, "nodes": [
                { "id": "PRRC_1", "databaseId": 1, "body": "Should this back off longer?",
                  "path": "src/backoff.rs", "line": 12, "startLine": 10, "originalLine": 12,
                  "originalStartLine": 10, "outdated": false,
                  "createdAt": "2026-12-05T09:31:00Z", "replyTo": null },
                { "id": "PRRC_2", "databaseId": 2, "body": "Typo", "path": "README.md",
                  "line": 3, "startLine": null, "originalLine": 3, "originalStartLine": null,
                  "outdated": false, "createdAt": "2026-12-05T09:32:00Z", "replyTo": null }
            ] }
        }])
    } else {
        json!([])
    };
    graphql(
        "PendingReview",
        json!({ "owner": "octocat", "name": "Hello-World", "number": 1347 }),
        200,
        json!({
            "repository": { "pullRequest": {
                "id": PULL, "headRefOid": HEAD, "reviews": { "nodes": reviews } } },
            "rateLimit": { "cost": 1, "remaining": 4990, "resetAt": "2026-12-05T11:00:00Z" }
        }),
    )
}

fn first_thread() -> NewReviewThread {
    NewReviewThread {
        path: "src/backoff.rs".into(),
        line: 12,
        side: DiffSide::Right,
        start_line: Some(10),
        start_side: Some(DiffSide::Right),
        body: "Should this back off longer?".into(),
    }
}

fn second_thread() -> NewReviewThread {
    NewReviewThread {
        path: "README.md".into(),
        line: 3,
        side: DiffSide::Left,
        start_line: None,
        start_side: None,
        body: "Typo".into(),
    }
}

struct Fixture {
    review: Entity<PendingReview>,
    transport: Arc<lycoris_github::ReplayTransport>,
    _root: tempfile::TempDir,
}

fn open(cx: &mut TestAppContext, exchanges: Vec<Value>) -> Fixture {
    let fixture = open_hidden(cx, exchanges);
    fixture
        .review
        .update(cx, |review, cx| review.set_shown(true, cx));
    cx.run_until_parked();
    fixture
}

/// Like [`open`], but nothing shows the review, so it is never read on its own (its panel
/// never opened).
fn open_hidden(cx: &mut TestAppContext, exchanges: Vec<Value>) -> Fixture {
    let mut all = vec![viewer_exchange(TOKEN, "octocat")];
    all.extend(exchanges);
    let transport = replay(Value::Array(all));
    let (_, session) = session(
        cx,
        Arc::new(MemoryStore::new()),
        transport.clone(),
        Arc::new(FakeGh::default()),
    );
    let host = Host::new("github.com").unwrap();
    let task = session.update(cx, |session, cx| {
        session.sign_in_with_token(host, Secret::new(TOKEN.to_owned()), cx)
    });
    cx.run_until_parked();
    cx.foreground_executor().block_test(task).unwrap();
    let (root, paths) = temp_paths();
    let data = Arc::new(DataDb::open(&paths).unwrap());
    let context = GitHubContext {
        session: session.clone(),
        cache: Arc::new(CacheDb::open(&paths).unwrap()),
        writes: cx.new(|_| GitHubWrites::new(session.clone(), data)),
        activity: cx.new(|_| WindowActivity::new()),
        capabilities: cx.new(|_| Capabilities::new()),
    };
    let repo = RemoteRepo {
        host: "github.com".into(),
        owner: "octocat".into(),
        name: "Hello-World".into(),
    };
    let review = cx.new(|cx| PendingReview::new(repo, 1347, context, cx));
    cx.run_until_parked();
    Fixture {
        review,
        transport,
        _root: root,
    }
}

/// The operation names and variables of the GraphQL requests sent, in order.
fn sent(fixture: &Fixture) -> Vec<(String, Value)> {
    fixture
        .transport
        .requests()
        .iter()
        .filter(|request| request.url().path() == "/graphql")
        .map(|request| {
            let body: Value = serde_json::from_slice(request.body_bytes()).unwrap();
            (
                body["operationName"].as_str().unwrap().to_owned(),
                body["variables"].clone(),
            )
        })
        .filter(|(operation, _)| operation != "PendingReview")
        .collect()
}

fn count(fixture: &Fixture, cx: &mut TestAppContext) -> usize {
    fixture.review.read_with(cx, PendingReview::comment_count)
}

#[gpui::test]
fn comments_show_at_once_and_wait_for_the_review_they_start(cx: &mut TestAppContext) {
    let fixture = open(
        cx,
        vec![
            read(false),
            graphql(
                "AddPullRequestReview",
                json!({ "pullRequestId": PULL, "commitOid": HEAD, "threads": [{
                    "path": "src/backoff.rs", "line": 12, "side": "RIGHT",
                    "startLine": 10, "startSide": "RIGHT", "body": "Should this back off longer?" }] }),
                200,
                json!({ "addPullRequestReview": { "pullRequestReview": {
                    "id": REVIEW, "databaseId": 9009, "state": "PENDING" } } }),
            ),
            graphql(
                "AddPullRequestReviewThread",
                json!({ "reviewId": REVIEW, "path": "README.md", "line": 3, "side": "LEFT",
                    "body": "Typo" }),
                200,
                json!({ "addPullRequestReviewThread": { "thread": { "id": "PRRT_2",
                    "comments": { "nodes": [{ "id": "PRRC_2", "databaseId": 2 }] } } } }),
            ),
            read(true),
            read(true),
        ],
    );
    assert_eq!(count(&fixture, cx), 0);

    fixture.review.update(cx, |review, cx| {
        review.add_comment(first_thread(), cx).unwrap();
        review.add_comment(second_thread(), cx).unwrap();
    });

    assert_eq!(count(&fixture, cx), 2, "both show before GitHub answers");
    let comments = fixture.review.read_with(cx, PendingReview::comments);
    assert!(comments.iter().all(is_unconfirmed_comment));
    let bodies: Vec<&str> = comments
        .iter()
        .map(|comment| comment.body.as_str())
        .collect();
    assert_eq!(bodies, ["Should this back off longer?", "Typo"]);
    assert!(fixture.review.read_with(cx, PendingReview::has_review));
    advance(cx, 5_000);
    assert_eq!(
        sent(&fixture),
        [
            (
                "AddPullRequestReview".to_owned(),
                json!({ "pullRequestId": PULL, "commitOid": HEAD, "threads": [{
                    "path": "src/backoff.rs", "line": 12, "side": "RIGHT",
                    "startLine": 10, "startSide": "RIGHT", "body": "Should this back off longer?" }] })
            ),
            (
                "AddPullRequestReviewThread".to_owned(),
                json!({ "reviewId": REVIEW, "path": "README.md", "line": 3, "side": "LEFT",
                    "body": "Typo" })
            ),
        ],
        "the second comment waited for the review's id"
    );
    let comments = fixture.review.read_with(cx, PendingReview::comments);
    assert_eq!(comments.len(), 2);
    assert!(
        !comments.iter().any(is_unconfirmed_comment),
        "GitHub's copies replaced the shown ones"
    );
    assert!(
        fixture.transport.unused().is_empty(),
        "{:?}",
        fixture.transport.unused()
    );
}

/// The review lives on GitHub: a new model (a restart) shows its comments and submits it as one
/// review. Submitting shows at once.
#[gpui::test]
fn a_review_from_before_a_restart_submits_as_one_review(cx: &mut TestAppContext) {
    let fixture = open(
        cx,
        vec![
            read(true),
            graphql(
                "SubmitPullRequestReview",
                json!({ "reviewId": REVIEW, "event": "REQUEST_CHANGES",
                    "body": "Two things before this goes in." }),
                200,
                json!({ "submitPullRequestReview": { "pullRequestReview": {
                    "id": REVIEW, "state": "CHANGES_REQUESTED",
                    "submittedAt": "2026-12-05T10:00:00Z" } } }),
            ),
            read(false),
        ],
    );
    let events = record_events(&fixture.review, cx);
    assert_eq!(count(&fixture, cx), 2, "the comments came back");

    fixture.review.update(cx, |review, cx| {
        review
            .submit(
                ReviewEvent::RequestChanges,
                "Two things before this goes in.\n",
                cx,
            )
            .unwrap();
    });

    assert_eq!(
        fixture
            .review
            .read_with(cx, |review, _| review.submitting()),
        Some(ReviewEvent::RequestChanges),
        "marked submitting in the same frame"
    );
    assert!(!fixture.review.read_with(cx, PendingReview::has_review));
    advance(cx, 5_000);
    assert_eq!(
        sent(&fixture),
        [(
            "SubmitPullRequestReview".to_owned(),
            json!({ "reviewId": REVIEW, "event": "REQUEST_CHANGES",
                "body": "Two things before this goes in." })
        )]
    );
    assert_eq!(
        events.lock().as_slice(),
        [PendingReviewEvent::Submitted(ReviewEvent::RequestChanges)]
    );
    assert_eq!(
        fixture
            .review
            .read_with(cx, |review, _| review.submitting()),
        None
    );
    assert_eq!(count(&fixture, cx), 0);
    assert!(
        fixture.transport.unused().is_empty(),
        "{:?}",
        fixture.transport.unused()
    );
}

#[gpui::test]
fn approving_without_comments_is_one_call(cx: &mut TestAppContext) {
    let fixture = open(
        cx,
        vec![
            read(false),
            graphql(
                "AddPullRequestReview",
                json!({ "pullRequestId": PULL, "commitOid": HEAD, "event": "APPROVE" }),
                200,
                json!({ "addPullRequestReview": { "pullRequestReview": {
                    "id": "PRR_10", "databaseId": 10, "state": "APPROVED" } } }),
            ),
            read(false),
        ],
    );
    let events = record_events(&fixture.review, cx);

    fixture.review.update(cx, |review, cx| {
        review.submit(ReviewEvent::Approve, "", cx).unwrap();
    });
    advance(cx, 5_000);

    assert_eq!(
        sent(&fixture),
        [(
            "AddPullRequestReview".to_owned(),
            json!({ "pullRequestId": PULL, "commitOid": HEAD, "event": "APPROVE" })
        )]
    );
    assert_eq!(
        events.lock().as_slice(),
        [PendingReviewEvent::Submitted(ReviewEvent::Approve)]
    );
}

#[gpui::test]
fn discarding_removes_the_review_at_once(cx: &mut TestAppContext) {
    let fixture = open(
        cx,
        vec![
            read(true),
            graphql(
                "DeletePullRequestReview",
                json!({ "reviewId": REVIEW }),
                200,
                json!({ "deletePullRequestReview": { "pullRequestReview": { "id": REVIEW } } }),
            ),
            read(false),
        ],
    );
    let events = record_events(&fixture.review, cx);

    fixture
        .review
        .update(cx, |review, cx| review.discard(cx).unwrap());

    assert_eq!(count(&fixture, cx), 0, "gone before GitHub answers");
    advance(cx, 5_000);
    assert_eq!(
        sent(&fixture),
        [(
            "DeletePullRequestReview".to_owned(),
            json!({ "reviewId": REVIEW })
        )]
    );
    assert_eq!(events.lock().as_slice(), [PendingReviewEvent::Discarded]);
    assert_eq!(count(&fixture, cx), 0);
}

/// A start GitHub refuses rolls back its comment and drops what waited for it, with the
/// reason for where the user acted: each comment on lines comes back with its text,
/// and the review's failure is reported too.
#[gpui::test]
fn a_failed_start_rolls_back_what_waited_for_it(cx: &mut TestAppContext) {
    let fixture = open(
        cx,
        vec![
            read(false),
            json!({
                "request": { "method": "POST", "url": "https://api.github.com/graphql",
                    "body": { "operationName": "AddPullRequestReview" } },
                "response": { "status": 502, "body": { "message": "Server Error" } }
            }),
        ],
    );
    let events = record_events(&fixture.review, cx);

    fixture.review.update(cx, |review, cx| {
        review.add_comment(first_thread(), cx).unwrap();
        review.add_comment(second_thread(), cx).unwrap();
    });
    assert_eq!(count(&fixture, cx), 2);
    advance(cx, 5_000);

    assert_eq!(count(&fixture, cx), 0);
    assert_eq!(
        events.lock().as_slice(),
        [
            PendingReviewEvent::CommentFailed {
                thread: second_thread(),
                error: WriteError::Unavailable,
            },
            // GitHub's 502 says nothing of whether it made the comment.
            PendingReviewEvent::CommentUnsure {
                thread: first_thread(),
                error: WriteError::Unavailable,
            },
            PendingReviewEvent::Failed(WriteError::Unavailable),
        ]
    );
    assert_eq!(
        sent(&fixture).len(),
        1,
        "the waiting comment was never sent"
    );
}

// ---------------------------------------------------------------------------------------
// A review started while another session submits or discards it

const THREAD: &str = "PRRT_kwDOAAABmc000001";
const REPLY: &str = "Capped at a second now.";

fn reply_exchange(review: &str) -> Value {
    graphql(
        "AddPullRequestReviewThreadReply",
        json!({ "reviewId": review, "threadId": THREAD, "body": REPLY }),
        200,
        json!({ "addPullRequestReviewThreadReply": { "comment": {
            "id": "PRRC_9", "databaseId": 9 } } }),
    )
}

fn start_exchange(review: &str) -> Value {
    graphql(
        "AddPullRequestReview",
        json!({ "pullRequestId": PULL, "commitOid": HEAD }),
        200,
        json!({ "addPullRequestReview": { "pullRequestReview": {
            "id": review, "databaseId": 9010, "state": "PENDING" } } }),
    )
}

fn reply(fixture: &Fixture, cx: &mut TestAppContext) {
    fixture.review.update(cx, |review, cx| {
        review.reply(THREAD, "src/backoff.rs", REPLY, cx).unwrap();
    });
}

/// A reply before the review was ever read (its panel never opened, nothing cached) is
/// not refused: the review is read once, and with none on GitHub one is started, then the
/// reply goes into it.
#[gpui::test]
fn a_reply_before_the_review_was_read_reads_it_then_starts_one(cx: &mut TestAppContext) {
    let fixture = open_hidden(
        cx,
        vec![
            read(false),
            start_exchange("PRR_new"),
            reply_exchange("PRR_new"),
            read(true),
            read(true),
        ],
    );
    let events = record_events(&fixture.review, cx);
    assert!(!fixture.review.read_with(cx, PendingReview::is_ready));

    reply(&fixture, cx);
    advance(cx, 5_000);

    assert_eq!(
        sent(&fixture),
        [
            (
                "AddPullRequestReview".to_owned(),
                json!({ "pullRequestId": PULL, "commitOid": HEAD })
            ),
            (
                "AddPullRequestReviewThreadReply".to_owned(),
                json!({ "reviewId": "PRR_new", "threadId": THREAD, "body": REPLY })
            ),
        ]
    );
    let reads = fixture
        .transport
        .requests()
        .iter()
        .filter(|request| {
            String::from_utf8_lossy(request.body_bytes()).contains("\"PendingReview\"")
        })
        .count();
    assert!(
        reads >= 1,
        "the review was read before anything was started"
    );
    assert_eq!(events.lock().as_slice(), []);
}

/// When the unread review already exists on GitHub (from another session), the reply
/// goes into it: a second pending review would be refused.
#[gpui::test]
fn a_reply_before_the_review_was_read_goes_into_the_one_github_has(cx: &mut TestAppContext) {
    let fixture = open_hidden(cx, vec![read(true), reply_exchange(REVIEW), read(true)]);
    let events = record_events(&fixture.review, cx);

    reply(&fixture, cx);
    advance(cx, 5_000);

    assert_eq!(
        sent(&fixture),
        [(
            "AddPullRequestReviewThreadReply".to_owned(),
            json!({ "reviewId": REVIEW, "threadId": THREAD, "body": REPLY })
        )]
    );
    assert_eq!(events.lock().as_slice(), []);
}

/// A reply that cannot go (here the review cannot be read: no access) comes back
/// with its text, so the page can put it back under its thread.
#[gpui::test]
fn a_reply_that_cannot_go_comes_back_with_its_text(cx: &mut TestAppContext) {
    let fixture = open_hidden(
        cx,
        vec![json!({
            "request": { "method": "POST", "url": "https://api.github.com/graphql",
                "body": { "operationName": "PendingReview" } },
            "response": { "status": 403, "body": { "message": "Resource not accessible" } }
        })],
    );
    let events = record_events(&fixture.review, cx);

    reply(&fixture, cx);
    advance(cx, 5_000);

    assert_eq!(sent(&fixture), [], "nothing was started");
    assert_eq!(
        events.lock().as_slice(),
        [
            PendingReviewEvent::ReplyFailed {
                thread_id: THREAD.to_owned(),
                body: REPLY.to_owned(),
                error: WriteError::NoAccess,
            },
            PendingReviewEvent::Failed(WriteError::NoAccess),
        ]
    );
}

/// A reply GitHub refuses after it was sent also comes back with its text.
#[gpui::test]
fn a_refused_reply_comes_back_with_its_text(cx: &mut TestAppContext) {
    let fixture = open(
        cx,
        vec![
            read(true),
            json!({
                "request": { "method": "POST", "url": "https://api.github.com/graphql",
                    "body": { "operationName": "AddPullRequestReviewThreadReply" } },
                "response": { "status": 403, "body": { "message": "Resource not accessible" } }
            }),
        ],
    );
    let events = record_events(&fixture.review, cx);

    reply(&fixture, cx);
    advance(cx, 5_000);

    assert_eq!(
        events.lock().as_slice(),
        [PendingReviewEvent::ReplyFailed {
            thread_id: THREAD.to_owned(),
            body: REPLY.to_owned(),
            error: WriteError::NoAccess,
        }]
    );
}

/// A reply answered by a server error may be on GitHub: it comes back as unsure,
/// for the page to look before it hands the text back (as a comment on lines does).
#[gpui::test]
fn a_reply_without_a_clear_answer_comes_back_unsure(cx: &mut TestAppContext) {
    let fixture = open(
        cx,
        vec![
            read(true),
            json!({
                "request": { "method": "POST", "url": "https://api.github.com/graphql",
                    "body": { "operationName": "AddPullRequestReviewThreadReply" } },
                "response": { "status": 502, "body": { "message": "Server Error" } }
            }),
        ],
    );
    let events = record_events(&fixture.review, cx);
    // The reply goes at a known moment, which the event carries: what to look for after.
    let at = chrono::DateTime::from_timestamp(1_796_378_400, 0).unwrap();
    lycoris_state::wall_clock::pin(Some(at));

    reply(&fixture, cx);
    lycoris_state::wall_clock::pin(None);
    advance(cx, 5_000);

    assert_eq!(
        events.lock().as_slice(),
        [PendingReviewEvent::ReplyUnsure {
            thread_id: THREAD.to_owned(),
            body: REPLY.to_owned(),
            sent: at,
            error: WriteError::Unavailable,
        }]
    );
}

/// A review submitted on github.com meanwhile is not written to again: the next
/// read shows none, and the next comment starts a new review.
#[gpui::test]
fn a_review_submitted_on_github_is_not_written_to_again(cx: &mut TestAppContext) {
    let fixture = open(
        cx,
        vec![
            read(true),
            read(false),
            graphql(
                "AddPullRequestReview",
                json!({ "pullRequestId": PULL, "commitOid": HEAD, "threads": [{
                    "path": "src/backoff.rs", "line": 12, "side": "RIGHT",
                    "startLine": 10, "startSide": "RIGHT", "body": "Should this back off longer?" }] }),
                200,
                json!({ "addPullRequestReview": { "pullRequestReview": {
                    "id": "PRR_new", "databaseId": 9010, "state": "PENDING" } } }),
            ),
            read(true),
        ],
    );
    assert!(fixture.review.read_with(cx, PendingReview::has_review));
    let sync = fixture
        .review
        .read_with(cx, |review, _| review.sync().clone());
    sync.update(cx, lycoris_state::ScopeSync::refresh);
    advance(cx, 5_000);
    assert!(
        !fixture.review.read_with(cx, PendingReview::has_review),
        "submitted on github.com"
    );

    fixture.review.update(cx, |review, cx| {
        review.add_comment(first_thread(), cx).unwrap();
    });
    advance(cx, 5_000);

    let operations: Vec<String> = sent(&fixture)
        .into_iter()
        .map(|(operation, _)| operation)
        .collect();
    assert_eq!(
        operations,
        ["AddPullRequestReview"],
        "a new review, not a thread on the submitted one"
    );
}

/// Discard while the review is being started deletes it once GitHub has made it,
/// instead of leaving an empty pending review behind.
#[gpui::test]
fn discarding_while_the_review_starts_deletes_it_once_made(cx: &mut TestAppContext) {
    let fixture = open(
        cx,
        vec![
            read(false),
            graphql(
                "AddPullRequestReview",
                json!({ "pullRequestId": PULL, "commitOid": HEAD, "threads": [{
                    "path": "src/backoff.rs", "line": 12, "side": "RIGHT",
                    "startLine": 10, "startSide": "RIGHT", "body": "Should this back off longer?" }] }),
                200,
                json!({ "addPullRequestReview": { "pullRequestReview": {
                    "id": "PRR_new", "databaseId": 9010, "state": "PENDING" } } }),
            ),
            graphql(
                "DeletePullRequestReview",
                json!({ "reviewId": "PRR_new" }),
                200,
                json!({ "deletePullRequestReview": { "pullRequestReview": { "id": "PRR_new" } } }),
            ),
            read(false),
            read(false),
        ],
    );
    let events = record_events(&fixture.review, cx);

    fixture.review.update(cx, |review, cx| {
        review.add_comment(first_thread(), cx).unwrap();
        review.add_comment(second_thread(), cx).unwrap();
        review.discard(cx).unwrap();
    });
    advance(cx, 5_000);

    let operations: Vec<String> = sent(&fixture)
        .into_iter()
        .map(|(operation, _)| operation)
        .collect();
    assert_eq!(
        operations,
        ["AddPullRequestReview", "DeletePullRequestReview"],
        "the second comment never went; the started review was deleted"
    );
    assert_eq!(events.lock().as_slice(), [PendingReviewEvent::Discarded]);
    assert_eq!(count(&fixture, cx), 0);
}

// ---------------------------------------------------------------------------------------

/// GitHub answers the start with a 2xx that names no review (`addPullRequestReview: null`):
/// nothing that waited for the review is dropped silently (and debug builds do not panic).
/// The waiting reply comes back with its text, the start is reported failed with
/// `WriteError::Incomplete`, and nothing else is sent.
#[gpui::test]
fn a_start_answered_without_a_review_id_hands_back_what_waited(cx: &mut TestAppContext) {
    let fixture = open(
        cx,
        vec![
            read(false),
            graphql(
                "AddPullRequestReview",
                json!({ "pullRequestId": PULL, "commitOid": HEAD }),
                200,
                json!({ "addPullRequestReview": null }),
            ),
        ],
    );
    // Intentional: omit the post-write PendingReview refetch so the test can observe that the
    // first comment stays pending while the waiting second comment is dropped.
    fixture.transport.allow_unmatched(
        "post-write PendingReview refetch omitted so the accepted first comment stays pending",
    );
    let events = record_events(&fixture.review, cx);

    fixture.review.update(cx, |review, cx| {
        review.add_comment(first_thread(), cx).unwrap();
        review.add_comment(second_thread(), cx).unwrap();
    });
    reply(&fixture, cx);
    advance(cx, 5_000);

    // The waiting comment on lines comes back with its text; the first one, which
    // may be on GitHub, is not handed back.
    assert_eq!(
        events.lock().as_slice(),
        [
            PendingReviewEvent::CommentFailed {
                thread: second_thread(),
                error: WriteError::Incomplete,
            },
            PendingReviewEvent::ReplyFailed {
                thread_id: THREAD.to_owned(),
                body: REPLY.to_owned(),
                error: WriteError::Incomplete,
            },
            PendingReviewEvent::Failed(WriteError::Incomplete),
        ]
    );
    assert_eq!(
        sent(&fixture)
            .iter()
            .map(|(operation, _)| operation.as_str())
            .collect::<Vec<_>>(),
        ["AddPullRequestReview"],
        "nothing that waited for the review was sent into no review"
    );
    // The first comment went with the accepted start and may be on GitHub: it stays shown
    // until the scope reads the review again (it refetches after every write).
    assert_eq!(
        count(&fixture, cx),
        1,
        "the waiting second comment is no longer pending"
    );
}
