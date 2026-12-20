//! The merge box's GitHub side: merging through `merge-async` with each method and the head
//! seen (`sha`), polling the merge's status, a merge already pending (409), auto-merge,
//! updating the branch, deleting and restoring the head branch, and the merge facts read
//! with the pull request, with its suggested reviewers, code-owner requests and deployments.

use lycoris_github::{
    ApiError, MergeAction, MergeAsync, MergeMessage, MergeMethod, MergeProgress, MergeRequest,
    PullNodeId, RepoRef, WriteRequest,
};

use crate::support::{self, assert_finished, run};

const SHA: &str = "6dcb09b5b57875f334f61aebed695e2e4193db5e";
const PULL_ID: &str = "PR_kwDOAAABmc5xyz01";

fn hello_world() -> RepoRef {
    RepoRef::new("octocat", "Hello-World")
}

fn direct(method: MergeMethod) -> MergeRequest {
    MergeRequest {
        action: MergeAction::Direct,
        method,
        sha: SHA.to_owned(),
        title: None,
        message: None,
        bypass_rules: false,
    }
}

/// Every request body the replay saw, parsed (`None` for an empty body), in order.
fn bodies(replay: &lycoris_github::ReplayTransport) -> Vec<Option<serde_json::Value>> {
    replay
        .requests()
        .iter()
        .map(|request| serde_json::from_slice(request.body_bytes()).ok())
        .collect()
}

#[test]
fn each_allowed_method_merges_with_the_head_seen_and_polls_to_the_end() {
    let (client, replay) = support::client("merge_async");
    let repo = hello_world();
    let merge = |request: &MergeRequest| {
        run(client.write(&WriteRequest::merge_async(&repo, 1347, request)))
            .map(|body| MergeAsync::from_merge_body(&body).unwrap())
    };

    // A merge commit with the edited message: accepted, then pending, then merged.
    let accepted = merge(&MergeRequest {
        title: Some("Merge pull request #1347 from octocat/fetch-scheduler".to_owned()),
        message: Some("Back off fetches when the remote is rate limited".to_owned()),
        ..direct(MergeMethod::Merge)
    })
    .unwrap();
    assert_eq!(accepted.progress, MergeProgress::Pending);
    assert!(!accepted.progress.is_terminal());
    let uuid = accepted.uuid.unwrap();
    let status = run(client.merge_async_status(&repo, 1347, &uuid)).unwrap();
    assert_eq!(status.progress, MergeProgress::Pending);
    let status = run(client.merge_async_status(&repo, 1347, &uuid)).unwrap();
    assert_eq!(status.progress, MergeProgress::Merged);
    assert!(status.progress.is_terminal());
    assert_eq!(
        status.sha.as_deref(),
        Some("e5bd3914e2e596debea16f433f57875b5b90bcd6")
    );

    // A squash GitHub cancels because the head moved: failed, with GitHub's words.
    let accepted = merge(&direct(MergeMethod::Squash)).unwrap();
    let status = run(client.merge_async_status(&repo, 1347, &accepted.uuid.unwrap())).unwrap();
    assert_eq!(status.progress, MergeProgress::Failed);
    assert_eq!(
        status.message.as_deref(),
        Some("Head branch was modified. Review and try the merge again.")
    );

    // A rebase by an admin past the rules: merged at once (200).
    let merged = merge(&MergeRequest {
        bypass_rules: true,
        ..direct(MergeMethod::Rebase)
    })
    .unwrap();
    assert_eq!(merged.progress, MergeProgress::Merged);

    // Through the queue: enqueued is final for it.
    let queued = merge(&MergeRequest {
        action: MergeAction::Queue,
        ..direct(MergeMethod::Squash)
    })
    .unwrap();
    assert_eq!(queued.progress, MergeProgress::Enqueued);
    assert!(queued.progress.is_terminal());

    // A second merge while one is pending: 409.
    let refused = merge(&direct(MergeMethod::Squash));
    assert!(
        matches!(&refused, Err(ApiError::Http { status, .. }) if status.as_u16() == 409),
        "{refused:?}"
    );
    assert_finished(&replay);

    let puts: Vec<serde_json::Value> = bodies(&replay).into_iter().flatten().collect();
    assert_eq!(
        puts,
        [
            serde_json::json!({
                "sha": SHA,
                "merge_action": "direct_merge",
                "merge_method": "merge",
                "commit_title": "Merge pull request #1347 from octocat/fetch-scheduler",
                "commit_message": "Back off fetches when the remote is rate limited",
            }),
            serde_json::json!({ "sha": SHA, "merge_action": "direct_merge", "merge_method": "squash" }),
            serde_json::json!({
                "sha": SHA,
                "merge_action": "direct_merge",
                "merge_method": "rebase",
                "bypass_rules": true,
            }),
            serde_json::json!({ "sha": SHA, "merge_action": "merge_queue" }),
            serde_json::json!({ "sha": SHA, "merge_action": "direct_merge", "merge_method": "squash" }),
        ],
        "every merge sends the head seen, and only what its route takes"
    );
}

