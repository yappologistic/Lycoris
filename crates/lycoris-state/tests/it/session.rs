//! The session: signing in (pasted token, GitHub CLI, device flow), finding accounts again at
//! start, signing out after a 401 exactly once, and answering git's credential helper and
//! askpass requests.

use std::sync::Arc;
use std::time::Duration;

use gpui::{Entity, TestAppContext};
use lycoris_git::GitEnv;
use lycoris_git::credential::{
    CredentialAction, IpcEndpoint, Prompt, Reply, Request, SecretString, run_credential_helper,
};
use lycoris_github::{ApiError, Host, Secret, TransportError};
use lycoris_state::{
    AccountStatus, Connectivity, DeviceSignInState, NoticeAction, Placement, Session, SessionEvent,
    Severity, TokenSource,
};
use lycoris_store::{
    AccountKey, CacheDb, CachedResponse, MemoryStore, SecretError, SecretStore, StoredToken,
};
use parking_lot::Mutex;

use crate::support::{FakeGh, rejected_exchange, replay, session, temp_paths, viewer_exchange};

const PASTED: &str = "ghp_FAKEpastedtoken";

fn github() -> Host {
    Host::new("github.com").unwrap()
}

fn octocat() -> AccountKey {
    AccountKey::new("github.com", "octocat")
}

fn no_gh() -> Arc<FakeGh> {
    Arc::new(FakeGh::default())
}

/// Signs in with the pasted token and waits for it.
fn sign_in_pasted(cx: &mut TestAppContext, session: &Entity<Session>) {
    let task = session.update(cx, |session, cx| {
        session.sign_in_with_token(github(), Secret::new(PASTED.to_owned()), cx)
    });
    cx.run_until_parked();
    let signed_in = cx.foreground_executor().block_test(task).unwrap();
    assert_eq!(signed_in.account, octocat());
}

fn events_of(cx: &mut TestAppContext, session: &Entity<Session>) -> Arc<Mutex<Vec<SessionEvent>>> {
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    cx.update(|cx| {
        cx.subscribe(session, move |_, event: &SessionEvent, _| {
            sink.lock().push(event.clone());
        })
        .detach();
    });
    events
}

