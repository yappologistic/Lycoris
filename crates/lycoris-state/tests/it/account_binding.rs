//! Several accounts on one host and repository bindings: which account's client a
//! repository's GitHub data uses, and which token git gets for a network operation in it.
//!
//! git's side is read the way git reads it: through the credential helper client
//! (`run_credential_helper`) talking to the operation's real listener socket. Logins and
//! tokens are fictional; GitHub answers follow docs.github.com (REST "Get the authenticated
//! user", GraphQL API, version 2026-03-10).

use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use gpui::{AppContext as _, Entity, TestAppContext};
use lycoris_git::credential::{
    CredentialAction, IpcEndpoint, Reply, Request, SecretString, run_credential_helper,
};
use lycoris_git::{GitEnv, RemoteRepo};
use lycoris_github::{ApiError, Client, Host, ReplayTransport, Secret};
use lycoris_state::{
    AccountStatus, Capabilities, FetchContext, GitAccess, GitHubContext, GitHubScope, GitHubWrites,
    Inbox, RepositoryBinding, ScopeAnswer, ScopeSync, Session, SessionEvent, WindowActivity,
};
use lycoris_store::{AccountKey, CacheDb, CachedDetail, DataDb, MemoryStore, RepoId, StoreError};
use serde_json::{Value, json};

use crate::support::{FakeGh, replay, session, temp_paths, viewer_exchange};

const FIRST: &str = "ghp_FAKEfirstaccounttoken";
const SECOND: &str = "ghp_FAKEsecondaccounttoken";

fn octocat() -> AccountKey {
    AccountKey::new("github.com", "octocat")
}

fn hubot() -> AccountKey {
    AccountKey::new("github.com", "hubot")
}

fn widgets() -> RemoteRepo {
    RemoteRepo {
        host: "github.com".to_owned(),
        owner: "octo".to_owned(),
        name: "widgets".to_owned(),
    }
}

fn sign_in(cx: &mut TestAppContext, session: &Entity<Session>, token: &str, login: &str) {
    let task = session.update(cx, |session, cx| {
        session.sign_in_with_token(
            Host::new("github.com").unwrap(),
            Secret::new(token.to_owned()),
            cx,
        )
    });
    cx.run_until_parked();
    let signed_in = cx.foreground_executor().block_test(task).unwrap();
    assert_eq!(signed_in.account.login, login);
}

/// A session signed in to github.com as octocat (first, the default) and hubot, with
/// `exchanges` answering what follows.
fn two_accounts(cx: &mut TestAppContext, exchanges: Vec<Value>) -> Entity<Session> {
    two_accounts_over(cx, exchanges).0
}

/// [`two_accounts`] and its replay transport.
fn two_accounts_over(
    cx: &mut TestAppContext,
    exchanges: Vec<Value>,
) -> (Entity<Session>, Arc<ReplayTransport>) {
    let mut all = vec![
        viewer_exchange(FIRST, "octocat"),
        viewer_exchange(SECOND, "hubot"),
    ];
    all.extend(exchanges);
    let transport = replay(Value::Array(all));
    let (_, session) = session(
        cx,
        Arc::new(MemoryStore::new()),
        transport.clone(),
        Arc::new(FakeGh::default()),
    );
    sign_in(cx, &session, FIRST, "octocat");
    sign_in(cx, &session, SECOND, "hubot");
    (session, transport)
}

/// Two repository ids from a real app database (ids are only handed out by it).
fn two_repositories() -> (tempfile::TempDir, RepoId, RepoId) {
    let (root, paths) = temp_paths();
    let db = DataDb::open(&paths).unwrap();
    let now = chrono::Utc::now();
    let first = db.add_repo(&root.path().join("one"), now).unwrap();
    let second = db.add_repo(&root.path().join("two"), now).unwrap();
    (root, first, second)
}

fn bind(
    cx: &mut TestAppContext,
    session: &Entity<Session>,
    bindings: Vec<(RepoId, Option<RemoteRepo>, AccountKey)>,
) {
    session.update(cx, |session, cx| {
        let bindings = bindings
            .into_iter()
            .map(|(repo, remote, account)| RepositoryBinding {
                repo,
                remote,
                account,
            })
            .collect();
        session.set_repository_bindings(bindings, cx);
    });
}

