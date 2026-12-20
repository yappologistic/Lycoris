//! Repository watch subscription read and mutations.

use lycoris_github::{RepoRef, RepositorySubscription, Subscription};
use serde_json::{Value, json};

use crate::support::{assert_finished, client, run};

#[test]
fn repository_subscription_reads_and_updates_every_state_with_exact_bodies() {
    let (client, replay) = client("subscription_repo");
    let repo = RepoRef::new("ada", "widgets");

    let current = run(client.repository_subscription(&repo)).unwrap();
    assert_eq!(
        current,
        RepositorySubscription {
            id: "R_kgDOAAABmc".into(),
            state: Subscription::Unsubscribed,
        }
    );

    assert_eq!(
        run(client.update_subscription(&current.id, Subscription::Subscribed)).unwrap(),
        Subscription::Subscribed
    );
    assert_eq!(
        run(client.update_subscription(&current.id, Subscription::Ignored)).unwrap(),
        Subscription::Ignored
    );
    assert_eq!(
        run(client.update_subscription(&current.id, Subscription::Unsubscribed)).unwrap(),
        Subscription::Unsubscribed
    );

    let requests = replay.requests();
    assert_eq!(requests.len(), 4);
    let body =
        |index: usize| -> Value { serde_json::from_slice(requests[index].body_bytes()).unwrap() };

    assert_eq!(body(0)["operationName"], json!("RepositorySubscription"));
    assert_eq!(
        body(0)["variables"],
        json!({ "owner": "ada", "name": "widgets" })
    );
    assert_eq!(
        body(0)["query"],
        json!(include_str!(
            "../../src/graphql/repository_subscription.graphql"
        ))
    );

    for (index, expected_state) in [(1, "SUBSCRIBED"), (2, "IGNORED"), (3, "UNSUBSCRIBED")] {
        let sent = body(index);
        assert_eq!(sent["operationName"], json!("UpdateSubscription"));
        assert_eq!(
            sent["variables"],
            json!({ "id": "R_kgDOAAABmc", "state": expected_state })
        );
        assert_eq!(
            sent["query"],
            json!(include_str!(
                "../../src/graphql/update_subscription.graphql"
            ))
        );
    }

    assert_finished(&replay);
}
