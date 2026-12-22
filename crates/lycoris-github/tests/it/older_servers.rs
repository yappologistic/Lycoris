//! Pull request reads on a GitHub Enterprise Server whose schema lacks a field the full
//! document selects: the pull request detail and the review threads are read from
//! their basic documents after one refusal, the refusal is remembered per host and kind, and
//! nothing but a schema refusal falls back. The issue documents' half is in `issue_extras`,
//! with the check of every basic document against the published 3.17 schema.
//!
//! Fixtures `pulls_ghes_{detail,review_threads,not_schema}.json`; their `source` documents
//! the shape of a refusal.

use std::sync::Arc;

use http::StatusCode;
use lycoris_github::{
    ApiError, Client, Conversation, DocumentKind, Fetched, FromBody, ReplayTransport, RepoRef,
    ReviewThreads, ServerSchemas,
};

use crate::issue_extras::{SERVER, document, enterprise, enterprise_over, operations};
use crate::support::{assert_finished, run};

fn hello_world() -> RepoRef {
    RepoRef::new("octocat", "Hello-World")
}

/// How often `operation` was asked.
fn asked(replay: &ReplayTransport, operation: &str) -> usize {
    operations(replay)
        .iter()
        .filter(|name| *name == operation)
        .count()
}

/// The document text sent for `operation` each time it was asked.
fn sent(replay: &ReplayTransport, operation: &str) -> Vec<String> {
    replay
        .requests()
        .iter()
        .filter_map(|request| {
            serde_json::from_slice::<serde_json::Value>(request.body_bytes()).ok()
        })
        .filter(|body| body["operationName"] == operation)
        .map(|body| body["query"].as_str().unwrap().to_owned())
        .collect()
}

fn conversation(client: &Client) -> Result<(Conversation, bytes::Bytes), ApiError> {
    match run(client.pull_conversation(&hello_world(), 1347))? {
        Fetched::Fresh { value, body, .. } => Ok((value, body)),
        Fetched::NotModified => panic!("a conversation is always fresh"),
    }
}

fn threads(client: &Client) -> Result<(ReviewThreads, bytes::Bytes), ApiError> {
    match run(client.review_threads(&hello_world(), 1347))? {
        Fetched::Fresh { value, body, .. } => Ok((value, body)),
        Fetched::NotModified => panic!("review threads are always fresh"),
    }
}

/// No Enterprise Server before 3.23 has `PullRequest.viewerCanAssign`, so each refuses the
/// full detail. The pull request is read from the basic document after that one refusal,
/// with its timeline as on github.com, and assigning follows the label permission.
#[test]
fn a_pull_request_on_an_older_server_is_read_from_the_basic_document_after_one_refusal() {
    let (client, replay) = enterprise("pulls_ghes_detail");
    let schemas = client.schemas().clone();
    assert!(!schemas.reads_basic(SERVER, DocumentKind::PullDetail));

    let (value, body) = conversation(&client).unwrap();
    assert_eq!(asked(&replay, "PullDetail"), 1, "refused once");
    assert_eq!(asked(&replay, "PullDetailBasic"), 1);
    assert_eq!(
        asked(&replay, "PullTimeline"),
        1,
        "the timeline is not asked again"
    );
    assert_eq!(
        sent(&replay, "PullDetailBasic"),
        [document("pull_detail_basic")]
    );

    // The whole pull request is there: header, sidebar, merge box and timeline.
    let pull = &value.pull;
    assert_eq!((pull.number, pull.base.as_str()), (1347, "main"));
    assert_eq!(pull.labels.len(), 2);
    assert!(!value.timeline.is_empty() && value.timeline_complete);
    // The server cannot say who may assign: whoever may label may.
    assert!(pull.viewer.label && pull.viewer.assign);
    assert_eq!(
        Conversation::from_body(&body).unwrap(),
        value,
        "the cached body decodes to the same conversation"
    );
    assert!(schemas.reads_basic(SERVER, DocumentKind::PullDetail));
    assert_finished_but(&replay, 2);
    replay.allow_unused("pulls_ghes_detail fixture holds a second read exercised by the next test");
}

