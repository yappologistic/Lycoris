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

use crate::support::{FakeGh, replay, session, viewer_exchange};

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