#[test]
fn auto_merge_branch_updates_and_head_branch_writes_send_the_documented_requests() {
    let (client, replay) = support::client("merge_writes");
    let repo = hello_world();
    let message = MergeMessage {
        headline: "Back off fetches when the remote is rate limited (#1347)".to_owned(),
        body: "* Honour retry-after".to_owned(),
    };
    let pull = PullNodeId::new(PULL_ID);
    let writes = [
        WriteRequest::enable_auto_merge(&pull, MergeMethod::Squash, SHA, Some(&message)),
        WriteRequest::disable_auto_merge(&pull),
        WriteRequest::update_pull_branch(&pull, SHA, false),
        WriteRequest::update_pull_branch(&pull, SHA, true),
        WriteRequest::delete_branch(&repo, "fetch-scheduler"),
        WriteRequest::restore_branch(&repo, "fetch-scheduler", SHA),
        WriteRequest::delete_branch(&repo, "feature/retry-after"),
    ];
    for write in &writes {
        run(client.write(write)).unwrap();
    }
    assert_finished(&replay);
    let variables: Vec<serde_json::Value> = bodies(&replay)
        .into_iter()
        .take(4)
        .map(|body| body.unwrap()["variables"].clone())
        .collect();
    assert_eq!(
        variables,
        [
            serde_json::json!({
                "id": PULL_ID,
                "method": "SQUASH",
                "head": SHA,
                "headline": "Back off fetches when the remote is rate limited (#1347)",
                "body": "* Honour retry-after",
            }),
            serde_json::json!({ "id": PULL_ID }),
            serde_json::json!({ "id": PULL_ID, "head": SHA, "method": "MERGE" }),
            serde_json::json!({ "id": PULL_ID, "head": SHA, "method": "REBASE" }),
        ]
    );
    let rest = bodies(&replay);
    assert_eq!(rest[4], None, "a delete has no body");
    assert_eq!(
        rest[5],
        Some(serde_json::json!({ "ref": "refs/heads/fetch-scheduler", "sha": SHA }))
    );
    assert_eq!(rest[6], None);
}

#[test]
fn the_merge_facts_decode_with_the_pull_request_and_old_bodies_read_as_unknown() {
    use lycoris_github::{
        AllowedMethods, CheckTally, Conversation, Fetched, FromBody as _, MergeStateStatus,
        Mergeable,
    };
    let (client, replay) = support::client("merge_pull_detail");
    let Fetched::Fresh { value, .. } = run(client.pull_conversation(&hello_world(), 1347)).unwrap()
    else {
        panic!("a conversation is always fresh");
    };
    assert_finished(&replay);
    assert_eq!(
        value.pull.base_oid, "9c2b0a6f5d4e3c2b1a0f9e8d7c6b5a4938271605",
        "the base commit GitHub compares with"
    );
    let facts = &value.pull.merge;
    assert!(facts.read);
    assert_eq!(facts.state, MergeStateStatus::Blocked);
    assert_eq!(facts.mergeable, Mergeable::NoConflicts);
    assert_eq!(
        facts.methods,
        AllowedMethods {
            merge: true,
            squash: true,
            rebase: false,
        }
    );
    assert_eq!(facts.preferred_method(), Some(MergeMethod::Squash));
    assert!(facts.auto_merge_allowed && facts.delete_branch_on_merge);
    let auto = facts.auto_merge.as_ref().unwrap();
    assert_eq!(
        (auto.method, auto.enabled_by.as_deref()),
        (MergeMethod::Squash, Some("monalisa"))
    );
    assert_eq!(facts.queue, None);
    assert!(facts.head_branch_exists && facts.can_be_rebased && !facts.queue_required);
    assert_eq!(
        facts.checks,
        CheckTally {
            passing: 2,
            failing: 2,
            pending: 1,
            skipped: 1,
            required_failing: 1,
            required_pending: 1,
            unread: 0,
        }
    );
    assert_eq!(
        facts
            .message(MergeMethod::Squash)
            .map(|m| m.headline.as_str()),
        Some("Back off fetches when the remote is rate limited (#1347)")
    );
    assert_eq!(facts.message(MergeMethod::Rebase), None);
    let viewer = facts.viewer;
    assert!(viewer.merge && viewer.disable_auto_merge && viewer.update_branch);
    assert!(viewer.delete_head_ref && !viewer.enable_auto_merge && !viewer.merge_as_admin);

    // A body cached before the merge fields were read decodes, with nothing known.
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("../fixtures/pull_conversation.json")).unwrap();
    let data = |index: usize| fixture["exchanges"][index]["response"]["body"]["data"].clone();
    let body = serde_json::json!({ "pull": data(0), "timeline": [data(1)] });
    let old = Conversation::from_body(body.to_string().as_bytes()).unwrap();
    assert_eq!(old.pull.merge.state, MergeStateStatus::Unknown);
    assert!(!old.pull.merge.read);
    assert_eq!(old.pull.base_oid, "", "no base commit read yet");
    assert!(!old.pull.merge.viewer.merge && old.pull.merge.methods == AllowedMethods::default());
}

