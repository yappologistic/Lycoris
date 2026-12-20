//! GitHub Enterprise Server: the meta probe, REST at `/api/v3` with the API version
//! the server's release accepts, GraphQL at `/api/graphql`, and a token sign-in's `GET /user`.

use std::sync::Arc;

use lycoris_github::{Client, GraphQlOperation, Host, OperationKind, ReplayTransport, Secret};
use serde::Serialize;

use crate::support::{TOKEN, assert_finished, run};

/// A client for the address someone typed, over the named fixture.
#[expect(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a missing fixture should fail the test loudly"
)]
fn enterprise(address: &str, fixture: &str) -> (Client, Arc<ReplayTransport>) {
    let replay = Arc::new(ReplayTransport::fixture(fixture).expect("fixture loads"));
    let host = Host::from_address(address).unwrap();
    let client = Client::new(host, Secret::new(TOKEN.to_owned()), replay.clone());
    (client, replay)
}

/// The signed-in login over GraphQL.
struct GhesViewer;

#[derive(Serialize)]
struct NoVariables {}

impl GraphQlOperation for GhesViewer {
    const NAME: &'static str = "GhesViewer";
    const DOCUMENT: &'static str = "query GhesViewer { viewer { login } }";
    const KIND: OperationKind = OperationKind::Query;
    type Variables = NoVariables;
    type Data = serde_json::Value;
}

#[test]
fn a_3_21_server_is_probed_then_spoken_to_with_the_newest_version() {
    let (probe, replay) = enterprise("https://GHE.example.com/api/v3/", "ghes_sign_in");
    assert_eq!(probe.host().api_version(), "2022-11-28");
    let meta = run(probe.server_meta()).unwrap();
    assert_eq!(meta.installed_version.as_deref(), Some("3.21.0"));

    let host = probe.host().clone().with_installed_version("3.21.0");
    assert_eq!(host.api_version(), "2026-03-10");
    let client = Client::new(host, Secret::new(TOKEN.to_owned()), replay.clone());
    let viewer = run(client.viewer()).unwrap();
    assert_eq!(viewer.login, "mona");
    let scopes = viewer.scopes.expect("a classic token has scopes");
    assert!(scopes.grants("repo"));
    let data = run(client.graphql::<GhesViewer>(&NoVariables {})).unwrap();
    assert_eq!(data, serde_json::json!({ "viewer": { "login": "mona" } }));

    let requests = replay.requests();
    let urls: Vec<&str> = requests
        .iter()
        .map(|request| request.url().as_str())
        .collect();
    assert_eq!(
        urls,
        [
            "https://ghe.example.com/api/v3/meta",
            "https://ghe.example.com/api/v3/user",
            "https://ghe.example.com/api/graphql",
        ]
    );
    for request in &requests {
        assert_eq!(
            request.headers()["authorization"].to_str().unwrap(),
            format!("Bearer {TOKEN}")
        );
    }
    assert_finished(&replay);
}

#[test]
fn an_older_server_keeps_the_version_every_release_accepts() {
    let (probe, replay) = enterprise("ghe.example.com", "ghes_older_release");
    let meta = run(probe.server_meta()).unwrap();
    let host = probe
        .host()
        .clone()
        .with_installed_version(meta.installed_version.as_deref().unwrap_or_default());
    assert_eq!(host.api_version(), "2022-11-28");
    let client = Client::new(host, Secret::new(TOKEN.to_owned()), replay.clone());
    assert_eq!(run(client.viewer()).unwrap().login, "mona");
    assert_finished(&replay);
}
