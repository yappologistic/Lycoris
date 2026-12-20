//! A pull request's detail: the conversation (header, sidebar and every rendered timeline
//! item type), timeline paging, the cached body, commits, and the detail's writes.

use lycoris_github::{
    ApiError, CloseReason, Conversation, EventKind, Fetched, FromBody, LockReason, PullState,
    PullStateChange, PullUpdate, ReactionContent, ReferenceState, RepoRef, RequestedReviewer,
    ReviewDecision, ReviewState, ReviewerState, RollupState, Subscription, TimelineItem,
    WriteRequest,
};

use crate::support::{self, assert_finished, run};

fn hello_world() -> RepoRef {
    RepoRef::new("octocat", "Hello-World")
}

// Test code: unwraps and panics on a broken fixture.
#[cfg(test)]
fn conversation(fixture: &str) -> (Conversation, bytes::Bytes) {
    let (client, replay) = support::client(fixture);
    let Fetched::Fresh { value, etag, body } =
        run(client.pull_conversation(&hello_world(), 1347)).unwrap()
    else {
        panic!("a conversation is always fresh");
    };
    assert_eq!(etag, None, "GraphQL has no ETags");
    assert_finished(&replay);
    (value, body)
}

#[test]
fn the_header_and_sidebar_decode_with_merged_reviewers() {
    let (conversation, _) = conversation("pull_conversation");
    let pull = &conversation.pull;
    assert_eq!(pull.id, "PR_kwDOAAABmc5xyz01");
    assert_eq!(pull.number, 1347);
    assert_eq!(pull.state, PullState::Open);
    assert!(!pull.draft);
    assert_eq!(pull.locked, None);
    assert!(pull.edited);
    assert_eq!(pull.base, "main");
    assert_eq!(pull.head.branch, "fetch-scheduler");
    assert_eq!(pull.head.repo, Some(hello_world()));
    assert_eq!(pull.review_decision, Some(ReviewDecision::ReviewRequired));
    assert_eq!(pull.checks, Some(RollupState::Success));
    assert_eq!(
        (pull.additions, pull.deletions, pull.changed_files),
        (14, 6, 5)
    );
    assert_eq!((pull.commit_count, pull.comment_count), (3, 6));
    let labels: Vec<&str> = pull
        .labels
        .iter()
        .map(|label| label.name.as_str())
        .collect();
    assert_eq!(labels, ["bug", "network"]);
    assert_eq!(pull.assignees[0].login, "monalisa");
    assert_eq!(pull.milestone.as_ref().map(|m| m.number), Some(4));
    assert_eq!(pull.subscription, Some(Subscription::Subscribed));
    assert!(pull.viewer.update && pull.viewer.label && !pull.viewer.is_author);

    // mkovac approved; hubot commented and was asked again, so reads as requested; the
    // team is requested; the viewer's pending review does not count.
    let reviewers: Vec<(&str, ReviewerState)> = pull
        .reviewers
        .iter()
        .map(|reviewer| (reviewer.reviewer.display_name(), reviewer.state))
        .collect();
    assert_eq!(
        reviewers,
        [
            ("mkovac", ReviewerState::Approved),
            ("hubot", ReviewerState::Requested),
            ("Core", ReviewerState::Requested),
        ]
    );
    let [issue] = pull.linked_issues.as_slice() else {
        panic!("one closing issue, got {:?}", pull.linked_issues);
    };
    assert_eq!((issue.number, issue.is_pull), (1340, false));
    assert_eq!(issue.state, ReferenceState::Open);

    let thumbs = pull.reactions[0];
    assert_eq!(thumbs.content, ReactionContent::ThumbsUp);
    assert_eq!((thumbs.count, thumbs.viewer_reacted), (2, true));
    assert_eq!(
        pull.reactions.len(),
        2,
        "reactions nobody chose are dropped"
    );
}

