//! Queued writes as plain data: they survive serialization unchanged and go out as exactly the
//! request they describe.

use std::sync::Arc;

use lycoris_github::{ApiError, Client, Host, ReplayTransport, Secret, WriteRequest};

use crate::support::{TOKEN, assert_finished, run};

fn replayed(scenario: &str) -> (Client, Arc<ReplayTransport>) {
    let replay = Arc::new(ReplayTransport::from_json(scenario).unwrap());
    let client = Client::new(
        Host::new("github.com").unwrap(),
        Secret::new(TOKEN.to_owned()),
        replay.clone(),
    );
    (client, replay)
}

#[test]
fn a_write_survives_a_round_trip_through_its_record() {
    let writes = [
        WriteRequest::patch(
            &["repos", "o", "r", "issues", "7"],
            serde_json::json!({ "state": "closed", "state_reason": "not_planned" }),
        ),
        WriteRequest::delete(
            &["repos", "o", "r", "git", "refs", "heads", "topic/a b"],
            None,
        ),
        WriteRequest::GraphQl {
            operation: "MarkReady".to_owned(),
            document: "mutation MarkReady { x }".to_owned(),
            variables: serde_json::json!({ "id": "PR_1" }),
        },
    ];
    for write in writes {
        let record = serde_json::to_vec(&write).unwrap();
        let back: WriteRequest = serde_json::from_slice(&record).unwrap();
        assert_eq!(back, write);
    }
}

#[test]
fn a_rest_write_sends_its_method_encoded_path_and_body() {
    let (client, replay) = replayed(
        r#"{"exchanges": [{"request": {"method": "POST",
            "url": "https://api.github.com/repos/o/r/issues/7/comments",
            "body": {"body": "Looks good"}},
          "response": {"status": 201, "body": {"id": 9}}},
          {"request": {"method": "DELETE", "url": "https://api.github.com/repos/o/r/git/refs/heads/topic%2Fa%20b"},
          "response": {"status": 204}}]}"#,
    );
    let created = run(client.write(&WriteRequest::post(
        &["repos", "o", "r", "issues", "7", "comments"],
        Some(serde_json::json!({ "body": "Looks good" })),
    )))
    .unwrap();
    assert_eq!(&created[..], br#"{"id":9}"#);
    let deleted = run(client.write(&WriteRequest::delete(
        &["repos", "o", "r", "git", "refs", "heads", "topic/a b"],
        None,
    )))
    .unwrap();
    assert!(deleted.is_empty());
    assert_finished(&replay);
}

/// The notifications endpoints answer 304 when the change was already made.
#[test]
fn a_304_to_a_write_means_already_done_and_a_409_is_an_error() {
    let (client, replay) = replayed(
        r#"{"exchanges": [{"request": {"method": "PATCH", "url": "https://api.github.com/notifications/threads/1"},
          "response": {"status": 304}},
          {"request": {"method": "PUT", "url": "https://api.github.com/repos/o/r/pulls/7/merge"},
          "response": {"status": 409, "body": {"message": "Head branch was modified. Review and try the merge again."}}}]}"#,
    );
    let done = run(client.write(&WriteRequest::rest(
        http::Method::PATCH,
        &["notifications", "threads", "1"],
        None,
    )))
    .unwrap();
    assert!(done.is_empty());
    let conflict = run(client.write(&WriteRequest::put(
        &["repos", "o", "r", "pulls", "7", "merge"],
        Some(serde_json::json!({ "sha": "abc" })),
    )));
    assert!(
        matches!(conflict, Err(ApiError::Http { status, .. }) if status.as_u16() == 409),
        "{conflict:?}"
    );
    assert_finished(&replay);
}
