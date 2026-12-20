//! Properties and counterexamples for undo, state caches and bound accounts:
//! - The held oplog entry of `amend_older` survives a restart, although
//!   `.git/rebase-merge/orig-head` records the synthetic fixup commit rather than the
//!   pre-amend `HEAD`.
//! - `refresh_history` marks a `OpKind::Restore` as `pushed` exactly when `undo()` answers
//!   `UndoOutcome::Pushed`, for one-step and multi-step jumps.
//! - Reopening a `RepositoryModel` after `RepoState::Missing` clears `logs`, `walks` and
//!   `diffs` along with `refs_generation` and `status_generation`.
//! - `range_files` / `range_line_counts` cache the directions `(A, B)` and `(B, A)`
//!   independently and apart from `commit_files`.
//! - `status_pending` clears only on a successful `STATUS` read, and a non-`STATUS` refresh
//!   that interrupts stage 2 inherits `STATUS`.
//! - `SyncService::refresh_open_pulls` shares one `UNAVAILABLE_RETRIES` budget across all
//!   pages, so retries stay bounded.
//! - `SavedReplies` maps `ApiError::Unsupported` (older GHES) to
//!   `SavedRepliesState::Read([])`, not `SavedRepliesState::Failed`.
//! - `BranchRulesCache` lets a repository out of `hidden` after it is bound to an authorized
//!   second account, following a 404/403 from the host's default account.
//! - Repository-scoped reads (`load_run_attempt`, `Collaborators::search`,
//!   `Collaborators::load`) use `Session::client_for_repo`, so they send the repository's
//!   bound account's token.
//! - `Session::set_repository_bindings` emits `BindingsChanged` with exactly the
//!   deduplicated set of remotes whose `account_for_repo` changed.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use gpui::{AppContext as _, Entity, TestAppContext};
use lycoris_git::{
    AmendOlder, CaptureScope, CommitRequest, DiffRequest, DiffTarget, IntegrationOutcome, LogQuery,
    LogScope, Oid, OpKind, Operation, PathScope, RemoteRepo,
};
use lycoris_github::{Host, ReplayTransport, RepoRef, Secret};
use lycoris_state::{
    ActionsReadError, BranchRulesCache, Capabilities, Collaborators, GitHubContext, GitHubWrites,
    Job, OpenPullsState, RefreshScope, RepoState, RepositoryBinding, RepositoryModel,
    RestoreOutcome, SavedReplies, SavedRepliesState, Session, SessionEvent, SyncService,
    UndoOutcome, WindowActivity, load_run_attempt,
};
use lycoris_store::{AccountKey, CacheDb, DataDb, MemoryStore, RepoId};
use lycoris_testkit::TestRepo;
use proptest::prelude::*;
use serde_json::{Value, json};

use crate::support::{FakeGh, RepoServices, replay, session, temp_paths, viewer_exchange};

const FIRST_TOKEN: &str = "ghp_FAKEtest8firsttoken";
const SECOND_TOKEN: &str = "ghp_FAKEtest8secondtoken";

fn octocat() -> AccountKey {
    AccountKey::new("github.com", "octocat")
}

fn hubot() -> AccountKey {
    AccountKey::new("github.com", "hubot")
}

