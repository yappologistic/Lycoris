//! The signed-in user: profile, token scopes, and a dead token.

use lycoris_github::{ApiError, RateResource};

use crate::support::{TOKEN, assert_finished, client, run};

#[test]
fn viewer_reports_login_and_scopes() {
    let (client, replay) = client("viewer");
    let viewer = run(client.viewer()).unwrap();
    assert_eq!(viewer.login, "octocat");
    assert_eq!(viewer.id, 583_231);
    assert_eq!(viewer.name.as_deref(), Some("The Octocat"));
    let scopes = viewer.scopes.expect("a classic token has scopes");
    assert_eq!(scopes.as_slice(), ["gist", "read:org", "repo", "workflow"]);
    assert!(scopes.grants("workflow"));
    assert_finished(&replay);
}

#[test]
fn a_token_without_classic_scopes_has_none() {
    let (client, replay) = client("viewer_fine_grained");
    let viewer = run(client.viewer()).unwrap();
    assert_eq!(viewer.scopes, None);
    assert_finished(&replay);
}

#[test]
fn a_rejected_token_is_unauthorized() {
    let (client, replay) = client("unauthorized");
    let error = run(client.viewer()).unwrap_err();
    assert!(matches!(error, ApiError::Unauthorized), "{error:?}");
    assert_finished(&replay);
}

#[test]
fn every_request_carries_the_standard_headers() {
    let (client, replay) = client("viewer");
    run(client.viewer()).unwrap();
    let requests = replay.requests();
    let headers = requests[0].headers();
    assert_eq!(headers["accept"], "application/vnd.github+json");
    assert_eq!(headers["x-github-api-version"], "2026-03-10");
    assert!(
        headers["user-agent"]
            .to_str()
            .unwrap()
            .starts_with("Lycoris/")
    );
    let authorization = &headers["authorization"];
    assert_eq!(authorization.to_str().unwrap(), format!("Bearer {TOKEN}"));
    assert!(authorization.is_sensitive());
    assert_eq!(requests[0].route(), "GET /user");
}

#[test]
fn rate_limit_headers_are_recorded_per_resource() {
    let (client, _replay) = client("viewer");
    assert_eq!(client.rate_limit(RateResource::Core), None);
    run(client.viewer()).unwrap();
    let core = client
        .rate_limit(RateResource::Core)
        .expect("the response carried the headers");
    assert_eq!((core.limit, core.remaining), (5000, 4998));
    assert_eq!(core.reset_at.timestamp(), 1_796_369_248);
    assert_eq!(client.rate_limit(RateResource::Graphql), None);
}