#[gpui::test]
fn a_pasted_token_is_checked_kept_in_the_store_and_found_again_at_start(cx: &mut TestAppContext) {
    let secrets = Arc::new(MemoryStore::new());
    let transport = replay(serde_json::json!([
        viewer_exchange(PASTED, "octocat"),
        viewer_exchange(PASTED, "octocat"),
    ]));
    let (_, first) = session(cx, secrets.clone(), transport.clone(), no_gh());
    let task = first.update(cx, |session, cx| {
        session.sign_in_with_token(github(), Secret::new(PASTED.to_owned()), cx)
    });
    cx.run_until_parked();
    let signed_in = cx.foreground_executor().block_test(task).unwrap();
    assert!(signed_in.remembered);
    assert_eq!(signed_in.missing_scopes, Vec::<(&str, &str)>::new());
    assert!(!signed_in.fine_grained);
    first.read_with(cx, |session, _| {
        let account = session.account(&octocat()).unwrap();
        assert_eq!(account.token_source, TokenSource::Keyring);
        assert_eq!(account.status, AccountStatus::Active);
        assert!(session.client_for("github.com").is_some());
        assert!(session.client_for("ghe.example.com").is_none());
    });
    let stored = secrets.get(&octocat()).unwrap().unwrap();
    assert!(stored.expose().contains(PASTED));

    // The next start finds the account through `SecretStore::accounts` and checks it.
    let (_, second) = session(cx, secrets, transport.clone(), no_gh());
    second.update(cx, Session::discover);
    cx.run_until_parked();
    second.read_with(cx, |session, _| {
        let account = session.account(&octocat()).unwrap();
        assert_eq!(account.status, AccountStatus::Active);
        assert_eq!(account.viewer.as_ref().unwrap().login, "octocat");
    });
    assert_eq!(transport.unused(), Vec::<String>::new());
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

#[gpui::test]
fn a_gh_sign_in_stores_only_a_marker_and_asks_gh_again_at_the_next_start(cx: &mut TestAppContext) {
    let secrets = Arc::new(MemoryStore::new());
    let gh = FakeGh::with_token("gho_FAKEfirst");
    // The second start must use the token gh holds then, not a copy of the first.
    let transport = replay(serde_json::json!([
        viewer_exchange("gho_FAKEfirst", "octocat"),
        viewer_exchange("gho_FAKEsecond", "octocat"),
    ]));
    let (_, first) = session(cx, secrets.clone(), transport.clone(), gh.clone());
    let task = first.update(cx, |session, cx| session.sign_in_with_gh(github(), cx));
    cx.run_until_parked();
    cx.foreground_executor().block_test(task).unwrap();
    first.read_with(cx, |session, _| {
        assert_eq!(
            session.account(&octocat()).unwrap().token_source,
            TokenSource::GhCli
        );
    });
    let stored = secrets.get(&octocat()).unwrap().unwrap();
    assert_eq!(stored.expose(), r#"{"kind":"gh-cli"}"#);
    assert_eq!(gh.times_asked(), 1);

    gh.set_token(Some("gho_FAKEsecond"));
    let (_, second) = session(cx, secrets, transport.clone(), gh.clone());
    second.update(cx, Session::discover);
    cx.run_until_parked();
    assert_eq!(gh.times_asked(), 2);
    second.read_with(cx, |session, _| {
        assert_eq!(
            session.account(&octocat()).unwrap().status,
            AccountStatus::Active
        );
    });
    assert_eq!(transport.unused(), Vec::<String>::new());
}

#[gpui::test]
fn a_gh_sign_in_without_a_gh_session_says_so(cx: &mut TestAppContext) {
    let (_, session) = session(
        cx,
        Arc::new(MemoryStore::new()),
        replay(serde_json::json!([])),
        no_gh(),
    );
    let task = session.update(cx, |session, cx| session.sign_in_with_gh(github(), cx));
    cx.run_until_parked();
    let error = cx.foreground_executor().block_test(task).unwrap_err();
    assert_eq!(
        error.to_string(),
        "the GitHub CLI is not signed in to github.com"
    );
    session.read_with(cx, |session, _| {
        assert_eq!(session.accounts(), Vec::<&lycoris_state::Account>::new());
    });
}

#[gpui::test]
fn a_rejected_token_is_not_kept(cx: &mut TestAppContext) {
    let secrets = Arc::new(MemoryStore::new());
    let (notices, session) = session(
        cx,
        secrets.clone(),
        replay(serde_json::json!([rejected_exchange(PASTED)])),
        no_gh(),
    );
    let task = session.update(cx, |session, cx| {
        session.sign_in_with_token(github(), Secret::new(PASTED.to_owned()), cx)
    });
    cx.run_until_parked();
    let error = cx.foreground_executor().block_test(task).unwrap_err();
    assert_eq!(error.to_string(), "GitHub rejected the token");
    assert_eq!(secrets.accounts().unwrap(), Vec::<AccountKey>::new());
    notices.read_with(cx, |notices, _| assert_eq!(notices.notices().len(), 0));
}

#[gpui::test]
fn a_401_signs_the_account_out_once_with_one_banner(cx: &mut TestAppContext) {
    let (notices, session) = session(
        cx,
        Arc::new(MemoryStore::new()),
        replay(serde_json::json!([viewer_exchange(PASTED, "octocat")])),
        no_gh(),
    );
    sign_in_pasted(cx, &session);
    let events = events_of(cx, &session);

    // Two pollers hit the 401 at the same time, and a third later.
    session.update(cx, |session, cx| {
        session.report_error(&octocat(), &ApiError::Unauthorized, cx);
        session.report_error(&octocat(), &ApiError::Unauthorized, cx);
    });
    cx.run_until_parked();
    session.update(cx, |session, cx| {
        session.report_error(&octocat(), &ApiError::Unauthorized, cx);
    });
    cx.run_until_parked();

    session.read_with(cx, |session, _| {
        assert_eq!(
            session.account(&octocat()).unwrap().status,
            AccountStatus::SignedOut
        );
        assert!(session.client_for("github.com").is_none());
        assert_eq!(session.git_access().helper_hosts(), Vec::<String>::new());
    });
    notices.read_with(cx, |notices, _| {
        let all: Vec<_> = notices.notices().iter().collect();
        assert_eq!(all.len(), 1);
        let banner = all[0];
        assert_eq!(banner.title.as_ref(), "Signed out of octocat");
        assert_eq!(banner.severity, Severity::Warning);
        assert_eq!(banner.placement, Placement::Banner);
        assert_eq!(banner.actions, vec![NoticeAction::SignIn(octocat())]);
        assert_eq!(banner.repeats, 1);
    });
    let signed_out = events
        .lock()
        .iter()
        .filter(|event| matches!(event, SessionEvent::SignedOut(_)))
        .count();
    assert_eq!(signed_out, 1);
}

#[gpui::test]
fn signing_in_again_clears_the_signed_out_banner(cx: &mut TestAppContext) {
    let (notices, session) = session(
        cx,
        Arc::new(MemoryStore::new()),
        replay(serde_json::json!([
            viewer_exchange(PASTED, "octocat"),
            viewer_exchange(PASTED, "octocat"),
        ])),
        no_gh(),
    );
    sign_in_pasted(cx, &session);
    session.update(cx, |session, cx| {
        session.report_error(&octocat(), &ApiError::Unauthorized, cx);
    });
    cx.run_until_parked();
    notices.read_with(cx, |notices, _| assert_eq!(notices.notices().len(), 1));
    sign_in_pasted(cx, &session);
    notices.read_with(cx, |notices, _| assert_eq!(notices.notices().len(), 0));
    session.read_with(cx, |session, _| {
        assert!(session.client_for("github.com").is_some());
    });
}

#[gpui::test]
fn a_401_for_a_gh_account_recovers_with_the_token_gh_holds_now(cx: &mut TestAppContext) {
    let gh = FakeGh::with_token("gho_FAKEfirst");
    let transport = replay(serde_json::json!([
        viewer_exchange("gho_FAKEfirst", "octocat"),
        viewer_exchange("gho_FAKEsecond", "octocat"),
    ]));
    let (notices, session) = session(
        cx,
        Arc::new(MemoryStore::new()),
        transport.clone(),
        gh.clone(),
    );
    let task = session.update(cx, |session, cx| session.sign_in_with_gh(github(), cx));
    cx.run_until_parked();
    cx.foreground_executor().block_test(task).unwrap();

    gh.set_token(Some("gho_FAKEsecond"));
    session.update(cx, |session, cx| {
        session.report_error(&octocat(), &ApiError::Unauthorized, cx);
    });
    cx.run_until_parked();
    session.read_with(cx, |session, _| {
        assert_eq!(
            session.account(&octocat()).unwrap().status,
            AccountStatus::Active
        );
        assert!(session.client_for("github.com").is_some());
    });
    notices.read_with(cx, |notices, _| assert_eq!(notices.notices().len(), 0));
    // The profile check after recovery went out with the new token.
    assert_eq!(transport.unused(), Vec::<String>::new());
}

#[gpui::test]
fn a_401_while_a_recovery_runs_joins_it_instead_of_starting_another(cx: &mut TestAppContext) {
    let gh = FakeGh::with_token("gho_FAKEfirst");
    let transport = replay(serde_json::json!([
        viewer_exchange("gho_FAKEfirst", "octocat"),
        viewer_exchange("gho_FAKEsecond", "octocat"),
    ]));
    let (_notices, session) = session(
        cx,
        Arc::new(MemoryStore::new()),
        transport.clone(),
        gh.clone(),
    );
    let task = session.update(cx, |session, cx| session.sign_in_with_gh(github(), cx));
    cx.run_until_parked();
    cx.foreground_executor().block_test(task).unwrap();
    let asked_at_sign_in = gh.times_asked();

    gh.set_token(Some("gho_FAKEsecond"));
    session.update(cx, |session, cx| {
        session.report_error(&octocat(), &ApiError::Unauthorized, cx);
    });
    // The recovery asked gh and is checking the new token when another poller hits the 401.
    while gh.times_asked() == asked_at_sign_in {
        assert!(cx.executor().tick(), "the recovery never asked gh");
    }
    session.update(cx, |session, cx| {
        session.report_error(&octocat(), &ApiError::Unauthorized, cx);
    });
    cx.run_until_parked();

    assert_eq!(gh.times_asked(), asked_at_sign_in + 1, "one recovery ran");
    session.read_with(cx, |session, _| {
        assert_eq!(
            session.account(&octocat()).unwrap().status,
            AccountStatus::Active
        );
    });
    assert_eq!(transport.unmatched(), Vec::<String>::new());
    assert_eq!(transport.unused(), Vec::<String>::new());
}

#[gpui::test]
fn a_401_for_a_gh_account_signs_out_when_gh_still_has_the_rejected_token(cx: &mut TestAppContext) {
    let gh = FakeGh::with_token("gho_FAKEfirst");
    let (notices, session) = session(
        cx,
        Arc::new(MemoryStore::new()),
        replay(serde_json::json!([viewer_exchange(
            "gho_FAKEfirst",
            "octocat"
        )])),
        gh,
    );
    let task = session.update(cx, |session, cx| session.sign_in_with_gh(github(), cx));
    cx.run_until_parked();
    cx.foreground_executor().block_test(task).unwrap();
    session.update(cx, |session, cx| {
        session.report_error(&octocat(), &ApiError::Unauthorized, cx);
    });
    cx.run_until_parked();
    session.read_with(cx, |session, _| {
        assert_eq!(
            session.account(&octocat()).unwrap().status,
            AccountStatus::SignedOut
        );
    });
    notices.read_with(cx, |notices, _| assert_eq!(notices.notices().len(), 1));
}

/// A secret store whose keyring is missing.
#[derive(Debug)]
struct NoKeyring;

impl SecretStore for NoKeyring {
    fn get(&self, _: &AccountKey) -> Result<Option<StoredToken>, SecretError> {
        Err(SecretError::Unavailable(
            "no org.freedesktop.secrets".into(),
        ))
    }

    fn set(&self, _: &AccountKey, _: &StoredToken) -> Result<(), SecretError> {
        Err(SecretError::Unavailable(
            "no org.freedesktop.secrets".into(),
        ))
    }

    fn delete(&self, _: &AccountKey) -> Result<bool, SecretError> {
        Err(SecretError::Unavailable(
            "no org.freedesktop.secrets".into(),
        ))
    }

    fn accounts(&self) -> Result<Vec<AccountKey>, SecretError> {
        Err(SecretError::Unavailable(
            "no org.freedesktop.secrets".into(),
        ))
    }
}

#[gpui::test]
fn without_a_keyring_the_sign_in_lasts_this_run_and_a_banner_says_so(cx: &mut TestAppContext) {
    let (notices, session) = session(
        cx,
        Arc::new(NoKeyring),
        replay(serde_json::json!([viewer_exchange(PASTED, "octocat")])),
        no_gh(),
    );
    let task = session.update(cx, |session, cx| {
        session.sign_in_with_token(github(), Secret::new(PASTED.to_owned()), cx)
    });
    cx.run_until_parked();
    let signed_in = cx.foreground_executor().block_test(task).unwrap();
    assert!(!signed_in.remembered);
    session.read_with(cx, |session, _| {
        assert_eq!(
            session.account(&octocat()).unwrap().token_source,
            TokenSource::Session
        );
        assert!(session.client_for("github.com").is_some());
    });
    notices.read_with(cx, |notices, _| {
        let all: Vec<_> = notices.notices().iter().collect();
        assert_eq!(all.len(), 1);
        assert_eq!(
            all[0].title.as_ref(),
            "No keyring found. You'll need to sign in again next time"
        );
        assert_eq!(all[0].placement, Placement::Banner);
    });
}

#[gpui::test]
fn signing_out_deletes_the_credential_and_everything_cached_for_the_host(cx: &mut TestAppContext) {
    let (_root, paths) = temp_paths();
    let cache = Arc::new(CacheDb::open(&paths).unwrap());
    let url = "https://api.github.com/repos/octocat/hello/pulls?head=octocat:main&state=all";
    cache
        .put_response(
            url,
            &CachedResponse {
                etag: Some("\"a\"".to_owned()),
                last_modified: None,
                fetched_at: chrono::Utc::now(),
                status: 200,
                body: Some(b"[]".to_vec()),
            },
        )
        .unwrap();
    let secrets = Arc::new(MemoryStore::new());
    let (_, session) = session(
        cx,
        secrets.clone(),
        replay(serde_json::json!([viewer_exchange(PASTED, "octocat")])),
        no_gh(),
    );
    sign_in_pasted(cx, &session);
    let task = session.update(cx, |session, cx| {
        session.sign_out(&octocat(), Some(cache.clone()), cx)
    });
    cx.run_until_parked();
    cx.foreground_executor().block_test(task);
    assert_eq!(secrets.get(&octocat()).unwrap(), None);
    assert_eq!(cache.get_response(url).unwrap(), None);
    session.read_with(cx, |session, _| {
        assert_eq!(session.accounts(), Vec::<&lycoris_state::Account>::new());
        assert!(session.client_for("github.com").is_none());
    });
}

#[gpui::test]
fn a_connection_failure_puts_the_session_offline_until_an_answer(cx: &mut TestAppContext) {
    let (_, session) = session(
        cx,
        Arc::new(MemoryStore::new()),
        replay(serde_json::json!([viewer_exchange(PASTED, "octocat")])),
        no_gh(),
    );
    sign_in_pasted(cx, &session);
    session.update(cx, |session, cx| {
        let error = ApiError::Transport(TransportError::Connect("connection refused".into()));
        session.report_error(&octocat(), &error, cx);
    });
    session.read_with(cx, |session, _| {
        assert!(matches!(
            session.connectivity(),
            Connectivity::Offline { .. }
        ));
        // Offline is not signed out: the account keeps its client.
        assert!(session.client_for("github.com").is_some());
    });
    session.update(cx, Session::report_success);
    session.read_with(cx, |session, _| {
        assert_eq!(session.connectivity(), Connectivity::Online);
    });
}

#[gpui::test]
fn a_rate_limit_is_remembered_with_its_reset_until_a_request_succeeds(cx: &mut TestAppContext) {
    let (_, session) = session(
        cx,
        Arc::new(MemoryStore::new()),
        replay(serde_json::json!([viewer_exchange(PASTED, "octocat")])),
        no_gh(),
    );
    sign_in_pasted(cx, &session);
    let at = |minute: u32| {
        chrono::TimeZone::with_ymd_and_hms(&chrono::Utc, 2026, 12, 4, 14, minute, 0).unwrap()
    };
    session.read_with(cx, |session, _| {
        assert_eq!(session.rate_limited_until(), None);
    });
    session.update(cx, |session, cx| {
        session.report_error(&octocat(), &ApiError::RateLimited { reset_at: at(2) }, cx);
    });
    session.read_with(cx, |session, _| {
        assert_eq!(session.rate_limited_until(), Some(at(2)));
        // A rate limit is an answer: the session is not offline.
        assert_eq!(session.connectivity(), Connectivity::Online);
    });
    // A second limit (GraphQL's, say) that resets later wins; an earlier one does not.
    session.update(cx, |session, cx| {
        session.report_error(&octocat(), &ApiError::RateLimited { reset_at: at(9) }, cx);
        session.report_error(&octocat(), &ApiError::RateLimited { reset_at: at(5) }, cx);
    });
    session.read_with(cx, |session, _| {
        assert_eq!(session.rate_limited_until(), Some(at(9)));
    });
    // Other failures leave it alone; an answer clears it.
    session.update(cx, |session, cx| {
        session.report_error(&octocat(), &ApiError::NotFound, cx);
    });
    session.read_with(cx, |session, _| {
        assert_eq!(session.rate_limited_until(), Some(at(9)));
    });
    session.update(cx, Session::report_success);
    session.read_with(cx, |session, _| {
        assert_eq!(session.rate_limited_until(), None);
    });
}

const CLIENT_ID: &str = "Iv1.0123456789abcdef";

fn device_exchanges(viewer_token: &str) -> serde_json::Value {
    serde_json::json!([
        {
            "request": {
                "method": "POST",
                "url": "https://github.com/login/device/code",
                "form": { "client_id": CLIENT_ID }
            },
            "response": { "status": 200, "body": {
                "device_code": "3584d83530557fdd1f46af8289938c8ef79f9dc5",
                "user_code": "WDJB-MJHT",
                "verification_uri": "https://github.com/login/device",
                "expires_in": 900,
                "interval": 5
            } }
        },
        {
            "request": {
                "method": "POST",
                "url": "https://github.com/login/oauth/access_token",
                "form": { "client_id": CLIENT_ID, "device_code": "3584d83530557fdd1f46af8289938c8ef79f9dc5" }
            },
            "response": { "status": 200, "body": { "error": "authorization_pending" } }
        },
        {
            "request": {
                "method": "POST",
                "url": "https://github.com/login/oauth/access_token",
                "form": { "client_id": CLIENT_ID, "device_code": "3584d83530557fdd1f46af8289938c8ef79f9dc5" }
            },
            "response": { "status": 200, "body": {
                "access_token": viewer_token,
                "expires_in": 28800,
                "refresh_token": "ghr_FAKEdevicerefresh",
                "refresh_token_expires_in": 15_897_600,
                "token_type": "bearer",
                "scope": "read:org,repo,user:email,workflow"
            } }
        },
        viewer_exchange(viewer_token, "octocat"),
    ])
}

#[gpui::test]
fn the_device_flow_shows_the_code_polls_and_keeps_the_token_with_its_refresh_data(
    cx: &mut TestAppContext,
) {
    let secrets = Arc::new(MemoryStore::new());
    let transport = replay(device_exchanges("gho_FAKEdevice"));
    let (_, session) = session(cx, secrets.clone(), transport.clone(), no_gh());
    let sign_in = session.update(cx, |session, cx| {
        session.start_device_sign_in(github(), CLIENT_ID.to_owned(), cx)
    });
    cx.run_until_parked();
    sign_in.read_with(cx, |sign_in, _| match sign_in.state() {
        DeviceSignInState::Waiting {
            user_code,
            verification_uri,
        } => {
            assert_eq!(user_code, "WDJB-MJHT");
            assert_eq!(verification_uri, "https://github.com/login/device");
        }
        other => panic!("expected the code to show, got {other:?}"),
    });
    // Nothing is polled before the interval GitHub set.
    cx.executor().advance_clock(Duration::from_secs(4));
    cx.run_until_parked();
    assert_eq!(transport.requests().len(), 1);
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(transport.requests().len(), 2);
    cx.executor().advance_clock(Duration::from_secs(5));
    cx.run_until_parked();
    sign_in.read_with(cx, |sign_in, _| {
        assert!(
            matches!(sign_in.state(), DeviceSignInState::SignedIn(signed_in) if signed_in.account == octocat()),
            "{:?}",
            sign_in.state()
        );
    });
    let stored: serde_json::Value =
        serde_json::from_str(secrets.get(&octocat()).unwrap().unwrap().expose()).unwrap();
    assert_eq!(stored["kind"], "token");
    assert_eq!(stored["token"], "gho_FAKEdevice");
    assert_eq!(stored["refresh_token"], "ghr_FAKEdevicerefresh");
    assert_eq!(stored["client_id"], CLIENT_ID);
    assert!(stored["expires_at"].is_string());
    session.read_with(cx, |session, _| {
        assert_eq!(
            session.account(&octocat()).unwrap().token_source,
            TokenSource::Keyring
        );
    });
    assert_eq!(transport.unused(), Vec::<String>::new());
}

#[gpui::test]
fn cancelling_the_device_flow_stops_polling_and_keeps_nothing(cx: &mut TestAppContext) {
    let secrets = Arc::new(MemoryStore::new());
    // Only the initial device-code request is recorded: strict replay fails if polling ever fires
    // after cancellation.
    let device_code_only = serde_json::Value::Array(vec![
        device_exchanges("gho_FAKEdevice").as_array().unwrap()[0].clone(),
    ]);
    let transport = replay(device_code_only);
    let (_, session) = session(cx, secrets.clone(), transport.clone(), no_gh());
    let sign_in = session.update(cx, |session, cx| {
        session.start_device_sign_in(github(), CLIENT_ID.to_owned(), cx)
    });
    cx.run_until_parked();
    sign_in.update(cx, lycoris_state::DeviceSignIn::cancel);
    cx.executor().advance_clock(Duration::from_secs(60));
    cx.run_until_parked();
    assert_eq!(transport.requests().len(), 1);
    sign_in.read_with(cx, |sign_in, _| {
        assert!(matches!(sign_in.state(), DeviceSignInState::Cancelled));
    });
    assert_eq!(secrets.accounts().unwrap(), Vec::<AccountKey>::new());
}

#[gpui::test]
fn an_expiring_device_token_is_renewed_and_the_new_pair_stored(cx: &mut TestAppContext) {
    let secrets = Arc::new(MemoryStore::new());
    let expires_at = chrono::Utc::now() + chrono::TimeDelta::minutes(2);
    let stored = serde_json::json!({
        "kind": "token",
        "token": "gho_FAKEold",
        "client_id": CLIENT_ID,
        "refresh_token": "ghr_FAKEoldrefreshtoken",
        "expires_at": expires_at,
    });
    secrets
        .set(&octocat(), &StoredToken::new(stored.to_string()))
        .unwrap();
    let transport = replay(serde_json::json!([
        {
            "request": {
                "method": "POST",
                "url": "https://github.com/login/oauth/access_token",
                "form": {
                    "client_id": CLIENT_ID,
                    "grant_type": "refresh_token",
                    "refresh_token": "ghr_FAKEoldrefreshtoken"
                }
            },
            "response": { "status": 200, "body": {
                "access_token": "gho_FAKEnew",
                "expires_in": 28800,
                "refresh_token": "ghr_FAKEnewrefreshtoken",
                "refresh_token_expires_in": 15_811_200,
                "token_type": "bearer",
                "scope": "repo"
            } }
        },
        viewer_exchange("gho_FAKEold", "octocat"),
        viewer_exchange("gho_FAKEnew", "octocat"),
    ]));
    let (notices, session) = session(cx, secrets.clone(), transport, no_gh());
    session.update(cx, Session::discover);
    cx.run_until_parked();
    let stored: serde_json::Value =
        serde_json::from_str(secrets.get(&octocat()).unwrap().unwrap().expose()).unwrap();
    assert_eq!(stored["token"], "gho_FAKEnew");
    assert_eq!(stored["refresh_token"], "ghr_FAKEnewrefreshtoken");
    session.read_with(cx, |session, _| {
        assert_eq!(
            session.account(&octocat()).unwrap().status,
            AccountStatus::Active
        );
    });
    let access = session.read_with(cx, |session, _| session.git_access());
    let reply = (access.answer())(credential_get("github.com", None));
    assert_eq!(
        reply,
        Reply::Credential {
            username: "octocat".to_owned(),
            password: SecretString::new("gho_FAKEnew"),
            expires_at: Some(stored_expiry(&stored)),
        }
    );
    notices.read_with(cx, |notices, _| assert_eq!(notices.notices().len(), 0));
}

fn stored_expiry(stored: &serde_json::Value) -> i64 {
    let text = stored["expires_at"].as_str().unwrap();
    chrono::DateTime::parse_from_rfc3339(text)
        .unwrap()
        .timestamp()
}

fn credential_get(host: &str, username: Option<&str>) -> Request {
    Request::Credential {
        action: CredentialAction::Get,
        protocol: "https".to_owned(),
        host: host.to_owned(),
        path: None,
        username: username.map(str::to_owned),
    }
}

#[gpui::test]
fn git_gets_the_token_only_for_the_signed_in_host_and_user(cx: &mut TestAppContext) {
    let (_, session) = session(
        cx,
        Arc::new(MemoryStore::new()),
        replay(serde_json::json!([viewer_exchange(PASTED, "octocat")])),
        no_gh(),
    );
    sign_in_pasted(cx, &session);
    let access = session.read_with(cx, |session, _| session.git_access());
    assert_eq!(access.helper_hosts(), vec!["github.com".to_owned()]);
    let answer = access.answer();

    assert_eq!(
        answer(credential_get("github.com", None)),
        Reply::Credential {
            username: "octocat".to_owned(),
            password: SecretString::new(PASTED),
            expires_at: None,
        }
    );
    assert_eq!(
        answer(credential_get("github.com", Some("octocat"))),
        Reply::Credential {
            username: "octocat".to_owned(),
            password: SecretString::new(PASTED),
            expires_at: None,
        }
    );
    assert_eq!(answer(credential_get("gitlab.com", None)), Reply::Cancel);
    assert_eq!(
        answer(credential_get("github.com", Some("someone-else"))),
        Reply::Cancel
    );
    let plain_http = Request::Credential {
        action: CredentialAction::Get,
        protocol: "http".to_owned(),
        host: "github.com".to_owned(),
        path: None,
        username: None,
    };
    assert_eq!(answer(plain_http), Reply::Cancel);
}

#[gpui::test]
fn git_reporting_the_token_rejected_signs_the_account_out(cx: &mut TestAppContext) {
    let (notices, session) = session(
        cx,
        Arc::new(MemoryStore::new()),
        replay(serde_json::json!([viewer_exchange(PASTED, "octocat")])),
        no_gh(),
    );
    sign_in_pasted(cx, &session);
    let answer = session
        .read_with(cx, |session, _| session.git_access())
        .answer();
    let erase = Request::Credential {
        action: CredentialAction::Erase,
        protocol: "https".to_owned(),
        host: "github.com".to_owned(),
        path: None,
        username: Some("octocat".to_owned()),
    };
    assert_eq!(answer(erase), Reply::Cancel);
    cx.run_until_parked();
    session.read_with(cx, |session, _| {
        assert_eq!(
            session.account(&octocat()).unwrap().status,
            AccountStatus::SignedOut
        );
    });
    notices.read_with(cx, |notices, _| assert_eq!(notices.notices().len(), 1));
    assert_eq!(answer(credential_get("github.com", None)), Reply::Cancel);
}

#[gpui::test]
fn the_credential_listener_answers_git_end_to_end(cx: &mut TestAppContext) {
    let (_, session) = session(
        cx,
        Arc::new(MemoryStore::new()),
        replay(serde_json::json!([viewer_exchange(PASTED, "octocat")])),
        no_gh(),
    );
    sign_in_pasted(cx, &session);
    let access = session.read_with(cx, |session, _| session.git_access());
    let runtime = tempfile::tempdir().unwrap();
    let network = access.network_env(runtime.path(), &GitEnv::user()).unwrap();
    let endpoint = IpcEndpoint {
        socket: network.env.var("LYCORIS_IPC").unwrap().unwrap().into(),
        nonce: network
            .env
            .var("LYCORIS_IPC_NONCE")
            .unwrap()
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned(),
    };
    let helpers: Vec<&(String, String)> = network
        .env
        .config()
        .iter()
        .filter(|(key, _)| key.contains("helper"))
        .collect();
    assert!(
        helpers.iter().any(|(key, _)| key.contains("github.com")),
        "{helpers:?}"
    );
    assert!(!helpers.iter().any(|(key, _)| key.contains("gitlab.com")));

    let mut output = Vec::new();
    run_credential_helper(
        "get",
        Some(&endpoint),
        &mut &b"protocol=https\nhost=github.com\n\n"[..],
        &mut output,
    )
    .unwrap();
    let output = String::from_utf8(output).unwrap();
    assert!(output.contains("username=octocat\n"), "{output}");
    assert!(output.contains(&format!("password={PASTED}\n")));

    let mut output = Vec::new();
    run_credential_helper(
        "get",
        Some(&endpoint),
        &mut &b"protocol=https\nhost=gitlab.com\n\n"[..],
        &mut output,
    )
    .unwrap();
    assert_eq!(String::from_utf8(output).unwrap(), "quit=1\n");
}

#[gpui::test]
fn passphrase_and_host_key_prompts_wait_for_the_user(cx: &mut TestAppContext) {
    let (_, session) = session(
        cx,
        Arc::new(MemoryStore::new()),
        replay(serde_json::json!([])),
        no_gh(),
    );
    let events = events_of(cx, &session);
    let access = session.read_with(cx, |session, _| session.git_access());

    let passphrase = Prompt::Passphrase {
        key: "/home/user/.ssh/id_ed25519".to_owned(),
    };
    let reply = cx.executor().spawn(access.ask(passphrase.clone()));
    cx.run_until_parked();
    let prompts = session.read_with(cx, |session, _| session.prompts());
    assert_eq!(prompts.len(), 1);
    assert_eq!(prompts[0].prompt, passphrase);
    assert!(
        events
            .lock()
            .iter()
            .any(|event| matches!(event, SessionEvent::PromptAdded(id) if *id == prompts[0].id))
    );
    let answered = session.update(cx, |session, cx| {
        session.answer_prompt(prompts[0].id, Some(SecretString::new("correct horse")), cx)
    });
    assert!(answered);
    cx.run_until_parked();
    assert_eq!(
        cx.foreground_executor().block_test(reply),
        Reply::Text(SecretString::new("correct horse"))
    );
    session.read_with(cx, |session, _| {
        assert_eq!(
            session.prompts(),
            Vec::<lycoris_state::CredentialPrompt>::new()
        );
    });

    // A host key is accepted only by an explicit answer; dismissing the prompt refuses it.
    let host_key = Prompt::HostKey {
        host: "github.com".to_owned(),
        fingerprint: "SHA256:+DiY3wvvV6TuJJhbpZisF/zLDA0zPMSvHdkr4UvCOqU".to_owned(),
        message: "The authenticity of host 'github.com' can't be established.".to_owned(),
    };
    let reply = cx.executor().spawn(access.ask(host_key));
    cx.run_until_parked();
    let id = session.read_with(cx, |session, _| session.prompts()[0].id);
    session.update(cx, |session, cx| session.answer_prompt(id, None, cx));
    cx.run_until_parked();
    assert_eq!(cx.foreground_executor().block_test(reply), Reply::Cancel);
    // Answering twice does nothing.
    assert!(!session.update(cx, |session, cx| session.answer_prompt(id, None, cx)));
}

#[gpui::test]
fn a_prompt_is_cancelled_when_the_session_goes_away(cx: &mut TestAppContext) {
    let (_, session) = session(
        cx,
        Arc::new(MemoryStore::new()),
        replay(serde_json::json!([])),
        no_gh(),
    );
    let access = session.read_with(cx, |session, _| session.git_access());
    let reply = cx.executor().spawn(access.ask(Prompt::Other {
        text: "Enter PIN for security key: ".to_owned(),
    }));
    cx.run_until_parked();
    // The job still holds its access, but nobody is left to answer.
    drop(session);
    // Released entities are dropped when effects are flushed at the end of an update.
    cx.update(|_| {});
    cx.run_until_parked();
    assert_eq!(cx.foreground_executor().block_test(reply), Reply::Cancel);
    let late = cx.executor().spawn(access.ask(Prompt::Other {
        text: "Enter PIN for security key: ".to_owned(),
    }));
    assert_eq!(cx.foreground_executor().block_test(late), Reply::Cancel);
}

/// When the operation that asked ends, its question leaves the queue, the
/// UI is told which one, and git's helper gets a cancel instead of waiting for an answer.
#[gpui::test]
fn the_question_of_an_operation_that_ended_is_withdrawn_and_the_helper_released(
    cx: &mut TestAppContext,
) {
    // Real listener and helper threads: the scheduler's non-deterministic mode.
    cx.executor().allow_parking();
    let (_, session) = session(
        cx,
        Arc::new(MemoryStore::new()),
        replay(serde_json::json!([])),
        no_gh(),
    );
    let events = events_of(cx, &session);
    let access = session.read_with(cx, |session, _| session.git_access());
    let runtime = tempfile::tempdir().unwrap();
    let network = access.network_env(runtime.path(), &GitEnv::user()).unwrap();
    let var = |name: &str| network.env.var(name).unwrap().unwrap().to_owned();
    let endpoint = IpcEndpoint {
        socket: var("LYCORIS_IPC").into(),
        nonce: var("LYCORIS_IPC_NONCE").to_str().unwrap().to_owned(),
    };
    let (sent, helper_done) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let answer = lycoris_git::credential::run_askpass(
            "Password for 'https://git.example': ",
            Some(&endpoint),
        );
        let _ = sent.send(answer.map(|answer| answer.is_some()).ok());
    });
    let mut asked = Vec::new();
    for _ in 0..500 {
        cx.run_until_parked();
        asked = session.read_with(cx, |session, _| session.prompts());
        if !asked.is_empty() {
            break;
        }
        if let Ok(early) = helper_done.recv_timeout(Duration::from_millis(10)) {
            panic!("the helper ended before asking: {early:?}");
        }
    }
    assert_eq!(asked.len(), 1, "git's question is queued");

    drop(network);
    cx.run_until_parked();
    assert!(session.read_with(cx, |session, _| session.prompts().is_empty()));
    assert!(
        events.lock().iter().any(
            |event| matches!(event, SessionEvent::PromptsWithdrawn(ids) if *ids == [asked[0].id])
        ),
        "the UI is told which question went"
    );
    assert_eq!(
        helper_done.recv_timeout(Duration::from_secs(5)).unwrap(),
        Some(false),
        "the helper got a cancel, not an answer"
    );
    // Answering it now does nothing.
    assert!(!session.update(cx, |session, cx| session.answer_prompt(
        asked[0].id,
        None,
        cx
    )));
}

