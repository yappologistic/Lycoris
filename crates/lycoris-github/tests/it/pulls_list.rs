//! Pull request lists: a repository's pull requests a page at a time, the probe that gates
//! refreshing them, and pull request searches (the dashboard and filters).

use lycoris_github::{
    ApiError, CheckCounts, DashboardSection, Fetched, FromBody, PullListState, PullProbe, PullRow,
    PullState, RepoRef, ReviewDecision, RollupState, RowReview,
};

use crate::support::{self, assert_finished, run};

fn hello() -> RepoRef {
    RepoRef::new("octo-org", "hello")
}

#[test]
fn the_open_list_reads_pages_by_cursor_with_rows_ready_to_draw() {
    let (client, replay) = support::client("pulls_list_open");

    let first = run(client.pull_list(&hello(), PullListState::Open, None)).unwrap();
    assert_eq!(first.total, 3);
    let cursor = first.next.clone().expect("a second page");
    let [failing, draft] = first.rows.as_slice() else {
        panic!("two rows on the first page, got {:?}", first.rows);
    };

    let row = &failing.row;
    assert_eq!(row.number, 418);
    assert_eq!(row.repo, hello());
    assert_eq!(row.state, PullState::Open);
    assert!(!row.draft);
    assert_eq!(row.head, "fetch-scheduler");
    assert_eq!(row.base, "main");
    assert_eq!(row.head_repo, Some(hello()), "from the repository itself");
    let summary = row.summary();
    assert_eq!(summary.head.branch, "fetch-scheduler");
    assert_eq!(summary.head.sha, row.head_sha);
    assert_eq!(summary.checks, Some(RollupState::Failure));
    assert_eq!(
        row.author.as_ref().map(|a| a.login.as_str()),
        Some("monalisa")
    );
    assert_eq!(row.review_decision, Some(ReviewDecision::ChangesRequested));
    assert_eq!(row.comments, 7);
    let labels: Vec<&str> = row.labels.iter().map(|label| label.name.as_str()).collect();
    assert_eq!(labels, ["bug", "sync", "perf"]);
    assert_eq!(row.label_count, 12, "the total, not the ten fetched");
    let checks = row.checks.expect("checks");
    assert_eq!(checks.state, RollupState::Failure);
    assert_eq!(
        checks.counts,
        CheckCounts {
            pending: 0,
            success: 3,
            failure: 1,
            neutral: 1,
        }
    );
    // Opinions first, then requests; hubot was asked again after asking for changes, and
    // the hidden (null) reviewer is skipped.
    let reviewers: Vec<(&str, RowReview)> = row
        .reviewers
        .iter()
        .map(|reviewer| (reviewer.login.as_str(), reviewer.review))
        .collect();
    assert_eq!(
        reviewers,
        [
            ("octocat", RowReview::Approved),
            ("hubot", RowReview::Requested),
            ("mkovac", RowReview::Commented),
            ("core", RowReview::Requested),
        ]
    );
    assert_eq!(row.reviewers[3].avatar_url, None, "teams have no avatar");

    // A deleted account, no checks, no review requirement.
    assert!(draft.row.draft);
    assert_eq!(draft.row.author, None);
    assert_eq!(draft.row.checks, None);
    assert_eq!(draft.row.review_decision, None);
    assert_eq!(draft.row.head_repo, None, "the fork was deleted");

    // Each row rebuilds from its cached node.
    assert_eq!(PullRow::from_body(&failing.body).unwrap(), failing.row);
    assert_eq!(PullRow::from_body(&draft.body).unwrap(), draft.row);

    let second = run(client.pull_list(&hello(), PullListState::Open, Some(&cursor))).unwrap();
    assert_eq!(second.next, None, "the last page");
    let [running] = second.rows.as_slice() else {
        panic!("the null node is skipped, got {:?}", second.rows);
    };
    let checks = running.row.checks.expect("checks");
    assert_eq!(checks.state, RollupState::Pending);
    assert_eq!((checks.counts.pending, checks.counts.success), (3, 3));
    assert_eq!(checks.total(), 6);
    assert_eq!(
        running.row.head_repo,
        Some(RepoRef::new("octocat", "hello")),
        "from a fork"
    );
    assert_eq!(running.row.summary().maintainer_can_modify, Some(true));
    assert_finished(&replay);
}

#[test]
fn the_closed_list_asks_for_closed_and_merged() {
    let (client, replay) = support::client("pulls_list_closed");
    let page = run(client.pull_list(&hello(), PullListState::Closed, None)).unwrap();
    let states: Vec<PullState> = page.rows.iter().map(|row| row.row.state).collect();
    assert_eq!(states, [PullState::Merged, PullState::Closed]);
    assert_finished(&replay);
}

#[test]
fn a_repository_out_of_reach_is_not_found() {
    let (client, replay) = support::client("pulls_list_not_found");
    let gone = RepoRef::new("octo-org", "gone");
    let result = run(client.pull_list(&gone, PullListState::Open, None));
    assert!(matches!(result, Err(ApiError::NotFound)), "{result:?}");
    assert_finished(&replay);
}

#[test]
fn the_probe_revalidates_and_reports_the_latest_change() {
    let (client, replay) = support::client("pulls_list_probe");

    let Fetched::Fresh { value, etag, body } = run(client.pull_list_probe(&hello(), None)).unwrap()
    else {
        panic!("the first probe is fresh");
    };
    let latest = value.latest.expect("a pull request");
    assert_eq!(latest.0, 418);
    assert_eq!(PullProbe::from_body(&body).unwrap(), value);

    let etag = etag.expect("an ETag");
    assert_eq!(
        run(client.pull_list_probe(&hello(), Some(&etag))).unwrap(),
        Fetched::NotModified
    );
    let Fetched::Fresh { value, .. } = run(client.pull_list_probe(&hello(), Some(&etag))).unwrap()
    else {
        panic!("the third probe sees a change");
    };
    assert_eq!(value.latest.map(|(number, _)| number), Some(420));
    assert_finished(&replay);
}

#[test]
fn a_dashboard_search_returns_rows_across_repositories() {
    let (client, replay) = support::client("search_pulls_review_requested");
    let page = run(client.search_pulls(&DashboardSection::ReviewRequested.search(), None)).unwrap();
    let rows: Vec<(String, u64)> = page
        .rows
        .iter()
        .map(|row| (row.row.repo.to_string(), row.row.number))
        .collect();
    assert_eq!(
        rows,
        [
            ("octo-org/runner".to_owned(), 77),
            ("monalisa/dotfiles".to_owned(), 5)
        ],
        "the issue node is skipped"
    );
    assert_eq!(page.total, 2);
    assert_eq!(page.next, None);
    assert_finished(&replay);
}
