//! An account that goes away or is swapped for another while its requests are out: the answer
//! to a request the old account made is neither shown nor written back to the cache that
//! signing out just cleared, and what the old account could see is read again as the new one.
//!
//! Requests can be held at the transport, so a test decides what happens before they are
//! answered. Repositories, logins and tokens are fictional.

use std::sync::Arc;

use futures::FutureExt as _;
use futures::channel::oneshot;
use futures::future::BoxFuture;
use gpui::{AppContext as _, Entity, TestAppContext};
use lycoris_git::RemoteRepo;
use lycoris_github::{
    ApiError, CheckRollup, Client, Host, ReplayTransport, RepoRef, Request, Response, RollupState,
    Secret, Transport, TransportError,
};
use lycoris_state::{
    AccountStatus, BranchRulesCache, BranchTarget, Capabilities, Collaborators, CommitPulls,
    FetchContext, GitHubContext, GitHubScope, GitHubWrites, OpenPullsState, RepoList,
    RepoListState, RepositoryBinding, ScopeAnswer, ScopeProblem, ScopeSync, Session, SyncService,
    SyncStatus, WindowActivity,
};
use lycoris_store::{AccountKey, CacheDb, CachedDetail, DataDb, MemoryStore, StoreError};
use parking_lot::Mutex;
use serde_json::{Value, json};

use crate::support::{FakeGh, replay, session, temp_paths, viewer_exchange};

const FIRST: &str = "ghp_FAKEfirstchangetoken";
const SECOND: &str = "ghp_FAKEsecondchangetoken";

/// The replay transport behind a gate: while held, requests wait for [`Gate::release`].
struct Gate {
    replay: Arc<ReplayTransport>,
    waiting: Mutex<Option<Vec<oneshot::Sender<()>>>>,
}

impl Gate {
    fn hold(&self) {
        *self.waiting.lock() = Some(Vec::new());
    }

    /// Lets the held requests go on to their answers; returns how many still waited.
    fn release(&self) -> usize {
        self.waiting
            .lock()
            .take()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|waiting| waiting.send(()).ok())
            .count()
    }
}

impl Transport for Gate {
    fn send(&self, request: Request) -> BoxFuture<'static, Result<Response, TransportError>> {
        let answer = self.replay.send(request);
        match &mut *self.waiting.lock() {
            None => answer,
            Some(waiting) => {
                let (sender, receiver) = oneshot::channel();
                waiting.push(sender);
                async move {
                    receiver.await.ok();
                    answer.await
                }
                .boxed()
            }
        }
    }
}

struct Fixture {
    gate: Arc<Gate>,
    session: Entity<Session>,
    cache: Arc<CacheDb>,
    data: Arc<DataDb>,
    root: tempfile::TempDir,
}

/// A session signed in to github.com as each of `accounts` (the first is the default), over a
/// gate serving `exchanges`.
fn fixture(
    cx: &mut TestAppContext,
    accounts: &[(&str, &str)],
    exchanges: impl IntoIterator<Item = Value>,
) -> Fixture {
    let viewers = accounts
        .iter()
        .map(|(token, login)| viewer_exchange(token, login));
    let gate = Arc::new(Gate {
        replay: replay(viewers.chain(exchanges).collect()),
        waiting: Mutex::new(None),
    });
    let (_, session) = session(
        cx,
        Arc::new(MemoryStore::new()),
        gate.clone(),
        Arc::new(FakeGh::default()),
    );
    for (token, _) in accounts {
        sign_in(&session, token, cx);
    }
    let (root, paths) = temp_paths();
    Fixture {
        gate,
        session,
        cache: Arc::new(CacheDb::open(&paths).unwrap()),
        data: Arc::new(DataDb::open(&paths).unwrap()),
        root,
    }
}

fn sign_in(session: &Entity<Session>, token: &str, cx: &mut TestAppContext) {
    let task = session.update(cx, |session, cx| {
        session.sign_in_with_token(
            Host::new("github.com").unwrap(),
            Secret::new(token.to_owned()),
            cx,
        )
    });
    cx.run_until_parked();
    cx.foreground_executor().block_test(task).unwrap();
}

impl Fixture {
    fn sign_out(&self, login: &str, cx: &mut TestAppContext) {
        let key = AccountKey::new("github.com", login);
        let done = self.session.update(cx, |session, cx| {
            session.sign_out(&key, Some(self.cache.clone()), cx)
        });
        cx.run_until_parked();
        cx.foreground_executor().block_test(done);
    }

    /// Has `octo/widgets` use `login`'s account.
    fn bind(&self, login: &str, cx: &mut TestAppContext) {
        let repo = self
            .data
            .add_repo(&self.root.path().join("widgets"), chrono::Utc::now())
            .unwrap();
        let binding = RepositoryBinding {
            repo,
            remote: Some(RemoteRepo {
                host: "github.com".to_owned(),
                owner: "octo".to_owned(),
                name: "widgets".to_owned(),
            }),
            account: AccountKey::new("github.com", login),
        };
        self.session.update(cx, |session, cx| {
            session.set_repository_bindings(vec![binding], cx);
        });
        cx.run_until_parked();
    }