/// A network that drops the request numbered `fail_at` (from 0) without an answer, as a
/// moment without Wi-Fi does, and serves the others from the replay.
struct DropsOneRequest {
    fail_at: usize,
    sent: Mutex<usize>,
    replay: Arc<lycoris_github::ReplayTransport>,
}

impl lycoris_github::Transport for DropsOneRequest {
    fn send(
        &self,
        request: lycoris_github::Request,
    ) -> futures::future::BoxFuture<'static, Result<lycoris_github::Response, TransportError>> {
        let number = {
            let mut sent = self.sent.lock();
            *sent += 1;
            *sent - 1
        };
        if number == self.fail_at {
            return Box::pin(async {
                Err(TransportError::Connect("network is unreachable".into()))
            });
        }
        self.replay.send(request)
    }
}

/// The user is on GitHub's page typing the code when one poll cannot reach GitHub: the
/// sign-in keeps waiting and polls again at the interval, so approving still signs in, rather
/// than failing and making the user start over with a new code.
#[gpui::test]
fn a_poll_that_cannot_reach_github_keeps_the_device_sign_in_waiting(cx: &mut TestAppContext) {
    let secrets = Arc::new(MemoryStore::new());
    let replay = replay(device_exchanges("gho_FAKEdevice"));
    let network = Arc::new(DropsOneRequest {
        fail_at: 1,
        sent: Mutex::new(0),
        replay: replay.clone(),
    });
    let (_, session) = session(cx, secrets, network, no_gh());
    let sign_in = session.update(cx, |session, cx| {
        session.start_device_sign_in(github(), CLIENT_ID.to_owned(), cx)
    });
    cx.run_until_parked();
    // The first poll fails to connect.
    cx.executor().advance_clock(Duration::from_secs(5));
    cx.run_until_parked();
    sign_in.read_with(cx, |sign_in, _| {
        assert!(
            matches!(sign_in.state(), DeviceSignInState::Waiting { .. }),
            "{:?}",
            sign_in.state()
        );
    });
    for _ in 0..2 {
        cx.executor().advance_clock(Duration::from_secs(5));
        cx.run_until_parked();
    }
    sign_in.read_with(cx, |sign_in, _| {
        assert!(
            matches!(sign_in.state(), DeviceSignInState::SignedIn(signed_in) if signed_in.account == octocat()),
            "{:?}",
            sign_in.state()
        );
    });
    assert_eq!(replay.unused(), Vec::<String>::new());
}

