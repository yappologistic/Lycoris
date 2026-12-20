//! A closed issue whose `stateReason` is still `REOPENED` reads as closed with no reason
//! (keeping the reason would label it "reopened" while closed). GitHub's `IssueStateReason`
//! enum includes `REOPENED`, and closing without a reason leaves the previous one
//! (docs.github.com GraphQL reference, `IssueStateReason`, read 2026-12-04).

use std::sync::Arc;

use lycoris_github::{Client, Host, IssueState, IssueStates, ReplayTransport, RepoRef, Secret};
use serde_json::Value;

use crate::support::{TOKEN, assert_finished, run};

#[test]
fn a_closed_issue_with_a_reopened_reason_reads_as_closed_without_one() {
    // The recorded first page of `issues_list`, with its first issue closed after a reopen.
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/issues_list.json"
    );
    let mut scenario: Value =
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let exchanges = scenario["exchanges"].as_array_mut().unwrap();
    exchanges.truncate(1);
    let node = &mut exchanges[0]["response"]["body"]["data"]["repository"]["issues"]["nodes"][0];
    assert_eq!(node["number"], 231);
    node["state"] = "CLOSED".into();
    node["stateReason"] = "REOPENED".into();
    let replay = Arc::new(ReplayTransport::from_json(&scenario.to_string()).unwrap());
    let client = Client::new(
        Host::new("github.com").unwrap(),
        Secret::new(TOKEN.to_owned()),
        replay.clone(),
    );

    let page = run(client.issue_list(
        &RepoRef::new("octo-org", "hello-world"),
        IssueStates::Open,
        None,
    ))
    .unwrap();
    assert_eq!(page.issues[0].state, IssueState::Closed(None));
    assert_finished(&replay);
}