    fn assert_finished(&self) {
        assert_eq!(self.gate.replay.unmatched(), Vec::<String>::new());
        assert_eq!(self.gate.replay.unused(), Vec::<String>::new());
    }
}

const SYNC_KEY: &str = "https://api.github.com/repos/octo/widgets/issues/7";

/// The title of issue 7 of `octo/widgets`.
#[derive(Clone)]
struct IssueTitle;

impl GitHubScope for IssueTitle {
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
            let query = "query IssueTitle { title }".to_owned();
            let data: Value = client
                .graphql_document("IssueTitle", query, json!({}))
                .await?;
            let title = data["title"].as_str().unwrap_or_default();
            Ok(ScopeAnswer::fresh(title.to_owned()))
        })
    }

    fn next_poll(&self, _value: Option<&String>) -> Option<std::time::Duration> {
        None
    }
}

fn issue_title(token: &str, title: &str) -> Value {
    json!({
        "request": {
            "method": "POST",
            "url": "https://api.github.com/graphql",
            "headers": { "authorization": format!("Bearer {token}") },
            "body": { "operationName": "IssueTitle" }
        },
        "response": { "status": 200, "body": { "data": { "title": title } } }
    })
}

/// Signing out clears the host's cache; a read that was still out must not write the
/// account's private data back into it, nor show it.
#[gpui::test]
fn an_answer_that_arrives_after_signing_out_is_neither_shown_nor_cached(cx: &mut TestAppContext) {
    let fixture = fixture(
        cx,
        &[(FIRST, "octocat")],
        [issue_title(FIRST, "A private plan")],
    );
    let context = GitHubContext {
        writes: cx.new(|_| GitHubWrites::new(fixture.session.clone(), fixture.data.clone())),
        session: fixture.session.clone(),
        cache: fixture.cache.clone(),
        activity: cx.new(|_| WindowActivity::new()),
        capabilities: cx.new(|_| Capabilities::new()),
    };
    let scope = cx.new(|cx| ScopeSync::new(IssueTitle, context, cx));
    cx.run_until_parked();
    fixture.gate.hold();
    scope.update(cx, |scope, cx| scope.set_shown(true, cx));
    cx.run_until_parked();
    assert!(scope.read_with(cx, |scope, _| scope.is_fetching()));

    fixture.sign_out("octocat", cx);
    fixture.gate.release();
    cx.run_until_parked();

    scope.read_with(cx, |scope, _| {
        assert_eq!(scope.value(), None);
        assert_eq!(scope.problem(), Some(&ScopeProblem::NoAccount));
        assert!(!scope.is_loading());
    });
    assert_eq!(fixture.cache.detail(SYNC_KEY).unwrap(), None);
    assert_eq!(fixture.cache.sync_state(SYNC_KEY).unwrap(), None);
}

const PULLS: &str = "https://api.github.com/repos/octo/widgets/pulls?head=octo%3Afeature&state=all&sort=updated&direction=desc&per_page=10";

/// The pull requests of the branch `feature`, asked with `token` and no ETag.
fn branch_pulls(token: &str, number: u64) -> Value {
    json!({
        "request": {
            "method": "GET",
            "url": PULLS,
            "headers": { "authorization": format!("Bearer {token}") }
        },
        "response": {
            "status": 200,
            "headers": { "etag": format!("W/\"{number}\"") },
            "body": [{
                "number": number,
                "title": format!("Pull request {number}"),
                "state": "closed",
                "draft": false,
                "html_url": format!("https://github.com/octo/widgets/pull/{number}"),
                "user": { "login": "octocat" },
                "base": { "ref": "main" },
                "head": {
                    "ref": "feature",
                    "sha": "6dcb09b5b57875f334f61aebed695e2e4193db5e",
                    "repo": { "name": "widgets", "owner": { "login": "octo" } }
                },
                "updated_at": "2026-12-03T10:00:00Z",
                "merged_at": null
            }]
        }
    })
}

/// The open pull requests of `octo/widgets` as `token` sees them: only `number`.
fn open_pulls(token: &str, number: u64) -> Value {
    json!({
        "request": {
            "method": "POST",
            "url": "https://api.github.com/graphql",
            "headers": { "authorization": format!("Bearer {token}") },
            "body": { "operationName": "OpenPulls" }
        },
        "response": { "status": 200, "body": { "data": { "repository": { "pullRequests": {
            "pageInfo": { "endCursor": null, "hasNextPage": false },
            "nodes": [{
                "number": number,
                "title": format!("Pull request {number}"),
                "isDraft": false,
                "url": format!("https://github.com/octo/widgets/pull/{number}"),
                "updatedAt": "2026-12-03T10:00:00Z",
                "maintainerCanModify": false,
                "author": { "login": "octocat" },
                "baseRefName": "main",
                "headRefName": "feature",
                "headRefOid": "6dcb09b5b57875f334f61aebed695e2e4193db5e",
                "headRepository": { "name": "widgets", "owner": { "login": "octo" } },
                "commits": { "nodes": [] }
            }]
        } } } } }
    })
}