#[test]
fn every_rendered_item_type_decodes_and_the_rest_are_skipped() {
    let (conversation, _) = conversation("pull_conversation");
    let items = &conversation.timeline;
    // 31 nodes: one unknown type, one null node and one reference by an invisible commit
    // are left out.
    assert_eq!(items.len(), 28);
    assert!(conversation.timeline_complete);

    let TimelineItem::Comment(first) = &items[0] else {
        panic!("a comment first, got {:?}", items[0]);
    };
    assert_eq!(first.database_id, Some(1_000_001));
    assert!(!first.viewer_did_author);
    assert!(
        first
            .body_html
            .starts_with("<p dir=\"auto\">Should this cap"),
        "the rendered HTML comes beside the Markdown: {:?}",
        first.body_html
    );

    let TimelineItem::Review(review) = &items[1] else {
        panic!("then a review, got {:?}", items[1]);
    };
    assert_eq!(review.state, ReviewState::Approved);
    assert_eq!(review.at.to_rfc3339(), "2026-12-01T11:05:00+00:00");
    assert_eq!(review.comment_count, 2);
    assert_eq!(
        review.commit.as_deref(),
        Some("7638417db6d59f3c431d3e1f261cc637155684cd"),
        "the head it was submitted on"
    );
    assert_eq!(review.comments[0].line, Some(42));
    assert!(!review.comments[0].is_reply);
    assert!(review.comments[1].outdated && review.comments[1].is_reply);

    let TimelineItem::Commit(commit) = &items[2] else {
        panic!("then a commit, got {:?}", items[2]);
    };
    assert_eq!(commit.checks, Some(RollupState::Failure));
    assert_eq!(
        commit.author.as_ref().map(|a| a.login.as_str()),
        Some("monalisa")
    );
    let TimelineItem::Commit(anonymous) = &items[3] else {
        panic!("a second commit, got {:?}", items[3]);
    };
    assert_eq!((anonymous.author.as_ref(), anonymous.checks), (None, None));
    assert_eq!(
        anonymous.author_name.as_deref(),
        Some("Someone Without An Account")
    );

    let kinds: Vec<&EventKind> = items
        .iter()
        .filter_map(|item| match item {
            TimelineItem::Event(event) => Some(&event.kind),
            _ => None,
        })
        .collect();
    assert!(matches!(
        kinds[0],
        EventKind::ForcePushed {
            before: Some(_),
            after: Some(_)
        }
    ));
    assert!(matches!(kinds[1], EventKind::Labeled(label) if label.name == "bug"));
    assert!(matches!(kinds[2], EventKind::Unlabeled(label) if label.name == "wip"));
    assert_eq!(kinds[3], &EventKind::Assigned("monalisa".to_owned()));
    assert_eq!(kinds[4], &EventKind::Unassigned("ghost".to_owned()));
    assert!(matches!(
        kinds[5],
        EventKind::ReviewRequested(Some(RequestedReviewer::Team { slug, .. })) if slug == "core"
    ));
    assert!(matches!(
        kinds[6],
        EventKind::ReviewRequestRemoved(Some(RequestedReviewer::User(actor))) if actor.login == "hubot"
    ));
    assert_eq!(
        kinds[7],
        &EventKind::ReviewDismissed {
            reviewer: Some("mkovac".to_owned()),
            message: Some("Stale after the force push".to_owned()),
        }
    );
    let EventKind::CrossReferenced { source, will_close } = kinds[8] else {
        panic!("a cross reference, got {:?}", kinds[8]);
    };
    assert!(!will_close);
    assert_eq!(source.repository, "octo-org/tracker");
    assert_eq!(
        source.state,
        ReferenceState::ClosedIssue(Some(CloseReason::Completed))
    );
    assert!(
        matches!(kinds[9], EventKind::ReferencedByCommit { headline, .. } if headline == "Mention #1347")
    );
    assert_eq!(kinds[10], &EventKind::ConvertedToDraft);
    assert_eq!(kinds[11], &EventKind::ReadyForReview);
    assert!(matches!(kinds[12], EventKind::Renamed { from, .. } if from == "Back off fetches"));
    assert!(
        matches!(kinds[13], EventKind::BaseChanged { from, to } if from == "develop" && to == "main")
    );
    assert_eq!(kinds[14], &EventKind::Milestoned("v1.2".to_owned()));
    assert_eq!(kinds[15], &EventKind::Demilestoned("v1.1".to_owned()));
    assert_eq!(kinds[16], &EventKind::Locked(Some(LockReason::TooHeated)));
    assert_eq!(kinds[17], &EventKind::Unlocked);
    assert_eq!(kinds[18], &EventKind::Closed(None));
    assert_eq!(kinds[19], &EventKind::Reopened);
    assert!(matches!(kinds[20], EventKind::Merged { into, oid: Some(_) } if into == "main"));
    assert_eq!(
        kinds[21],
        &EventKind::HeadRefDeleted("fetch-scheduler".to_owned())
    );
    assert_eq!(kinds[22], &EventKind::HeadRefRestored);

    let TimelineItem::Comment(mine) = &items[24] else {
        panic!("the viewer's comment, got {:?}", items[24]);
    };
    assert!(mine.viewer_did_author && mine.viewer_can_update);
}

#[test]
fn long_timelines_are_read_page_by_page_and_the_body_decodes_again() {
    let (client, replay) = support::client("pull_conversation_long");
    let Fetched::Fresh { value, body, .. } =
        run(client.pull_conversation(&hello_world(), 1347)).unwrap()
    else {
        panic!("a conversation is always fresh");
    };
    assert_eq!(value.timeline.len(), 300);
    assert_eq!(value.timeline_total, 300);
    assert!(value.timeline_complete);
    // Later pages resume from the previous page's cursor (the fixture's variables).
    assert_finished(&replay);
    let afters: Vec<serde_json::Value> = replay
        .requests()
        .iter()
        .skip(1)
        .map(|request| {
            let body: serde_json::Value = serde_json::from_slice(request.body_bytes()).unwrap();
            body["variables"]["after"].clone()
        })
        .collect();
    assert_eq!(
        afters,
        [
            serde_json::Value::Null,
            "Y3Vyc29yOjEwMA==".into(),
            "Y3Vyc29yOjIwMA==".into()
        ]
    );

    let pull = &value.pull;
    assert!(pull.draft);
    assert_eq!(pull.locked, Some(LockReason::TooHeated));
    assert_eq!(pull.head.repo, None, "the fork was deleted");
    assert!(pull.cross_repository);
    assert_eq!(pull.subscription, None, "the viewer cannot subscribe");

    assert_eq!(Conversation::from_body(&body).unwrap(), value);
}

