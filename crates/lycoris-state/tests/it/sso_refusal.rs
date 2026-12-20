//! A SAML single sign-on refusal keeps its authorization URL.
//!
//! A repository of an organization that enforces SAML single sign-on answers a token that is
//! not yet authorized for it with `403` and `X-GitHub-SSO: required; url=<authorize URL>`
//! (docs.github.com, "Authenticating to the REST API": "the X-GitHub-SSO header will include a
//! URL that you can follow to authorize your token"). `lycoris-github` maps that to
//! `ApiError::SsoRequired { url }`, and `ScopeSync::failed` must not fold it into
//! `ScopeProblem::NoAccess`: the URL would be dropped, every screen would say the account
//! "can't see" the data, polling would stop, and nothing would offer the authorization the
//! user needs.
//!
//! Every list scope probes REST first, so this is the first answer an SSO-protected repository
//! gives. Repositories and the URL are fictional.

use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use gpui::{AppContext as _, TestAppContext};
use lycoris_github::{ApiError, Client, Host, Secret};
use lycoris_state::{
    Capabilities, FetchContext, GitHubContext, GitHubScope, GitHubWrites, ProbeRequest,
    ScopeAnswer, ScopeProblem, ScopeSync, WindowActivity,
};
use lycoris_store::{CacheDb, DataDb, MemoryStore, StoreError};
use serde_json::json;

use crate::support::{FakeGh, replay, session, temp_paths, viewer_exchange};

const TOKEN: &str = "ghp_FAKEssotoken";
const AUTHORIZE: &str = "https://github.com/orgs/acme/sso?authorization_request=FAKE123";

/// A list of `acme/internal`, probed like every list scope; the fetch is never reached.
#[derive(Clone)]
struct AcmeIssues;

impl GitHubScope for AcmeIssues {
    type Value = Vec<u64>;

    fn host(&self) -> &'static str {
        "github.com"
    }

    fn key(&self) -> String {
        "repos/acme/internal/issues#open".to_owned()
    }

    fn read_cache(&self, _cache: &CacheDb) -> Result<Option<Vec<u64>>, StoreError> {
        Ok(None)
    }

    fn write_cache(&self, _cache: &CacheDb, _value: &Vec<u64>) -> Result<(), StoreError> {
        Ok(())
    }

    fn probe(&self) -> Option<ProbeRequest> {
        Some(ProbeRequest::new(
            &["repos", "acme", "internal", "issues"],
            &[("per_page", "1")],
        ))
    }

    fn fetch(
        &self,
        _client: Client,
        _context: FetchContext,
    ) -> BoxFuture<'static, Result<ScopeAnswer<Vec<u64>>, ApiError>> {
        Box::pin(async { Ok(ScopeAnswer::fresh(Vec::new())) })
    }

    fn next_poll(&self, _value: Option<&Vec<u64>>) -> Option<Duration> {
        Some(Duration::from_secs(120))
    }
}

#[gpui::test]
fn an_sso_refusal_keeps_its_authorization_url(cx: &mut TestAppContext) {
    let replay = replay(json!([
        viewer_exchange(TOKEN, "octocat"),
        {
            "request": {
                "method": "GET",
                "url": "https://api.github.com/repos/acme/internal/issues?per_page=1"
            },
            "response": {
                "status": 403,
                "headers": {
                    "x-github-sso": format!("required; url={AUTHORIZE}"),
                    "x-ratelimit-remaining": "4990"
                },
                "body": { "message": "Resource protected by organization SAML enforcement. \
                    You must grant your Personal Access token access to this organization." }
            }
        }
    ]));
    let (_, session) = session(
        cx,
        Arc::new(MemoryStore::new()),
        replay,
        Arc::new(FakeGh::default()),
    );
    let task = session.update(cx, |session, cx| {
        session.sign_in_with_token(
            Host::new("github.com").unwrap(),
            Secret::new(TOKEN.to_owned()),
            cx,
        )
    });
    cx.run_until_parked();
    cx.foreground_executor().block_test(task).unwrap();

    let (_root, paths) = temp_paths();
    let data = Arc::new(DataDb::open(&paths).unwrap());
    let context = GitHubContext {
        session: session.clone(),
        cache: Arc::new(CacheDb::open(&paths).unwrap()),
        writes: cx.new(|_| GitHubWrites::new(session.clone(), data)),
        activity: cx.new(|_| WindowActivity::new()),
        capabilities: cx.new(|_| Capabilities::new()),
    };
    let scope = cx.new(|cx| ScopeSync::new(AcmeIssues, context, cx));
    cx.run_until_parked();
    scope.update(cx, |scope, cx| scope.set_shown(true, cx));
    cx.run_until_parked();

    let problem = scope.read_with(cx, |scope, _| scope.problem().cloned());
    assert!(problem.is_some(), "the probe was refused");
    // Fails today: `Some(NoAccess)`, the same as a repository this account cannot see.
    assert_ne!(
        problem,
        Some(ScopeProblem::NoAccess),
        "SSO is not 'no access'"
    );
    assert!(
        format!("{problem:?}").contains(AUTHORIZE),
        "the authorization URL reaches the screen: {problem:?}"
    );
}