/// A sync service listing the open pull requests of `octo/widgets`, not refreshed yet.
fn sync_service(fixture: &Fixture, cx: &mut TestAppContext) -> Entity<SyncService> {
    let (session, cache) = (fixture.session.clone(), fixture.cache.clone());
    let sync = cx.new(|cx| SyncService::new(session, cache, cx));
    let repository = ("github.com".to_owned(), RepoRef::new("octo", "widgets"));
    sync.update(cx, |sync, cx| sync.set_repository(Some(repository), cx));
    cx.run_until_parked();
    sync
}

fn follow_feature(sync: &Entity<SyncService>, cx: &mut TestAppContext) {
    let target = BranchTarget {
        host: "github.com".to_owned(),
        repo: RepoRef::new("octo", "widgets"),
        branch: "feature".to_owned(),
        pushed: None,
    };
    sync.update(cx, |sync, cx| sync.set_target(Some(target), cx));
    cx.run_until_parked();
}

/// The branch's pull request and the open ones, by number.
fn numbers(sync: &Entity<SyncService>, cx: &mut TestAppContext) -> (Option<u64>, Vec<u64>) {
    sync.read_with(cx, |sync, _| {
        (
            sync.branch().pull.as_ref().map(|pull| pull.number),
            sync.open_pulls().pulls.iter().map(|p| p.number).collect(),
        )
    })
}

#[gpui::test]
fn choosing_another_account_for_a_repository_rereads_its_pull_requests_at_once(
    cx: &mut TestAppContext,
) {
    let fixture = fixture(
        cx,
        &[(FIRST, "octocat"), (SECOND, "hubot")],
        [
            branch_pulls(FIRST, 1),
            open_pulls(FIRST, 1),
            branch_pulls(SECOND, 2),
            open_pulls(SECOND, 2),
        ],
    );
    let sync = sync_service(&fixture, cx);
    follow_feature(&sync, cx);
    sync.update(cx, SyncService::refresh_open_pulls);
    cx.run_until_parked();
    assert_eq!(numbers(&sync, cx), (Some(1), vec![1]));

    fixture.bind("hubot", cx);

    assert_eq!(numbers(&sync, cx), (Some(2), vec![2]));
    fixture.assert_finished();
}

#[gpui::test]
fn signing_out_the_default_account_rereads_the_pull_requests_with_the_other_one(
    cx: &mut TestAppContext,
) {
    let fixture = fixture(
        cx,
        &[(FIRST, "octocat"), (SECOND, "hubot")],
        [
            branch_pulls(FIRST, 1),
            open_pulls(FIRST, 1),
            branch_pulls(SECOND, 2),
            open_pulls(SECOND, 2),
        ],
    );
    let sync = sync_service(&fixture, cx);
    follow_feature(&sync, cx);
    sync.update(cx, SyncService::refresh_open_pulls);
    cx.run_until_parked();

    fixture.sign_out("octocat", cx);

    assert_eq!(numbers(&sync, cx), (Some(2), vec![2]));
    fixture.assert_finished();
}

/// The list a repository opens with comes from the cache. `#` completion and the palette read
/// it without asking, so another account's list is read at once, and only then.
#[gpui::test]
fn a_cached_list_is_read_again_as_the_new_account(cx: &mut TestAppContext) {
    let fixture = fixture(
        cx,
        &[(FIRST, "octocat"), (SECOND, "hubot")],
        [open_pulls(FIRST, 1), open_pulls(SECOND, 2)],
    );
    let earlier = sync_service(&fixture, cx);
    earlier.update(cx, SyncService::refresh_open_pulls);
    cx.run_until_parked();
    drop(earlier);
    let sync = sync_service(&fixture, cx);
    assert_eq!(numbers(&sync, cx).1, [1], "shown from the cache");

    fixture.bind("hubot", cx);

    assert_eq!(numbers(&sync, cx).1, [2]);
    fixture.assert_finished();
}

