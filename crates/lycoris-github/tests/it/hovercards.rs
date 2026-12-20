//! Hover cards: an issue or pull request by number (which of the two it is, its state,
//! title and author) and a user's profile facts, one read each.

use lycoris_github::{
    ApiError, CloseReason, IssueState, ItemKind, PullState, ReplayTransport, RepoRef,
};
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
fn a_number_reads_as_the_pull_request_or_the_issue_it_is() {
    let (client, replay) = client("hovercards");
    let repo = RepoRef::new("octo-org", "hello-world");

    let pull = run(client.hovercard_item(&repo, 77)).unwrap();
    assert_eq!(pull.title, "Read the remote HEAD before fetching");
    assert_eq!(pull.repo, repo);
    assert_eq!(pull.number, 77);
    assert_eq!(
        pull.kind,
        ItemKind::PullRequest {
            state: PullState::Open,
            draft: true
        }
    );
    assert!(pull.kind.is_pull_request());
    assert_eq!(
        pull.author.map(|author| author.login).as_deref(),
        Some("mona")
    );

    let issue = run(client.hovercard_item(&repo, 198)).unwrap();
    assert_eq!(
        issue.kind,
        ItemKind::Issue(IssueState::Closed(Some(CloseReason::NotPlanned)))
    );
    assert!(!issue.kind.is_pull_request());
    assert_eq!(issue.author, None, "a deleted account");

    let missing = run(client.hovercard_item(&repo, 999_999));
    assert!(matches!(missing, Err(ApiError::NotFound)), "{missing:?}");

    let bodies = sent(&replay);
    assert_eq!(bodies[0]["operationName"], "HovercardItem");
    assert_eq!(
        bodies[0]["variables"],
        json!({ "owner": "octo-org", "name": "hello-world", "number": 77 }),
        "the repository and the number, nothing else"
    );

    let user = run(client.hovercard_user("mona")).unwrap();
    assert_eq!(user.login, "mona");
    assert_eq!(user.name.as_deref(), Some("Mona Lisa"));
    assert_eq!(user.company.as_deref(), Some("@octo-org"), "trimmed");
    let organisation = run(client.hovercard_user("octo-org"));
    assert!(
        matches!(organisation, Err(ApiError::NotFound)),
        "{organisation:?}"
    );
    let bodies = sent(&replay);
    assert_eq!(bodies[3]["operationName"], "HovercardUser");
    assert_eq!(bodies[3]["variables"], json!({ "login": "mona" }));
    assert_finished(&replay);
}
