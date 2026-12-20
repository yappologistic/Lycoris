//! The viewer's pending review: read and decoded (also from the cached body), and every review
//! write's exact request.

use lycoris_github::{
    DiffSide, Fetched, FromBody, NewReviewThread, PendingReviewState, PullNodeId, RepoRef,
    ReviewEvent, ReviewNodeId, ReviewWriteAnswer, ThreadNodeId, WriteRequest,
};

use crate::support::{self, assert_finished, run};

const PULL: &str = "PR_kwDOAAABmc5xyz01";
const HEAD: &str = "6dcb09b5b57875f334f61aebed695e2e4193db5e";
const REVIEW: &str = "PRR_kwDOAAABmc000009";

#[test]
fn the_pending_review_is_read_with_its_comments_and_decodes_again_from_the_cache() {
    let (client, replay) = support::client("reviews_pending");
    let repo = RepoRef::new("octocat", "Hello-World");

    let Fetched::Fresh { value, body, .. } = run(client.pending_review(&repo, 1347)).unwrap()
    else {
        panic!("GraphQL answers are always fresh");
    };
    let Fetched::Fresh { value: none, .. } = run(client.pending_review(&repo, 1347)).unwrap()
    else {
        panic!("GraphQL answers are always fresh");
    };

    assert_finished(&replay);
    assert_eq!(value.pull_id, PULL);
    assert_eq!(value.head, HEAD);
    let review = value.review.as_ref().unwrap();
    assert_eq!(review.id, REVIEW);
    assert_eq!(review.comment_count, 2);
    assert_eq!(review.commit.as_deref(), Some(HEAD));
    let [range, reply] = review.comments.as_slice() else {
        panic!("two comments: {:?}", review.comments);
    };
    assert_eq!(range.path, "src/backoff.rs");
    assert_eq!((range.start_line, range.line), (Some(10), Some(12)));
    assert_eq!(range.reply_to, None);
    assert!(reply.outdated);
    assert_eq!(reply.shown_line(), Some(3), "outdated: its original line");
    assert_eq!(reply.reply_to.as_deref(), Some("PRRC_kwDOAAABmc000001"));
    assert_eq!(PendingReviewState::from_body(&body).unwrap(), value);
    assert_eq!(none.review, None);
    assert_eq!(none.pull_id, PULL);
}