/// The same when the account changes while the cache is still being read.
#[gpui::test]
fn a_list_still_read_from_the_cache_is_read_again_as_the_new_account(cx: &mut TestAppContext) {
    let fixture = fixture(
        cx,
        &[(FIRST, "octocat"), (SECOND, "hubot")],
        [open_pulls(FIRST, 1), open_pulls(SECOND, 2)],
    );
    let earlier = sync_service(&fixture, cx);
    earlier.update(cx, SyncService::refresh_open_pulls);
    cx.run_until_parked();
    drop(earlier);
    let (session, cache) = (fixture.session.clone(), fixture.cache.clone());
    let sync = cx.new(|cx| SyncService::new(session, cache, cx));
    let repository = ("github.com".to_owned(), RepoRef::new("octo", "widgets"));
    sync.update(cx, |sync, cx| sync.set_repository(Some(repository), cx));

    fixture.bind("hubot", cx);

    assert_eq!(numbers(&sync, cx).1, [2]);
    fixture.assert_finished();
}

/// The same when the account signs out while the cache is still being read.
#[gpui::test]
fn a_list_still_read_from_the_cache_at_a_sign_out_is_read_again(cx: &mut TestAppContext) {
    let fixture = fixture(
        cx,
        &[(FIRST, "octocat"), (SECOND, "hubot")],
        [open_pulls(FIRST, 1), open_pulls(SECOND, 2)],
    );
    let earlier = sync_service(&fixture, cx);
    earlier.update(cx, SyncService::refresh_open_pulls);
    cx.run_until_parked();
    drop(earlier);
    let (session, cache) = (fixture.session.clone(), fixture.cache.clone());
    let sync = cx.new(|cx| SyncService::new(session, cache, cx));
    let repository = ("github.com".to_owned(), RepoRef::new("octo", "widgets"));
    sync.update(cx, |sync, cx| sync.set_repository(Some(repository), cx));

    fixture.sign_out("octocat", cx);

    assert_eq!(numbers(&sync, cx).1, [2]);
    fixture.assert_finished();
}

/// What an account saw stays while the one that replaced it asks, and goes when it signs out,
/// also when the new account got no answer.
#[gpui::test]
fn what_a_replaced_account_saw_goes_when_it_signs_out(cx: &mut TestAppContext) {
    let failed = |mut exchange: Value, status: u16| {
        exchange["response"] = json!({ "status": status, "body": { "message": "No" } });
        exchange
    };
    let fixture = fixture(
        cx,
        &[(FIRST, "octocat"), (SECOND, "hubot")],
        [
            branch_pulls(FIRST, 1),
            open_pulls(FIRST, 1),
            failed(branch_pulls(SECOND, 2), 500),
            failed(open_pulls(SECOND, 2), 404),
            // Asked again once nothing of the first account may be shown.
            branch_pulls(SECOND, 2),
            open_pulls(SECOND, 2),
        ],
    );
    let sync = sync_service(&fixture, cx);
    follow_feature(&sync, cx);
    sync.update(cx, SyncService::refresh_open_pulls);
    cx.run_until_parked();
    fixture.bind("hubot", cx);
    assert_eq!(numbers(&sync, cx), (Some(1), vec![1]), "no answer yet");

    fixture.sign_out("octocat", cx);

    assert_eq!(numbers(&sync, cx), (Some(2), vec![2]));
    fixture.assert_finished();
}

/// The cache is kept per host: a list an account left there can be shown to the next one of the
/// repository. It goes as well when the account that read it signs out.
#[gpui::test]
fn a_cached_list_goes_when_the_account_that_read_it_signs_out(cx: &mut TestAppContext) {
    let fixture = fixture(
        cx,
        &[(FIRST, "octocat"), (SECOND, "hubot")],
        [open_pulls(FIRST, 1), open_pulls(SECOND, 2)],
    );
    let earlier = sync_service(&fixture, cx);
    earlier.update(cx, SyncService::refresh_open_pulls);
    cx.run_until_parked();
    drop(earlier);
    fixture.bind("hubot", cx);
    let sync = sync_service(&fixture, cx);
    assert_eq!(numbers(&sync, cx).1, [1], "shown from the cache");

    fixture.sign_out("octocat", cx);

    assert_eq!(numbers(&sync, cx).1, [2]);
    fixture.assert_finished();
}

/// The same when the repository was opened before the accounts were known, as at the start.
#[gpui::test]
fn a_list_cached_before_the_accounts_were_known_is_read_again(cx: &mut TestAppContext) {
    let before = fixture(cx, &[(FIRST, "octocat")], [open_pulls(FIRST, 1)]);
    let earlier = sync_service(&before, cx);
    earlier.update(cx, SyncService::refresh_open_pulls);
    cx.run_until_parked();
    let mut fixture = fixture(
        cx,
        &[],
        [
            viewer_exchange(FIRST, "octocat"),
            viewer_exchange(SECOND, "hubot"),
            open_pulls(SECOND, 2),
        ],
    );
    fixture.cache = before.cache.clone();
    let sync = sync_service(&fixture, cx);
    sign_in(&fixture.session, FIRST, cx);
    sign_in(&fixture.session, SECOND, cx);
    assert_eq!(numbers(&sync, cx).1, [1], "shown from the cache");

    fixture.bind("hubot", cx);

    assert_eq!(numbers(&sync, cx).1, [2]);
    fixture.assert_finished();
}