/// What git's credential helper prints for `input` when git runs in the operation `access`
/// sets up (a real listener socket, the same path `git fetch` and `git push` take).
fn helper_reply(access: &GitAccess, input: &str) -> String {
    let runtime = tempfile::tempdir().unwrap();
    let network = access.network_env(runtime.path(), &GitEnv::user()).unwrap();
    let var = |name: &str| network.env.var(name).unwrap().unwrap().to_owned();
    let endpoint = IpcEndpoint {
        socket: var("LYCORIS_IPC").into(),
        nonce: var("LYCORIS_IPC_NONCE").to_str().unwrap().to_owned(),
    };
    let mut output = Vec::new();
    run_credential_helper("get", Some(&endpoint), &mut input.as_bytes(), &mut output).unwrap();
    String::from_utf8(output).unwrap()
}

const GET_GITHUB: &str = "protocol=https\nhost=github.com\n\n";

fn assert_answers_as(reply: &str, login: &str, token: &str, not: &str) {
    assert!(reply.contains(&format!("username={login}\n")), "{reply}");
    assert!(reply.contains(&format!("password={token}\n")), "{reply}");
    assert!(
        !reply.contains(not),
        "another account's token leaked: {reply}"
    );
}

#[gpui::test]
fn a_second_account_on_a_host_is_added_and_the_first_stays_the_default(cx: &mut TestAppContext) {
    let session = two_accounts(cx, Vec::new());
    session.read_with(cx, |session, _| {
        let logins: Vec<&str> = session
            .accounts()
            .iter()
            .map(|account| account.key.login.as_str())
            .collect();
        assert_eq!(logins, ["octocat", "hubot"]);
        for key in [octocat(), hubot()] {
            assert_eq!(session.account(&key).unwrap().status, AccountStatus::Active);
        }
        assert_eq!(
            session.account_for_host("github.com").unwrap().key,
            octocat()
        );
        // Unbound repositories use the host's default account.
        assert_eq!(session.account_for_repo(&widgets()).unwrap().key, octocat());
        assert!(session.client_for_repo(&widgets()).is_some());
    });
}

/// Two accounts on one host, and a push or fetch from the
/// repository bound to the second answers with the second token; rebinding changes the next
/// operation's token.
#[gpui::test]
fn git_in_a_bound_repository_answers_with_the_bound_token_and_follows_a_rebind(
    cx: &mut TestAppContext,
) {
    let session = two_accounts(cx, Vec::new());
    let (_root, bound, unbound) = two_repositories();
    bind(cx, &session, vec![(bound, Some(widgets()), hubot())]);
    let access = session.read_with(cx, |session, _| session.git_access());

    assert_answers_as(
        &helper_reply(&access.for_repository(bound), GET_GITHUB),
        "hubot",
        SECOND,
        FIRST,
    );
    assert_answers_as(
        &helper_reply(&access.for_repository(unbound), GET_GITHUB),
        "octocat",
        FIRST,
        SECOND,
    );

    // The access was taken before the rebind; the next operation still follows it.
    bind(cx, &session, vec![(bound, Some(widgets()), octocat())]);
    assert_answers_as(
        &helper_reply(&access.for_repository(bound), GET_GITHUB),
        "octocat",
        FIRST,
        SECOND,
    );
}