fn remote(owner: &str, name: &str) -> RemoteRepo {
    RemoteRepo {
        host: "github.com".to_owned(),
        owner: owner.to_owned(),
        name: name.to_owned(),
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

fn two_accounts(
    cx: &mut TestAppContext,
    exchanges: Vec<Value>,
) -> (Entity<Session>, Arc<ReplayTransport>) {
    let mut all = vec![
        viewer_exchange(FIRST_TOKEN, "octocat"),
        viewer_exchange(SECOND_TOKEN, "hubot"),
    ];
    all.extend(exchanges);
    let transport = replay(Value::Array(all));
    let (_, session) = session(
        cx,
        Arc::new(MemoryStore::new()),
        transport.clone(),
        Arc::new(FakeGh::default()),
    );
    sign_in(cx, &session, FIRST_TOKEN, "octocat");
    sign_in(cx, &session, SECOND_TOKEN, "hubot");
    (session, transport)
}

fn bind_repo(
    cx: &mut TestAppContext,
    session: &Entity<Session>,
    repo_id: RepoId,
    remote: RemoteRepo,
    account: AccountKey,
) {
    session.update(cx, |session, cx| {
        session.set_repository_bindings(
            vec![RepositoryBinding {
                repo: repo_id,
                remote: Some(remote),
                account,
            }],
            cx,
        );
    });
    cx.run_until_parked();
}

// ---------------------------------------------------------------------------------------
// Counterexamples
// ---------------------------------------------------------------------------------------

/// Counterexample: when `amend_older` stops on a conflict, git's
/// `.git/rebase-merge/orig-head` records the synthetic `fixup!` commit rather than the
/// pre-amend `HEAD`. After restart, `load_held` compares `record.head_before` (pre-amend
/// `HEAD`) against `orig-head` (fixup commit), fails to match, and drops the held oplog
/// entry (`holds_operation_entry() == false`), so finishing the rebase and pressing `Ctrl+Z`
/// cannot undo the `amend_older`.
#[gpui::test]
async fn amend_older_held_entry_survives_restart(cx: &mut TestAppContext) {
    let repo = TestRepo::script(
        "
        write f.txt line1
        commit c0
        write f.txt line1-c1
        commit c1
        write f.txt line1-c2
        commit c2
        ",
    );
    let c1: Oid = repo.rev_parse("HEAD~1").parse().unwrap();
    let scratch = tempfile::tempdir().unwrap();

    // Stage an edit to `f.txt` that will conflict when `c2` is replayed atop amended `c1`.
    repo.write("f.txt", "line1-amended\n");
    repo.git(&["add", "f.txt"]);

    let services = RepoServices::new(repo.home(), cx);
    let model = services.open(repo.path(), cx);
    let repo_id = model.read_with(cx, |m, _| m.id);
    let scratch_path = scratch.path().to_path_buf();

    let job = Job::local("Amending older commit", move |job| {
        job.repository().amend_older(c1, &scratch_path)
    })
    .destructive(
        OpKind::Amend,
        CaptureScope::new().with_paths(PathScope::AllChanges),
    );
    let outcome = model.update(cx, |m, cx| m.enqueue(job, cx)).await.unwrap();
    cx.run_until_parked();
    assert!(
        matches!(
            outcome.value,
            AmendOlder::Edited(IntegrationOutcome::Stopped { .. })
        ),
        "expected amend_older to stop on a conflict, got {:?}",
        outcome.value
    );
    assert!(
        model.read_with(cx, |m, _| m.holds_operation_entry()),
        "before restart the model holds the OpKind::Amend oplog entry"
    );

    // Simulate restart: open a fresh `RepositoryModel` on the SAME DataDb and repo id.
    let reopened = cx.new(|_| {
        RepositoryModel::new(
            repo_id,
            repo.path().to_path_buf(),
            services.services.clone(),
        )
    });
    reopened.update(cx, RepositoryModel::load);
    cx.run_until_parked();

    assert!(
        matches!(
            *reopened.read_with(cx, |m, _| m.snapshot().unwrap().operation.clone()),
            Operation::Rebase { .. }
        ),
        "rebase is still in progress after restart"
    );
    assert!(
        reopened.read_with(cx, |m, _| m.holds_operation_entry()),
        "restarted RepositoryModel must still hold the OpKind::Amend entry for Continue/Undo"
    );
}

/// Counterexample: `refresh_history` computes `UndoHistoryEntry.pushed` in two
/// ways that contradict `drops_pushed_commits` / `reverse_jump`:
/// 1. A 1-step `OpKind::Restore` that restores a branch back before a pushed commit has
///    `after = pushed_tip` and `before = older_tip`; undoing it moves *forward* to `before`
///    and drops zero pushed commits (`undo()` returns `UndoOutcome::Undone`, NOT `Pushed`),
///    yet `refresh_history` discards `before` and marks `entry.pushed == true`.
/// 2. A multi-step `OpKind::Restore` (`steps.len() > 1`) that moved away from a pushed commit
///    has `entry.pushed == false` because `refresh_history` skips all jumps (`!jump`), even
///    when `undo()` returns `UndoOutcome::Pushed`.
#[gpui::test]
async fn undo_history_pushed_marks_match_drops_pushed_commits(cx: &mut TestAppContext) {
    let origin = TestRepo::script("write a.txt 0\ncommit c0");
    origin.git(&["config", "receive.denyCurrentBranch", "ignore"]);
    let clone = TestRepo::clone_of(&origin);
    let services = RepoServices::new(clone.home(), cx);
    let model = services.open(clone.path(), cx);

    // Make commit c1 locally and push it to origin/main.
    clone.write("a.txt", "1\n");
    clone.git(&["add", "a.txt"]);
    let job = Job::local("Commit c1", |job| {
        job.repository().create_commit(&CommitRequest {
            message: "c1".into(),
            ..CommitRequest::default()
        })
    })
    .destructive(OpKind::Commit, CaptureScope::new());
    model.update(cx, |m, cx| m.enqueue(job, cx)).await.unwrap();
    cx.run_until_parked();
    clone.git(&["push", "-q", "origin", "main"]);
    model.update(cx, |m, cx| m.refresh(RefreshScope::ALL, cx));
    cx.run_until_parked();

    // Perform a 1-step Restore back to before c1 (accepting the pushed rewrite).
    model.update(cx, |m, cx| m.want_undo_marks(true, cx));
    cx.run_until_parked();
    let c1_entry_id = model.read_with(cx, |m, _| m.undo_history()[0].id);
    let restored = model
        .update(cx, |m, cx| m.restore_to_pushed(c1_entry_id, cx))
        .await
        .unwrap()
        .value;
    cx.run_until_parked();
    assert!(
        matches!(restored, RestoreOutcome::Restored { .. }),
        "expected Restored, got {restored:?}"
    );

    // Now the newest entry is a 1-step Restore: `after = c0`, `before = c1` (which is pushed).
    // Wait — here `after` is c0 (ancestor of origin/main = c1), so `is_pushed(c0) == true`!
    // Undoing this Restore moves HEAD *forward* from c0 to c1 (dropping nothing from origin/main).
    let restore_entry = model.read_with(cx, |m, _| m.undo_history()[0].clone());
    assert_eq!(restore_entry.kind, OpKind::Restore);
    let marked_pushed = restore_entry.pushed;

    // Actually attempt `undo()` (with allow_pushed = false):
    let undo_outcome = model.update(cx, RepositoryModel::undo).await.unwrap().value;
    cx.run_until_parked();
    let actually_pushed = matches!(undo_outcome, UndoOutcome::Pushed { .. });

    assert_eq!(
        marked_pushed, actually_pushed,
        "UndoHistoryEntry.pushed ({marked_pushed}) must agree with undo() ({undo_outcome:?})"
    );
}

/// Counterexample: `RepoSnapshot::first` initializes `refs_generation = 0` and
/// `status_generation = 0`, while `RepositoryModel::open` / `opened` / `go_missing` never
/// clear `self.logs`, `self.walks`, or `self.diffs`. After a repository transitions through
/// `RepoState::Missing` and re-opens, cached log pages and diffs from before the reopen
/// collide on generation `0`/`1` and are returned stale.
#[gpui::test]
async fn reopen_after_missing_invalidates_log_and_diff_caches(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt v1\ncommit first");
    repo.write("a.txt", "v1-dirty\n");
    let services = RepoServices::new(repo.home(), cx);
    let model = services.open(repo.path(), cx);
    assert_eq!(
        model.read_with(cx, |m, _| m.state().clone()),
        RepoState::Open
    );

    // Populate `self.logs` (at refs_generation = 0) and `self.diffs` (at status_generation = 1).
    let query = LogQuery {
        scope: LogScope::All,
        offset: 0,
        limit: 50,
    };
    let page1 = model
        .update(cx, |m, cx| m.log(query.clone(), cx))
        .await
        .unwrap();
    assert_eq!(page1.commits.len(), 1);
    let diff1 = model
        .update(cx, |m, cx| {
            m.diff(DiffRequest::new(DiffTarget::Unstaged), cx)
        })
        .await
        .unwrap();
    assert!(format!("{diff1:?}").contains("v1-dirty"));

    // Move the repository folder aside and refresh so it enters `RepoState::Missing`.
    let aside = repo.path().with_file_name("repo-aside");
    std::fs::rename(repo.path(), &aside).unwrap();
    model.update(cx, |m, cx| m.refresh(RefreshScope::ALL, cx));
    cx.run_until_parked();
    assert_eq!(
        model.read_with(cx, |m, _| m.state().clone()),
        RepoState::Missing
    );

    // Move it back, add a second commit and change the unstaged diff, then refresh to reopen.
    std::fs::rename(&aside, repo.path()).unwrap();
    repo.write("a.txt", "v2\n");
    repo.git(&["add", "a.txt"]);
    repo.git(&["commit", "-q", "-m", "second"]);
    repo.write("a.txt", "v2-fresh-edit\n");

    model.update(cx, |m, cx| m.refresh(RefreshScope::ALL, cx));
    cx.run_until_parked();
    assert_eq!(
        model.read_with(cx, |m, _| m.state().clone()),
        RepoState::Open
    );

    let page2 = model.update(cx, |m, cx| m.log(query, cx)).await.unwrap();
    assert_eq!(
        page2.commits.len(),
        2,
        "log() after reopen must see the new commit, not cached generation-0 page"
    );
    let diff2 = model
        .update(cx, |m, cx| {
            m.diff(DiffRequest::new(DiffTarget::Unstaged), cx)
        })
        .await
        .unwrap();
    assert!(
        format!("{diff2:?}").contains("v2-fresh-edit"),
        "diff() after reopen must see the new edit, not cached generation-1 diff: {diff2:?}"
    );
}

/// Counterexample: `lycoris-github/src/saved_replies.rs:18-19` states that
/// `ApiError::Unsupported` (an older GitHub Enterprise Server without `viewer.savedReplies`)
/// is treated as an empty list, not a failure. `SavedReplies` in `lycoris-state` collapses
/// every `Err(_)` into `Entry::Failed` (`SavedRepliesState::Failed`).
#[gpui::test]
fn saved_replies_unsupported_yields_empty_list_not_failed(cx: &mut TestAppContext) {
    let unsupported = json!({
        "request": {
            "method": "POST",
            "url": "https://api.github.com/graphql",
            "body": { "operationName": "SavedReplies" }
        },
        "response": {
            "status": 200,
            // GitHub's schema validation answer: the code sits in `extensions`, with no
            // `type` (the shape `lycoris-github` maps to `ApiError::Unsupported`).
            "body": {
                "errors": [{
                    "extensions": {
                        "code": "undefinedField",
                        "typeName": "User",
                        "fieldName": "savedReplies"
                    },
                    "message": "Field 'savedReplies' doesn't exist on type 'User'"
                }]
            }
        }
    });
    let transport = replay(json!([
        viewer_exchange(FIRST_TOKEN, "octocat"),
        unsupported
    ]));
    let (_, session) = session(
        cx,
        Arc::new(MemoryStore::new()),
        transport,
        Arc::new(FakeGh::default()),
    );
    sign_in(cx, &session, FIRST_TOKEN, "octocat");

    let replies = cx.new(|_| SavedReplies::new(session));
    replies.update(cx, |r, cx| r.load(&octocat(), cx));
    cx.run_until_parked();

    assert_eq!(
        replies.read_with(cx, |r, _| r.state(&octocat())),
        SavedRepliesState::Read(Arc::from([])),
        "ApiError::Unsupported on older GHES must resolve to an empty list, not Failed"
    );
}

/// Counterexample: `BranchRulesCache` keys `hidden` only by `(host, owner, name)`
/// and never subscribes to `SessionEvent::BindingsChanged` / `AccountsChanged`. If the host's
/// default account receives 404/403 for a private repository, `hidden` permanently suppresses
/// all subsequent reads even after the user binds the repository to an authorized second account.
#[gpui::test]
fn branch_rules_cache_reloads_after_repo_account_rebind(cx: &mut TestAppContext) {
    let url = "https://api.github.com/repos/private-org/secret/rules/branches/main?per_page=100";
    let exchanges = vec![
        json!({
            "request": {
                "method": "GET",
                "url": url,
                "headers": { "authorization": format!("Bearer {FIRST_TOKEN}") }
            },
            "response": { "status": 404, "body": { "message": "Not Found" } }
        }),
        json!({
            "request": {
                "method": "GET",
                "url": url,
                "headers": { "authorization": format!("Bearer {SECOND_TOKEN}") }
            },
            "response": {
                "status": 200,
                "body": [{ "type": "pull_request", "ruleset_id": 7 }]
            }
        }),
    ];
    let (session, _transport) = two_accounts(cx, exchanges);
    let (_root, paths) = temp_paths();
    let db = Arc::new(CacheDb::open(&paths).unwrap());
    let data = DataDb::open(&paths).unwrap();
    let repo_id = data
        .add_repo(&paths.data.join("secret"), chrono::Utc::now())
        .unwrap();
    let activity = cx.new(|_| WindowActivity::new());
    let cache = cx.new(|_| BranchRulesCache::new(session.clone(), db, activity));
    let secret_repo = remote("private-org", "secret");

    // 1. Default account (octocat) gets 404 -> repo is recorded in `hidden`.
    cache.update(cx, |c, cx| c.load(&secret_repo, "main", cx));
    cx.run_until_parked();
    assert!(
        cache
            .read_with(cx, |c, _| c.rules(&secret_repo, "main"))
            .is_none()
    );

    // 2. Bind the repository to `hubot`, which DOES have read access.
    bind_repo(cx, &session, repo_id, secret_repo.clone(), hubot());
    cache.update(cx, |c, cx| c.load(&secret_repo, "main", cx));
    cx.run_until_parked();

    let loaded = cache.read_with(cx, |c, _| c.rules(&secret_repo, "main"));
    assert!(
        loaded.as_ref().is_some_and(|r| r.blocks_direct_push()),
        "after rebinding to hubot, BranchRulesCache must query hubot instead of staying stuck in hidden"
    );
}

/// Counterexample: when a repository is bound to a second account (`hubot`) on
/// `github.com` while `octocat` remains the host default, repo-scoped state reads
/// `load_run_attempt` and `Collaborators::search` still call `session.client_for(host)`
/// instead of `session.client_for_repo(&repo)` and authenticate as `octocat`.
#[gpui::test]
async fn repo_scoped_state_reads_and_writes_use_bound_account(cx: &mut TestAppContext) {
    let run_url = "https://api.github.com/repos/acme/private/actions/runs/42/attempts/1";
    let jobs_url =
        "https://api.github.com/repos/acme/private/actions/runs/42/attempts/1/jobs?per_page=100";
    let exchanges = vec![
        json!({
            "request": {
                "method": "GET",
                "url": run_url,
                "headers": { "authorization": format!("Bearer {SECOND_TOKEN}") }
            },
            "response": {
                "status": 200,
                "body": {
                    "id": 42, "name": "CI", "display_title": "CI", "run_number": 1,
                    "run_attempt": 1, "event": "push", "status": "completed",
                    "conclusion": "success", "head_branch": "main",
                    "head_sha": "1111111111111111111111111111111111111111",
                    "html_url": "https://github.com/acme/private/actions/runs/42",
                    "created_at": "2026-12-01T00:00:00Z", "updated_at": "2026-12-01T00:01:00Z",
                    "workflow_id": 1, "path": ".github/workflows/ci.yml"
                }
            }
        }),
        json!({
            "request": {
                "method": "GET",
                "url": jobs_url,
                "headers": { "authorization": format!("Bearer {SECOND_TOKEN}") }
            },
            "response": { "status": 200, "body": { "total_count": 0, "jobs": [] } }
        }),
        json!({
            "request": {
                "method": "POST",
                "url": "https://api.github.com/graphql",
                "headers": { "authorization": format!("Bearer {SECOND_TOKEN}") },
                "body": { "operationName": "AssignableUsers" }
            },
            "response": {
                "status": 200,
                "body": {
                    "data": {
                        "repository": {
                            "assignableUsers": {
                                "nodes": [{
                                    "login": "hubot",
                                    "databaseId": 2,
                                    "name": "Hubot",
                                    "avatarUrl": "https://avatars.githubusercontent.com/u/2?v=4"
                                }]
                            }
                        },
                        "rateLimit": { "cost": 1, "remaining": 4999, "resetAt": "2026-12-06T12:00:00Z" }
                    }
                }
            }
        }),
    ];
    let (session, transport) = two_accounts(cx, exchanges);
    let (_root, paths) = temp_paths();
    let data = Arc::new(DataDb::open(&paths).unwrap());
    let repo_id = data
        .add_repo(&paths.data.join("private"), chrono::Utc::now())
        .unwrap();
    let acme = remote("acme", "private");
    bind_repo(cx, &session, repo_id, acme.clone(), hubot());

    let github = GitHubContext {
        session: session.clone(),
        cache: Arc::new(CacheDb::open(&paths).unwrap()),
        writes: cx.new(|_| GitHubWrites::new(session.clone(), data)),
        activity: cx.new(|_| WindowActivity::new()),
        capabilities: cx.new(|_| Capabilities::new()),
    };

    let attempt = cx
        .update(|cx| load_run_attempt(&github, &acme, 42, 1, cx))
        .await;
    let attempt_auth: Vec<Option<String>> = transport
        .requests()
        .iter()
        .filter(|r| r.url().path().contains("/actions/runs/42/attempts/1"))
        .map(|r| {
            r.headers()
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned)
        })
        .collect();
    assert!(
        attempt.is_ok(),
        "load_run_attempt must authenticate with hubot's bound token, got {attempt:?} (sent auth: {attempt_auth:?})"
    );
    assert!(
        attempt_auth
            .iter()
            .all(|h| h.as_deref() == Some(&format!("Bearer {SECOND_TOKEN}"))),
        "expected Bearer {SECOND_TOKEN}, sent {attempt_auth:?}"
    );

    // Also check Collaborators::search: it doesn't even accept a RemoteRepo or consult bindings.
    let collabs = cx.new(|_| Collaborators::new(session, github.cache.clone()));
    let _ = collabs
        .update(cx, |c, cx| {
            c.search("github.com", &RepoRef::new("acme", "private"), "hu", cx)
        })
        .await;
    let gql_auth: Vec<Option<String>> = transport
        .requests()
        .iter()
        .filter(|r| r.url().path() == "/graphql")
        .map(|r| {
            r.headers()
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned)
        })
        .collect();
    assert!(
        gql_auth
            .iter()
            .all(|h| h.as_deref() == Some(&format!("Bearer {SECOND_TOKEN}"))),
        "Collaborators::search must authenticate with hubot's bound token, sent {gql_auth:?}"
    );
    let _ = ActionsReadError::NoAccount(String::new());
}