/// Without a cached list there is nothing of the old account to replace: nothing is asked.
#[gpui::test]
fn an_empty_cached_list_asks_nothing_when_the_account_changes(cx: &mut TestAppContext) {
    let fixture = fixture(cx, &[(FIRST, "octocat"), (SECOND, "hubot")], []);
    let sync = sync_service(&fixture, cx);

    fixture.bind("hubot", cx);

    assert_eq!(numbers(&sync, cx).1, [0; 0]);
    fixture.assert_finished();
}

/// The same for the pull requests of a repository, which keep their own cache rows.
#[gpui::test]
fn open_pull_requests_listed_after_signing_out_are_not_cached(cx: &mut TestAppContext) {
    let fixture = fixture(cx, &[(FIRST, "octocat")], [open_pulls(FIRST, 1)]);
    let sync = sync_service(&fixture, cx);
    fixture.gate.hold();
    sync.update(cx, SyncService::refresh_open_pulls);
    cx.run_until_parked();

    fixture.sign_out("octocat", cx);
    fixture.gate.release();
    cx.run_until_parked();

    assert_eq!(numbers(&sync, cx), (None, vec![]));
    assert!(matches!(
        sync.read_with(cx, |sync, _| sync.open_pulls().state.clone()),
        OpenPullsState::Failed(_)
    ));
    let key = "https://api.github.com/repos/octo/widgets/pulls?state=open";
    assert_eq!(fixture.cache.get_response(key).unwrap(), None);
}

/// The lists kept under their own keys: the account's repositories (private ones among them)
/// and the people of a repository.
#[gpui::test]
fn lists_read_across_a_sign_out_are_not_cached(cx: &mut TestAppContext) {
    let repositories = "https://api.github.com/user/repos";
    let repo = json!({
        "name": "plans", "owner": { "login": "octocat" }, "description": null, "private": true,
        "fork": false, "archived": false, "pushed_at": "2026-12-01T09:00:00Z",
        "clone_url": "https://github.com/octocat/plans.git",
        "ssh_url": "git@github.com:octocat/plans.git"
    });
    let fixture = fixture(
        cx,
        &[(FIRST, "octocat")],
        [
            json!({
                "request": {
                    "method": "GET",
                    "url": format!("{repositories}?per_page=100&sort=pushed")
                },
                "response": { "status": 200, "body": [repo] }
            }),
            json!({
                "request": {
                    "method": "POST",
                    "url": "https://api.github.com/graphql",
                    "body": { "operationName": "AssignableUsers" }
                },
                "response": { "status": 200, "body": { "data": { "repository": {
                    "assignableUsers": { "nodes": [{
                        "login": "monalisa", "databaseId": 2, "name": null,
                        "avatarUrl": "https://avatars.example.com/u/2"
                    }] }
                } } } }
            }),
        ],
    );
    let (session, cache) = (fixture.session.clone(), fixture.cache.clone());
    let list = cx.new(|cx| RepoList::new("github.com".to_owned(), session, cache, cx));
    let (session, cache) = (fixture.session.clone(), fixture.cache.clone());
    let people = cx.new(|_| Collaborators::new(session, cache));
    cx.run_until_parked();
    fixture.gate.hold();
    list.update(cx, RepoList::refresh);
    let asked = people.update(cx, |people, cx| {
        people.load("github.com", &RepoRef::new("octo", "widgets"), cx)
    });
    cx.run_until_parked();

    fixture.sign_out("octocat", cx);
    // The list gave its request up with its account.
    assert_eq!(fixture.gate.release(), 1, "the people's was still out");
    cx.run_until_parked();
    cx.foreground_executor().block_test(asked);

    for key in [
        repositories,
        "https://api.github.com/repos/octo/widgets/assignees#octocat",
    ] {
        assert_eq!(fixture.cache.get_response(key).unwrap(), None, "{key}");
    }
    fixture.assert_finished();
}