#[test]
fn suggested_reviewers_code_owners_and_deployments_come_with_the_pull_request() {
    use lycoris_github::{
        Conversation, DeploymentState, Fetched, FromBody as _, RequestedReviewer,
    };
    let (client, replay) = support::client("merge_pull_detail");
    let Fetched::Fresh { value, .. } = run(client.pull_conversation(&hello_world(), 1347)).unwrap()
    else {
        panic!("a conversation is always fresh");
    };
    assert_finished(&replay);
    let pull = &value.pull;
    let suggested: Vec<_> = pull
        .suggested_reviewers
        .iter()
        .map(|s| (s.reviewer.login.as_str(), s.author, s.commenter))
        .collect();
    assert_eq!(suggested, [("grace", true, false), ("mkovac", false, true)]);
    let owners: Vec<_> = pull
        .reviewers
        .iter()
        .filter(|reviewer| reviewer.code_owner)
        .map(|reviewer| &reviewer.reviewer)
        .collect();
    assert!(
        matches!(
            owners.as_slice(),
            [RequestedReviewer::User(hubot), RequestedReviewer::Team { slug, .. }]
                if hubot.login == "hubot" && slug == "core"
        ),
        "hubot (asked again after a review) and Core were asked as code owners: {owners:?}"
    );
    let deployments: Vec<_> = pull
        .deployments
        .iter()
        .map(|d| (d.environment.as_str(), d.state, d.url.as_deref()))
        .collect();
    assert_eq!(
        deployments,
        [
            (
                "preview",
                Some(DeploymentState::Success),
                Some("https://pr-1347.preview.example.com")
            ),
            ("production", Some(DeploymentState::Failure), None),
        ],
        "the latest per environment, newest first"
    );

    // A body cached before these were read has none of them.
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("../fixtures/pull_conversation.json")).unwrap();
    let data = |index: usize| fixture["exchanges"][index]["response"]["body"]["data"].clone();
    let body = serde_json::json!({ "pull": data(0), "timeline": [data(1)] });
    let old = Conversation::from_body(body.to_string().as_bytes()).unwrap();
    assert!(old.pull.suggested_reviewers.is_empty() && old.pull.deployments.is_empty());
    assert!(
        old.pull
            .reviewers
            .iter()
            .all(|reviewer| !reviewer.code_owner)
    );
}

/// A head commit with more checks than one page holds: the tally says how many were not read,
/// so nothing downstream takes the first hundred for all of them.
#[test]
fn checks_past_the_first_page_are_counted_as_not_read() {
    use lycoris_github::{Conversation, FromBody as _};
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("../fixtures/merge_pull_detail.json")).unwrap();
    let data = |index: usize| fixture["exchanges"][index]["response"]["body"]["data"].clone();
    let mut pull = data(0);
    let passed = serde_json::json!({
        "__typename": "CheckRun", "status": "COMPLETED", "conclusion": "SUCCESS",
        "isRequired": false
    });
    pull["repository"]["pullRequest"]["mergeChecks"] = serde_json::json!({
        "contexts": { "totalCount": 130, "nodes": vec![passed; 100] }
    });
    let body = serde_json::json!({ "pull": pull, "timeline": [data(1)] });
    let checks = Conversation::from_body(body.to_string().as_bytes())
        .unwrap()
        .pull
        .merge
        .checks;
    assert_eq!(
        (checks.passing, checks.failing, checks.pending),
        (100, 0, 0)
    );
    assert_eq!(checks.total(), 130, "every check GitHub has");
}
