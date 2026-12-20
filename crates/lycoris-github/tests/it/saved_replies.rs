//! Saved replies: one read lists them in GitHub's order, without the ones that have nothing
//! to insert.

use lycoris_github::ReplayTransport;
use serde_json::{Value, json};

use crate::support::{assert_finished, client, run};

/// The JSON bodies of the requests the replay received, in order.
fn sent(replay: &ReplayTransport) -> Vec<Value> {
    replay
        .requests()
        .iter()
        .filter_map(|request| serde_json::from_slice(request.body_bytes()).ok())
        .collect()
}

#[test]
fn saved_replies_are_read_in_one_request_and_empty_ones_are_left_out() {
    let (client, replay) = client("saved_replies");

    let replies = run(client.saved_replies()).unwrap();
    let titles: Vec<&str> = replies.iter().map(|reply| reply.title.as_str()).collect();
    assert_eq!(
        titles,
        ["Needs a reproduction", "Duplicate", "Thanks, merged"],
        "GitHub's order; the null node and the reply without a body are skipped"
    );
    assert_eq!(replies[1].body, "Duplicate of #");
    assert_eq!(replies[1].id, "SR_kwDOAAAAAc4AAAAC");
    assert!(
        replies[0].body.contains("\n\n- [ ] Lycoris version\n"),
        "the body is the Markdown as written: {:?}",
        replies[0].body
    );

    assert_eq!(run(client.saved_replies()).unwrap(), Vec::new());

    let bodies = sent(&replay);
    assert_eq!(bodies.len(), 2, "one request per read, no paging");
    assert_eq!(bodies[0]["operationName"], "SavedReplies");
    assert_eq!(bodies[0]["variables"], json!({}));
    assert!(
        bodies[0]["query"]
            .as_str()
            .is_some_and(|query| query.starts_with('#') || query.contains("query SavedReplies")),
    );
    assert_finished(&replay);
}
