//! Restoring the accounts a previous version kept: the secret-store entries Lycoris 0.2.0
//! wrote (its `{"kind": …}` JSON, or a bare token) come back signed in with one profile check
//! each and no prompt or banner; a network failure at start, including an Enterprise Server's
//! meta probe, leaves them signed in and the session offline (a transient state, never
//! "Signed out"); and a GitHub CLI account whose `gh` has no session says so with the fix.
//! Logins and tokens are made up.

use std::sync::Arc;

use futures::future::BoxFuture;
use gpui::TestAppContext;
use lycoris_github::{Request, Response, Transport, TransportError};
use lycoris_state::{AccountStatus, Connectivity, NoticeAction, Session};
use lycoris_store::{AccountKey, MemoryStore, SecretStore, StoredToken};
use serde_json::json;

use crate::support::{FakeGh, rejected_exchange, replay, session, viewer_exchange};

/// The store as 0.2.0 left it: a pasted token, a GitHub CLI account and a bare token, the
/// exact strings 0.2.0's `Credential::encode` wrote (and the bare form it read).
fn store_from_0_2_0(extra: &[(AccountKey, &str)]) -> Arc<MemoryStore> {
    let store = Arc::new(MemoryStore::new());
    let entries = [
        (
            AccountKey::new("github.com", "octocat"),
            r#"{"kind":"token","token":"ghp_FAKEstoredby020"}"#,
        ),
        (
            AccountKey::new("github.com", "hubot"),
            r#"{"kind":"gh-cli"}"#,
        ),
        (
            AccountKey::new("github.com", "monalisa"),
            "ghp_FAKEbaretokenby020",
        ),
    ];
    for (key, value) in entries.iter().chain(extra) {
        store
            .set(key, &StoredToken::new((*value).to_owned()))
            .unwrap();
    }
    store
}

#[gpui::test]
fn accounts_kept_by_0_2_0_restore_signed_in_without_a_prompt_or_banner(cx: &mut TestAppContext) {
    let transport = replay(json!([
        viewer_exchange("ghp_FAKEstoredby020", "octocat"),
        viewer_exchange("gho_FAKEghsession", "hubot"),
        viewer_exchange("ghp_FAKEbaretokenby020", "monalisa"),
    ]));
    let gh = FakeGh::with_token("gho_FAKEghsession");
    let (notices, session) = session(cx, store_from_0_2_0(&[]), transport.clone(), gh);
    session.update(cx, Session::discover);
    cx.run_until_parked();
    session.read_with(cx, |session, _| {
        for login in ["octocat", "hubot", "monalisa"] {
            let account = session
                .account(&AccountKey::new("github.com", login))
                .unwrap_or_else(|| panic!("{login} is restored"));
            assert_eq!(account.status, AccountStatus::Active, "{login}");
        }
        assert_eq!(
            session.prompts(),
            [] as [lycoris_state::CredentialPrompt; 0]
        );
    });
    notices.read_with(cx, |notices, _| assert_eq!(notices.notices().len(), 0));
    // One profile check per account and nothing else: github.com is never probed.
    assert_eq!(transport.requests().len(), 3);
    assert_eq!(transport.unmatched(), Vec::<String>::new());
    assert_eq!(transport.unused(), Vec::<String>::new());
}

/// A network that is down: every request fails to connect.
struct Offline;

impl Transport for Offline {
    fn send(&self, _: Request) -> BoxFuture<'static, Result<Response, TransportError>> {
        Box::pin(async { Err(TransportError::Connect("network is unreachable".into())) })
    }
}