/// The rules of a branch, kept under the account's own key: neither the rules nor GitHub's
/// refusal to show them come back after signing out.
#[gpui::test]
fn branch_rules_read_across_a_sign_out_are_not_cached(cx: &mut TestAppContext) {
    let rules =
        |branch: &str| format!("https://api.github.com/repos/octo/widgets/rules/branches/{branch}");
    let answer = |branch: &str, status: u16, body: Value| {
        json!({
            "request": { "method": "GET", "url": format!("{}?per_page=100", rules(branch)) },
            "response": { "status": status, "body": body }
        })
    };
    let main = json!([{
        "type": "non_fast_forward", "ruleset_source_type": "Repository",
        "ruleset_source": "octo/widgets", "ruleset_id": 42
    }]);
    let fixture = fixture(
        cx,
        &[(FIRST, "octocat")],
        [
            answer("main", 200, main),
            answer("plans", 404, json!({ "message": "Not Found" })),
        ],
    );
    let repo = RemoteRepo {
        host: "github.com".to_owned(),
        owner: "octo".to_owned(),
        name: "widgets".to_owned(),
    };
    let (session, cache) = (fixture.session.clone(), fixture.cache.clone());
    let activity = cx.new(|_| WindowActivity::new());
    let known = cx.new(|_| BranchRulesCache::new(session, cache, activity));
    fixture.gate.hold();
    known.update(cx, |known, cx| {
        known.load(&repo, "main", cx);
        known.load(&repo, "plans", cx);
    });
    cx.run_until_parked();

    fixture.sign_out("octocat", cx);
    assert_eq!(fixture.gate.release(), 2, "both were still out");
    cx.run_until_parked();

    for branch in ["main", "plans"] {
        let key = format!("{}#octocat", rules(branch));
        assert_eq!(fixture.cache.get_response(&key).unwrap(), None, "{branch}");
        let shown = known.read_with(cx, |known, _| known.rules(&repo, branch));
        assert_eq!(shown, None, "{branch}");
    }
    fixture.assert_finished();
}

/// The repositories `token`'s account can see: only `login/name`, a private one.
fn repositories(token: &str, login: &str, name: &str) -> Value {
    json!({
        "request": {
            "method": "GET",
            "url": "https://api.github.com/user/repos?per_page=100&sort=pushed",
            "headers": { "authorization": format!("Bearer {token}") }
        },
        "response": { "status": 200, "body": [{
            "name": name, "owner": { "login": login }, "description": null, "private": true,
            "fork": false, "archived": false, "pushed_at": "2026-12-01T09:00:00Z",
            "clone_url": format!("https://github.com/{login}/{name}.git"),
            "ssh_url": format!("git@github.com:{login}/{name}.git")
        }] }
    })
}

/// github.com's repository list, as the clone dialog keeps it for the whole run.
fn repository_list(fixture: &Fixture, cx: &mut TestAppContext) -> Entity<RepoList> {
    let (session, cache) = (fixture.session.clone(), fixture.cache.clone());
    let list = cx.new(|cx| RepoList::new("github.com".to_owned(), session, cache, cx));
    cx.run_until_parked();
    list
}

fn names(list: &Entity<RepoList>, cx: &mut TestAppContext) -> Vec<String> {
    list.read_with(cx, |list, _| {
        let names = list.repos().iter().map(|repo| repo.full_name.to_string());
        names.collect()
    })
}

/// A list nobody can read any more says so, instead of "Loading…" for good.
fn assert_says_to_sign_in(list: &Entity<RepoList>, cx: &mut TestAppContext) {
    let state = list.read_with(cx, |list, _| list.state().clone());
    let expected = "Sign in to github.com to list your repositories.".to_owned();
    assert_eq!(state, RepoListState::Failed(expected));
}

#[gpui::test]
fn repositories_that_arrive_after_signing_out_are_not_listed(cx: &mut TestAppContext) {
    let fixture = fixture(
        cx,
        &[(FIRST, "octocat")],
        [repositories(FIRST, "octocat", "plans")],
    );
    let list = repository_list(&fixture, cx);
    fixture.gate.hold();
    list.update(cx, RepoList::refresh);
    cx.run_until_parked();

    fixture.sign_out("octocat", cx);
    fixture.gate.release();
    cx.run_until_parked();

    assert_eq!(names(&list, cx), Vec::<String>::new());
    assert_says_to_sign_in(&list, cx);
}

/// The list is kept for the whole run and read once: signing out empties it, and whoever
/// speaks for the host next gets their own.
#[gpui::test]
fn a_listed_repository_does_not_outlive_its_account(cx: &mut TestAppContext) {
    let fixture = fixture(
        cx,
        &[(FIRST, "octocat"), (SECOND, "hubot")],
        [
            repositories(FIRST, "octocat", "plans"),
            repositories(SECOND, "hubot", "robots"),
        ],
    );
    let list = repository_list(&fixture, cx);
    list.update(cx, RepoList::refresh);
    cx.run_until_parked();
    assert_eq!(names(&list, cx), ["octocat/plans"]);

    fixture.sign_out("octocat", cx);
    assert_eq!(names(&list, cx), ["hubot/robots"]);

    fixture.sign_out("hubot", cx);
    assert_eq!(names(&list, cx), Vec::<String>::new());
    assert_says_to_sign_in(&list, cx);
    fixture.assert_finished();
}