#[test]
fn a_missing_pull_request_is_not_found() {
    let replay = std::sync::Arc::new(
        lycoris_github::ReplayTransport::from_json(
            r#"{"exchanges": [{"request": {"method": "POST", "url": "https://api.github.com/graphql",
                "body": {"operationName": "PullDetail"}},
              "response": {"status": 200, "body": {"data": {"repository": {"pullRequest": null}},
                "errors": [{"type": "NOT_FOUND", "message": "Could not resolve to a PullRequest with the number of 1347."}]}}}]}"#,
        )
        .unwrap(),
    );
    let client = lycoris_github::Client::new(
        lycoris_github::Host::new("github.com").unwrap(),
        lycoris_github::Secret::new(support::TOKEN.to_owned()),
        replay.clone(),
    );
    let result = run(client.pull_conversation(&hello_world(), 1347));
    assert!(matches!(result, Err(ApiError::NotFound)), "{result:?}");
    assert_finished(&replay);
}

#[test]
fn commits_decode_with_their_checks() {
    let (client, replay) = support::client("pull_commits");
    let commits = run(client.pull_commits(&hello_world(), 1347)).unwrap();
    let headlines: Vec<&str> = commits.iter().map(|c| c.headline.as_str()).collect();
    assert_eq!(
        headlines,
        [
            "Cap retry-after at 15 minutes",
            "Show the wait in the status bar"
        ]
    );
    assert_eq!(commits[0].checks, Some(RollupState::Failure));
    assert_eq!(commits[1].author, None);
    assert_finished(&replay);
}

/// A revert is one GraphQL mutation on the merged pull request's node id; its answer names
/// the new pull request, and an answer without one (GitHub refused, or answered `null`) names
/// none.
#[test]
fn a_revert_asks_for_a_new_pull_request_and_reads_its_number() {
    let WriteRequest::GraphQl {
        operation,
        document,
        variables,
    } = WriteRequest::revert_pull_request("PR_kwDOAAABmc5xyz01")
    else {
        panic!("a revert is a GraphQL mutation");
    };
    assert_eq!(operation, "RevertPull");
    assert!(document.contains("revertPullRequest(input: { pullRequestId: $id })"));
    assert_eq!(
        variables,
        serde_json::json!({ "id": "PR_kwDOAAABmc5xyz01" })
    );
    let answer = serde_json::json!({
        "revertPullRequest": {
            "revertPullRequest": {
                "number": 1348,
                "url": "https://github.com/octocat/Hello-World/pull/1348"
            }
        }
    });
    assert_eq!(
        lycoris_github::reverted_pull_number(answer.to_string().as_bytes()),
        Some(1348)
    );
    let refused = serde_json::json!({ "revertPullRequest": null });
    assert_eq!(
        lycoris_github::reverted_pull_number(refused.to_string().as_bytes()),
        None
    );
}

#[test]
fn the_detail_writes_send_exactly_the_documented_requests() {
    let (client, replay) = support::client("pull_writes");
    let repo = hello_world();
    let writes = [
        WriteRequest::update_pull(
            &repo,
            1347,
            &PullUpdate {
                title: Some("Back off when rate limited".to_owned()),
                ..PullUpdate::default()
            },
        ),
        WriteRequest::update_pull(
            &repo,
            1347,
            &PullUpdate {
                state: Some(PullStateChange::Closed),
                base: Some("develop".to_owned()),
                ..PullUpdate::default()
            },
        ),
        WriteRequest::request_reviewers(&repo, 1347, &["mkovac".to_owned()]),
        WriteRequest::remove_reviewers(&repo, 1347, &["hubot".to_owned()], &["core".to_owned()]),
        WriteRequest::convert_to_draft("PR_kwDOAAABmc5xyz01"),
        WriteRequest::mark_ready_for_review("PR_kwDOAAABmc5xyz01"),
    ];
    for write in &writes {
        run(client.write(write)).unwrap();
    }
    let refused = run(client.write(&WriteRequest::set_subscription(
        "PR_kwDOAAABmc5xyz01",
        Subscription::Unsubscribed,
    )));
    assert!(
        matches!(&refused, Err(ApiError::Http { status, .. }) if status.as_u16() == 403),
        "a token without the notifications scope is refused: {refused:?}"
    );
    assert_finished(&replay);

    // Compared as JSON values: the order of an object's keys is not part of the request, and
    // it differs by build (GPUI turns on serde_json's `preserve_order`, so a workspace build
    // writes fields in declaration order while this crate alone writes them sorted).
    let bodies: Vec<serde_json::Value> = replay
        .requests()
        .iter()
        .take(4)
        .map(|request| serde_json::from_slice(request.body_bytes()).unwrap())
        .collect();
    assert_eq!(
        bodies,
        [
            serde_json::json!({ "title": "Back off when rate limited" }),
            serde_json::json!({ "state": "closed", "base": "develop" }),
            serde_json::json!({ "reviewers": ["mkovac"] }),
            serde_json::json!({ "reviewers": ["hubot"], "team_reviewers": ["core"] }),
        ]
    );
}

#[test]
fn queued_writes_survive_serialization() {
    // The queue stores writes as JSON across restarts; what comes back sends the same.
    let write = WriteRequest::update_pull(
        &hello_world(),
        1347,
        &PullUpdate {
            body: Some("- [x] done".to_owned()),
            ..PullUpdate::default()
        },
    );
    let stored = serde_json::to_string(&write).unwrap();
    assert_eq!(
        serde_json::from_str::<WriteRequest>(&stored).unwrap(),
        write
    );
}