#[gpui::test]
fn a_network_failure_at_start_never_signs_anyone_out(cx: &mut TestAppContext) {
    let enterprise = AccountKey::new("ghe.example.com", "mona");
    let store = store_from_0_2_0(&[(
        enterprise,
        r#"{"kind":"token","token":"ghp_FAKEenterpriseby020"}"#,
    )]);
    let gh = FakeGh::with_token("gho_FAKEghsession");
    let (notices, session) = session(cx, store, Arc::new(Offline), gh);
    session.update(cx, Session::discover);
    cx.run_until_parked();
    session.read_with(cx, |session, _| {
        assert!(matches!(
            session.connectivity(),
            Connectivity::Offline { .. }
        ));
        for account in session.accounts() {
            assert_eq!(account.status, AccountStatus::Active, "{}", account.key);
        }
        assert_eq!(session.accounts().len(), 4);
        // The Enterprise Server's failed probe left its client working.
        assert!(session.client_for("ghe.example.com").is_some());
        assert!(session.client_for("github.com").is_some());
    });
    notices.read_with(cx, |notices, _| {
        let signed_out: Vec<_> = notices
            .notices()
            .iter()
            .filter(|notice| {
                notice
                    .actions
                    .iter()
                    .any(|action| matches!(action, NoticeAction::SignIn(_)))
            })
            .map(|notice| notice.title.to_string())
            .collect();
        assert_eq!(signed_out, Vec::<String>::new());
    });
}

#[gpui::test]
fn a_github_cli_account_without_a_gh_session_says_how_to_fix_it(cx: &mut TestAppContext) {
    let hubot = AccountKey::new("github.com", "hubot");
    let store = Arc::new(MemoryStore::new());
    store
        .set(&hubot, &StoredToken::new(r#"{"kind":"gh-cli"}"#.to_owned()))
        .unwrap();
    let (notices, session) = session(cx, store, replay(json!([])), Arc::new(FakeGh::default()));
    session.update(cx, Session::discover);
    cx.run_until_parked();
    session.read_with(cx, |session, _| {
        assert_eq!(
            session.account(&hubot).unwrap().status,
            AccountStatus::SignedOut
        );
    });
    notices.read_with(cx, |notices, _| {
        let all: Vec<_> = notices.notices().iter().collect();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].title.as_ref(), "GitHub CLI session not found");
        assert_eq!(
            all[0].detail.as_deref(),
            Some(
                "Lycoris signs hubot in through the GitHub CLI, which has no session for github.com. Run gh auth login --hostname github.com in a terminal, then choose Sign in."
            )
        );
        assert_eq!(all[0].actions, vec![NoticeAction::SignIn(hubot.clone())]);
    });
}

/// A network that can be switched off: while down every request fails to connect; while up
/// requests go to the replay transport.
struct Switchable {
    down: parking_lot::Mutex<bool>,
    replay: Arc<lycoris_github::ReplayTransport>,
}

impl Transport for Switchable {
    fn send(&self, request: Request) -> BoxFuture<'static, Result<Response, TransportError>> {
        if *self.down.lock() {
            return Offline.send(request);
        }
        self.replay.send(request)
    }
}