/// The refusal is remembered per host, for every client that shares the record (the session's
/// clients do) and for that kind of document alone: the next read sends the basic document
/// at once, and neither github.com nor the server's other documents are affected.
#[test]
fn a_refused_pull_request_detail_is_remembered_for_the_host() {
    let (client, replay) = enterprise("pulls_ghes_detail");
    let (first, _) = conversation(&client).unwrap();

    // Another account's client, or the same account after its token was renewed.
    let second = enterprise_over(&replay).with_schemas(client.schemas().clone());
    let (again, _) = conversation(&second).unwrap();
    assert_eq!(again, first);
    assert_eq!(asked(&replay, "PullDetail"), 1, "not asked twice per run");
    assert_eq!(asked(&replay, "PullDetailBasic"), 2);
    assert_finished(&replay);

    let schemas = client.schemas();
    assert!(schemas.reads_basic(SERVER, DocumentKind::PullDetail));
    assert!(!schemas.reads_basic("github.com", DocumentKind::PullDetail));
    for other in [
        DocumentKind::IssueRows,
        DocumentKind::IssueDetail,
        DocumentKind::PullRows,
        DocumentKind::ReviewThreads,
    ] {
        assert!(!schemas.reads_basic(SERVER, other), "{other:?}");
    }

    // A client with a record of its own (another run) asks for the full document again.
    let fresh = ServerSchemas::new();
    assert!(!fresh.reads_basic(SERVER, DocumentKind::PullDetail));
}

/// An Enterprise Server before 3.19 has no `viewerCanUnminimize` on a review comment. Its
/// threads are read from the basic document after one refusal, every page of it, and whoever
/// may hide a comment may show it again.
#[test]
fn review_threads_on_an_older_server_are_read_from_the_basic_document() {
    let (client, replay) = enterprise("pulls_ghes_review_threads");
    let (value, body) = threads(&client).unwrap();
    assert_eq!(
        operations(&replay),
        ["ReviewThreads", "ReviewThreadsBasic", "ReviewThreadsBasic"],
        "one refusal, then both pages from the basic document"
    );
    assert_eq!(
        sent(&replay, "ReviewThreadsBasic")[0],
        document("review_threads_basic")
    );
    assert_eq!(value.threads.len(), 3);
    let comments: Vec<_> = value
        .threads
        .iter()
        .flat_map(|thread| &thread.comments)
        .collect();
    assert_eq!(comments.len(), 5);
    for comment in &comments {
        assert!(comment.viewer_can_minimize, "the fixture's viewer may hide");
        assert!(comment.viewer_can_unminimize, "so they may show it again");
    }
    assert_eq!(ReviewThreads::from_body(&body).unwrap(), value);

    // The second read asks for the basic document alone.
    let (again, _) = threads(&client).unwrap();
    assert_eq!(again, value);
    assert_eq!(asked(&replay, "ReviewThreads"), 1);
    assert!(
        client
            .schemas()
            .reads_basic(SERVER, DocumentKind::ReviewThreads)
    );
    assert!(
        !client
            .schemas()
            .reads_basic(SERVER, DocumentKind::PullDetail)
    );
    assert_finished(&replay);
}

/// Whether an error is the one a failure maps to.
type Check = fn(&ApiError) -> bool;

