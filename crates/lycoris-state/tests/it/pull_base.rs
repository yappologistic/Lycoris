//! Changing a pull request's base through its detail scope: the new base shows at once,
//! a base GitHub refuses (no such branch: 422) rolls back with GitHub's reason, and an accepted
//! one is confirmed by the refetch that follows, timeline event included.
//!
//! The writes are hand-written from docs.github.com "Update a pull request" (`PATCH
//! /repos/{owner}/{repo}/pulls/{pull_number}`, `base`: "The name of the branch you want your
//! changes pulled into. This should be an existing branch on the current repository."; 422
//! "Validation failed"), API version 2026-03-10; the 422 body has the shape GitHub sends for an
//! invalid field (`{"resource":"PullRequest","field":"base","code":"invalid"}`). The reads are
//! `lycoris-github`'s `pull_conversation` fixture. Repositories and people are fictional.

use std::sync::Arc;

use gpui::{AppContext as _, Entity, TestAppContext};
use lycoris_git::RemoteRepo;
use lycoris_github::{EventKind, Host, Secret, TimelineItem};
use lycoris_state::{
    Capabilities, GitHubContext, GitHubWrites, PullChange, PullDetailScope, ScopeSync,
    WindowActivity, WriteError, base_refusal, submit_pull_change,
};
use lycoris_store::{AccountKey, CacheDb, DataDb, MemoryStore};
use serde_json::{Value, json};

use crate::support::{FakeGh, replay, session, temp_paths, viewer_exchange};

const TOKEN: &str = "ghp_FAKEbasetoken";
const PULL: &str = "https://api.github.com/repos/octocat/Hello-World/pulls/1347";

/// The `pull_conversation` fixture's two exchanges (detail, one timeline page), with the base
/// set to `base`; `retargeted` adds the timeline event GitHub records for the change.
fn conversation(base: &str, retargeted: bool) -> Vec<Value> {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../lycoris-github/tests/fixtures/pull_conversation.json"
    ))
    .unwrap();
    let mut exchanges = fixture["exchanges"].as_array().unwrap().clone();
    exchanges[0]["response"]["body"]["data"]["repository"]["pullRequest"]["baseRefName"] =
        base.into();
    if retargeted {
        let nodes =
            exchanges[1]["response"]["body"]["data"]["repository"]["pullRequest"]["timelineItems"]
                ["nodes"]
                .as_array_mut()
                .unwrap();
        nodes.push(json!({
            "__typename": "BaseRefChangedEvent",
            "actor": { "login": "octocat", "avatarUrl": "" },
            "createdAt": "2026-12-04T12:00:00Z",
            "previousRefName": "main",
            "currentRefName": base
        }));
    }
    exchanges
}

/// The probe of the pull request, answered 200 with `etag`: a first read, or (asked with
/// `if_none_match`) a pull request that changed since.
fn probe(if_none_match: Option<&str>, etag: &str) -> Value {
    let mut request = json!({ "method": "GET", "url": PULL });
    if let Some(tag) = if_none_match {
        request["headers"] = json!({ "if-none-match": tag });
    }
    json!({
        "request": request,
        "response": { "status": 200, "headers": { "etag": etag },
            "body": { "number": 1347, "state": "open", "updated_at": "2026-12-04T08:00:00Z" } }
    })
}

fn patch(base: &str, status: u16, body: &Value) -> Value {
    json!({
        "request": { "method": "PATCH", "url": PULL, "body": { "base": base } },
        "response": { "status": status, "body": body }
    })
}

struct Fixture {
    detail: Entity<ScopeSync<PullDetailScope>>,
    account: AccountKey,
    transport: Arc<lycoris_github::ReplayTransport>,
    /// Holds the databases' directory until the test ends.
    _root: tempfile::TempDir,
}

