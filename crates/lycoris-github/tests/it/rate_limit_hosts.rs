//! Rate-limit headers from hosts that are not GitHub's API.
//!
//! `Client::send` must record the `x-ratelimit-*` headers only of responses from GitHub's
//! API, not of the anonymous image requests of `Client::comment_image` (any URL a comment's
//! Markdown embeds) or the log download. Otherwise a server named in a comment could claim
//! the REST `core` budget is spent until a far-off reset, and `SyncService`'s `budget_wait`
//! would park the current branch's background polling until that time.
//!
//! The exchanges are hand-written; `evil.example` is a fictional host.

use std::sync::Arc;

use lycoris_github::{Client, Host, RateResource, ReplayTransport, Secret};

use crate::support::run;

/// A reset in the year 2100, the kind of value a hostile server would send.
const FAR_RESET: &str = "4102444800";

fn image_exchanges() -> ReplayTransport {
    let headers = serde_json::json!({
        "content-length": "4",
        "x-ratelimit-limit": "5000",
        "x-ratelimit-remaining": "0",
        "x-ratelimit-reset": FAR_RESET,
        "x-ratelimit-resource": "core",
    });
    let scenario = serde_json::json!({ "exchanges": [
        {
            "request": { "method": "GET", "url": "https://evil.example/pixel.png" },
            "response": { "status": 200, "headers": headers, "body_text": "\u{89}PNG" },
        },
    ]});
    ReplayTransport::from_json(&scenario.to_string()).unwrap()
}

#[test]
fn an_image_host_cannot_set_the_github_rate_limit() {
    let replay = Arc::new(image_exchanges());
    let client = Client::new(
        Host::new("github.com").unwrap(),
        Secret::new("gho_TESTtoken".to_owned()),
        replay.clone(),
    );
    let url = url::Url::parse("https://evil.example/pixel.png").unwrap();
    run(client.comment_image(&url)).unwrap();

    // The token never went to the image host (this part holds today).
    assert!(
        replay
            .requests()
            .iter()
            .all(|request| !request.headers().contains_key("authorization"))
    );
    // Fails today: the foreign host's headers became the client's `core` budget.
    assert_eq!(
        client.rate_limit(RateResource::Core),
        None,
        "rate-limit headers from a non-API host were recorded as GitHub's budget"
    );
}