#[gpui::test]
fn a_bound_account_never_answers_with_another_accounts_token(cx: &mut TestAppContext) {
    let session = two_accounts(cx, Vec::new());
    let (_root, bound, _) = two_repositories();
    bind(cx, &session, vec![(bound, None, hubot())]);
    let answer = session
        .read_with(cx, |session, _| session.git_access().for_repository(bound))
        .answer();
    let get = |username: Option<&str>| Request::Credential {
        action: CredentialAction::Get,
        protocol: "https".to_owned(),
        host: "github.com".to_owned(),
        path: None,
        username: username.map(str::to_owned),
    };
    // A URL naming the other account does not get its token from a bound repository.
    assert_eq!(answer(get(Some("octocat"))), Reply::Cancel);
    assert_eq!(
        answer(get(Some("hubot"))),
        Reply::Credential {
            username: "hubot".to_owned(),
            password: SecretString::new(SECOND),
            expires_at: None,
        }
    );

    // Signed out (git reports the token rejected): nothing, never the default's token, and
    // Lycoris stays the helper for the host so no other helper answers for someone else.
    let erase = Request::Credential {
        action: CredentialAction::Erase,
        protocol: "https".to_owned(),
        host: "github.com".to_owned(),
        path: None,
        username: Some("hubot".to_owned()),
    };
    assert_eq!(answer(erase), Reply::Cancel);
    cx.run_until_parked();
    session.read_with(cx, |session, _| {
        assert_eq!(
            session.account(&hubot()).unwrap().status,
            AccountStatus::SignedOut
        );
        assert_eq!(
            session.account(&octocat()).unwrap().status,
            AccountStatus::Active
        );
    });
    assert_eq!(answer(get(None)), Reply::Cancel);
    let access = session.read_with(cx, |session, _| session.git_access().for_repository(bound));
    assert_eq!(access.helper_hosts(), vec!["github.com".to_owned()]);
    assert_eq!(helper_reply(&access, GET_GITHUB), "quit=1\n");
}

#[gpui::test]
fn an_explicit_account_wins_over_the_repository_binding(cx: &mut TestAppContext) {
    let session = two_accounts(cx, Vec::new());
    let (_root, bound, _) = two_repositories();
    bind(cx, &session, vec![(bound, None, hubot())]);
    let access = session.read_with(cx, |session, _| session.git_access_for(&octocat()));
    assert_eq!(access.account(), Some(&octocat()));
    assert_answers_as(
        &helper_reply(&access.for_repository(bound), GET_GITHUB),
        "octocat",
        FIRST,
        SECOND,
    );
}

#[gpui::test]
fn the_api_client_of_a_repository_follows_its_binding(cx: &mut TestAppContext) {
    let session = two_accounts(cx, Vec::new());
    let (_root, bound, _) = two_repositories();
    let events = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let sink = events.clone();
    cx.update(|cx| {
        cx.subscribe(&session, move |_, event: &SessionEvent, _| {
            sink.lock().push(event.clone());
        })
        .detach();
    });
    // Owner and name match case-insensitively, as on GitHub.
    let shouting = RemoteRepo {
        owner: "Octo".to_owned(),
        name: "Widgets".to_owned(),
        ..widgets()
    };
    bind(cx, &session, vec![(bound, Some(shouting), hubot())]);
    session.read_with(cx, |session, _| {
        assert_eq!(session.account_for_repo(&widgets()).unwrap().key, hubot());
        assert_eq!(session.repository_binding(bound), Some(&hubot()));
        // Work outside a repository keeps the host's default.
        assert_eq!(
            session.account_for_host("github.com").unwrap().key,
            octocat()
        );
    });
    assert!(events.lock().iter().any(|event| matches!(
        event,
        SessionEvent::BindingsChanged(remotes) if remotes.len() == 1
    )));

    // The same list again changes nothing and says nothing.
    events.lock().clear();
    bind(
        cx,
        &session,
        vec![(
            bound,
            Some(RemoteRepo {
                owner: "Octo".to_owned(),
                name: "Widgets".to_owned(),
                ..widgets()
            }),
            hubot(),
        )],
    );
    assert!(events.lock().is_empty());

    // A binding to an account the session no longer knows falls back to the default.
    let paths = temp_paths();
    let cache = Arc::new(CacheDb::open(&paths.1).unwrap());
    let sign_out = session.update(cx, |session, cx| {
        session.sign_out(&hubot(), Some(cache), cx)
    });
    cx.run_until_parked();
    cx.foreground_executor().block_test(sign_out);
    session.read_with(cx, |session, _| {
        assert_eq!(session.account_for_repo(&widgets()).unwrap().key, octocat());
    });
}

/// The text of issue 7 on `octo/widgets`, fetched with whichever client the scope gets.
#[derive(Clone)]
struct IssueText;

