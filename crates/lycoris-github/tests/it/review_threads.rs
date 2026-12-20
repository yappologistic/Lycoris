//! Review threads: every page read and decoded (resolved, outdated, hidden, replies), the
//! cached body decoding to the same value, and each thread write's exact request.

use lycoris_github::{
    CommentNodeId, DiffSide, Fetched, FromBody, HideReason, ReactionContent, RepoRef,
    ReviewThreads, ThreadNodeId, WriteRequest,
};

use crate::support::{self, assert_finished, run};

#[test]
fn threads_are_read_over_every_page_and_decoded_as_github_reports_them() {
    let (client, replay) = support::client("review_threads");
    let repo = RepoRef::new("octocat", "Hello-World");
    let Fetched::Fresh { value, body, .. } = run(client.review_threads(&repo, 1347)).unwrap()
    else {
        panic!("GraphQL answers are always fresh");
    };
    assert_finished(&replay);
    assert_eq!(value.total, 3);
    assert_eq!(value.threads.len(), 3, "the second page is read");

    let open = &value.threads[0];
    assert!(!open.resolved && !open.outdated);
    assert_eq!(open.path, "src/backoff.rs");
    assert_eq!(open.shown_line(), Some(12));
    assert_eq!(open.side, DiffSide::Right);
    assert!(open.viewer_can_resolve && !open.viewer_can_unresolve);
    assert_eq!(open.review_id(), Some("PRR_kwDOAAABmc000001"));
    assert_eq!(open.comments.len(), 2);
    assert!(!open.comments[0].is_reply && open.comments[1].is_reply);
    assert_eq!(open.comments[0].database_id, Some(2_000_001));
    assert_eq!(
        open.comments[0].reactions.len(),
        1,
        "groups nobody chose drop"
    );
    assert_eq!(
        open.comments[0].reactions[0].content,
        ReactionContent::ThumbsUp
    );
    assert!(open.comments[1].viewer_did_author && open.comments[1].viewer_can_delete);
    assert!(open.has_comment_by("OCTOCAT") && open.viewer_commented());

    let outdated = &value.threads[1];
    assert!(outdated.outdated);
    assert_eq!(outdated.line, None, "the line is gone from the head");
    assert_eq!(
        outdated.shown_line(),
        Some(40),
        "shown against its original line"
    );
    assert_eq!(outdated.shown_start_line(), Some(38));
    assert_eq!(outdated.comments[1].minimized.as_deref(), Some("spam"));
    assert!(outdated.comments[1].viewer_can_unminimize);

    let resolved = &value.threads[2];
    assert!(resolved.resolved && resolved.viewer_can_unresolve);
    assert_eq!(resolved.resolved_by.as_deref(), Some("hubot"));
    assert_eq!(resolved.side, DiffSide::Left);

    assert_eq!(
        ReviewThreads::from_body(&body).unwrap(),
        value,
        "a cached body decodes to the same threads"
    );
    let (thread, index) = value.find_comment("PRRC_kwDOAAABmc000004").unwrap();
    assert_eq!((thread.id.as_str(), index), ("PRRT_kwDOAAABmc000002", 1));
}

#[test]
fn thread_writes_send_the_documented_mutations() {
    let (client, replay) = support::client("review_thread_writes");
    let writes = [
        WriteRequest::resolve_thread(&ThreadNodeId::new("PRRT_kwDOAAABmc000001")),
        WriteRequest::unresolve_thread(&ThreadNodeId::new("PRRT_kwDOAAABmc000003")),
        WriteRequest::hide_comment(
            &CommentNodeId::new("PRRC_kwDOAAABmc000003"),
            HideReason::OffTopic,
        ),
        WriteRequest::unhide_comment(&CommentNodeId::new("PRRC_kwDOAAABmc000004")),
        WriteRequest::delete_review_comment(&CommentNodeId::new("PRRC_kwDOAAABmc000002")),
    ];
    for write in &writes {
        run(client.write(write)).unwrap();
    }
    assert_finished(&replay);
    let bodies: Vec<serde_json::Value> = replay
        .requests()
        .iter()
        .map(|request| serde_json::from_slice(request.body_bytes()).unwrap())
        .collect();
    let expected = [
        (
            "ResolveReviewThread",
            serde_json::json!({ "id": "PRRT_kwDOAAABmc000001" }),
        ),
        (
            "UnresolveReviewThread",
            serde_json::json!({ "id": "PRRT_kwDOAAABmc000003" }),
        ),
        (
            "MinimizeComment",
            serde_json::json!({ "id": "PRRC_kwDOAAABmc000003", "classifier": "OFF_TOPIC" }),
        ),
        (
            "UnminimizeComment",
            serde_json::json!({ "id": "PRRC_kwDOAAABmc000004" }),
        ),
        (
            "DeleteReviewComment",
            serde_json::json!({ "id": "PRRC_kwDOAAABmc000002" }),
        ),
    ];
    assert_eq!(bodies.len(), expected.len());
    for (body, (operation, variables)) in bodies.iter().zip(expected) {
        assert_eq!(body["operationName"], operation);
        assert_eq!(body["variables"], variables, "{operation}");
        assert!(
            body["query"]
                .as_str()
                .is_some_and(|query| query.contains(operation)),
            "{operation} sends its document"
        );
    }
}