/// An account signed in with the browser, whose access token expired while the computer was
/// asleep, and a start without a network: the renewal cannot reach GitHub, which says nothing
/// about the refresh token, so the account stays signed in, and the renewal is tried again
/// once the network is back.
#[gpui::test]
fn an_expired_token_that_cannot_be_renewed_offline_keeps_the_account(cx: &mut TestAppContext) {
    const CLIENT_ID: &str = "Iv1.0123456789abcdef";
    let octocat = AccountKey::new("github.com", "octocat");
    let store = Arc::new(MemoryStore::new());
    let stored = json!({
        "kind": "token",
        "token": "gho_FAKEexpired",
        "client_id": CLIENT_ID,
        "refresh_token": "ghr_FAKEstillgood",
        "expires_at": chrono::Utc::now() - chrono::TimeDelta::hours(3),
    });
    store
        .set(&octocat, &StoredToken::new(stored.to_string()))
        .unwrap();
    let replay = replay(json!([
        {
            "request": {
                "method": "POST",
                "url": "https://github.com/login/oauth/access_token",
                "form": {
                    "client_id": CLIENT_ID,
                    "grant_type": "refresh_token",
                    "refresh_token": "ghr_FAKEstillgood"
                }
            },
            "response": { "status": 200, "body": {
                "access_token": "gho_FAKErenewed",
                "expires_in": 28800,
                "refresh_token": "ghr_FAKErenewed",
                "refresh_token_expires_in": 15_811_200,
                "token_type": "bearer",
                "scope": "repo"
            } }
        },
        viewer_exchange("gho_FAKErenewed", "octocat"),
    ]));
    let network = Arc::new(Switchable {
        down: parking_lot::Mutex::new(true),
        replay: replay.clone(),
    });
    let (notices, session) = session(
        cx,
        store.clone(),
        network.clone(),
        Arc::new(FakeGh::default()),
    );
    session.update(cx, Session::discover);
    cx.run_until_parked();
    session.read_with(cx, |session, _| {
        assert_eq!(
            session.account(&octocat).unwrap().status,
            AccountStatus::Active
        );
        assert!(matches!(
            session.connectivity(),
            Connectivity::Offline { .. }
        ));
    });
    notices.read_with(cx, |notices, _| {
        let titles: Vec<_> = notices
            .notices()
            .iter()
            .map(|notice| notice.title.to_string())
            .collect();
        assert_eq!(titles, Vec::<String>::new());
    });

    *network.down.lock() = false;
    cx.executor()
        .advance_clock(lycoris_state::OFFLINE_FIRST_RETRY);
    cx.run_until_parked();
    let stored: serde_json::Value =
        serde_json::from_str(store.get(&octocat).unwrap().unwrap().expose()).unwrap();
    assert_eq!(stored["token"], "gho_FAKErenewed");
    assert_eq!(stored["refresh_token"], "ghr_FAKErenewed");
    session.read_with(cx, |session, _| {
        assert_eq!(
            session.account(&octocat).unwrap().status,
            AccountStatus::Active
        );
        assert_eq!(session.connectivity(), Connectivity::Online);
    });
    assert_eq!(replay.unused(), Vec::<String>::new());
}

/// The other side of the renewal: GitHub answering that the refresh token is no longer good
/// (`bad_refresh_token`) signs the account out, with one "Signed out" banner offering Sign in.
#[gpui::test]
fn a_refresh_token_github_refuses_signs_the_account_out_with_a_banner(cx: &mut TestAppContext) {
    const CLIENT_ID: &str = "Iv1.0123456789abcdef";
    let octocat = AccountKey::new("github.com", "octocat");
    let store = Arc::new(MemoryStore::new());
    let stored = json!({
        "kind": "token",
        "token": "gho_FAKEexpired",
        "client_id": CLIENT_ID,
        "refresh_token": "ghr_FAKEalreadyused",
        "expires_at": chrono::Utc::now() - chrono::TimeDelta::hours(3),
    });
    store
        .set(&octocat, &StoredToken::new(stored.to_string()))
        .unwrap();
    let transport = replay(json!([
        {
            "request": {
                "method": "POST",
                "url": "https://github.com/login/oauth/access_token",
                "form": { "grant_type": "refresh_token", "refresh_token": "ghr_FAKEalreadyused" }
            },
            "response": { "status": 200, "body": {
                "error": "bad_refresh_token",
                "error_description": "The refresh token passed is incorrect or expired."
            } }
        },
        rejected_exchange("gho_FAKEexpired"),
    ]));
    let (notices, session) = session(cx, store, transport.clone(), Arc::new(FakeGh::default()));
    session.update(cx, Session::discover);
    cx.run_until_parked();
    session.read_with(cx, |session, _| {
        assert_eq!(
            session.account(&octocat).unwrap().status,
            AccountStatus::SignedOut
        );
    });
    notices.read_with(cx, |notices, _| {
        let all: Vec<_> = notices.notices().iter().collect();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].title.as_ref(), "Signed out of octocat");
        assert_eq!(all[0].actions, vec![NoticeAction::SignIn(octocat.clone())]);
    });
    assert_eq!(transport.unused(), Vec::<String>::new());
}

/// GitHub failing on its side (a 502) while renewing is no answer about the refresh token
/// either, nor is a proxy that wants a sign-in (407), a timeout (408) or too many requests (429):
/// the account stays signed in, nothing is asked again before the backoff (the
/// profile check's 401 starts no second renewal), and the renewal after it succeeds.
#[gpui::test]
fn a_renewal_github_fails_on_its_side_is_tried_again_after_the_backoff(cx: &mut TestAppContext) {
    for status in [502, 407, 408, 429] {
        renewal_answered_with(status, cx);
    }
}