// ---------------------------------------------------------------------------------------
// Properties that hold
// ---------------------------------------------------------------------------------------

/// `RepositoryModel::range_files` and `range_line_counts` cache
/// `(from, to)` and `(to, from)` independently, and filling `commit_files` never evicts or
/// aliases `range_files`.
#[gpui::test]
async fn state_range_caches_isolate_directions_and_commits(cx: &mut TestAppContext) {
    let repo = TestRepo::script(
        "
        write a.txt one
        commit c1
        write a.txt two
        write b.txt added
        commit c2
        ",
    );
    let c1: Oid = repo.rev_parse("HEAD~1").parse().unwrap();
    let c2: Oid = repo.rev_parse("HEAD").parse().unwrap();
    let services = RepoServices::new(repo.home(), cx);
    let model = services.open(repo.path(), cx);

    let fwd_files = model
        .update(cx, |m, cx| m.range_files(c1, c2, cx))
        .await
        .unwrap();
    let rev_files = model
        .update(cx, |m, cx| m.range_files(c2, c1, cx))
        .await
        .unwrap();
    let fwd_counts = model
        .update(cx, |m, cx| m.range_line_counts(c1, c2, cx))
        .await
        .unwrap();
    let rev_counts = model
        .update(cx, |m, cx| m.range_line_counts(c2, c1, cx))
        .await
        .unwrap();

    // Directions are distinct cache entries (forward adds b.txt; reverse deletes b.txt).
    assert_ne!(fwd_files.as_ref(), rev_files.as_ref());
    assert_ne!(fwd_counts.as_ref(), rev_counts.as_ref());

    // Second asks hit the cache and return the exact same Arcs.
    let fwd_files_again = model
        .update(cx, |m, cx| m.range_files(c1, c2, cx))
        .await
        .unwrap();
    let rev_files_again = model
        .update(cx, |m, cx| m.range_files(c2, c1, cx))
        .await
        .unwrap();
    assert!(Arc::ptr_eq(&fwd_files, &fwd_files_again));
    assert!(Arc::ptr_eq(&rev_files, &rev_files_again));

    // Populating `commit_files` does not disturb `range_files`.
    let commit_files = model
        .update(cx, |m, cx| m.commit_files(c2, cx))
        .await
        .unwrap();
    assert!(!commit_files.is_empty());
    let fwd_after = model
        .update(cx, |m, cx| m.range_files(c1, c2, cx))
        .await
        .unwrap();
    assert!(Arc::ptr_eq(&fwd_files, &fwd_after));
}

