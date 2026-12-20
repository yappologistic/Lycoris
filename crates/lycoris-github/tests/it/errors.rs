//! Refusals the app reacts to (rate limits, SSO), and that no `Debug` output carries the token.

use std::fmt::Write as _;

use chrono::DateTime;
use lycoris_github::{ApiError, PageCursor, RepoRef};

use crate::support::{self, TOKEN, assert_finished, run};

#[test]
fn an_exhausted_primary_limit_is_rate_limited_until_the_reset() {
    let (client, replay) = support::client("rate_limited");
    let error = run(client.repo("cli", "cli", None)).unwrap_err();
    let ApiError::RateLimited { reset_at } = error else {
        panic!("expected a rate limit, got {error:?}");
    };
    assert_eq!(reset_at.timestamp(), 1_796_369_248);
    assert_finished(&replay);
}

#[test]
fn a_secondary_limit_waits_for_retry_after() {
    let (client, replay) = support::client("secondary_rate_limited");
    let error = run(client.repo("cli", "cli", None)).unwrap_err();
    let ApiError::RateLimited { reset_at } = error else {
        panic!("expected a rate limit, got {error:?}");
    };
    // 60 seconds after the response's Date header (06:30:00 GMT).
    assert_eq!(
        reset_at,
        DateTime::parse_from_rfc3339("2026-12-04T06:31:00Z").unwrap()
    );
    assert_finished(&replay);
}

#[test]
fn sso_enforcement_carries_the_authorisation_url() {
    let (client, replay) = support::client("sso_required");
    let error = run(client.repo("octo-org", "private", None)).unwrap_err();
    assert!(
        matches!(&error, ApiError::SsoRequired { url } if url == "https://github.com/orgs/octo-org/sso?authorization_request=A0B1C2D3E4F5"),
        "{error:?}"
    );
    assert_finished(&replay);
}

/// Runs a few scenarios, success and failure, and checks the `Debug` text of every request
/// sent, every response received and every error returned.
#[test]
fn the_token_never_appears_in_debug_output() {
    let mut printed = String::new();

    let (client, replay) = support::client("unauthorized");
    let error = run(client.viewer()).unwrap_err();
    write!(printed, "{error:?} {error} {client:?}").unwrap();
    for request in replay.requests() {
        write!(printed, "{request:?} {request:#?}").unwrap();
    }

    let (client, replay) = support::client("my_repos");
    replay.allow_unused("only requests page 1 of my_repos to inspect Debug output");
    let page = run(client.my_repos(PageCursor::first())).unwrap();
    write!(printed, "{page:?}").unwrap();
    for request in replay.requests() {
        write!(printed, "{request:?}").unwrap();
    }

    let (client, replay) = support::client("create_pull_already_exists");
    let new = lycoris_github::NewPull {
        title: "t".to_owned(),
        head: "octocat:new-topic".to_owned(),
        base: "master".to_owned(),
        body: String::new(),
        draft: false,
        maintainer_can_modify: true,
    };
    let error = run(client.create_pull(&RepoRef::new("octocat", "Hello-World"), &new)).unwrap_err();
    write!(printed, "{error:?}").unwrap();
    for request in replay.requests() {
        write!(printed, "{request:?}").unwrap();
    }

    // A transport failure keeps the request out of its message too.
    let replay = std::sync::Arc::new(lycoris_github::ReplayTransport::new(Vec::new()));
    replay.allow_unmatched("intentionally triggers a transport failure for Debug inspection");
    let client = lycoris_github::Client::new(
        lycoris_github::Host::new("github.com").unwrap(),
        lycoris_github::Secret::new(TOKEN.to_owned()),
        replay,
    );
    let error = run(client.repo("nobody", "nothing", None)).unwrap_err();
    write!(printed, "{error:?} {error}").unwrap();

    assert!(!printed.contains(TOKEN), "token leaked into: {printed}");
    assert!(
        !printed.contains("TESTtoken"),
        "part of the token leaked into: {printed}"
    );
}
