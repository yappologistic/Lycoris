//! Conversation comments and reactions as queued writes: the exact requests, and the posted
//! comment read back from GitHub's answer.

use lycoris_github::{Comment, ReactionContent, RepoRef, WriteRequest};

use crate::support::{self, assert_finished, run};

#[test]
fn comments_post_and_edit_and_reactions_add_and_remove() {
    let (client, replay) = support::client("comment_writes");
    let repo = RepoRef::new("octocat", "Hello-World");

    let answer = run(client.write(&WriteRequest::add_comment(&repo, 1347, "Ship it"))).unwrap();
    let posted = Comment::from_created(&answer).unwrap();
    assert_eq!(posted.database_id, Some(1_000_099));
    assert_eq!(posted.id, "IC_kwDOAAABmc001099");
    assert_eq!(posted.body, "Ship it");
    assert!(posted.viewer_did_author && posted.viewer_can_update);
    assert_eq!(
        posted.author.map(|author| author.login).as_deref(),
        Some("octocat")
    );

    run(client.write(&WriteRequest::edit_comment(
        &repo,
        1_000_099,
        "Ship it, please",
    )))
    .unwrap();
    run(client.write(&WriteRequest::add_reaction(
        "PR_kwDOAAABmc5xyz01",
        ReactionContent::Hooray,
    )))
    .unwrap();
    run(client.write(&WriteRequest::remove_reaction(
        "IC_kwDOAAABmc000001",
        ReactionContent::ThumbsUp,
    )))
    .unwrap();
    assert_finished(&replay);

    let bodies: Vec<serde_json::Value> = replay
        .requests()
        .iter()
        .map(|request| serde_json::from_slice(request.body_bytes()).unwrap())
        .collect();
    assert_eq!(bodies[0], serde_json::json!({ "body": "Ship it" }));
    assert_eq!(bodies[1], serde_json::json!({ "body": "Ship it, please" }));
    assert_eq!(
        bodies[2]["variables"],
        serde_json::json!({ "id": "PR_kwDOAAABmc5xyz01", "content": "HOORAY" })
    );
    assert_eq!(bodies[3]["operationName"], "RemoveReaction");
}

#[test]
fn images_load_within_the_cap_and_only_attachments_get_the_token() {
    let (client, replay) = support::client("comment_images");
    let url = |text: &str| url::Url::parse(text).unwrap();
    let attachment =
        url("https://github.com/user-attachments/assets/2f1c7a40-1d1e-4b0a-9d1c-3a6f0b7d2e11");

    let loaded = run(client.comment_image(&attachment)).unwrap();
    assert_eq!(loaded.as_deref(), Some(&b"PNGDATA"[..]), "a whole range");
    let small = run(client.comment_image(&url("https://images.example.com/small.gif"))).unwrap();
    assert_eq!(
        small.as_deref(),
        Some(&b"GIF8"[..]),
        "range ignored, small body"
    );
    let huge = run(client.comment_image(&url("https://images.example.com/huge.png"))).unwrap();
    assert_eq!(huge, None, "larger than the cap: only the first range came");
    let cut = run(client.comment_image(&url("https://images.example.com/cut.png"))).unwrap();
    assert_eq!(
        cut, None,
        "fewer bytes than the total: never a truncated image"
    );
    let gone = run(client.comment_image(&url("https://images.example.com/gone.png")));
    assert!(
        gone.is_err(),
        "a refusal is an error the view shows as failed"
    );
    let plain = run(client.comment_image(&url("http://images.example.com/a.png"))).unwrap();
    assert_eq!(plain, None, "never over plain http");
    assert_finished(&replay);

    let requests = replay.requests();
    assert!(
        requests
            .iter()
            .all(|request| request.method() == http::Method::GET),
        "no HEAD: the attachment redirect is presigned for GET only"
    );
    assert!(
        requests.iter().all(lycoris_github::Request::is_image),
        "every image request follows redirects only to GitHub's image hosts"
    );
    let authorized: Vec<bool> = requests
        .iter()
        .map(|request| request.headers().contains_key(http::header::AUTHORIZATION))
        .collect();
    assert_eq!(authorized, [true, false, false, false, false]);
}

#[test]
fn an_image_sent_whole_past_the_cap_is_cut_off_and_not_shown() {
    // A server that ignores the range and streams more than the cap is
    // stopped by the transport (here the replay, which applies the same limit) instead of
    // being buffered whole; the image is simply not shown.
    let cap = usize::try_from(lycoris_github::MAX_IMAGE_BYTES).unwrap();
    let fixture = serde_json::json!({
        "description": "One image a server sends whole, two bytes past the cap.",
        "exchanges": [{
            "request": { "method": "GET", "url": "https://images.example.com/endless.png" },
            "response": { "status": 200, "headers": {}, "body_text": "x".repeat(cap + 2) }
        }]
    });
    let replay = std::sync::Arc::new(
        lycoris_github::ReplayTransport::from_json(&fixture.to_string()).unwrap(),
    );
    let client = lycoris_github::Client::new(
        lycoris_github::Host::new("github.com").unwrap(),
        lycoris_github::Secret::new(support::TOKEN.to_owned()),
        replay.clone(),
    );
    let url = url::Url::parse("https://images.example.com/endless.png").unwrap();
    assert_eq!(run(client.comment_image(&url)).unwrap(), None);
    assert_finished(&replay);
    assert_eq!(
        replay.requests()[0].body_limit(),
        lycoris_github::MAX_IMAGE_BYTES + 1,
        "one byte past the cap is enough to know it is too large"
    );
}

#[test]
fn a_body_past_the_requests_limit_is_a_transport_failure() {
    use lycoris_github::Transport as _;

    let fixture = r#"{ "description": "A small body.", "exchanges": [
        { "request": { "method": "GET", "url": "https://api.github.com/user" },
          "response": { "status": 200, "headers": {}, "body_text": "abcdef" } },
        { "request": { "method": "GET", "url": "https://api.github.com/user" },
          "response": { "status": 200, "headers": {}, "body_text": "abcdef" } } ] }"#;
    let replay = lycoris_github::ReplayTransport::from_json(fixture).unwrap();
    let url = url::Url::parse("https://api.github.com/user").unwrap();
    let request = lycoris_github::Request::new(http::Method::GET, url, "GET /user");
    let error = run(replay.send(request.clone().max_bytes(5))).unwrap_err();
    assert!(error.is_body_too_large(), "{error:?}");
    let exact = run(replay.send(request.max_bytes(6))).unwrap();
    assert_eq!(&exact.body[..], b"abcdef", "exactly the limit is fine");
}