/// Only the schema's refusal falls back. A rejected token, a forbidden repository, the rate
/// limit, a failed query, a gateway error and a failed connection each stay that error: no
/// basic document is sent, and nothing is remembered about the server.
#[test]
fn an_auth_or_network_error_does_not_fall_back_for_a_pull_request() {
    let (client, replay) = enterprise("pulls_ghes_not_schema");
    let expected: [(&str, Check); 5] = [
        ("a rejected token", |error| {
            matches!(error, ApiError::Unauthorized)
        }),
        (
            "a forbidden repository",
            |error| matches!(error, ApiError::Http { status, .. } if *status == StatusCode::FORBIDDEN),
        ),
        ("the rate limit", |error| {
            matches!(error, ApiError::RateLimited { .. })
        }),
        ("a failed query", |error| {
            matches!(error, ApiError::GraphQl { .. })
        }),
        (
            "a gateway error",
            |error| matches!(error, ApiError::Http { status, .. } if *status == StatusCode::BAD_GATEWAY),
        ),
    ];
    for (index, (what, is_expected)) in expected.into_iter().enumerate() {
        let error = threads(&client).expect_err(what);
        assert!(is_expected(&error), "{what}: {error:?}");
        assert_eq!(
            operations(&replay).len(),
            index + 1,
            "{what} is not followed by a second request"
        );
    }

    // The pull request itself, with a rejected token.
    let error = conversation(&client).expect_err("a rejected token");
    assert!(matches!(error, ApiError::Unauthorized), "{error:?}");
    assert_eq!(asked(&replay, "PullDetail"), 1);
    replay.allow_unused("PullDetail 401 stops before the fixture's PullTimeline exchange");

    // No connection: the transport fails before any answer.
    let offline = Arc::new(ReplayTransport::from_json(r#"{"exchanges": []}"#).unwrap());
    offline.allow_unmatched("empty replay simulates an unreachable network");
    let unreachable = enterprise_over(&offline);
    let error = conversation(&unreachable).expect_err("no connection");
    assert!(matches!(error, ApiError::Transport(_)), "{error:?}");
    let error = threads(&unreachable).expect_err("no connection");
    assert!(matches!(error, ApiError::Transport(_)), "{error:?}");

    for replay in [&replay, &offline] {
        assert_eq!(asked(replay, "PullDetailBasic"), 0);
        assert_eq!(asked(replay, "ReviewThreadsBasic"), 0);
    }
    for client in [&client, &unreachable] {
        for kind in [DocumentKind::PullDetail, DocumentKind::ReviewThreads] {
            assert!(
                !client.schemas().reads_basic(SERVER, kind),
                "nothing was learnt about the schema ({kind:?})"
            );
        }
    }
}

/// A basic document is its full document without the fields older servers lack: nothing
/// else may drift apart, or an older server would silently read a different pull request.
#[test]
fn each_basic_pull_document_is_the_full_one_without_the_fields_older_servers_lack() {
    /// The document without its comment lines.
    fn query(name: &str) -> Vec<String> {
        document(name)
            .lines()
            .filter(|line| !line.trim_start().starts_with('#'))
            .map(str::to_owned)
            .collect()
    }
    /// `lines` without the selection that starts with the line `field`, up to its closing
    /// brace when it opens one.
    fn without(lines: &[String], field: &str) -> Vec<String> {
        let start = lines
            .iter()
            .position(|line| line.trim() == field)
            .unwrap_or_else(|| panic!("no `{field}`"));
        let mut depth = 0;
        let last = lines[start..]
            .iter()
            .position(|line| {
                depth += line.matches('{').count();
                depth -= line.matches('}').count();
                depth == 0
            })
            .expect("the selection ends");
        [&lines[..start], &lines[start + last + 1..]].concat()
    }
    let detail = [
        "defaultBranchRef { name }",
        "viewerCanAssign",
        "stackEntry { position }",
        "stack {",
    ];
    for (name, operation, fields) in [
        ("pull_detail", "PullDetail", &detail[..]),
        ("review_threads", "ReviewThreads", &["viewerCanUnminimize"]),
    ] {
        let expected: Vec<String> = fields
            .iter()
            .fold(query(name), |lines, field| without(&lines, field))
            .into_iter()
            .map(|line| {
                line.replace(
                    &format!("query {operation}("),
                    &format!("query {operation}Basic("),
                )
            })
            .collect();
        assert_eq!(query(&format!("{name}_basic")), expected, "{name}_basic");
    }
}

/// Every exchange of `replay` was used but the last `left`, which a later read of the same
/// fixture uses.
fn assert_finished_but(replay: &ReplayTransport, left: usize) {
    assert_eq!(replay.unused().len(), left, "{:?}", replay.unused());
    assert_eq!(replay.unmatched(), Vec::<String>::new());
}