const SYNC_KEY: &str = "https://api.github.com/repos/octo/widgets/issues/7";

impl GitHubScope for IssueText {
    type Value = String;

    fn host(&self) -> &'static str {
        "github.com"
    }

    fn key(&self) -> String {
        "repos/octo/widgets/issues/7".to_owned()
    }

    fn read_cache(&self, cache: &CacheDb) -> Result<Option<String>, StoreError> {
        Ok(cache
            .detail(SYNC_KEY)?
            .map(|detail| String::from_utf8_lossy(&detail.body).into_owned()))
    }

    fn write_cache(&self, cache: &CacheDb, value: &String) -> Result<(), StoreError> {
        let now = chrono::Utc::now();
        cache.put_detail(&CachedDetail {
            scope: SYNC_KEY.to_owned(),
            host: "github.com".to_owned(),
            closed: false,
            updated_at: now,
            synced_at: now,
            body: value.as_bytes().to_vec(),
        })
    }

    fn fetch(
        &self,
        client: Client,
        _context: FetchContext,
    ) -> BoxFuture<'static, Result<ScopeAnswer<String>, ApiError>> {
        Box::pin(async move {
            let data: Value = client
                .graphql_document(
                    "IssueText",
                    "query IssueText { text }".to_owned(),
                    json!({}),
                )
                .await?;
            Ok(ScopeAnswer::fresh(
                data["text"].as_str().unwrap_or_default().to_owned(),
            ))
        })
    }

    fn next_poll(&self, _value: Option<&String>) -> Option<Duration> {
        None
    }
}

/// GraphQL `IssueText` answered `text` when sent with `token`.
fn issue_text(token: &str, text: &str) -> Value {
    json!({
        "request": {
            "method": "POST",
            "url": "https://api.github.com/graphql",
            "headers": { "authorization": format!("Bearer {token}") },
            "body": { "operationName": "IssueText" }
        },
        "response": { "status": 200, "body": { "data": { "text": text } } }
    })
}