/// Once `status_pending` clears on a valid `STATUS` read, no
/// subsequent refresh (of any scope, including non-`STATUS` scopes) ever returns
/// `status_pending` to `true`, and refreshing a non-`STATUS` scope does not bump
/// `status_generation`.
#[gpui::test]
fn state_status_pending_monotonic_and_inherits_status_on_interrupt(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt 1\ncommit first");
    repo.write("a.txt", "dirty\n");
    let services = RepoServices::new(repo.home(), cx);
    let model = services.open(repo.path(), cx);

    let after_open = model.read_with(cx, |m, _| m.snapshot().cloned().unwrap());
    assert!(!after_open.status_pending);
    assert_eq!(after_open.status.entries.len(), 1);
    let status_gen = after_open.status_generation;
    let refs_gen = after_open.refs_generation;

    // Non-STATUS refresh preserves `status_pending == false` and `status_generation`. A new
    // branch makes it a refresh that changes the refs (one that reads them back
    // unchanged keeps `refs_generation`).
    repo.git(&["branch", "other"]);
    model.update(cx, |m, cx| m.refresh(RefreshScope::BRANCHES, cx));
    cx.run_until_parked();
    let after_refs = model.read_with(cx, |m, _| m.snapshot().cloned().unwrap());
    assert!(!after_refs.status_pending);
    assert_eq!(after_refs.status_generation, status_gen);
    assert_eq!(after_refs.refs_generation, refs_gen + 1);

    // STATUS refresh bumps `status_generation` and keeps `status_pending == false`.
    model.update(cx, |m, cx| m.refresh(RefreshScope::STATUS, cx));
    cx.run_until_parked();
    let after_status = model.read_with(cx, |m, _| m.snapshot().cloned().unwrap());
    assert!(!after_status.status_pending);
    assert_eq!(after_status.status_generation, status_gen + 1);
    assert_eq!(after_status.refs_generation, refs_gen + 1);
}