#[test]
fn reviews_with_more_than_twenty_inline_comments_are_read_in_full() {
    let (client, replay) = support::client("pull_conversation_review_comments");
    let Fetched::Fresh { value, body, .. } =
        run(client.pull_conversation(&hello_world(), 1347)).unwrap()
    else {
        panic!("a conversation is always fresh");
    };
    assert_finished(&replay);
    let reviews: Vec<&lycoris_github::Review> = value
        .timeline
        .iter()
        .filter_map(|item| match item {
            TimelineItem::Review(review) => Some(review),
            _ => None,
        })
        .collect();
    let [long, short] = reviews[..] else {
        panic!("two reviews, got {}", reviews.len());
    };
    assert_eq!(long.comment_count, 145);
    let bodies: Vec<String> = long.comments.iter().map(|c| c.body.clone()).collect();
    let expected: Vec<String> = (0..145).map(|i| format!("Inline note {i}")).collect();
    assert_eq!(bodies, expected, "every comment once, oldest first");
    assert_eq!(short.comments.len(), 2);

    // Later pages continue from the previous page's cursor, for the review that has more.
    let requests: Vec<serde_json::Value> = replay
        .requests()
        .iter()
        .map(|request| serde_json::from_slice(request.body_bytes()).unwrap())
        .filter(|body: &serde_json::Value| body["operationName"] == "ReviewComments")
        .collect();
    let variables: Vec<&serde_json::Value> =
        requests.iter().map(|body| &body["variables"]).collect();
    assert_eq!(
        variables,
        [
            &serde_json::json!({"id": "PRR_long", "after": "Y3Vyc29yOnYyOpIUAA=="}),
            &serde_json::json!({"id": "PRR_long", "after": "Y3Vyc29yOnYyOpJ4AA=="}),
        ]
    );
    assert!(
        requests[0]["query"]
            .as_str()
            .is_some_and(|query| query.contains("comments(first: 100, after: $after)")),
        "the documented query is sent"
    );

    // The cached body holds the extra pages, so a conversation read from the cache is whole.
    assert_eq!(Conversation::from_body(&body).unwrap(), value);
}

/// The `pull_conversation_review_comments` scenario (`PRR_long`: 20 inline comments in the
/// timeline, then pages of 100 and 25) with `edit` applied to its exchanges.
#[cfg(test)]
fn review_comments_scenario(
    edit: impl FnOnce(&mut Vec<serde_json::Value>),
) -> (
    lycoris_github::Client,
    std::sync::Arc<lycoris_github::ReplayTransport>,
) {
    let mut scenario: serde_json::Value = serde_json::from_str(include_str!(
        "../fixtures/pull_conversation_review_comments.json"
    ))
    .unwrap();
    let exchanges = scenario["exchanges"].as_array_mut().unwrap();
    edit(exchanges);
    let replay = std::sync::Arc::new(
        lycoris_github::ReplayTransport::from_json(&scenario.to_string()).unwrap(),
    );
    let client = lycoris_github::Client::new(
        lycoris_github::Host::new("github.com").unwrap(),
        lycoris_github::Secret::new(support::TOKEN.to_owned()),
        replay.clone(),
    );
    (client, replay)
}

/// The number of inline comments each review of `conversation` holds, in timeline order.
#[cfg(test)]
fn comments_per_review(conversation: &Conversation) -> Vec<usize> {
    conversation
        .timeline
        .iter()
        .filter_map(|item| match item {
            TimelineItem::Review(review) => Some(review.comments.len()),
            _ => None,
        })
        .collect()
}

#[test]
fn a_review_deleted_before_its_next_page_keeps_the_comments_already_read() {
    // `node(id:)` for a node that no longer exists: a null node beside a NOT_FOUND error, as
    // GitHub's GraphQL reports unresolvable ids (shape taken from GitHub's usual answers, not
    // recorded live for this query).
    let (client, replay) = review_comments_scenario(|exchanges| {
        exchanges[2]["response"]["body"] = serde_json::json!({
            "data": {
                "rateLimit": { "cost": 1, "remaining": 4988, "resetAt": "2026-12-04T11:00:00Z" },
                "node": null
            },
            "errors": [{
                "type": "NOT_FOUND",
                "path": ["node"],
                "locations": [{ "line": 8, "column": 3 }],
                "message": "Could not resolve to a node with the global id of 'PRR_long'"
            }]
        });
        // Paging stops there: the second page is never asked for.
        exchanges.remove(3);
    });
    let Fetched::Fresh { value, body, .. } =
        run(client.pull_conversation(&hello_world(), 1347)).unwrap()
    else {
        panic!("a conversation is always fresh");
    };
    assert_finished(&replay);
    assert_eq!(
        comments_per_review(&value),
        [20, 2],
        "the pull request, its timeline and the review's first comments survive"
    );
    assert_eq!(Conversation::from_body(&body).unwrap(), value);
}