/// A 401 for the account that just signed out says nothing about the next one.
#[gpui::test]
fn a_late_refusal_of_a_signed_out_account_leaves_the_next_one_signed_in(cx: &mut TestAppContext) {
    let refused = json!({
        "request": {
            "method": "GET",
            "url": "https://api.github.com/user/repos?per_page=100&sort=pushed",
            "headers": { "authorization": format!("Bearer {FIRST}") }
        },
        "response": { "status": 401, "body": { "message": "Bad credentials" } }
    });
    let fixture = fixture(
        cx,
        &[(FIRST, "octocat"), (SECOND, "hubot")],
        [refused, repositories(SECOND, "hubot", "robots")],
    );
    let list = repository_list(&fixture, cx);
    fixture.gate.hold();
    list.update(cx, RepoList::refresh);
    cx.run_until_parked();

    fixture.sign_out("octocat", cx);
    fixture.gate.release();
    cx.run_until_parked();

    fixture.session.read_with(cx, |session, _| {
        let hubot = session.account(&AccountKey::new("github.com", "hubot"));
        assert_eq!(hubot.unwrap().status, AccountStatus::Active);
    });
}

#[gpui::test]
fn the_old_accounts_rate_limit_does_not_stop_the_new_ones_open_pull_requests(
    cx: &mut TestAppContext,
) {
    let limited = json!({
        "request": {
            "method": "GET",
            "url": PULLS,
            "headers": { "authorization": format!("Bearer {FIRST}") }
        },
        "response": {
            "status": 403,
            "headers": {
                "x-ratelimit-limit": "5000",
                "x-ratelimit-remaining": "0",
                "x-ratelimit-used": "5000",
                "x-ratelimit-resource": "core",
                "x-ratelimit-reset": (chrono::Utc::now().timestamp() + 1800).to_string()
            },
            "body": { "message": "API rate limit exceeded" }
        }
    });
    let fixture = fixture(
        cx,
        &[(FIRST, "octocat"), (SECOND, "hubot")],
        [
            open_pulls(FIRST, 1),
            limited,
            branch_pulls(SECOND, 2),
            open_pulls(SECOND, 2),
        ],
    );
    let sync = sync_service(&fixture, cx);
    sync.update(cx, SyncService::refresh_open_pulls);
    cx.run_until_parked();
    follow_feature(&sync, cx);
    let status = sync.read_with(cx, |sync, _| sync.status());
    assert!(
        matches!(status, SyncStatus::RateLimited { .. }),
        "{status:?}"
    );

    fixture.bind("hubot", cx);

    assert_eq!(numbers(&sync, cx), (Some(2), vec![2]));
    fixture.assert_finished();
}

const HEAD: &str = "6dcb09b5b57875f334f61aebed695e2e4193db5e";

/// The checks of [`HEAD`] as `token` sees them: one, finished with `conclusion`.
fn finished_checks(token: &str, conclusion: &str) -> [Value; 2] {
    let commit = format!("https://api.github.com/repos/octo/widgets/commits/{HEAD}");
    let request = |path: &str| {
        json!({
            "method": "GET",
            "url": format!("{commit}/{path}?per_page=100"),
            "headers": { "authorization": format!("Bearer {token}") }
        })
    };
    [
        json!({
            "request": request("check-runs"),
            "response": { "status": 200, "body": { "total_count": 1, "check_runs": [{
                "id": 1, "name": "build", "status": "completed", "conclusion": conclusion,
                "started_at": "2026-12-03T10:00:00Z", "completed_at": "2026-12-03T10:01:00Z",
                "html_url": "https://github.com/octo/widgets/runs/1", "details_url": null,
                "app": { "slug": "github-actions", "name": "GitHub Actions" },
                "check_suite": { "id": 1 }, "output": {}
            }] } }
        }),
        json!({
            "request": request("status"),
            "response": { "status": 200, "body": {
                "state": "success", "statuses": [], "total_count": 0, "sha": HEAD
            } }
        }),
    ]
}

/// Finished checks are not polled, but another account may be told something else.
#[gpui::test]
fn finished_checks_are_read_again_as_the_new_account(cx: &mut TestAppContext) {
    let mut exchanges = vec![branch_pulls(FIRST, 1), branch_pulls(SECOND, 2)];
    exchanges.extend(finished_checks(FIRST, "success"));
    exchanges.extend(finished_checks(SECOND, "failure"));
    let fixture = fixture(cx, &[(FIRST, "octocat"), (SECOND, "hubot")], exchanges);
    let sync = sync_service(&fixture, cx);
    let target = BranchTarget {
        host: "github.com".to_owned(),
        repo: RepoRef::new("octo", "widgets"),
        branch: "feature".to_owned(),
        pushed: Some(HEAD.to_owned()),
    };
    sync.update(cx, |sync, cx| sync.set_target(Some(target), cx));
    cx.run_until_parked();
    let checks = |cx: &mut TestAppContext| {
        sync.read_with(cx, |sync, _| {
            sync.branch().checks.as_ref().and_then(CheckRollup::state)
        })
    };
    assert_eq!(checks(cx), Some(RollupState::Success));

    fixture.bind("hubot", cx);

    assert_eq!(checks(cx), Some(RollupState::Failure));
    fixture.assert_finished();
}