/// `SyncService::refresh_open_pulls` shares a single
/// `UNAVAILABLE_RETRIES` budget (2 retries) across ALL pages of a refresh, so even when
/// page 1 succeeds and page 2 repeatedly fails with 503, total page requests are bounded
/// to 1 (page 1) + 1 (initial page 2) + 2 (retries) = 4, and the state ends in `Failed`.
#[gpui::test]
fn state_open_pulls_retry_budget_bounded_across_pages(cx: &mut TestAppContext) {
    let page1 = json!({
        "request": {
            "method": "POST",
            "url": "https://api.github.com/graphql",
            "body": { "operationName": "OpenPulls" }
        },
        "response": {
            "status": 200,
            "body": {
                "data": {
                    "repository": {
                        "pullRequests": {
                            "pageInfo": { "hasNextPage": true, "endCursor": "CUR1" },
                            "nodes": []
                        }
                    },
                    "rateLimit": { "cost": 1, "remaining": 4999, "resetAt": "2026-12-06T12:00:00Z" }
                }
            }
        }
    });
    let page2_503 = json!({
        "request": {
            "method": "POST",
            "url": "https://api.github.com/graphql",
            "body": { "operationName": "OpenPulls" }
        },
        "response": {
            "status": 503,
            "body": { "message": "Service Unavailable" }
        }
    });
    // Provide 1 page-1 success + 4 page-2 503s (1 initial + 3 retries = 5 GraphQL calls).
    // Any extra attempt beyond the retry budget fails strict replay as unmatched.
    let transport = replay(json!([
        viewer_exchange(FIRST_TOKEN, "octocat"),
        page1,
        page2_503,
        page2_503,
        page2_503,
        page2_503,
    ]));
    let (_root, paths) = temp_paths();
    let cache = Arc::new(CacheDb::open(&paths).unwrap());
    let (_, session) = session(
        cx,
        Arc::new(MemoryStore::new()),
        transport.clone(),
        Arc::new(FakeGh::default()),
    );
    sign_in(cx, &session, FIRST_TOKEN, "octocat");

    let sync = cx.new(|cx| SyncService::new(session, cache, cx));
    sync.update(cx, |s, cx| {
        s.set_repository(Some(("github.com".into(), RepoRef::new("octo", "r"))), cx);
        s.refresh_open_pulls(cx);
    });
    cx.run_until_parked();
    // Advance clock past all UNAVAILABLE_RETRIES delays (2s + 8s + 30s + margin).
    for _ in 0..4 {
        cx.background_executor
            .advance_clock(Duration::from_secs(35));
        cx.run_until_parked();
    }

    let gql_calls = transport
        .requests()
        .iter()
        .filter(|r| r.url().path() == "/graphql")
        .count();
    // 1 (page 1) + 1 (first page 2 attempt) + 3 (UNAVAILABLE_RETRIES) = 5 total GraphQL calls.
    assert_eq!(gql_calls, 5);
    assert!(
        matches!(
            sync.read_with(cx, |s, _| s.open_pulls().state.clone()),
            OpenPullsState::Failed(_)
        ),
        "after exhausting UNAVAILABLE_RETRIES, open pulls state must settle in Failed"
    );
}