/// A keyring that reads but no longer writes (its collection locked again and the unlock
/// prompt dismissed).
#[derive(Debug)]
struct ReadOnlyKeyring(MemoryStore);

impl SecretStore for ReadOnlyKeyring {
    fn get(&self, account: &AccountKey) -> Result<Option<StoredToken>, SecretError> {
        self.0.get(account)
    }

    fn set(&self, _: &AccountKey, _: &StoredToken) -> Result<(), SecretError> {
        Err(SecretError::Dismissed)
    }

    fn delete(&self, account: &AccountKey) -> Result<bool, SecretError> {
        self.0.delete(account)
    }

    fn accounts(&self) -> Result<Vec<AccountKey>, SecretError> {
        self.0.accounts()
    }
}

/// A renewed token pair the keyring would not take: refresh tokens are single-use, so the
/// pair kept there is spent and the next start will have to sign in again. The renewal still
/// works for this run, and a banner says so now instead of a surprise "Signed out" later.
#[gpui::test]
fn a_renewed_token_the_keyring_would_not_keep_is_said_at_once(cx: &mut TestAppContext) {
    let inner = MemoryStore::new();
    let stored = serde_json::json!({
        "kind": "token",
        "token": "gho_FAKEold",
        "client_id": CLIENT_ID,
        "refresh_token": "ghr_FAKEoldrefreshtoken",
        "expires_at": chrono::Utc::now() - chrono::TimeDelta::minutes(1),
    });
    inner
        .set(&octocat(), &StoredToken::new(stored.to_string()))
        .unwrap();
    let transport = replay(serde_json::json!([
        {
            "request": {
                "method": "POST",
                "url": "https://github.com/login/oauth/access_token",
                "form": { "grant_type": "refresh_token", "refresh_token": "ghr_FAKEoldrefreshtoken" }
            },
            "response": { "status": 200, "body": {
                "access_token": "gho_FAKEnew",
                "expires_in": 28800,
                "refresh_token": "ghr_FAKEnewrefreshtoken",
                "refresh_token_expires_in": 15_811_200,
                "token_type": "bearer",
                "scope": "repo"
            } }
        },
        rejected_exchange("gho_FAKEold"),
        viewer_exchange("gho_FAKEnew", "octocat"),
    ]));
    let (notices, session) = session(
        cx,
        Arc::new(ReadOnlyKeyring(inner)),
        transport.clone(),
        no_gh(),
    );
    session.update(cx, Session::discover);
    cx.run_until_parked();
    session.read_with(cx, |session, _| {
        let account = session.account(&octocat()).unwrap();
        assert_eq!(account.status, AccountStatus::Active);
        assert_eq!(account.token_source, TokenSource::Session);
    });
    notices.read_with(cx, |notices, _| {
        let titles: Vec<_> = notices
            .notices()
            .iter()
            .map(|notice| notice.title.to_string())
            .collect();
        assert_eq!(
            titles,
            ["The keyring stayed locked. You'll need to sign in again next time"]
        );
    });
    assert_eq!(transport.unused(), Vec::<String>::new());
}

