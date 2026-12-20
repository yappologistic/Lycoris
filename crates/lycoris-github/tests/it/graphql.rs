//! Every GraphQL document checked against GitHub's vendored public schema, and the typed
//! runner's classes and error mapping.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use apollo_compiler::{ExecutableDocument, Schema};
use lycoris_github::{
    ApiError, Client, GraphQlOperation, Host, OperationKind, ReplayTransport, RequestClass, Secret,
};
use serde::Serialize;

use crate::support::{TOKEN, assert_finished, client, run};

fn graphql_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/graphql")
}

/// GitHub's public schema; a broken file fails the test loudly.
fn schema() -> apollo_compiler::validation::Valid<Schema> {
    let text = fs::read_to_string(graphql_dir().join("schema.docs.graphql")).expect("schema");
    Schema::parse_and_validate(text, "schema.docs.graphql")
        .map_err(|invalid| invalid.errors.to_string())
        .expect("GitHub's public schema validates")
}

/// Every `.graphql` file is one self-contained document (its operation and the fragments it
/// uses), valid against the schema: fields, arguments, types and variables all exist.
#[test]
fn every_document_validates_against_the_vendored_schema() {
    let schema = schema();
    let mut documents: Vec<PathBuf> = fs::read_dir(graphql_dir())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.extension().is_some_and(|ext| ext == "graphql")
                && path
                    .file_name()
                    .is_some_and(|name| name != "schema.docs.graphql")
        })
        .collect();
    documents.sort();
    assert!(documents.len() >= 3, "found {documents:?}");
    let failures: Vec<String> = documents
        .iter()
        .filter_map(|path| {
            let text = fs::read_to_string(path).unwrap();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            ExecutableDocument::parse_and_validate(&schema, text, &name)
                .err()
                .map(|invalid| format!("{name}:\n{}", invalid.errors))
        })
        .collect();
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

#[test]
fn a_query_with_an_unknown_field_fails_validation() {
    let schema = schema();
    let valid = "query ViewerLogin { viewer { login } rateLimit { cost remaining resetAt } }";
    assert!(ExecutableDocument::parse_and_validate(&schema, valid, "valid.graphql").is_ok());
    let renamed = "query ViewerLogin { viewer { loginName } }";
    let invalid = ExecutableDocument::parse_and_validate(&schema, renamed, "invalid.graphql");
    let errors = invalid.err().map(|invalid| invalid.errors.to_string());
    assert!(
        errors
            .as_deref()
            .is_some_and(|text| text.contains("loginName")),
        "{errors:?}"
    );
}

/// The templates query through the typed runner.
struct PullTemplates;

#[derive(Serialize)]
struct RepoVariables {
    owner: &'static str,
    name: &'static str,
}

impl GraphQlOperation for PullTemplates {
    const NAME: &'static str = "PullTemplates";
    const DOCUMENT: &'static str = include_str!("../../src/graphql/pull_templates.graphql");
    const KIND: OperationKind = OperationKind::Query;
    type Variables = RepoVariables;
    type Data = serde_json::Value;
}

#[test]
fn the_typed_runner_sends_the_operation_as_a_read_and_maps_not_found() {
    let (client, replay) = client("graphql_not_found");
    let variables = RepoVariables {
        owner: "cli",
        name: "does-not-exist-zz",
    };
    let result = run(client.graphql::<PullTemplates>(&variables));
    assert!(matches!(result, Err(ApiError::NotFound)), "{result:?}");
    let requests = replay.requests();
    assert_eq!(requests[0].request_class(), RequestClass::Read);
    let body: serde_json::Value = serde_json::from_slice(requests[0].body_bytes()).unwrap();
    assert_eq!(body["query"], PullTemplates::DOCUMENT);
    assert_finished(&replay);
}

/// A mutation through the typed runner.
struct MarkReady;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct MarkReadyVariables {
    pull_request_id: &'static str,
}

impl GraphQlOperation for MarkReady {
    const NAME: &'static str = "MarkReady";
    const DOCUMENT: &'static str = "mutation MarkReady($pullRequestId: ID!) { \
        markPullRequestReadyForReview(input: {pullRequestId: $pullRequestId}) { clientMutationId } }";
    const KIND: OperationKind = OperationKind::Mutation;
    type Variables = MarkReadyVariables;
    type Data = serde_json::Value;
}

fn replayed(scenario: &str) -> (Client, Arc<ReplayTransport>) {
    let replay = Arc::new(ReplayTransport::from_json(scenario).unwrap());
    let client = Client::new(
        Host::new("github.com").unwrap(),
        Secret::new(TOKEN.to_owned()),
        replay.clone(),
    );
    (client, replay)
}

#[test]
fn mutations_are_writes_and_missing_scopes_hide_the_control() {
    // INSUFFICIENT_SCOPES as GitHub sends it for a token without the needed scope.
    let (client, replay) = replayed(
        r#"{"exchanges": [{"request": {"method": "POST", "url": "https://api.github.com/graphql",
            "body": {"operationName": "MarkReady", "variables": {"pullRequestId": "PR_1"}}},
          "response": {"status": 200, "body": {"errors": [{"type": "INSUFFICIENT_SCOPES",
            "message": "Your token has not been granted the required scopes to execute this query."}]}}}]}"#,
    );
    let result = run(client.graphql::<MarkReady>(&MarkReadyVariables {
        pull_request_id: "PR_1",
    }));
    assert!(
        matches!(result, Err(ApiError::Http { status, .. }) if status.as_u16() == 403),
        "{result:?}"
    );
    assert_eq!(replay.requests()[0].request_class(), RequestClass::Write);
    assert_finished(&replay);
}

