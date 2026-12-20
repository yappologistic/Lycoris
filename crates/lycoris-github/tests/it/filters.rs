//! The list filters' requests: a filtered page with its open and closed counts in one round
//! trip (pull requests and issues), and the choices a repository offers the filter menus.

use lycoris_github::{
    ApiError, FilteredQueries, FromBody as _, IssueState, IssueSummary, PullRow, RepoFilterOptions,
    RepoRef, StateCounts,
};
use serde_json::{Value, json};

use crate::support::{assert_finished, client, run};

/// The JSON body of the only request the replay received.
fn sent_body(replay: &lycoris_github::ReplayTransport) -> Value {
    let requests = replay.requests();
    assert_eq!(requests.len(), 1, "one round trip");
    serde_json::from_slice(requests[0].body_bytes()).unwrap()
}

#[test]
fn a_filtered_pull_page_comes_with_its_open_and_closed_counts_in_one_request() {
    let (client, replay) = client("filtered_search_pulls");
    let filter = |state: &str| {
        format!("is:pr repo:octo-org/hello {state} label:\"good first issue\" archived:false")
    };
    let queries = FilteredQueries {
        rows: format!("{} sort:updated-desc", filter("is:open")),
        open: filter("is:open"),
        closed: filter("is:closed"),
    };

    let (page, counts) = run(client.filtered_pulls(&queries)).unwrap();

    assert_eq!(
        counts,
        StateCounts {
            open: 51,
            closed: 340
        }
    );
    assert_eq!(page.total, 51);
    assert_eq!(page.next.as_deref(), Some("Y3Vyc29yOjUw"));
    let [cached] = page.rows.as_slice() else {
        panic!(
            "the null node and the issue are skipped, got {:?}",
            page.rows
        );
    };
    assert_eq!(cached.row.number, 77);
    assert_eq!(cached.row.repo, RepoRef::new("octo-org", "hello"));
    assert_eq!(cached.row.labels[0].name, "good first issue");
    assert_eq!(
        PullRow::from_body(&cached.body).unwrap(),
        cached.row,
        "the cached node restores the same row"
    );

    let body = sent_body(&replay);
    assert_eq!(body["operationName"], "FilteredPullRequests");
    assert_eq!(
        body["variables"],
        json!({ "search": queries.rows, "open": queries.open, "closed": queries.closed }),
        "the three searches and nothing else"
    );
    assert_finished(&replay);
}

#[test]
fn a_filtered_issue_page_comes_with_its_counts_and_skips_pull_requests() {
    let (client, replay) = client("filtered_search_issues");
    let filter = |state: &str| format!("repo:octo-org/hello-world is:issue {state} label:bug");
    let queries = FilteredQueries {
        rows: format!("{} sort:created-asc", filter("is:closed")),
        open: filter("is:open"),
        closed: filter("is:closed"),
    };

    let (page, counts) = run(client.filtered_issues(&queries)).unwrap();

    assert_eq!(counts, StateCounts { open: 7, closed: 2 });
    assert_eq!(page.total, 2);
    assert_eq!(page.next, None, "the last page has no cursor to follow");
    let numbers: Vec<u64> = page.issues.iter().map(|issue| issue.number).collect();
    assert_eq!(numbers, [198], "the pull request node is skipped");
    assert!(matches!(page.issues[0].state, IssueState::Closed(_)));
    assert_eq!(page.rows.len(), page.issues.len());
    assert_eq!(
        IssueSummary::from_row_json(&page.rows[0]).unwrap(),
        page.issues[0],
        "the cached row restores the same issue"
    );

    let body = sent_body(&replay);
    assert_eq!(body["operationName"], "FilteredIssues");
    assert_eq!(
        body["variables"],
        json!({ "query": queries.rows, "open": queries.open, "closed": queries.closed })
    );
    assert_finished(&replay);
}

#[test]
fn the_filter_choices_of_a_repository_come_in_one_request_and_restore_from_their_body() {
    let (client, replay) = client("filter_options");
    let repo = RepoRef::new("octo-org", "hello-world");

    let (options, body) = run(client.repo_filter_options(&repo)).unwrap();

    let labels: Vec<&str> = options
        .labels
        .iter()
        .map(|label| label.name.as_str())
        .collect();
    assert_eq!(
        labels,
        ["bug", "good first issue", "size:XS"],
        "the null node is skipped"
    );
    assert_eq!(options.labels[0].color, "d73a4a");
    assert!(options.more_labels, "140 labels, 3 read");
    let milestones: Vec<&str> = options
        .milestones
        .iter()
        .map(|milestone| milestone.title.as_str())
        .collect();
    assert_eq!(milestones, ["0.2", "Next release"]);
    assert!(!options.more_milestones);
    let people: Vec<(&str, Option<&str>, Option<u64>)> = options
        .people
        .iter()
        .map(|user| (user.login.as_str(), user.name.as_deref(), user.id))
        .collect();
    assert_eq!(
        people,
        [
            ("monalisa", Some("Mona Lisa"), Some(2)),
            ("hubot", None, Some(3)),
            ("octocat", None, None),
        ],
        "an empty display name is no name"
    );
    assert!(!options.more_people);
    assert_eq!(
        RepoFilterOptions::from_body(&body).unwrap(),
        options,
        "the cached body restores the same choices"
    );

    let sent = replay.requests();
    let sent: Value = serde_json::from_slice(sent[0].body_bytes()).unwrap();
    assert_eq!(sent["operationName"], "RepoFilterOptions");
    assert_eq!(
        sent["variables"],
        json!({ "owner": "octo-org", "name": "hello-world" })
    );

    let missing = run(client.repo_filter_options(&RepoRef::new("octo-org", "secret")));
    assert!(matches!(missing, Err(ApiError::NotFound)), "{missing:?}");
    assert_finished(&replay);
}
