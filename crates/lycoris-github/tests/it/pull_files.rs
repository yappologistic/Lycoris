//! Files changed: every page of the REST listing decoded (patches, renames, binary files),
//! the 3,000-file cap, the viewer's viewed marks over GraphQL pages, and the exact bodies of
//! the mark and unmark mutations.

use std::sync::Arc;

use lycoris_github::{
    Client, Fetched, FileChange, FromBody, Host, MAX_FILE_PAGES, MAX_PULL_FILES, PullFiles,
    ReplayTransport, RepoRef, Secret, ViewedFiles, ViewedState, WriteRequest,
};

use crate::support::{self, TOKEN, assert_finished, run};

fn repo() -> RepoRef {
    RepoRef::new("octocat", "Hello-World")
}

#[test]
fn files_are_read_over_every_page_with_their_patches() {
    let (client, replay) = support::client("pull_files");
    let Fetched::Fresh { value, etag, body } = run(client.pull_files(&repo(), 1347, None)).unwrap()
    else {
        panic!("a first read is fresh");
    };
    assert_finished(&replay);
    let paths: Vec<&str> = value.files.iter().map(|file| file.path.as_str()).collect();
    assert_eq!(
        paths,
        ["README.md", "docs/guide.md", "logo.png", "src/backoff.rs"],
        "the second page, linked under /repositories/<id>, is followed"
    );
    assert_eq!(
        value.head.as_deref(),
        Some("6dcb09b5b57875f334f61aebed695e2e4193db5e"),
        "the commit the patches are numbered at"
    );
    let readme = &value.files[0];
    assert_eq!(readme.status, FileChange::Modified);
    assert_eq!((readme.additions, readme.deletions), (2, 1));
    assert!(
        readme.patch.as_deref().is_some_and(
            |patch| patch.starts_with("@@ -1,3 +1,4 @@\n # Hello-World\n-Hello world!")
        )
    );
    let renamed = &value.files[1];
    assert_eq!(renamed.status, FileChange::Renamed);
    assert_eq!(renamed.previous_path.as_deref(), Some("guide.md"));
    assert_eq!(renamed.patch, None, "a pure rename has no patch");
    assert_eq!(value.files[2].status, FileChange::Removed);
    assert_eq!(value.files[2].patch, None, "a binary file has no patch");
    assert_eq!(value.files[3].status, FileChange::Added);
    assert!(!value.is_capped());
    assert_eq!(
        etag, None,
        "a plain-array listing over two pages keeps no validator"
    );
    assert_eq!(
        PullFiles::from_body(&body).unwrap(),
        value,
        "a cached body decodes to the same files"
    );
}

/// A pull request with more files than GitHub lists: 30 full pages, each linking on.
fn capped_scenario() -> String {
    let url = |page: usize| {
        if page == 1 {
            "https://api.github.com/repos/octocat/Hello-World/pulls/1347/files?per_page=100"
                .to_owned()
        } else {
            format!(
                "https://api.github.com/repositories/1296269/pulls/1347/files?per_page=100&page={page}"
            )
        }
    };
    let exchanges: Vec<serde_json::Value> = (1..=MAX_FILE_PAGES)
        .map(|page| {
            let files: Vec<serde_json::Value> = (0..100)
                .map(|index| {
                    serde_json::json!({
                        "filename": format!("src/file_{page}_{index}.rs"),
                        "status": "added", "additions": 1, "deletions": 0,
                        "patch": "@@ -0,0 +1 @@\n+x"
                    })
                })
                .collect();
            let next = url(page + 1);
            serde_json::json!({
                "request": { "method": "GET", "url": url(page) },
                "response": {
                    "status": 200,
                    "headers": { "link": format!("<{next}>; rel=\"next\"") },
                    "body": files
                }
            })
        })
        .collect();
    serde_json::json!({ "exchanges": exchanges }).to_string()
}

#[test]
fn a_listing_stops_at_githubs_three_thousand_files_and_says_so() {
    let replay = Arc::new(ReplayTransport::from_json(&capped_scenario()).unwrap());
    let client = Client::new(
        Host::new("github.com").unwrap(),
        Secret::new(TOKEN.to_owned()),
        replay.clone(),
    );
    let Fetched::Fresh { value, .. } = run(client.pull_files(&repo(), 1347, None)).unwrap() else {
        panic!("a first read is fresh");
    };
    // The 31st page is linked but never asked for: no unmatched request.
    assert_finished(&replay);
    assert_eq!(value.files.len(), MAX_PULL_FILES);
    assert!(value.is_capped());
}

#[test]
fn viewed_marks_are_read_over_every_page() {
    let (client, replay) = support::client("pull_files_viewed");
    let Fetched::Fresh { value, body, .. } = run(client.viewed_files(&repo(), 1347)).unwrap()
    else {
        panic!("GraphQL answers are always fresh");
    };
    assert_finished(&replay);
    assert_eq!(value.state("README.md"), ViewedState::Viewed);
    assert_eq!(value.state("docs/guide.md"), ViewedState::Dismissed);
    assert_eq!(value.state("logo.png"), ViewedState::Unviewed);
    assert!(value.is_viewed("src/backoff.rs"), "the second page is read");
    assert_eq!(value.viewed_count(), 2);
    assert_eq!(ViewedFiles::from_body(&body).unwrap(), value);
}

#[test]
fn marking_and_unmarking_send_the_documented_mutations() {
    let (client, replay) = support::client("pull_files_viewed_writes");
    let pull = "PR_kwDOAAABmc0000001";
    for write in [
        WriteRequest::mark_file_viewed(pull, "logo.png"),
        WriteRequest::unmark_file_viewed(pull, "README.md"),
    ] {
        run(client.write(&write)).unwrap();
    }
    assert_finished(&replay);
    let bodies: Vec<serde_json::Value> = replay
        .requests()
        .iter()
        .map(|request| serde_json::from_slice(request.body_bytes()).unwrap())
        .collect();
    let document = |name: &str| {
        std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("src/graphql")
                .join(name),
        )
        .unwrap()
    };
    assert_eq!(
        bodies,
        [
            serde_json::json!({
                "query": document("mark_file_viewed.graphql"),
                "operationName": "MarkFileAsViewed",
                "variables": { "pullRequestId": pull, "path": "logo.png" },
            }),
            serde_json::json!({
                "query": document("unmark_file_viewed.graphql"),
                "operationName": "UnmarkFileAsViewed",
                "variables": { "pullRequestId": pull, "path": "README.md" },
            }),
        ]
    );
}