#[test]
fn a_follow_up_page_that_fails_keeps_the_pages_before_it() {
    let (client, replay) = review_comments_scenario(|exchanges| {
        exchanges[3]["response"] = serde_json::json!({
            "status": 502,
            "headers": { "content-type": "application/json" },
            "body": { "message": "Server Error" }
        });
    });
    let Fetched::Fresh { value, .. } = run(client.pull_conversation(&hello_world(), 1347)).unwrap()
    else {
        panic!("a conversation is always fresh");
    };
    assert_finished(&replay);
    assert_eq!(comments_per_review(&value), [120, 2]);
}

#[test]
fn a_follow_up_refused_for_the_token_fails_the_conversation() {
    // The account must sign in again: the scope has to see that, not a partial conversation.
    let (client, replay) = review_comments_scenario(|exchanges| {
        exchanges[2]["response"] = serde_json::json!({
            "status": 401,
            "headers": { "content-type": "application/json" },
            "body": { "message": "Bad credentials" }
        });
        exchanges.remove(3);
    });
    let result = run(client.pull_conversation(&hello_world(), 1347));
    assert!(matches!(result, Err(ApiError::Unauthorized)), "{result:?}");
    assert_finished(&replay);
}

/// A transport that holds `ReviewComments` requests until released, counting them, so a test
/// can see how many are in flight at once.
#[cfg(test)]
struct HeldFollowUps {
    inner: std::sync::Arc<lycoris_github::ReplayTransport>,
    release: futures::future::Shared<futures::channel::oneshot::Receiver<()>>,
    held: std::sync::atomic::AtomicUsize,
}

#[cfg(test)]
impl lycoris_github::Transport for HeldFollowUps {
    fn send(
        &self,
        request: lycoris_github::Request,
    ) -> futures::future::BoxFuture<
        'static,
        Result<lycoris_github::Response, lycoris_github::TransportError>,
    > {
        use futures::FutureExt as _;
        let inner = self.inner.clone();
        let follow_up = serde_json::from_slice::<serde_json::Value>(request.body_bytes())
            .is_ok_and(|body| body["operationName"] == "ReviewComments");
        if !follow_up {
            return inner.send(request);
        }
        self.held.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let release = self.release.clone();
        async move {
            let _ = release.await;
            inner.send(request).await
        }
        .boxed()
    }
}

#[test]
fn reviews_are_completed_concurrently() {
    use futures::FutureExt as _;
    // PRR_short gets a second page too (3 comments: 2 in the timeline, 1 after).
    let (_, replay) = review_comments_scenario(|exchanges| {
        let nodes = exchanges[1]
            .pointer_mut("/response/body/data/repository/pullRequest/timelineItems/nodes")
            .unwrap()
            .as_array_mut()
            .unwrap();
        let short = nodes
            .iter_mut()
            .find(|node| node["id"] == "PRR_short")
            .unwrap();
        short["comments"]["totalCount"] = serde_json::json!(3);
        short["comments"]["pageInfo"]["hasNextPage"] = serde_json::json!(true);
        let mut more = exchanges[3].clone();
        more["request"]["body"]["variables"] =
            serde_json::json!({ "id": "PRR_short", "after": "Y3Vyc29yOnYyOpICAA==" });
        let node = more.pointer_mut("/response/body/data/node").unwrap();
        node["id"] = serde_json::json!("PRR_short");
        node["comments"]["totalCount"] = serde_json::json!(3);
        node["comments"]["nodes"]
            .as_array_mut()
            .unwrap()
            .truncate(1);
        exchanges.push(more);
    });
    let (release, released) = futures::channel::oneshot::channel();
    let transport = std::sync::Arc::new(HeldFollowUps {
        inner: replay.clone(),
        release: released.shared(),
        held: std::sync::atomic::AtomicUsize::new(0),
    });
    let client = lycoris_github::Client::new(
        lycoris_github::Host::new("github.com").unwrap(),
        lycoris_github::Secret::new(support::TOKEN.to_owned()),
        transport.clone(),
    );
    let repo = hello_world();
    let mut read = std::pin::pin!(client.pull_conversation(&repo, 1347));
    let mut context = std::task::Context::from_waker(futures::task::noop_waker_ref());
    assert!(read.as_mut().poll(&mut context).is_pending());
    assert_eq!(
        transport.held.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "both reviews' first follow-up pages are in flight together"
    );
    release.send(()).unwrap();
    let Fetched::Fresh { value, .. } = run(read).unwrap() else {
        panic!("a conversation is always fresh");
    };
    assert_finished(&replay);
    assert_eq!(comments_per_review(&value), [145, 3]);
}

#[test]
fn re_requesting_a_review_posts_the_login_to_the_rerequest_endpoint() {
    let (client, replay) = support::client("pull_rerequest_review");
    let repo = hello_world();
    run(client.write(&WriteRequest::re_request_review(&repo, 1347, "mkovac"))).unwrap();
    let refused = run(client.write(&WriteRequest::re_request_review(&repo, 1347, "stranger")));
    assert!(
        matches!(&refused, Err(ApiError::Validation { messages }) if messages[0].contains("collaborators")),
        "a login that cannot review is refused with GitHub's reason: {refused:?}"
    );
    assert_finished(&replay);
    let request = &replay.requests()[0];
    assert_eq!(request.method().as_str(), "POST");
    assert_eq!(
        request.url().path(),
        "/repos/octocat/Hello-World/pulls/1347/requested_reviewers/rerequest"
    );
    let body: serde_json::Value = serde_json::from_slice(request.body_bytes()).unwrap();
    assert_eq!(body, serde_json::json!({ "reviewers": ["mkovac"] }));
}