fn open(cx: &mut TestAppContext, exchanges: Vec<Value>) -> Fixture {
    let transport = replay(Value::Array(exchanges));
    let (_, session) = session(
        cx,
        Arc::new(MemoryStore::new()),
        transport.clone(),
        Arc::new(FakeGh::default()),
    );
    let host = Host::new("github.com").unwrap();
    let task = session.update(cx, |session, cx| {
        session.sign_in_with_token(host.clone(), Secret::new(TOKEN.to_owned()), cx)
    });
    cx.run_until_parked();
    cx.foreground_executor().block_test(task).unwrap();
    let (root, paths) = temp_paths();
    let data = Arc::new(DataDb::open(&paths).unwrap());
    let context = GitHubContext {
        session: session.clone(),
        cache: Arc::new(CacheDb::open(&paths).unwrap()),
        writes: cx.new(|_| GitHubWrites::new(session.clone(), data)),
        activity: cx.new(|_| WindowActivity::new()),
        capabilities: cx.new(|_| Capabilities::new()),
    };
    let scope = PullDetailScope::new(
        RemoteRepo {
            host: "github.com".to_owned(),
            owner: "octocat".to_owned(),
            name: "Hello-World".to_owned(),
        },
        1347,
    );
    let detail = cx.new(|cx| ScopeSync::new(scope, context, cx));
    detail.update(cx, |detail, cx| detail.set_shown(true, cx));
    cx.run_until_parked();
    Fixture {
        detail,
        account: AccountKey::new("github.com", "octocat"),
        transport,
        _root: root,
    }
}

fn base(fixture: &Fixture, cx: &mut TestAppContext) -> Option<String> {
    fixture.detail.read_with(cx, |detail, _| {
        detail.value().map(|value| value.pull().base.clone())
    })
}

#[gpui::test]
fn a_base_github_refuses_rolls_back_with_its_reason(cx: &mut TestAppContext) {
    let mut exchanges = vec![viewer_exchange(TOKEN, "octocat"), probe(None, "W/\"p1\"")];
    exchanges.extend(conversation("main", false));
    exchanges.push(patch(
        "nope",
        422,
        &json!({
            "message": "Validation Failed",
            "errors": [{ "resource": "PullRequest", "field": "base", "code": "invalid" }],
            "documentation_url": "https://docs.github.com/rest/pulls/pulls#update-a-pull-request",
            "status": "422"
        }),
    ));
    let fixture = open(cx, exchanges);
    assert_eq!(base(&fixture, cx).as_deref(), Some("main"));

    let task = fixture.detail.update(cx, |detail, cx| {
        submit_pull_change(
            detail,
            fixture.account.clone(),
            PullChange::Base("nope".to_owned()),
            cx,
        )
    });
    assert_eq!(base(&fixture, cx).as_deref(), Some("nope"), "shown at once");
    cx.run_until_parked();
    let error = cx
        .foreground_executor()
        .block_test(task.unwrap())
        .unwrap_err();
    assert_eq!(
        error,
        WriteError::Refused("PullRequest.base invalid".to_owned())
    );
    assert_eq!(
        base_refusal(&error, "nope").as_deref(),
        Some("There's no branch named “nope” on GitHub to merge into.")
    );
    assert_eq!(base(&fixture, cx).as_deref(), Some("main"), "rolled back");
    assert_eq!(fixture.transport.unmatched(), Vec::<String>::new());
}

#[gpui::test]
fn an_accepted_base_is_confirmed_by_the_refetch(cx: &mut TestAppContext) {
    let mut exchanges = vec![viewer_exchange(TOKEN, "octocat"), probe(None, "W/\"p1\"")];
    exchanges.extend(conversation("main", false));
    exchanges.push(patch(
        "develop",
        200,
        &json!({ "number": 1347, "state": "open", "base": { "ref": "develop" } }),
    ));
    // The write makes the scope read again, without the probe's ETag (scope.rs, "Optimistic
    // writes").
    exchanges.push(probe(None, "W/\"p2\""));
    exchanges.extend(conversation("develop", true));
    let fixture = open(cx, exchanges);

    let task = fixture.detail.update(cx, |detail, cx| {
        submit_pull_change(
            detail,
            fixture.account.clone(),
            PullChange::Base("develop".to_owned()),
            cx,
        )
    });
    cx.run_until_parked();
    cx.foreground_executor().block_test(task.unwrap()).unwrap();
    cx.run_until_parked();
    assert_eq!(base(&fixture, cx).as_deref(), Some("develop"));
    let retargeted = fixture.detail.read_with(cx, |detail, _| {
        detail.value().is_some_and(|value| {
            value.conversation.timeline.iter().any(|item| {
                matches!(item, TimelineItem::Event(event) if matches!(
                    &event.kind,
                    EventKind::BaseChanged { from, to } if from == "main" && to == "develop"
                ))
            })
        })
    });
    assert!(retargeted, "the refetched timeline records the change");
    assert_eq!(fixture.transport.unused(), Vec::<String>::new());
    assert_eq!(fixture.transport.unmatched(), Vec::<String>::new());
}