/// "Add account" while the browser (or `gh`, or the pasted token) is still the account
/// already signed in answers for that account again: the sign-in says so, so the dialog can
/// tell the user that nothing was added. Signing in again after a "Signed out", or another
/// login on the host, is not "already signed in".
#[gpui::test]
fn a_sign_in_as_an_account_already_signed_in_says_so(cx: &mut TestAppContext) {
    let (_, session) = session(
        cx,
        Arc::new(MemoryStore::new()),
        replay(serde_json::json!([
            viewer_exchange(PASTED, "octocat"),
            viewer_exchange(PASTED, "octocat"),
            viewer_exchange(PASTED, "octocat"),
            viewer_exchange("ghp_FAKEhubot", "hubot"),
        ])),
        no_gh(),
    );
    let sign_in = |token: &str, cx: &mut TestAppContext| {
        let task = session.update(cx, |session, cx| {
            session.sign_in_with_token(github(), Secret::new(token.to_owned()), cx)
        });
        cx.run_until_parked();
        cx.foreground_executor().block_test(task).unwrap()
    };
    assert!(!sign_in(PASTED, cx).existing_account, "the first sign-in");
    assert!(
        sign_in(PASTED, cx).existing_account,
        "the same account again"
    );
    session.update(cx, |session, cx| {
        session.report_error(&octocat(), &ApiError::Unauthorized, cx);
    });
    cx.run_until_parked();
    assert!(
        !sign_in(PASTED, cx).existing_account,
        "signing in again after being signed out"
    );
    assert!(
        !sign_in("ghp_FAKEhubot", cx).existing_account,
        "another login on the host"
    );
}