/// The `pull_conversation` fixture's detail decoded from the cache form, after `edit` changed
/// its raw `PullDetail` data.
#[cfg(test)]
fn pull_edited(edit: impl FnOnce(&mut serde_json::Value)) -> lycoris_github::PullDetail {
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("../fixtures/pull_conversation.json")).unwrap();
    let data = |index: usize| fixture["exchanges"][index]["response"]["body"]["data"].clone();
    let mut pull = data(0);
    edit(&mut pull);
    let body = serde_json::json!({ "pull": pull, "timeline": [data(1)] });
    Conversation::from_body(body.to_string().as_bytes())
        .unwrap()
        .pull
}

#[test]
fn only_reviewers_github_would_accept_can_be_re_requested() {
    use lycoris_github::{Actor, AuthorAssociation, Reviewer};
    // The fixture: monalisa (a member) opened it, the viewer may update it, mkovac
    // (a collaborator) approved, hubot has an open request, the team "core" too.
    let pull = pull_edited(|_| {});
    let named = |name: &str| {
        pull.reviewers
            .iter()
            .find(|known| known.reviewer.display_name() == name)
            .unwrap()
            .clone()
    };
    let mkovac = named("mkovac");
    assert_eq!(mkovac.association, Some(AuthorAssociation::Collaborator));
    assert!(!mkovac.bot);
    assert!(mkovac.can_re_request(&pull));
    assert!(!named("hubot").can_re_request(&pull), "already requested");
    assert!(!named("Core").can_re_request(&pull), "a team");

    let person = |login: &str, association| Reviewer {
        reviewer: RequestedReviewer::User(Actor {
            login: login.to_owned(),
            avatar_url: String::new(),
            is_bot: false,
        }),
        state: ReviewerState::Commented,
        association,
        bot: false,
        code_owner: false,
    };
    for state in [
        ReviewerState::Approved,
        ReviewerState::ChangesRequested,
        ReviewerState::Commented,
        ReviewerState::Dismissed,
    ] {
        let reviewer = Reviewer {
            state,
            ..mkovac.clone()
        };
        assert!(reviewer.can_re_request(&pull), "{state:?}");
    }

    // Associations that can carry access qualify, an unknown one (an old cache) too; the
    // ones that name only commit history or nothing do not.
    for association in [
        Some(AuthorAssociation::Owner),
        Some(AuthorAssociation::Member),
        Some(AuthorAssociation::Collaborator),
        None,
    ] {
        assert!(
            person("ada", association).can_re_request(&pull),
            "{association:?}"
        );
    }
    for association in [
        AuthorAssociation::Contributor,
        AuthorAssociation::FirstTimeContributor,
        AuthorAssociation::FirstTimer,
        AuthorAssociation::Mannequin,
        AuthorAssociation::None,
    ] {
        assert!(
            !person("ada", Some(association)).can_re_request(&pull),
            "{association:?}"
        );
    }

    // The author's own replies in review threads make reviews; GitHub never asks the
    // author (logins compare without case).
    assert!(
        !person("MonaLisa", Some(AuthorAssociation::Member)).can_re_request(&pull),
        "the author"
    );

    // A bot, as GitHub types the review's author.
    let with_bot = pull_edited(|pull| {
        pull["repository"]["pullRequest"]["latestReviews"]["nodes"][0]["author"]["__typename"] =
            serde_json::json!("Bot");
    });
    let bot = with_bot
        .reviewers
        .iter()
        .find(|known| known.reviewer.display_name() == "mkovac")
        .unwrap();
    assert!(bot.bot);
    assert!(!bot.can_re_request(&with_bot), "a bot");

    // A viewer who cannot update the pull request cannot request reviews.
    let read_only = pull_edited(|pull| {
        pull["repository"]["pullRequest"]["viewerCanUpdate"] = serde_json::json!(false);
    });
    assert!(!mkovac.can_re_request(&read_only), "no write access");

    // A viewer who opened it may request only as an owner, member or collaborator.
    let by_viewer = |association: &str| {
        pull_edited(|pull| {
            pull["repository"]["pullRequest"]["viewerDidAuthor"] = serde_json::json!(true);
            pull["repository"]["pullRequest"]["authorAssociation"] = serde_json::json!(association);
        })
    };
    assert!(mkovac.can_re_request(&by_viewer("COLLABORATOR")));
    assert!(
        !mkovac.can_re_request(&by_viewer("CONTRIBUTOR")),
        "an author from a fork"
    );

    // A closed or merged pull request takes no review requests.
    for state in ["CLOSED", "MERGED"] {
        let done = pull_edited(|pull| {
            pull["repository"]["pullRequest"]["state"] = serde_json::json!(state);
        });
        assert_ne!(done.state, PullState::Open, "{state}");
        assert!(!mkovac.can_re_request(&done), "{state}");
    }
}

