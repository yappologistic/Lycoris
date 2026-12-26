//! Pull requests: the branch's pull requests (revalidated), open pull requests with CI over
//! GraphQL, creating one, reviewers, the template and reviewer candidates.

use lycoris_github::{
    ApiError, Fetched, FromBody, NewPull, OpenPulls, PullState, PullSummary, RepoRef, RollupState,
    UserSummary,
};

use crate::support::{self, assert_finished, run};

fn go_gh() -> RepoRef {
    RepoRef::new("cli", "go-gh")
}

fn hello_world() -> RepoRef {
    RepoRef::new("octocat", "Hello-World")
}

#[test]
fn pulls_for_branch_qualifies_the_head_and_revalidates() {
    let (client, replay) = support::client("pulls_for_branch");
    let branch = "dependabot/github_actions/codeql-actions-dd39455b1f";

    let Fetched::Fresh { value, etag, body } =
        run(client.pulls_for_branch(&go_gh(), branch, None)).unwrap()
    else {
        panic!("expected a fresh list");
    };
    let [pull] = value.as_slice() else {
        panic!("one pull request for the branch, got {value:?}");
    };
    assert_eq!(pull.number, 339);
    assert_eq!(pull.state, PullState::Open);
    assert!(!pull.draft);
    assert_eq!(pull.url, "https://github.com/cli/go-gh/pull/339");
    assert_eq!(pull.author.as_deref(), Some("dependabot[bot]"));
    assert_eq!(pull.base, "trunk");
    assert_eq!(pull.head.branch, branch);
    assert_eq!(pull.head.sha, "711d6c84479fdb74cf51ca6b59265bbd16763ef8");
    assert_eq!(pull.head.repo, Some(go_gh()));
    // REST lists say nothing about these; they stay unknown rather than defaulted.
    assert_eq!(pull.maintainer_can_modify, None);
    assert_eq!(pull.review_decision, None);
    assert_eq!(pull.checks, None);
    assert_eq!(Vec::<PullSummary>::from_body(&body).unwrap(), value);

    let etag = etag.unwrap();
    let again = run(client.pulls_for_branch(&go_gh(), branch, Some(&etag))).unwrap();
    assert_eq!(again, Fetched::NotModified);
    assert_finished(&replay);
}

#[test]
fn open_pulls_come_page_by_page_with_their_ci_state() {
    let (client, replay) = support::client("open_pulls");
    let first = run(client.open_pulls_page(&go_gh(), None)).unwrap();
    let numbers: Vec<u64> = first.pulls.iter().map(|pull| pull.number).collect();
    assert_eq!(numbers, [339, 338]);
    let bot = &first.pulls[0];
    assert_eq!(bot.author.as_deref(), Some("dependabot"));
    assert_eq!(bot.state, PullState::Open);
    assert_eq!(bot.checks, Some(RollupState::Success));
    assert_eq!(bot.maintainer_can_modify, Some(false));
    assert_eq!(bot.review_decision, None, "the listing does not ask for it");

    let cursor = first.next.clone().expect("GitHub has a second page");
    let second = run(client.open_pulls_page(&go_gh(), Some(&cursor))).unwrap();
    assert_eq!(second.next, None, "the last page has no next one");
    let [from_fork] = second.pulls.as_slice() else {
        panic!(
            "one pull request on the second page, got {:?}",
            second.pulls
        );
    };
    assert_eq!(from_fork.number, 177);
    assert!(from_fork.draft);
    assert_eq!(from_fork.head.branch, "fix-typo");
    assert_eq!(from_fork.head.repo, Some(RepoRef::new("octocat", "go-gh")));
    assert_eq!(from_fork.checks, None, "no checks ran on the fork's head");
    assert_eq!(from_fork.maintainer_can_modify, Some(true));

    // The pages read are what a cache keeps: both decode to the whole list, and the first
    // alone says that more are open than it holds.
    let whole = OpenPulls::cache_body(&[first.raw.clone(), second.raw]).unwrap();
    let whole = OpenPulls::from_body(&whole).unwrap();
    let all: Vec<PullSummary> = first.pulls.iter().chain(&second.pulls).cloned().collect();
    assert_eq!(whole.pulls, all);
    assert!(!whole.truncated);
    let cut = OpenPulls::cache_body(&[first.raw]).unwrap();
    let cut = OpenPulls::from_body(&cut).unwrap();
    assert_eq!(cut.pulls, first.pulls);
    assert!(cut.truncated);
    assert_finished(&replay);
}

/// The open pull request listing asks GitHub for little: 25 first, 50 after, and neither the
/// review decision nor the state, because GitHub answered pages of 100 with them on a busy
/// repository with a 502. These are the exact request bodies.
#[test]
fn open_pulls_ask_for_a_small_first_page_then_pages_of_fifty() {
    let (client, replay) = support::client("open_pulls");
    let first = run(client.open_pulls_page(&go_gh(), None)).unwrap();
    run(client.open_pulls_page(&go_gh(), first.next.as_deref())).unwrap();

    let document = include_str!("../../src/graphql/open_pulls.graphql");
    let bodies: Vec<serde_json::Value> = replay
        .requests()
        .iter()
        .map(|request| serde_json::from_slice(request.body_bytes()).unwrap())
        .collect();
    let body = |first: u32, after: serde_json::Value| {
        serde_json::json!({
            "query": document,
            "operationName": "OpenPulls",
            "variables": { "owner": "cli", "name": "go-gh", "first": first, "after": after },
        })
    };
    assert_eq!(
        bodies,
        [
            body(25, serde_json::Value::Null),
            body(
                50,
                serde_json::json!("Y3Vyc29yOnYyOpK0MjAyNi0xMi0wM1QyMzo1NzozOFrOiEoDMg==")
            ),
        ]
    );
    // What made the page heavy is gone from the document itself.
    assert!(document.contains("pullRequests(first: $first, after: $after, states: OPEN"));
    assert!(!document.contains("reviewDecision"));
    let states = document
        .lines()
        .filter(|line| line.trim() == "state")
        .count();
    assert_eq!(states, 1, "the CI rollup's state, not the pull request's");
    assert_finished(&replay);
}