fn renewal_answered_with(status: u16, cx: &mut TestAppContext) {
    const CLIENT_ID: &str = "Iv1.0123456789abcdef";
    let octocat = AccountKey::new("github.com", "octocat");
    let store = Arc::new(MemoryStore::new());
    let stored = json!({
        "kind": "token",
        "token": "gho_FAKEexpired",
        "client_id": CLIENT_ID,
        "refresh_token": "ghr_FAKEstillgood",
        "expires_at": chrono::Utc::now() - chrono::TimeDelta::minutes(30),
    });
    store
        .set(&octocat, &StoredToken::new(stored.to_string()))
        .unwrap();
    let refresh_request = json!({
        "method": "POST",
        "url": "https://github.com/login/oauth/access_token",
        "form": { "grant_type": "refresh_token", "refresh_token": "ghr_FAKEstillgood" }
    });
    let transport = replay(json!([
        { "request": refresh_request, "response": { "status": status, "body": "no" } },
        rejected_exchange("gho_FAKEexpired"),
        { "request": refresh_request, "response": { "status": 200, "body": {
            "access_token": "gho_FAKErenewed",
            "expires_in": 28800,
            "refresh_token": "ghr_FAKErenewed",
            "refresh_token_expires_in": 15_811_200,
            "token_type": "bearer",
            "scope": "repo"
        } } },
        viewer_exchange("gho_FAKErenewed", "octocat"),
    ]));
    let (notices, session) = session(
        cx,
        store.clone(),
        transport.clone(),
        Arc::new(FakeGh::default()),
    );
    session.update(cx, Session::discover);
    cx.run_until_parked();
    assert_eq!(
        transport.requests().len(),
        2,
        "one renewal and the profile check"
    );
    session.read_with(cx, |session, _| {
        assert_eq!(
            session.account(&octocat).unwrap().status,
            AccountStatus::Active,
            "{status}"
        );
    });
    notices.read_with(cx, |notices, _| assert_eq!(notices.notices().len(), 0));

    cx.executor()
        .advance_clock(lycoris_state::OFFLINE_FIRST_RETRY);
    cx.run_until_parked();
    let stored: serde_json::Value =
        serde_json::from_str(store.get(&octocat).unwrap().unwrap().expose()).unwrap();
    assert_eq!(stored["token"], "gho_FAKErenewed");
    assert_eq!(transport.unused(), Vec::<String>::new());
}

/// A client error from GitHub's OAuth endpoint (here a 404: the server has no OAuth App
/// renewal) is an answer, not an outage: the token cannot be renewed, so the account is
/// signed out rather than kept retrying.
#[gpui::test]
fn a_renewal_github_answers_with_a_client_error_signs_the_account_out(cx: &mut TestAppContext) {
    const CLIENT_ID: &str = "Iv1.0123456789abcdef";
    let octocat = AccountKey::new("github.com", "octocat");
    let store = Arc::new(MemoryStore::new());
    let stored = json!({
        "kind": "token",
        "token": "gho_FAKEexpired",
        "client_id": CLIENT_ID,
        "refresh_token": "ghr_FAKEstillgood",
        "expires_at": chrono::Utc::now() - chrono::TimeDelta::minutes(30),
    });
    store
        .set(&octocat, &StoredToken::new(stored.to_string()))
        .unwrap();
    let transport = replay(json!([
        { "request": {
            "method": "POST",
            "url": "https://github.com/login/oauth/access_token",
            "form": { "grant_type": "refresh_token", "refresh_token": "ghr_FAKEstillgood" }
        }, "response": { "status": 404, "body": { "message": "Not Found" } } },
        rejected_exchange("gho_FAKEexpired"),
    ]));
    let (_notices, session) = session(cx, store, transport.clone(), Arc::new(FakeGh::default()));
    session.update(cx, Session::discover);
    cx.run_until_parked();
    session.read_with(cx, |session, _| {
        assert_eq!(
            session.account(&octocat).unwrap().status,
            AccountStatus::SignedOut
        );
    });
    assert_eq!(transport.unused(), Vec::<String>::new());
}