/// The detail and the first timeline page go out together, and the
/// conversation is handed over after the first round trip (and after the 2nd page, doubling),
/// not only once the last page answered.
#[test]
fn the_detail_and_first_page_go_out_together_and_show_before_the_last_page() {
    let (client, held) = support::Held::client("pull_conversation_long");
    let repo = hello_world();
    let shown = std::sync::Arc::new(parking_lot::Mutex::new(Vec::new()));
    let partials = shown.clone();
    let read = client.pull_conversation_progressive(&repo, 1347, move |conversation| {
        partials
            .lock()
            .push((conversation.timeline.len(), conversation.timeline_complete));
    });
    let mut after_round_trip = Vec::new();
    let (answer, waves) = held.waves(read, |trip| {
        after_round_trip.push((trip, shown.lock().clone()));
    });
    let Fetched::Fresh { value, .. } = answer.unwrap() else {
        panic!("a conversation is always fresh");
    };
    assert_eq!(
        waves,
        [
            vec!["PullDetail", "PullTimeline"],
            vec!["PullTimeline"],
            vec!["PullTimeline"]
        ],
        "only the pages that need the previous page's cursor wait for it"
    );
    assert_eq!(
        after_round_trip,
        [
            (1, vec![(100, false)]),
            (2, vec![(100, false), (200, false)])
        ],
        "the first page shows after one round trip, the second after two"
    );
    assert_eq!(value.timeline.len(), 300);
    assert!(value.timeline_complete);
    assert_finished(held.replay());
}

/// A conversation read in one round trip hands nothing over: the answer is the whole value.
#[test]
fn a_short_conversation_hands_over_no_partial_value() {
    let (client, held) = support::Held::client("pull_conversation");
    let repo = hello_world();
    let partials = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = partials.clone();
    let (answer, waves) = held.waves(
        client.pull_conversation_progressive(&repo, 1347, move |_| {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }),
        |_| {},
    );
    assert!(answer.is_ok());
    assert_eq!(waves, [vec!["PullDetail", "PullTimeline"]]);
    assert_eq!(partials.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert_finished(held.replay());
}

/// Long reviews' inline comments are follow-ups: the conversation shows first with the 20
/// comments the timeline carries, then whole.
#[test]
fn a_conversation_shows_before_its_inline_comment_follow_ups() {
    let (client, held) = support::Held::client("pull_conversation_review_comments");
    let repo = hello_world();
    let shown = std::sync::Arc::new(parking_lot::Mutex::new(Vec::new()));
    let partials = shown.clone();
    let (answer, waves) = held.waves(
        client.pull_conversation_progressive(&repo, 1347, move |conversation| {
            partials.lock().push(comments_per_review(&conversation));
        }),
        |_| {},
    );
    let Fetched::Fresh { value, .. } = answer.unwrap() else {
        panic!("a conversation is always fresh");
    };
    assert_eq!(
        waves,
        [
            vec!["PullDetail", "PullTimeline"],
            vec!["ReviewComments"],
            vec!["ReviewComments"]
        ]
    );
    assert_eq!(
        *shown.lock(),
        [vec![20, 2]],
        "one partial value, before the follow-ups"
    );
    assert_eq!(comments_per_review(&value), [145, 2]);
    assert_finished(held.replay());
}

/// The `pull_conversation` scenario (detail, then one timeline page) with `edit` applied to
/// its two responses' bodies.
#[cfg(test)]
fn conversation_answered(
    edit: impl FnOnce(&mut serde_json::Value, &mut serde_json::Value),
) -> (
    Result<Fetched<Conversation>, ApiError>,
    std::sync::Arc<lycoris_github::ReplayTransport>,
) {
    let mut scenario: serde_json::Value =
        serde_json::from_str(include_str!("../fixtures/pull_conversation.json")).unwrap();
    let exchanges = scenario["exchanges"].as_array_mut().unwrap();
    let (detail, timeline) = exchanges.split_at_mut(1);
    edit(
        &mut detail[0]["response"]["body"],
        &mut timeline[0]["response"]["body"],
    );
    let replay = std::sync::Arc::new(
        lycoris_github::ReplayTransport::from_json(&scenario.to_string()).unwrap(),
    );
    let client = lycoris_github::Client::new(
        lycoris_github::Host::new("github.com").unwrap(),
        lycoris_github::Secret::new(support::TOKEN.to_owned()),
        replay.clone(),
    );
    (run(client.pull_conversation(&hello_world(), 1347)), replay)
}

/// A GraphQL error at `path` (field names and indices) of type `kind`.
#[cfg(test)]
fn graphql_error(kind: &str, path: &serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "type": kind,
        "path": path,
        "locations": [{"line": 7, "column": 5}],
        "message": "Although you appear to have the correct authorization credentials, the \
            organization has enabled OAuth App access restrictions."
    })
}