#[test]
fn review_writes_send_the_documented_mutations_exactly() {
    let (client, replay) = support::client("reviews_writes");
    let first = NewReviewThread {
        path: "src/backoff.rs".into(),
        line: 12,
        side: DiffSide::Right,
        start_line: Some(10),
        start_side: Some(DiffSide::Right),
        body: "Should this back off longer?".into(),
    };
    let one_line = NewReviewThread {
        path: "README.md".into(),
        line: 3,
        side: DiffSide::Left,
        start_line: None,
        // A start side without a start line is left out.
        start_side: Some(DiffSide::Left),
        body: "Typo".into(),
    };
    let (pull, review) = (PullNodeId::new(PULL), ReviewNodeId::new(REVIEW));
    let writes = [
        WriteRequest::start_review(&pull, HEAD, Some(&first)),
        WriteRequest::add_review_thread(&review, &one_line),
        WriteRequest::add_review_reply(
            &review,
            &ThreadNodeId::new("PRRT_kwDOAAABmc000001"),
            "Agreed with the above.",
        ),
        WriteRequest::submit_review(
            &review,
            ReviewEvent::RequestChanges,
            "Two things before this goes in.",
        ),
        WriteRequest::review_now(&pull, HEAD, ReviewEvent::Approve, ""),
        WriteRequest::discard_review(&ReviewNodeId::new("PRR_kwDOAAABmc000011")),
    ];
    let answers: Vec<ReviewWriteAnswer> = writes
        .iter()
        .map(|write| ReviewWriteAnswer::from_body(&run(client.write(write)).unwrap()).unwrap())
        .collect();

    assert_finished(&replay);
    let bodies: Vec<serde_json::Value> = replay
        .requests()
        .iter()
        .map(|request| serde_json::from_slice(request.body_bytes()).unwrap())
        .collect();
    let expected = [
        (
            "AddPullRequestReview",
            serde_json::json!({
                "pullRequestId": PULL,
                "commitOid": HEAD,
                "threads": [{
                    "path": "src/backoff.rs", "line": 12, "side": "RIGHT",
                    "startLine": 10, "startSide": "RIGHT",
                    "body": "Should this back off longer?",
                }],
            }),
        ),
        (
            "AddPullRequestReviewThread",
            serde_json::json!({
                "reviewId": REVIEW, "path": "README.md", "line": 3, "side": "LEFT", "body": "Typo",
            }),
        ),
        (
            "AddPullRequestReviewThreadReply",
            serde_json::json!({
                "reviewId": REVIEW,
                "threadId": "PRRT_kwDOAAABmc000001",
                "body": "Agreed with the above.",
            }),
        ),
        (
            "SubmitPullRequestReview",
            serde_json::json!({
                "reviewId": REVIEW,
                "event": "REQUEST_CHANGES",
                "body": "Two things before this goes in.",
            }),
        ),
        (
            "AddPullRequestReview",
            serde_json::json!({ "pullRequestId": PULL, "commitOid": HEAD, "event": "APPROVE" }),
        ),
        (
            "DeletePullRequestReview",
            serde_json::json!({ "reviewId": "PRR_kwDOAAABmc000011" }),
        ),
    ];
    assert_eq!(bodies.len(), expected.len());
    for (body, (operation, variables)) in bodies.iter().zip(expected) {
        assert_eq!(body["operationName"], operation);
        assert_eq!(body["variables"], variables, "{operation}");
        assert!(
            body["query"]
                .as_str()
                .is_some_and(|query| query.contains(&format!("mutation {operation}"))),
            "{operation} sends its document"
        );
    }
    assert_eq!(answers[0].review_id.as_deref(), Some(REVIEW));
    assert_eq!(answers[0].review_state.as_deref(), Some("PENDING"));
    assert_eq!(
        answers[1].thread_id.as_deref(),
        Some("PRRT_kwDOAAABmc000093")
    );
    assert_eq!(
        answers[1].comment_id.as_deref(),
        Some("PRRC_kwDOAAABmc000093")
    );
    assert_eq!(
        answers[2].comment_id.as_deref(),
        Some("PRRC_kwDOAAABmc000092")
    );
    assert_eq!(
        answers[3].review_state.as_deref(),
        Some("CHANGES_REQUESTED")
    );
    assert_eq!(answers[4].review_state.as_deref(), Some("APPROVED"));
}

/// Dismissing a review sends `dismissPullRequestReview` with the review's node id and the
/// message GitHub requires
/// (<https://docs.github.com/en/graphql/reference/mutations#dismisspullrequestreview>).
#[test]
fn dismissing_a_review_sends_its_id_and_the_reason() {
    let replay = std::sync::Arc::new(
        lycoris_github::ReplayTransport::from_json(
            &serde_json::json!({ "exchanges": [{
                "request": {
                    "method": "POST",
                    "url": "https://api.github.com/graphql",
                    "body": {
                        "operationName": "DismissPullRequestReview",
                        "variables": {
                            "reviewId": "PRR_kwDOAAABmc000001",
                            "message": "Approved before the API change",
                        },
                    },
                },
                "response": {
                    "status": 200,
                    "body": { "data": { "dismissPullRequestReview": { "pullRequestReview": {
                        "id": "PRR_kwDOAAABmc000001", "state": "DISMISSED",
                    } } } },
                },
            }] })
            .to_string(),
        )
        .unwrap(),
    );
    let client = lycoris_github::Client::new(
        lycoris_github::Host::new("github.com").unwrap(),
        lycoris_github::Secret::new(support::TOKEN.to_owned()),
        replay.clone(),
    );
    let review = ReviewNodeId::new("PRR_kwDOAAABmc000001");

    run(client.write(&WriteRequest::dismiss_review(
        &review,
        "Approved before the API change",
    )))
    .unwrap();

    assert_finished(&replay);
    let body: serde_json::Value =
        serde_json::from_slice(replay.requests()[0].body_bytes()).unwrap();
    let query = body["query"].as_str().unwrap();
    assert!(
        query.contains("mutation DismissPullRequestReview"),
        "{query}"
    );
    assert!(
        query.contains(
            "dismissPullRequestReview(input: { pullRequestReviewId: $reviewId, message: $message })"
        ),
        "the review and the message go into the input: {query}"
    );
}
