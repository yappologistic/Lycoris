//! GitHub Enterprise Server accounts: the meta probe is asked once per host and
//! run, it picks the API version every client of the host sends, and an address that is not a
//! GitHub server is refused before a token is checked. Answers follow docs.github.com (GHES
//! 3.21 "Get GitHub Enterprise Server meta information" and "API Versions"); the host, logins
//! and tokens are made up.

use std::sync::Arc;

use gpui::{Entity, TestAppContext};
use lycoris_github::{Host, ReplayTransport, Secret};
use lycoris_state::{AccountStatus, Session, SignInError, SignedIn};
use lycoris_store::{AccountKey, MemoryStore};
use serde_json::{Value, json};

use crate::support::{FakeGh, replay, session};

const MONA: &str = "ghp_FAKEenterprisemonatoken";
const HUBOT: &str = "ghp_FAKEenterprisehubottoken";
const SERVER: &str = "ghe.example.com";

fn meta(installed_version: &str) -> Value {
    json!({
        "request": {
            "method": "GET",
            "url": "https://ghe.example.com/api/v3/meta",
            "headers": { "x-github-api-version": "2022-11-28" }
        },
        "response": {
            "status": 200,
            "body": {
                "verifiable_password_authentication": false,
                "installed_version": installed_version
            }
        }
    })
}

/// `GET /user` on the server answered for `login`, when sent with `token` and `version`.
fn user(token: &str, version: &str, login: &str) -> Value {
    json!({
        "request": {
            "method": "GET",
            "url": "https://ghe.example.com/api/v3/user",
            "headers": {
                "authorization": format!("Bearer {token}"),
                "x-github-api-version": version
            }
        },
        "response": {
            "status": 200,
            "headers": { "x-oauth-scopes": "repo, read:org, workflow" },
            "body": { "login": login, "id": 3, "name": null, "avatar_url": "" }
        }
    })
}

fn sign_in(
    cx: &mut TestAppContext,
    session: &Entity<Session>,
    address: &str,
    token: &str,
) -> Result<SignedIn, SignInError> {
    let host = Host::from_address(address).unwrap();
    let task = session.update(cx, |session, cx| {
        session.sign_in_with_token(host, Secret::new(token.to_owned()), cx)
    });
    cx.run_until_parked();
    cx.foreground_executor().block_test(task)
}

fn meta_requests(transport: &ReplayTransport) -> usize {
    transport
        .requests()
        .iter()
        .filter(|request| request.url().path() == "/api/v3/meta")
        .count()
}

fn assert_finished(transport: &ReplayTransport) {
    assert_eq!(
        transport.unmatched(),
        Vec::<String>::new(),
        "unrecorded requests"
    );
    assert_eq!(
        transport.unused(),
        Vec::<String>::new(),
        "recorded but not sent"
    );
}

#[gpui::test]
fn signing_in_probes_the_server_once_and_speaks_the_version_its_release_accepts(
    cx: &mut TestAppContext,
) {
    let transport = replay(json!([
        meta("3.21.0"),
        user(MONA, "2026-03-10", "mona"),
        user(HUBOT, "2026-03-10", "hubot"),
    ]));
    let (_, session) = session(
        cx,
        Arc::new(MemoryStore::new()),
        transport.clone(),
        Arc::new(FakeGh::default()),
    );
    let first = sign_in(cx, &session, "https://GHE.example.com/", MONA).unwrap();
    assert_eq!(first.account, AccountKey::new(SERVER, "mona"));
    // A second account on the same server: no second probe.
    let second = sign_in(cx, &session, "ghe.example.com", HUBOT).unwrap();
    assert_eq!(second.account, AccountKey::new(SERVER, "hubot"));
    session.read_with(cx, |session, _| {
        let client = session.client_for(SERVER).unwrap();
        assert_eq!(client.host().api_version(), "2026-03-10");
        assert_eq!(
            session
                .account(&AccountKey::new(SERVER, "hubot"))
                .unwrap()
                .status,
            AccountStatus::Active
        );
    });
    assert_eq!(meta_requests(&transport), 1);
    assert_finished(&transport);
}

#[gpui::test]
fn a_restored_account_works_at_once_and_is_upgraded_after_one_background_probe(
    cx: &mut TestAppContext,
) {
    let secrets = Arc::new(MemoryStore::new());
    let signing_in = replay(json!([meta("3.21.0"), user(MONA, "2026-03-10", "mona")]));
    let (_, first) = session(cx, secrets.clone(), signing_in, Arc::new(FakeGh::default()));
    sign_in(cx, &first, SERVER, MONA).unwrap();

    // The next run: the profile check goes out at once with the version every release
    // accepts, next to the probe; then clients send the newest version 3.21 accepts.
    let restarting = replay(json!([
        meta("3.21.0"),
        user(MONA, "2022-11-28", "mona"),
        user(MONA, "2026-03-10", "mona"),
    ]));
    let (_, second) = session(cx, secrets, restarting.clone(), Arc::new(FakeGh::default()));
    second.update(cx, Session::discover);
    cx.run_until_parked();
    let client = second.read_with(cx, |session, _| session.client_for(SERVER).unwrap());
    assert_eq!(client.host().api_version(), "2026-03-10");
    let viewer = cx
        .foreground_executor()
        .block_test(client.viewer())
        .unwrap();
    assert_eq!(viewer.login, "mona");
    assert_eq!(meta_requests(&restarting), 1);
    assert_finished(&restarting);
}

#[gpui::test]
fn an_address_that_is_not_a_github_server_is_refused_before_the_token_is_sent_to_user(
    cx: &mut TestAppContext,
) {
    let transport = replay(json!([{
        "request": { "method": "GET", "url": "https://ghe.example.com/api/v3/meta" },
        "response": { "status": 404, "body": { "message": "Not Found" } }
    }]));
    let (_, session) = session(
        cx,
        Arc::new(MemoryStore::new()),
        transport.clone(),
        Arc::new(FakeGh::default()),
    );
    let error = sign_in(cx, &session, "https://ghe.example.com", MONA).unwrap_err();
    assert!(
        matches!(&error, SignInError::NotAServer { host } if host == SERVER),
        "{error:?}"
    );
    session.read_with(cx, |session, _| {
        assert_eq!(session.accounts(), [] as [&lycoris_state::Account; 0]);
    });
    assert_finished(&transport);
}