/// The service remembers what the branches left before showed; signing out forgets that also
/// while no branch is followed.
#[gpui::test]
fn a_branch_left_before_signing_out_shows_nothing_of_the_old_account(cx: &mut TestAppContext) {
    let fixture = fixture(cx, &[(FIRST, "octocat")], [branch_pulls(FIRST, 1)]);
    let sync = sync_service(&fixture, cx);
    follow_feature(&sync, cx);
    assert_eq!(numbers(&sync, cx).0, Some(1));
    sync.update(cx, |sync, cx| sync.set_target(None, cx));

    fixture.sign_out("octocat", cx);
    follow_feature(&sync, cx);

    assert_eq!(numbers(&sync, cx).0, None);
}

/// The same for the branch and the open pull requests on screen when the account signs out.
#[gpui::test]
fn what_is_shown_of_a_repository_goes_with_its_account(cx: &mut TestAppContext) {
    let fixture = fixture(
        cx,
        &[(FIRST, "octocat")],
        [branch_pulls(FIRST, 1), open_pulls(FIRST, 1)],
    );
    let sync = sync_service(&fixture, cx);
    follow_feature(&sync, cx);
    sync.update(cx, SyncService::refresh_open_pulls);
    cx.run_until_parked();
    assert_eq!(numbers(&sync, cx), (Some(1), vec![1]));

    fixture.sign_out("octocat", cx);
    assert_eq!(numbers(&sync, cx), (None, vec![]));
    assert_eq!(
        sync.read_with(cx, |sync, _| sync.status()),
        SyncStatus::NoAccount
    );

    sync.update(cx, |sync, cx| sync.set_target(None, cx));
    follow_feature(&sync, cx);
    assert_eq!(numbers(&sync, cx).0, None);
}

/// The pull requests that contain [`HEAD`], as `token` sees them.
fn commit_pulls(token: &str, status: u16, pulls: &[u64]) -> Value {
    let pulls: Vec<Value> = pulls
        .iter()
        .map(|number| json!({ "number": number, "title": "Spin", "state": "open" }))
        .collect();
    json!({
        "request": {
            "method": "GET",
            "url": format!(
                "https://api.github.com/repos/octo/widgets/commits/{HEAD}/pulls?per_page=10"
            ),
            "headers": { "authorization": format!("Bearer {token}") }
        },
        "response": { "status": status, "body": pulls }
    })
}

/// Shows the commit's page and returns the pull requests it names.
fn commit_page(pulls: &Entity<CommitPulls>, cx: &mut TestAppContext) -> Option<Vec<u64>> {
    let remote = RemoteRepo {
        host: "github.com".to_owned(),
        owner: "octo".to_owned(),
        name: "widgets".to_owned(),
    };
    let oid = HEAD.parse().unwrap();
    pulls.update(cx, |pulls, cx| pulls.load(&remote, oid, cx));
    cx.run_until_parked();
    let known = pulls.read_with(cx, |pulls, _| pulls.known(&remote, oid))?;
    Some(known.iter().map(|pull| pull.number).collect())
}

/// A repository the first account cannot see answers "not found", which reads as "no pull
/// requests" and used to stand for the rest of the run, whatever account was chosen then.
#[gpui::test]
fn a_commits_pull_requests_are_asked_for_again_as_another_account(cx: &mut TestAppContext) {
    let fixture = fixture(
        cx,
        &[(FIRST, "octocat"), (SECOND, "hubot")],
        [
            commit_pulls(FIRST, 404, &[]),
            commit_pulls(SECOND, 200, &[7]),
        ],
    );
    let session = fixture.session.clone();
    let pulls = cx.new(|cx| CommitPulls::new(session, cx));
    assert_eq!(commit_page(&pulls, cx), Some(vec![]));

    fixture.bind("hubot", cx);

    assert_eq!(commit_page(&pulls, cx), Some(vec![7]));
    fixture.assert_finished();
}

/// A commit looked at before its branch was pushed has no pull request yet.
#[gpui::test]
fn a_commit_without_pull_requests_is_asked_for_again_after_a_while(cx: &mut TestAppContext) {
    let fixture = fixture(
        cx,
        &[(FIRST, "octocat")],
        [
            commit_pulls(FIRST, 200, &[]),
            commit_pulls(FIRST, 200, &[7]),
        ],
    );
    let session = fixture.session.clone();
    let pulls = cx.new(|cx| CommitPulls::new(session, cx));
    assert_eq!(commit_page(&pulls, cx), Some(vec![]));
    assert_eq!(commit_page(&pulls, cx), Some(vec![]), "not asked again yet");
    assert_eq!(fixture.gate.replay.unused().len(), 1);

    cx.executor()
        .advance_clock(std::time::Duration::from_mins(5));

    assert_eq!(commit_page(&pulls, cx), Some(vec![7]));
    assert_eq!(commit_page(&pulls, cx), Some(vec![7]), "found: it stands");
    fixture.assert_finished();
}
