//! Team reviewers: the teams a repository's pull requests can ask to review, and
//! asking one.

use lycoris_github::{RepoRef, TeamSummary, WriteRequest};

use crate::support::{self, assert_finished, run};

#[test]
fn a_repositorys_teams_are_listed_and_one_is_asked_to_review() {
    let (client, replay) = support::client("reviewer_teams");
    let teams = run(client.reviewer_teams(&RepoRef::new("octocat", "Hello-World"))).unwrap();
    assert_eq!(
        teams,
        [
            TeamSummary {
                slug: "core".to_owned(),
                name: "Core".to_owned(),
            },
            TeamSummary {
                slug: "docs-writers".to_owned(),
                name: "Docs Writers".to_owned(),
            },
        ]
    );
    let personal = run(client.reviewer_teams(&RepoRef::new("ada", "widgets"))).unwrap();
    assert_eq!(personal, [], "a repository owned by a person has no teams");

    let request =
        WriteRequest::request_team_review(&RepoRef::new("octocat", "Hello-World"), 1347, "core");
    run(client.write(&request)).unwrap();
    assert_finished(&replay);
    let sent: serde_json::Value =
        serde_json::from_slice(replay.requests()[2].body_bytes()).unwrap();
    assert_eq!(sent, serde_json::json!({ "team_reviewers": ["core"] }));
}