#[test]
fn fields_an_oauth_restricted_organisation_hides_leave_holes_not_a_failure() {
    // The fork and a closing issue live in an organisation that restricts OAuth apps, as does
    // the first timeline item's source: GitHub nulls each and says so, beside the rest.
    let (result, replay) = conversation_answered(|detail, timeline| {
        let pull = &mut detail["data"]["repository"]["pullRequest"];
        pull["headRepository"] = serde_json::Value::Null;
        pull["closingIssuesReferences"]["nodes"][0] = serde_json::Value::Null;
        detail["errors"] = serde_json::json!([
            graphql_error(
                "FORBIDDEN",
                &serde_json::json!(["repository", "pullRequest", "headRepository"])
            ),
            graphql_error(
                "FORBIDDEN",
                &serde_json::json!([
                    "repository",
                    "pullRequest",
                    "closingIssuesReferences",
                    "nodes",
                    0
                ])
            ),
        ]);
        timeline["data"]["repository"]["pullRequest"]["timelineItems"]["nodes"][0] =
            serde_json::Value::Null;
        timeline["errors"] = serde_json::json!([graphql_error(
            "NOT_FOUND",
            &serde_json::json!([
                "repository",
                "pullRequest",
                "timelineItems",
                "nodes",
                0,
                "source"
            ])
        )]);
    });
    let Ok(Fetched::Fresh { value, .. }) = result else {
        panic!("the conversation still loads: {result:?}");
    };
    assert_eq!(value.pull.head.repo, None, "the hidden fork reads as gone");
    assert!(
        value.pull.linked_issues.is_empty(),
        "the hidden issue is left out"
    );
    assert_eq!(value.timeline.len(), 27, "the other 27 items are all there");
    assert!(
        matches!(value.timeline[0], TimelineItem::Review(_)),
        "the hidden comment is skipped: {:?}",
        value.timeline[0]
    );
    assert_finished(&replay);
}

#[test]
fn the_pull_request_itself_refused_still_fails() {
    // `repository.pullRequest` is the object asked for: no hole to show around.
    let (result, replay) = conversation_answered(|detail, timeline| {
        detail["data"]["repository"]["pullRequest"] = serde_json::Value::Null;
        detail["errors"] = serde_json::json!([graphql_error(
            "FORBIDDEN",
            &serde_json::json!(["repository", "pullRequest"])
        )]);
        *timeline = serde_json::Value::Null;
    });
    assert!(
        matches!(result, Err(ApiError::Http { status, .. }) if status.as_u16() == 403),
        "{result:?}"
    );
    assert_eq!(replay.requests().len(), 1, "no timeline page is asked for");
    replay.allow_unused("PullDetail refusal stops before requesting the timeline exchange");
}

#[test]
fn a_hole_beside_any_other_error_fails() {
    let (result, replay) = conversation_answered(|detail, _| {
        detail["data"]["repository"]["pullRequest"]["headRepository"] = serde_json::Value::Null;
        detail["errors"] = serde_json::json!([
            {"message": "Something went wrong while executing your query."},
            graphql_error("FORBIDDEN", &serde_json::json!(["repository", "pullRequest", "headRepository"])),
        ]);
    });
    assert!(
        matches!(&result, Err(ApiError::GraphQl { messages }) if messages.len() == 2),
        "{result:?}"
    );
    replay.allow_unused("GraphQL failure stops before requesting the timeline exchange");
}

/// The `pull_conversation` scenario with the response of the exchange `failing` (0: the
/// detail, 1: the first timeline page) replaced by a 502, read progressively: the answer and
/// every partial value handed over.
#[cfg(test)]
fn conversation_with_bad_gateway(
    failing: usize,
) -> (
    Result<Fetched<Conversation>, ApiError>,
    Vec<Conversation>,
    std::sync::Arc<lycoris_github::ReplayTransport>,
) {
    let mut scenario: serde_json::Value =
        serde_json::from_str(include_str!("../fixtures/pull_conversation.json")).unwrap();
    scenario["exchanges"][failing]["response"] =
        serde_json::json!({ "status": 502, "body_text": "<html>Bad Gateway</html>" });
    let replay = std::sync::Arc::new(
        lycoris_github::ReplayTransport::from_json(&scenario.to_string()).unwrap(),
    );
    let client = lycoris_github::Client::new(
        lycoris_github::Host::new("github.com").unwrap(),
        lycoris_github::Secret::new(support::TOKEN.to_owned()),
        replay.clone(),
    );
    let shown = std::sync::Arc::new(parking_lot::Mutex::new(Vec::new()));
    let partials = shown.clone();
    let answer =
        run(
            client.pull_conversation_progressive(&hello_world(), 1347, move |conversation| {
                partials.lock().push(conversation);
            }),
        );
    let shown = shown.lock().clone();
    (answer, shown, replay)
}

/// GitHub answers a long timeline with 502 now and then. The header read
/// beside it is handed over on its own, so the screen keeps it while the timeline is asked
/// again; the read still fails.
#[test]
fn a_timeline_that_fails_still_hands_over_the_header() {
    let (answer, shown, replay) = conversation_with_bad_gateway(1);
    assert_finished(&replay);
    assert!(
        matches!(answer, Err(ApiError::Http { status, .. }) if status.as_u16() == 502),
        "{answer:?}"
    );
    assert_eq!(shown.len(), 1, "the header, once");
    let header = &shown[0];
    assert_eq!(header.pull.number, 1347);
    assert_ne!(header.pull.title, "");
    assert_eq!(header.timeline, []);
    assert!(!header.timeline_complete, "the timeline is still to come");
}

/// Without the detail there is no header to hand over, and the read ends at once: the
/// timeline page beside it is not waited for (the replay answers the detail first, so the
/// page is never asked).
#[test]
fn a_detail_that_fails_hands_over_nothing() {
    let (answer, shown, replay) = conversation_with_bad_gateway(0);
    assert!(answer.is_err());
    assert_eq!(shown, []);
    assert_eq!(replay.unmatched(), Vec::<String>::new());
    assert_eq!(replay.requests().len(), 1, "no timeline page is asked for");
    replay.allow_unused("502 on detail stops before requesting the timeline exchange");
}
