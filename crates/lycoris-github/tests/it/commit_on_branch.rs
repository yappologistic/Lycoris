//! Applying a suggestion on GitHub: the file at the head, the exact `createCommitOnBranch`
//! request, and a moved branch recognised as stale.

use lycoris_github::{ApiError, BranchCommit, RepoRef, WriteRequest, committed_oid, is_stale_head};

use crate::support::{self, assert_finished, run};

const HEAD: &str = "6dcb09b5b57875f334f61aebed695e2e4193db5e";

#[test]
fn a_suggestion_is_committed_on_the_head_branch_and_a_moved_branch_is_stale() {
    let (client, replay) = support::client("commit_on_branch");
    let repo = RepoRef::new("octocat", "Hello-World");

    let file = run(client.file_at(&repo, HEAD, "src/back off.rs")).unwrap();
    assert_eq!(&file[..], b"fn backoff() -> u64 {\n    100\n}\n");
    let commit = BranchCommit {
        repo,
        branch: "feature/backoff".into(),
        expected_head: HEAD.into(),
        path: "src/back off.rs".into(),
        contents: b"fn backoff() -> u64 {\n    200\n}\n".to_vec(),
        headline: "Apply suggestions from code review".into(),
        body: "Co-authored-by: Mona Reviewer <mona@localhost>".into(),
    };
    let write = WriteRequest::commit_on_branch(&commit);
    let answer = run(client.write(&write)).unwrap();
    let refused = run(client.write(&write)).unwrap_err();

    assert_finished(&replay);
    assert_eq!(
        committed_oid(&answer).unwrap(),
        "7638417db6d59f3c431d3e1f261cc637155684cd"
    );
    let ApiError::GraphQl { messages } = &refused else {
        panic!("a GraphQL refusal: {refused:?}");
    };
    assert!(
        messages.iter().any(|message| is_stale_head(message)),
        "{messages:?}"
    );
    let body: serde_json::Value =
        serde_json::from_slice(replay.requests()[1].body_bytes()).unwrap();
    assert_eq!(body["operationName"], "CreateCommitOnBranch");
    assert_eq!(
        body["variables"],
        serde_json::json!({ "input": {
            "branch": {
                "repositoryNameWithOwner": "octocat/Hello-World",
                "branchName": "feature/backoff",
            },
            "expectedHeadOid": HEAD,
            "message": {
                "headline": "Apply suggestions from code review",
                "body": "Co-authored-by: Mona Reviewer <mona@localhost>",
            },
            "fileChanges": { "additions": [{
                "path": "src/back off.rs",
                "contents": "Zm4gYmFja29mZigpIC0+IHU2NCB7CiAgICAyMDAKfQo=",
            }] },
        }})
    );
}
