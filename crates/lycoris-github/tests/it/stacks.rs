//! Stacked pull requests: the stack read with a pull request's detail and with a list row,
//! the REST writes that make, extend and dissolve one, the lookup before linking, and a
//! server without stacks.
//!
//! The exchanges are written from the schemas of docs.github.com/en/rest/pulls/stacks (API
//! version 2026-03-10) and the vendored GraphQL schema (read 2026-12-22): GitHub is never
//! written to for a recording.

use std::sync::Arc;

use lycoris_github::{
    ApiError, Client, Conversation, DocumentKind, FromBody as _, Host, MergeStateStatus,
    PullListState, PullState, ReplayTransport, RepoRef, ReviewDecision, RollupState, RowStack,
    Secret, StackLookup, StackRecord, WriteRequest,
};
use serde_json::{Value, json};

use crate::support::{TOKEN, assert_finished, run};

fn hello() -> RepoRef {
    RepoRef::new("octocat", "Hello-World")
}

fn replayed(exchanges: &Value) -> (Client, Arc<ReplayTransport>) {
    let scenario = json!({ "exchanges": exchanges }).to_string();
    let replay = Arc::new(ReplayTransport::from_json(&scenario).unwrap());
    let host = Host::new("github.com").unwrap();
    let client = Client::new(host, Secret::new(TOKEN.to_owned()), replay.clone());
    (client, replay)
}

/// One REST exchange under the repository; `body` is what the request must carry.
fn rest(method: &str, path: &str, body: Option<&Value>, status: u16, answer: &Value) -> Value {
    let url = format!("https://api.github.com/repos/octocat/Hello-World/{path}");
    let mut request = json!({ "method": method, "url": url });
    if let Some(body) = body {
        request["body"] = body.clone();
    }
    json!({ "request": request, "response": { "status": status, "body": answer } })
}

/// A stack as the REST endpoints answer it.
fn record(number: u64, pulls: &[u64]) -> Value {
    let pulls: Vec<Value> = pulls
        .iter()
        .map(|number| {
            json!({ "number": number, "state": "open", "draft": false, "merged_at": null,
                    "head": { "ref": format!("layer-{number}"), "sha": "aa" } })
        })
        .collect();
    json!({ "id": 9, "number": number, "node_id": "PRS_9", "open": true,
            "url": "https://api.github.com/repos/octocat/Hello-World/stacks/4",
            "base": { "ref": "main" }, "created_at": "2026-12-20T10:00:00Z",
            "pull_requests": pulls })
}

/// The whole stack comes with the pull request's own read, and an older cached body, which
/// has no stack fields, still decodes.
#[test]
fn a_pull_request_carries_its_stack() {
    let fixture: Value =
        serde_json::from_str(include_str!("../fixtures/pull_conversation.json")).unwrap();
    let mut detail = fixture["exchanges"][0]["response"]["body"]["data"].clone();
    let decode = |detail: &Value| {
        let body = json!({ "pull": detail, "timeline": [] }).to_string();
        Conversation::from_body(body.as_bytes()).unwrap().pull
    };
    assert_eq!(decode(&detail).stack, None);

    let layer = |number: u64, state: &str, merge: &str, review: Value, rollup: Value| {
        json!({ "number": number, "title": format!("Layer {number}"), "state": state,
                "isDraft": false, "headRefName": format!("layer-{number}"), "headRefOid": "aa",
                "baseRefName": "main", "reviewDecision": review, "mergeable": "MERGEABLE",
                "mergeStateStatus": merge, "isInMergeQueue": false,
                "isMergeQueueEnabled": false, "statusCheckRollup": rollup })
    };
    let pull = &mut detail["repository"]["pullRequest"];
    pull["stackEntry"] = json!({ "position": 2 });
    pull["stack"] = json!({ "number": 4, "size": 2, "baseRefName": "main", "entries": { "nodes": [
        { "position": 1, "pullRequest":
            layer(1346, "OPEN", "BLOCKED", json!("REVIEW_REQUIRED"), json!({ "state": "FAILURE" })) },
        { "position": 2, "pullRequest": layer(1347, "OPEN", "A_NEW_ONE", json!(null), json!(null)) },
    ]}});
    let stack = decode(&detail).stack.expect("a stack");
    assert_eq!((stack.number, stack.size, stack.position), (4, 2, 2));
    assert_eq!(stack.base, "main");
    let below = stack.landing().next().expect("the layer below lands too");
    assert_eq!((below.number, below.state), (1346, PullState::Open));
    assert_eq!(below.review_decision, Some(ReviewDecision::ReviewRequired));
    assert_eq!(below.checks, Some(RollupState::Failure));
    assert_eq!(below.merge_state, MergeStateStatus::Blocked);
    assert_eq!(
        stack.current().map(|layer| layer.merge_state),
        Some(MergeStateStatus::Unknown),
        "a state GitHub adds later is not taken for ready"
    );
}

