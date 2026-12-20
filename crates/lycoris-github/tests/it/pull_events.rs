//! The pull request events added for the conversation (auto-merge, merge queue, automatic base
//! changes, links, duplicates, transfers, pins and deployments) decode from the timeline page as
//! GitHub sends them.

use lycoris_github::{DeploymentState, EventKind, Fetched, ReferenceState, RepoRef, TimelineItem};

use crate::support::{self, assert_finished, run};

// Test code: unwraps and panics on a broken fixture.
#[test]
fn every_new_pull_request_event_decodes() {
    let (client, replay) = support::client("pull_conversation_events");
    let Fetched::Fresh { value, .. } =
        run(client.pull_conversation(&RepoRef::new("octocat", "Hello-World"), 1347)).unwrap()
    else {
        panic!("a conversation is always fresh");
    };
    assert_finished(&replay);

    let kinds: Vec<EventKind> = value
        .timeline
        .iter()
        .map(|item| match item {
            TimelineItem::Event(event) => event.kind.clone(),
            other => panic!("only events in this page, got {other:?}"),
        })
        .collect();
    assert_eq!(kinds.len(), 14, "one row per node: {kinds:#?}");

    assert_eq!(kinds[0], EventKind::AutoMergeEnabled);
    assert_eq!(
        kinds[1],
        EventKind::AutoMergeDisabled(Some("A new commit was pushed".to_owned()))
    );
    assert_eq!(kinds[2], EventKind::AddedToMergeQueue);
    assert_eq!(
        kinds[3],
        EventKind::RemovedFromMergeQueue(Some("a required check failed".to_owned()))
    );
    assert_eq!(
        kinds[4],
        EventKind::AutomaticBaseChange {
            from: "feature/backoff-core".to_owned(),
            to: "main".to_owned(),
            succeeded: true,
        }
    );
    assert_eq!(
        kinds[5],
        EventKind::AutomaticBaseChange {
            from: "release/1.4".to_owned(),
            to: "main".to_owned(),
            succeeded: false,
        }
    );
    let EventKind::Connected { source, subject } = &kinds[6] else {
        panic!("a link, got {:?}", kinds[6]);
    };
    assert!(source.is_pull && source.number == 1347);
    assert!(!subject.is_pull && subject.number == 1200);
    assert_eq!(subject.state, ReferenceState::Open);
    let EventKind::Disconnected { subject, .. } = &kinds[7] else {
        panic!("an unlink, got {:?}", kinds[7]);
    };
    assert_eq!(subject.number, 1200);
    let EventKind::MarkedAsDuplicate(Some(canonical)) = &kinds[8] else {
        panic!("a duplicate of a visible item, got {:?}", kinds[8]);
    };
    assert_eq!(
        (canonical.number, canonical.state),
        (1299, ReferenceState::ClosedPull)
    );
    assert_eq!(
        kinds[9],
        EventKind::Transferred(Some("octocat/Spoon-Knife".to_owned()))
    );
    assert_eq!(kinds[10], EventKind::Pinned);
    assert_eq!(kinds[11], EventKind::Deployed(Some("staging".to_owned())));
    assert_eq!(
        kinds[12],
        EventKind::DeploymentEnvironmentChanged {
            environment: Some("staging".to_owned()),
            state: DeploymentState::Success,
        }
    );
    assert_eq!(kinds[13], EventKind::MarkedAsDuplicate(None));

    let TimelineItem::Event(removed) = &value.timeline[3] else {
        panic!("item 3 is an event, got {:?}", value.timeline[3]);
    };
    assert!(
        removed.actor.is_none(),
        "GitHub removes from the queue by itself"
    );
}