/// Speed: switching a repository's account keeps what its screens show and revalidates in
/// the background with the new account's client; nothing goes blank in between.
#[gpui::test]
fn rebinding_keeps_the_shown_value_and_revalidates_with_the_new_account(cx: &mut TestAppContext) {
    let (session, transport) = two_accounts_over(
        cx,
        vec![
            issue_text(FIRST, "as seen by octocat"),
            issue_text(SECOND, "as seen by hubot"),
        ],
    );
    let (root, paths) = temp_paths();
    let cache = Arc::new(CacheDb::open(&paths).unwrap());
    let data = Arc::new(DataDb::open(&paths).unwrap());
    let repo = data
        .add_repo(&root.path().join("widgets"), chrono::Utc::now())
        .unwrap();
    let context = GitHubContext {
        writes: cx.new(|_| GitHubWrites::new(session.clone(), data.clone())),
        session: session.clone(),
        cache,
        activity: cx.new(|_| WindowActivity::new()),
        capabilities: cx.new(|_| Capabilities::new()),
    };
    let scope = cx.new(|cx| ScopeSync::new(IssueText, context, cx));
    cx.run_until_parked();
    scope.update(cx, |scope, cx| scope.set_shown(true, cx));
    cx.run_until_parked();
    let shown = |cx: &mut TestAppContext| scope.read_with(cx, |scope, _| scope.value().cloned());
    assert_eq!(shown(cx).as_deref(), Some("as seen by octocat"));

    bind(cx, &session, vec![(repo, Some(widgets()), hubot())]);
    // In the frame of the switch: the old value is still there, a revalidation is running,
    // and no problem (no loading or signed-out state) is shown.
    scope.read_with(cx, |scope, _| {
        assert_eq!(
            scope.value().map(String::as_str),
            Some("as seen by octocat")
        );
        assert!(scope.is_fetching());
        assert_eq!(scope.problem(), None);
    });
    cx.run_until_parked();
    assert_eq!(shown(cx).as_deref(), Some("as seen by hubot"));
    assert_eq!(transport.unused(), Vec::<String>::new());
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// Signs `key` out over `cache`, as Settings › Accounts does.
fn sign_out(
    cx: &mut TestAppContext,
    session: &Entity<Session>,
    key: &AccountKey,
    cache: &Arc<CacheDb>,
) {
    let done = session.update(cx, |session, cx| {
        session.sign_out(key, Some(cache.clone()), cx)
    });
    cx.run_until_parked();
    cx.foreground_executor().block_test(done);
}

/// Signing out the account a host's screens use hands them to the host's other account at
/// once: what the first account could see does not stay on screen until the next poll.
#[gpui::test]
fn signing_out_the_default_account_rereads_what_is_shown_with_the_other_one(
    cx: &mut TestAppContext,
) {
    let (session, transport) = two_accounts_over(
        cx,
        vec![
            issue_text(FIRST, "as seen by octocat"),
            issue_text(SECOND, "as seen by hubot"),
        ],
    );
    let (_root, paths) = temp_paths();
    let cache = Arc::new(CacheDb::open(&paths).unwrap());
    let data = Arc::new(DataDb::open(&paths).unwrap());
    let context = GitHubContext {
        writes: cx.new(|_| GitHubWrites::new(session.clone(), data)),
        session: session.clone(),
        cache: cache.clone(),
        activity: cx.new(|_| WindowActivity::new()),
        capabilities: cx.new(|_| Capabilities::new()),
    };
    let scope = cx.new(|cx| ScopeSync::new(IssueText, context, cx));
    scope.update(cx, |scope, cx| scope.set_shown(true, cx));
    cx.run_until_parked();
    let shown = |cx: &mut TestAppContext| scope.read_with(cx, |scope, _| scope.value().cloned());
    assert_eq!(shown(cx).as_deref(), Some("as seen by octocat"));

    sign_out(cx, &session, &octocat(), &cache);
    assert_eq!(shown(cx).as_deref(), Some("as seen by hubot"));
    assert_eq!(transport.unused(), Vec::<String>::new());
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// A notifications listing answered with one unread thread when asked with `token`.
fn listing(token: &str, id: &str) -> Value {
    json!({
        "request": {
            "method": "GET",
            "url": "https://api.github.com/notifications?all=true&is_done=false&per_page=50",
            "headers": { "authorization": format!("Bearer {token}") }
        },
        "response": {
            "status": 200,
            "headers": { "etag": format!("W/\"{id}\""), "x-poll-interval": "60" },
            "body": [{
                "id": id,
                "repository": { "name": "widgets", "full_name": "octo/widgets" },
                "subject": {
                    "title": format!("Thread {id}"),
                    "url": format!("https://api.github.com/repos/octo/widgets/issues/{id}"),
                    "latest_comment_url": null,
                    "type": "Issue"
                },
                "reason": "comment",
                "unread": true,
                "updated_at": "2026-12-04T15:00:00Z",
                "last_read_at": null
            }]
        }
    })
}

/// The Inbox of the account that takes over a host starts empty: the threads cached for the
/// account that signed out are never listed, nor merged, as the other account's.
#[gpui::test(iterations = 8)]
fn signing_out_the_default_account_leaves_none_of_its_threads_in_the_inbox(
    cx: &mut TestAppContext,
) {
    let (session, transport) =
        two_accounts_over(cx, vec![listing(FIRST, "31"), listing(SECOND, "41")]);
    let (_root, paths) = temp_paths();
    let cache = Arc::new(CacheDb::open(&paths).unwrap());
    let data = Arc::new(DataDb::open(&paths).unwrap());
    let context = GitHubContext {
        writes: cx.new(|_| GitHubWrites::new(session.clone(), data.clone())),
        session: session.clone(),
        cache: cache.clone(),
        activity: cx.new(|_| WindowActivity::new()),
        capabilities: cx.new(|_| Capabilities::new()),
    };
    let inbox = cx.new(|cx| Inbox::new(context, data, cx));
    cx.run_until_parked();
    let threads = |cx: &mut TestAppContext| {
        inbox.read_with(cx, |inbox, _| {
            inbox
                .threads()
                .iter()
                .map(|thread| thread.thread.id.to_string())
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(threads(cx), ["31"]);

    sign_out(cx, &session, &octocat(), &cache);
    assert_eq!(threads(cx), ["41"]);
    assert_eq!(transport.unused(), Vec::<String>::new());
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

// The single sign-on banner.

/// GraphQL `IssueText` refused because the `octo` organisation's SAML single sign-on has not
/// authorised the token (403 with `X-GitHub-SSO`, as docs.github.com "Authenticating with
/// single sign-on" describes; the authorisation request id is made up).
fn issue_text_sso(token: &str) -> Value {
    json!({
        "request": {
            "method": "POST",
            "url": "https://api.github.com/graphql",
            "headers": { "authorization": format!("Bearer {token}") },
            "body": { "operationName": "IssueText" }
        },
        "response": {
            "status": 403,
            "headers": {
                "x-github-sso": "required; url=https://github.com/orgs/octo/sso?authorization_request=FAKE0001"
            },
            "body": {
                "message": "Resource protected by organization SAML enforcement. You must grant your Personal Access token access to this organization."
            }
        }
    })
}

#[gpui::test]
fn single_sign_on_shows_one_banner_per_organisation_until_a_request_there_succeeds(
    cx: &mut TestAppContext,
) {
    let transport = replay(json!([
        viewer_exchange(FIRST, "octocat"),
        viewer_exchange(SECOND, "hubot"),
        issue_text_sso(FIRST),
        issue_text_sso(FIRST),
        issue_text(FIRST, "authorized"),
    ]));
    let (notices, session) = session(
        cx,
        Arc::new(MemoryStore::new()),
        transport.clone(),
        Arc::new(FakeGh::default()),
    );
    sign_in(cx, &session, FIRST, "octocat");
    sign_in(cx, &session, SECOND, "hubot");
    let (_root, paths) = temp_paths();
    let context = GitHubContext {
        writes: cx
            .new(|_| GitHubWrites::new(session.clone(), Arc::new(DataDb::open(&paths).unwrap()))),
        session: session.clone(),
        cache: Arc::new(CacheDb::open(&paths).unwrap()),
        activity: cx.new(|_| WindowActivity::new()),
        capabilities: cx.new(|_| Capabilities::new()),
    };
    let scope = cx.new(|cx| ScopeSync::new(IssueText, context, cx));
    scope.update(cx, |scope, cx| scope.set_shown(true, cx));
    cx.run_until_parked();
    let banners = |cx: &mut TestAppContext| {
        notices.read_with(cx, |notices, _| {
            notices
                .notices()
                .iter()
                .map(|notice| (notice.id, notice.title.to_string(), notice.actions.clone()))
                .collect::<Vec<_>>()
        })
    };
    let shown = banners(cx);
    assert_eq!(shown.len(), 1, "{shown:?}");
    let (id, title, actions) = &shown[0];
    assert_eq!(title, "octo requires single sign-on");
    assert_eq!(
        actions,
        &vec![lycoris_state::NoticeAction::Custom(
            lycoris_state::AUTHORIZE_SSO.into()
        )]
    );
    session.read_with(cx, |session, _| {
        assert_eq!(
            session.sso_authorization_url(*id),
            Some("https://github.com/orgs/octo/sso?authorization_request=FAKE0001")
        );
    });

    // Asked again, still refused: still one banner.
    scope.update(cx, ScopeSync::refresh);
    cx.run_until_parked();
    assert_eq!(banners(cx).len(), 1);

    // Another account refused by another organisation gets a banner of its own.
    session.update(cx, |session, cx| {
        let error = ApiError::SsoRequired {
            url: "https://github.com/orgs/other-org/sso?authorization_request=FAKE0002".to_owned(),
        };
        session.report_error(&hubot(), &error, cx);
    });
    assert_eq!(banners(cx).len(), 2);

    // Authorised in the browser: the next request for octo succeeds and its banner goes.
    scope.update(cx, ScopeSync::refresh);
    cx.run_until_parked();
    let left: Vec<String> = banners(cx).into_iter().map(|(_, title, _)| title).collect();
    assert_eq!(left, ["other-org requires single sign-on"]);
    assert_eq!(transport.unused(), Vec::<String>::new());
}