/// The fixture's first page of open pull requests, as `operation` answers it, with the first
/// row at `place`.
fn list_page(operation: &str, place: &Value) -> Value {
    let fixture: Value =
        serde_json::from_str(include_str!("../fixtures/pulls_list_open.json")).unwrap();
    let mut exchange = fixture["exchanges"][0].clone();
    exchange["request"]["body"]["operationName"] = json!(operation);
    exchange["response"]["body"]["data"]["repository"]["pullRequests"]["nodes"][0]["stackEntry"] =
        place.clone();
    exchange
}

/// A row knows its place in a stack from the list's own read.
#[test]
fn a_list_row_carries_its_place_in_a_stack() {
    let place = json!({ "position": 2, "stack": { "size": 3 } });
    let (client, replay) = replayed(&json!([list_page("PullRequestList", &place)]));
    let repo = RepoRef::new("octo-org", "hello");
    let page = run(client.pull_list(&repo, PullListState::Open, None)).unwrap();
    let places: Vec<Option<RowStack>> = page.rows.iter().map(|cached| cached.row.stack).collect();
    let second = RowStack {
        position: 2,
        size: 3,
    };
    assert_eq!(places, [Some(second), None]);
    assert_finished(&replay);
}

/// A server whose schema has no stacks still lists its pull requests: one refusal, then the
/// basic document, also for the next page and the searches.
#[test]
fn a_server_without_stacks_lists_pull_requests_without_them() {
    let mut refused = list_page("PullRequestList", &Value::Null);
    refused["response"]["body"] = json!({ "errors": [{
        "message": "Field 'stackEntry' doesn't exist on type 'PullRequest'",
        "path": ["fragment PullRowFields", "stackEntry"],
        "extensions": { "code": "undefinedField", "typeName": "PullRequest",
                        "fieldName": "stackEntry" },
    }]});
    let basic = list_page("PullRequestListBasic", &Value::Null);
    let (client, replay) = replayed(&json!([refused, basic, basic]));
    let repo = RepoRef::new("octo-org", "hello");
    for _ in 0..2 {
        let page = run(client.pull_list(&repo, PullListState::Open, None)).unwrap();
        assert_eq!(page.rows.len(), 2);
        assert!(page.rows.iter().all(|cached| cached.row.stack.is_none()));
    }
    assert!(
        client
            .schemas()
            .reads_basic("github.com", DocumentKind::PullRows)
    );
    assert_finished(&replay);
}

/// Creating names the pull requests from the bottom up, extending only the new ones, and
/// dissolving sends no body; GitHub answers the last with the rest of the stack or nothing.
#[test]
fn a_stack_is_made_extended_and_dissolved() {
    let created = json!({ "pull_requests": [101, 102] });
    let added = json!({ "pull_requests": [103] });
    let (client, replay) = replayed(&json!([
        rest(
            "POST",
            "stacks",
            Some(&created),
            201,
            &record(4, &[101, 102])
        ),
        rest(
            "POST",
            "stacks/4/add",
            Some(&added),
            200,
            &record(4, &[101, 102, 103])
        ),
        rest("POST", "stacks/4/unstack", None, 204, &Value::Null),
    ]));
    let write = |request: WriteRequest| run(client.write(&request)).unwrap();
    let stack =
        StackRecord::from_write_body(&write(WriteRequest::create_stack(&hello(), &[101, 102])))
            .unwrap();
    assert_eq!((stack.number, stack.open), (4, true));
    let stack =
        StackRecord::from_write_body(&write(WriteRequest::add_to_stack(&hello(), 4, &[103])))
            .unwrap();
    assert_eq!(stack.pulls, [101, 102, 103]);
    write(WriteRequest::unstack(&hello(), 4));
    assert_finished(&replay);
    let sent: Vec<Option<Value>> = replay
        .requests()
        .iter()
        .map(|request| serde_json::from_slice(request.body_bytes()).ok())
        .collect();
    assert_eq!(sent, [Some(created), Some(added), None]);
}

/// The lookup before linking: the stack holding the pull request, none, or a server without
/// stacks. A stack that does not hold it is never taken for its own.
#[test]
fn the_lookup_tells_a_stack_from_none_and_from_no_stacks_at_all() {
    let path = "stacks?pull_request=102";
    let missing = json!({ "message": "Not Found" });
    let (client, replay) = replayed(&json!([
        rest("GET", path, None, 200, &json!([record(4, &[101, 102])])),
        rest("GET", path, None, 200, &json!([])),
        rest("GET", path, None, 200, &json!([record(5, &[7, 8])])),
        rest("GET", path, None, 404, &missing),
        rest("GET", path, None, 500, &missing),
    ]));
    let look = || run(client.stack_with(&hello(), 102));
    let held = StackRecord {
        number: 4,
        pulls: vec![101, 102],
        open: true,
    };
    assert_eq!(look().unwrap(), StackLookup::Stack(held));
    assert_eq!(look().unwrap(), StackLookup::None);
    assert_eq!(look().unwrap(), StackLookup::None);
    assert_eq!(look().unwrap(), StackLookup::Unavailable);
    assert!(matches!(look(), Err(ApiError::Http { .. })));
    assert_finished(&replay);
}
