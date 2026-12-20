//! Search across repositories: one page mixes issues and pull requests, each naming its
//! repository, and the next page follows the cursor.

use lycoris_github::{CloseReason, IssueState, ItemKind, PullState, ReplayTransport, RepoRef};
use serde_json::Value;

use crate::support::{assert_finished, client, run};

/// The variables of the requests the replay received, in order.
fn sent(replay: &ReplayTransport) -> Vec<Value> {
    replay
        .requests()
        .iter()
        .filter_map(|request| serde_json::from_slice::<Value>(request.body_bytes()).ok())
        .filter_map(|body| body.get("variables").cloned())
        .collect()
}

#[test]
fn a_search_reads_issues_and_pull_requests_of_any_repository_page_by_page() {
    let (client, replay) = client("search_items");

    let first = run(client.search_items("is:open assignee:@me", None)).unwrap();
    assert_eq!(first.total, 5);
    let shown: Vec<(String, u64, ItemKind)> = first
        .items
        .iter()
        .map(|item| (item.repo.to_string(), item.number, item.kind))
        .collect();
    assert_eq!(
        shown,
        [
            (
                "octo-org/hello-world".to_owned(),
                77,
                ItemKind::PullRequest {
                    state: PullState::Open,
                    draft: true
                }
            ),
            (
                "octo-org/hello-world".to_owned(),
                198,
                ItemKind::Issue(IssueState::Closed(Some(CloseReason::NotPlanned)))
            ),
            (
                "ada/widgets".to_owned(),
                12,
                ItemKind::PullRequest {
                    state: PullState::Merged,
                    draft: false
                }
            ),
        ],
        "a result GitHub answers as null is skipped"
    );
    let pull = &first.items[0];
    assert_eq!(pull.title, "Read the remote HEAD before fetching");
    assert_eq!(pull.url, "https://github.com/octo-org/hello-world/pull/77");
    assert_eq!(pull.comments, 3);
    assert_eq!(pull.updated_at.to_rfc3339(), "2026-12-05T10:15:00+00:00");
    assert_eq!(pull.author.as_ref().map(|a| a.login.as_str()), Some("mona"));
    assert!(first.items[1].author.is_none(), "a deleted account");
    assert!(first.items[2].author.as_ref().is_some_and(|a| a.is_bot));

    let next = first.next.expect("there is a second page");
    let second = run(client.search_items("is:open assignee:@me", Some(&next))).unwrap();
    assert_eq!(second.next, None, "the last page has no cursor to follow");
    assert_eq!(second.items.len(), 1);
    assert_eq!(second.items[0].repo, RepoRef::new("ada", "widgets"));
    assert_eq!(second.items[0].kind, ItemKind::Issue(IssueState::Open));

    let variables = sent(&replay);
    assert_eq!(variables[0]["query"], "is:open assignee:@me");
    assert_eq!(variables[0]["after"], Value::Null);
    assert_eq!(variables[1]["after"], "Y3Vyc29yOjQ=");
    assert_finished(&replay);
}