#[test]
fn graphql_not_found_maps_to_not_found() {
    let (client, replay) = support::client("graphql_not_found");
    let error = run(client.pull_templates(&RepoRef::new("cli", "does-not-exist-zz"))).unwrap_err();
    assert!(matches!(error, ApiError::NotFound), "{error:?}");
    assert_finished(&replay);
}

fn new_pull() -> NewPull {
    NewPull {
        title: "Amazing new feature".to_owned(),
        head: "octocat:new-topic".to_owned(),
        base: "master".to_owned(),
        body: "Please pull these awesome changes in!".to_owned(),
        draft: false,
        maintainer_can_modify: true,
    }
}

#[test]
fn create_pull_returns_the_new_pull_request() {
    let (client, replay) = support::client("create_pull");
    let created = run(client.create_pull(&hello_world(), &new_pull())).unwrap();
    assert_eq!(created.number, 1347);
    assert_eq!(
        created.url,
        "https://github.com/octocat/Hello-World/pull/1347"
    );
    assert_eq!(created.state, PullState::Open);
    assert_eq!(created.maintainer_can_modify, Some(true));
    assert_eq!(created.head.branch, "new-topic");

    let requests = replay.requests();
    let sent: serde_json::Value = serde_json::from_slice(requests[0].body_bytes()).unwrap();
    assert_eq!(sent["body"], "Please pull these awesome changes in!");
    assert_eq!(requests[0].headers()["content-type"], "application/json");
    assert_finished(&replay);
}

#[test]
fn an_existing_pull_request_is_reported_with_its_url() {
    let (client, replay) = support::client("create_pull_already_exists");
    let error = run(client.create_pull(&hello_world(), &new_pull())).unwrap_err();
    assert!(
        matches!(&error, ApiError::AlreadyExists { url: Some(url) } if url == "https://github.com/octocat/Hello-World/pull/1347"),
        "{error:?}"
    );
    assert_finished(&replay);
}

#[test]
fn other_refusals_keep_githubs_message() {
    let (client, replay) = support::client("create_pull_no_commits");
    let error = run(client.create_pull(&hello_world(), &new_pull())).unwrap_err();
    assert!(
        matches!(&error, ApiError::Validation { messages } if messages == &["No commits between master and new-topic"]),
        "{error:?}"
    );
    assert_finished(&replay);
}

#[test]
fn reviewers_are_requested_in_one_call() {
    let (client, replay) = support::client("request_reviewers");
    let logins = ["monalisa".to_owned(), "hubot".to_owned()];
    run(client.request_reviewers(&hello_world(), 1347, &logins)).unwrap();
    // An empty list makes no request at all.
    run(client.request_reviewers(&hello_world(), 1347, &[])).unwrap();
    assert_eq!(replay.requests().len(), 1);
    assert_finished(&replay);
}

#[test]
fn a_reviewer_who_cannot_review_is_a_validation_error() {
    let (client, replay) = support::client("request_reviewers_not_collaborator");
    let error =
        run(client.request_reviewers(&hello_world(), 1347, &["stranger".to_owned()])).unwrap_err();
    assert!(
        matches!(&error, ApiError::Validation { messages } if messages[0].starts_with("Reviews may only be requested from collaborators")),
        "{error:?}"
    );
    assert_finished(&replay);
}

#[test]
fn the_template_is_read_from_the_default_branch() {
    let (client, replay) = support::client("pull_template");
    let templates = run(client.pull_templates(&RepoRef::new("cli", "cli"))).unwrap();
    let [template] = templates.as_slice() else {
        panic!("one template, got {templates:?}");
    };
    assert!(
        template
            .body
            .starts_with("<!--\nThank you for contributing to GitHub CLI!"),
        "{template:?}"
    );
    assert_finished(&replay);

    let (client, replay) = support::client("pull_template_none");
    assert_eq!(run(client.pull_templates(&go_gh())).unwrap(), []);
    assert_finished(&replay);
}

#[test]
fn every_non_empty_template_is_listed_for_the_picker() {
    let (client, replay) = support::client("pull_templates_several");
    let templates = run(client.pull_templates(&RepoRef::new("ada", "widgets"))).unwrap();
    let names: Vec<&str> = templates
        .iter()
        .map(|template| template.filename.as_str())
        .collect();
    assert_eq!(names, ["bug_fix.md", "feature.md"]);
    assert_eq!(templates[1].body, "## Feature\n\nWhat does it add?\n");
    assert_finished(&replay);
}

#[test]
fn collaborators_match_the_query() {
    let (client, replay) = support::client("collaborators");
    let users = run(client.collaborators(&go_gh(), "mona")).unwrap();
    assert_eq!(
        users,
        [
            UserSummary {
                login: "monalisa".to_owned(),
                id: Some(2),
                name: Some("Mona Lisa Octocat".to_owned()),
                avatar_url: "https://avatars.githubusercontent.com/u/2?v=4".to_owned(),
            },
            UserSummary {
                login: "octocat".to_owned(),
                id: Some(583_231),
                name: None,
                avatar_url: "https://avatars.githubusercontent.com/u/583231?v=4".to_owned(),
            },
        ]
    );
    assert_finished(&replay);
}