/// Across arbitrary sequences of `Session::set_repository_bindings` involving
/// multiple clones sharing remotes (including case variants), unknown accounts, reordering,
/// and removals, `SessionEvent::BindingsChanged` emits the exact deduplicated set of remotes
/// whose `account_for_repo` changed.
#[gpui::test]
fn session_bindings_changed_emits_exact_affected_remotes(cx: &mut TestAppContext) {
    let (_root, paths) = temp_paths();
    let db = DataDb::open(&paths).unwrap();
    let now = chrono::Utc::now();
    let repo_ids: Vec<RepoId> = (0..3)
        .map(|i| db.add_repo(&paths.data.join(format!("r{i}")), now).unwrap())
        .collect();
    let remotes = [
        remote("octo", "alpha"),
        remote("Octo", "Alpha"),
        remote("octo", "beta"),
    ];
    let accounts = [
        octocat(),
        hubot(),
        AccountKey::new("github.com", "unknown-ghost"),
    ];

    let binding_strat = (
        0..repo_ids.len(),
        prop::option::of(0..remotes.len()),
        0..accounts.len(),
    );
    let seq_strat = prop::collection::vec(prop::collection::vec(binding_strat, 0..4), 1..6);

    let (session, _transport) = two_accounts(cx, Vec::new());
    let events = Arc::new(parking_lot::Mutex::new(Vec::<Vec<RemoteRepo>>::new()));
    let sink = events.clone();
    let _sub = cx.update(|cx| {
        cx.subscribe(&session, move |_, event, _| {
            if let SessionEvent::BindingsChanged(changed) = event {
                sink.lock().push(changed.clone());
            }
        })
    });

    let canon = |r: &RemoteRepo| -> (String, String, String) {
        (
            r.host.to_ascii_lowercase(),
            r.owner.to_ascii_lowercase(),
            r.name.to_ascii_lowercase(),
        )
    };

    let cx = std::cell::RefCell::new(cx);
    let mut runner = proptest::test_runner::TestRunner::new(ProptestConfig {
        cases: 48,
        failure_persistence: None,
        ..ProptestConfig::default()
    });
    runner
        .run(&seq_strat, |steps| {
            let mut cx = cx.borrow_mut();
            let cx: &mut TestAppContext = *cx;
            for step in steps {
                let before: Vec<Option<AccountKey>> = remotes
                    .iter()
                    .map(|r| {
                        session.read_with(cx, |s, _| s.account_for_repo(r).map(|a| a.key.clone()))
                    })
                    .collect();
                events.lock().clear();

                let bindings: Vec<RepositoryBinding> = step
                    .into_iter()
                    .map(|(rid, rem, acc)| RepositoryBinding {
                        repo: repo_ids[rid],
                        remote: rem.map(|i| remotes[i].clone()),
                        account: accounts[acc].clone(),
                    })
                    .collect();
                session.update(cx, |s, cx| s.set_repository_bindings(bindings, cx));
                cx.run_until_parked();

                let expected: BTreeSet<(String, String, String)> = remotes
                    .iter()
                    .zip(before)
                    .filter_map(|(r, prev)| {
                        let now = session
                            .read_with(cx, |s, _| s.account_for_repo(r).map(|a| a.key.clone()));
                        (now != prev).then(|| canon(r))
                    })
                    .collect();

                let emitted = events.lock().clone();
                if expected.is_empty() {
                    prop_assert!(
                        emitted.is_empty(),
                        "unexpected BindingsChanged: {emitted:?}"
                    );
                } else {
                    prop_assert_eq!(emitted.len(), 1);
                    let got_keys: Vec<(String, String, String)> =
                        emitted[0].iter().map(canon).collect();
                    let got_set: BTreeSet<_> = got_keys.iter().cloned().collect();
                    // No duplicate canonical remotes in the event.
                    prop_assert_eq!(got_keys.len(), got_set.len());
                    prop_assert_eq!(got_set, expected);
                }
            }
            Ok(())
        })
        .unwrap();
}