/// A network where every request after the first takes `delay` and then times out.
struct SlowToFail {
    delay: Duration,
    executor: gpui::BackgroundExecutor,
    sent: Mutex<usize>,
    replay: Arc<lycoris_github::ReplayTransport>,
}

impl lycoris_github::Transport for SlowToFail {
    fn send(
        &self,
        request: lycoris_github::Request,
    ) -> futures::future::BoxFuture<'static, Result<lycoris_github::Response, TransportError>> {
        let mut sent = self.sent.lock();
        *sent += 1;
        if *sent == 1 {
            return self.replay.send(request);
        }
        let (executor, delay) = (self.executor.clone(), self.delay);
        Box::pin(async move {
            executor.timer(delay).await;
            Err(TransportError::Timeout("no answer".into()))
        })
    }
}

/// The code is valid for 15 minutes from when it was shown, however long each poll takes to
/// fail: with polls of 55 s and pauses of 5 s the sign-in ends after 15 of them, not after the
/// 180 that the pauses alone would allow.
#[gpui::test]
fn slow_polls_do_not_keep_an_expired_device_code_waiting(cx: &mut TestAppContext) {
    let mut exchanges = device_exchanges("gho_FAKEdevice");
    exchanges.as_array_mut().unwrap().truncate(1);
    let network = Arc::new(SlowToFail {
        delay: Duration::from_secs(55),
        executor: cx.executor(),
        sent: Mutex::new(0),
        replay: replay(exchanges),
    });
    let (_, session) = session(cx, Arc::new(MemoryStore::new()), network.clone(), no_gh());
    let sign_in = session.update(cx, |session, cx| {
        session.start_device_sign_in(github(), CLIENT_ID.to_owned(), cx)
    });
    cx.run_until_parked();
    let pass = |seconds: u64, cx: &mut TestAppContext| {
        for _ in 0..seconds / 5 {
            cx.executor().advance_clock(Duration::from_secs(5));
            cx.run_until_parked();
        }
    };
    pass(14 * 60, cx);
    sign_in.read_with(cx, |sign_in, _| {
        assert!(
            matches!(sign_in.state(), DeviceSignInState::Waiting { .. }),
            "the code is still valid: {:?}",
            sign_in.state()
        );
    });
    pass(2 * 60, cx);
    sign_in.read_with(cx, |sign_in, _| {
        assert!(
            matches!(sign_in.state(), DeviceSignInState::Failed(_)),
            "{:?}",
            sign_in.state()
        );
    });
    let asked = *network.sent.lock();
    pass(5 * 60, cx);
    assert_eq!(*network.sent.lock(), asked, "it no longer polls");
}