#[test]
fn background_clients_mark_their_requests() {
    let (client, replay) = replayed(
        r#"{"exchanges": [{"request": {"method": "GET", "url": "https://api.github.com/repos/o/r/pulls?per_page=1"},
          "response": {"status": 200, "headers": {"etag": "W/\"1\""}, "body": []}}]}"#,
    );
    let probe =
        run(client
            .background()
            .probe(&["repos", "o", "r", "pulls"], &[("per_page", "1")], None))
        .unwrap();
    assert_eq!(
        probe,
        lycoris_github::Probe::Changed {
            etag: Some("W/\"1\"".to_owned())
        }
    );
    assert_eq!(
        replay.requests()[0].request_priority(),
        lycoris_github::Priority::Background
    );
    assert_eq!(client.priority(), lycoris_github::Priority::User);
    assert_finished(&replay);
}

/// GitHub reports a field its schema lacks as a validation error with `extensions.code` and no
/// `type` (an Enterprise server older than the field); any other unmapped error stays
/// `GraphQl`.
#[test]
fn a_schema_error_means_the_server_lacks_the_feature() {
    let (client, replay) = replayed(
        r#"{"exchanges": [{"request": {"method": "POST", "url": "https://api.github.com/graphql"},
          "response": {"status": 200, "body": {"errors": [{"path": ["query PullTemplates", "repository", "pullRequestTemplates"],
            "extensions": {"code": "undefinedField", "typeName": "Repository", "fieldName": "pullRequestTemplates"},
            "locations": [{"line": 2, "column": 5}],
            "message": "Field 'pullRequestTemplates' doesn't exist on type 'Repository'"}]}}},
          {"request": {"method": "POST", "url": "https://api.github.com/graphql"},
          "response": {"status": 200, "body": {"errors": [{"message": "Something went wrong while executing your query."}]}}}]}"#,
    );
    let variables = RepoVariables {
        owner: "o",
        name: "r",
    };
    let unsupported = run(client.graphql::<PullTemplates>(&variables));
    assert!(
        matches!(&unsupported, Err(ApiError::Unsupported { message }) if message.contains("pullRequestTemplates")),
        "{unsupported:?}"
    );
    let other = run(client.graphql::<PullTemplates>(&variables));
    assert!(matches!(other, Err(ApiError::GraphQl { .. })), "{other:?}");
    assert_finished(&replay);
}

/// The templates query decoded into a type that needs every template.
struct StrictTemplates;

#[derive(serde::Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
struct StrictRepository {
    pull_request_templates: Vec<StrictTemplate>,
}

#[derive(serde::Deserialize, Debug)]
struct StrictTemplate {
    body: String,
}

#[derive(serde::Deserialize, Debug)]
struct StrictData {
    repository: StrictRepository,
}

impl GraphQlOperation for StrictTemplates {
    const NAME: &'static str = "PullTemplates";
    const DOCUMENT: &'static str = include_str!("../../src/graphql/pull_templates.graphql");
    const KIND: OperationKind = OperationKind::Query;
    type Variables = RepoVariables;
    type Data = StrictData;
}

#[test]
fn a_hole_the_decoder_cannot_take_reads_as_the_error_not_a_decode_failure() {
    // A partial answer whose null lands where the type needs a value: the 403 explains it.
    let (client, replay) = replayed(
        r#"{"exchanges": [{"request": {"method": "POST", "url": "https://api.github.com/graphql"},
          "response": {"status": 200, "body": {
            "data": {"repository": {"pullRequestTemplates": [null, {"body": "Thanks!"}]}},
            "errors": [{"type": "FORBIDDEN", "path": ["repository", "pullRequestTemplates", 0],
              "message": "Resource not accessible by integration"}]}}}]}"#,
    );
    let result = run(client.graphql::<StrictTemplates>(&RepoVariables {
        owner: "o",
        name: "r",
    }));
    assert!(
        matches!(result, Err(ApiError::Http { status, .. }) if status.as_u16() == 403),
        "{result:?}"
    );
    assert_finished(&replay);
}

#[test]
fn a_partial_answer_reaches_a_typed_caller() {
    let (client, replay) = replayed(
        r#"{"exchanges": [{"request": {"method": "POST", "url": "https://api.github.com/graphql"},
          "response": {"status": 200, "body": {
            "data": {"repository": {"pullRequestTemplates": [{"body": "Thanks!"}], "hidden": null}},
            "errors": [{"type": "NOT_FOUND", "path": ["repository", "hidden", "nodes"],
              "message": "Could not resolve to a node"}]}}}]}"#,
    );
    let data = run(client.graphql::<StrictTemplates>(&RepoVariables {
        owner: "o",
        name: "r",
    }))
    .unwrap();
    assert_eq!(data.repository.pull_request_templates[0].body, "Thanks!");
    assert_finished(&replay);
}
