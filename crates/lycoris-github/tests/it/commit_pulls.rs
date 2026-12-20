//! The pull requests of a commit: merged, open draft and closed ones told apart, and a commit
//! GitHub does not have answered as "none".

use lycoris_github::{CommitPull, PullState, RepoRef};

use crate::support::{self, assert_finished, run};

#[test]
fn a_commits_pull_requests_are_read_with_their_state() {
    let (client, replay) = support::client("commit_pulls_merged");
    let repo = RepoRef::new("octocat", "Hello-World");

    let merged =
        run(client.commit_pulls(&repo, "6dcb09b5b57875f334f61aebed695e2e4193db5e")).unwrap();
    let on_branch =
        run(client.commit_pulls(&repo, "7638417db6d59f3c431d3e1f261cc637155684cd")).unwrap();
    let unknown =
        run(client.commit_pulls(&repo, "0000000000000000000000000000000000000001")).unwrap();

    assert_finished(&replay);
    assert_eq!(
        merged,
        [CommitPull {
            number: 1347,
            title: "Amazing new feature".into(),
            state: PullState::Merged,
            draft: false,
        }]
    );
    assert_eq!(
        on_branch,
        [
            CommitPull {
                number: 1400,
                title: "Draft: try a faster parser".into(),
                state: PullState::Open,
                draft: true,
            },
            CommitPull {
                number: 1390,
                title: "Try a faster parser (first attempt)".into(),
                state: PullState::Closed,
                draft: false,
            },
        ]
    );
    assert_eq!(unknown, []);
    // One request per commit, each asking for a short page.
    let urls: Vec<String> = replay
        .requests()
        .iter()
        .map(|request| request.url().to_string())
        .collect();
    assert_eq!(urls.len(), 3);
    assert!(
        urls.iter().all(|url| url.ends_with("/pulls?per_page=10")),
        "{urls:?}"
    );
}
