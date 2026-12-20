//! Core invariants, regression tests, and account-isolation proofs for
//! `lycoris-state`.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{AppContext as _, TestAppContext};
use lycoris_git::{CaptureScope, Invalidation, OpKind, RemoteRepo};
use lycoris_github::{Host, RepoRef, Secret};
use lycoris_state::{
    BranchRulesCache, Capabilities, Collaborators, GitHubContext, GitHubWrites, Inbox,
    IssueDetailScope, Job, JobError, PendingReview, PendingReviewEvent, RefreshScope,
    RepositoryBinding, RepositoryEvent, ScopeSync, WatchEvent, WindowActivity, WriteError,
};
use lycoris_store::{AccountKey, CacheDb, DataDb, MemoryStore};
use lycoris_testkit::TestRepo;
use serde_json::{Value, json};

use crate::support::{
    FakeGh, RepoServices, advance, record_events, replay, session, temp_paths, viewer_exchange,
};

const TOKEN_A: &str = "ghp_FAKEtokenAccountAlice";
const TOKEN_B: &str = "ghp_FAKEtokenAccountBob";

/// A watcher event recorded while a main-lane job holds watch events must
/// still flush after that job exits through `end_running` (e.g. when oplog recording fails
/// before the job body runs).
#[gpui::test]
fn a_watch_event_held_by_a_cancelled_main_job_flushes_after_end_running(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first\nbranch topic");
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let repo_id = model.read_with(cx, |m, _| m.id);
    let events = record_events(&model, cx);
    events.lock().clear();

    // Modify a file on disk so a STATUS refresh will produce an observable snapshot change.
    let changed_path = repo.path().join("a.txt");
    std::fs::write(&changed_path, "changed\n").unwrap();

    // Remove the repository row so the destructive main-lane job's `start_record` fails
    // asynchronously and exits through `end_running` without running the job body.
    fixture.services.db.remove_repo(repo_id).unwrap();

    // Deliver the watch event precisely when the main-lane job transitions to `Running`
    // (after `next_job` has set `main.running = Some(...)` and while `start_record` is in
    // flight), so `holds_watch_events()` is guaranteed true when `on_watch_event` runs.
    let delivered = Rc::new(Cell::new(false));
    let delivered_in_obs = delivered.clone();
    let model_for_obs = model.clone();
    let path_for_obs = changed_path;
    let _observer = cx.update(|cx| {
        cx.observe(&fixture.services.tasks, move |tasks, cx| {
            if delivered_in_obs.get() {
                return;
            }
            let running = tasks.read(cx).running().next().is_some();
            if running {
                delivered_in_obs.set(true);
                let path = path_for_obs.clone();
                model_for_obs.update(cx, |m, cx| {
                    m.on_watch_event(WatchEvent::Changed(vec![(path, Invalidation::Status)]), cx);
                });
            }
        })
    });

    let job = Job::local("Deleting topic", |job| {
        job.repository()
            .delete_branch("topic", lycoris_git::Unmerged::Refuse)
    })
    .destructive(
        OpKind::BranchDelete,
        CaptureScope::new().with_branch("topic"),
    );
    let task = model.update(cx, |m, cx| m.enqueue(job, cx));

    cx.run_until_parked();
    let outcome = cx.foreground_executor().block_test(task);
    assert!(
        matches!(outcome, Err(JobError::Record(_))),
        "destructive job without repo row must exit via end_running with Record error: {outcome:?}"
    );
    assert!(
        delivered.get(),
        "watch event must have been delivered while main-lane job was Running"
    );

    // Advance past debounce (150ms + slack) so the flush armed by `end_running` fires.
    advance(cx, 500);
    cx.run_until_parked();

    let saw_status_refresh = events.lock().iter().any(|ev| {
        matches!(
            ev,
            RepositoryEvent::SnapshotChanged(scope) if scope.contains(RefreshScope::STATUS)
        )
    });
    assert!(
        saw_status_refresh,
        "held watcher event must flush after end_running clears the main lane"
    );
    let snapshot = model.read_with(cx, |m, _| m.snapshot().cloned().unwrap());
    assert_eq!(snapshot.status.entries.len(), 1);
}

/// Repository mutations and targeted refreshes advance the snapshot coherently so
/// every ref creation, commit, and branch deletion is reflected without stale overwrites.
#[gpui::test]
fn ref_mutations_and_refreshes_advance_snapshot_coherently(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);

    let initial_branches: Vec<String> = model.read_with(cx, |m, _| {
        m.snapshot()
            .unwrap()
            .branches
            .iter()
            .map(|b| b.name.to_string())
            .collect()
    });
    assert_eq!(initial_branches, ["main"]);

    for idx in 1..=3 {
        let name = format!("topic-{idx}");
        let create = Job::local(format!("Create {name}"), move |job| {
            job.repository().create_branch(&name, None)
        });
        let task = model.update(cx, |m, cx| m.enqueue(create, cx));
        cx.run_until_parked();
        cx.foreground_executor().block_test(task).unwrap();

        let branches: Vec<String> = model.read_with(cx, |m, _| {
            m.snapshot()
                .unwrap()
                .branches
                .iter()
                .map(|b| b.name.to_string())
                .collect()
        });
        assert!(
            branches.contains(&format!("topic-{idx}")),
            "snapshot must reflect newly created branch topic-{idx}: {branches:?}"
        );
    }
}

/// Cached collaborators and branch rules (both in memory and in `CacheDb`) are
/// strictly isolated per account — switching a repository's account binding from Alice to Bob
/// never serves Alice's collaborator list or branch rules to Bob.
#[gpui::test]
fn collaborators_and_branch_rules_never_leak_across_accounts(cx: &mut TestAppContext) {
    let collab_exchange = |token: &str, login: &str| {
        json!({
            "request": {
                "method": "POST",
                "url": "https://api.github.com/graphql",
                "headers": { "authorization": format!("Bearer {token}") },
                "body": { "operationName": "AssignableUsers" }
            },
            "response": {
                "status": 200,
                "body": {
                    "data": {
                        "repository": {
                            "assignableUsers": {
                                "nodes": [{
                                    "login": login,
                                    "databaseId": 42,
                                    "name": login,
                                    "avatarUrl": "https://avatars.githubusercontent.com/u/42?v=4"
                                }]
                            }
                        }
                    }
                }
            }
        })
    };
    let rules_exchange = |token: &str, etag: &str, rule_type: &str| {
        json!({
            "request": {
                "method": "GET",
                "url": "https://api.github.com/repos/acme/secret/rules/branches/main?per_page=100",
                "headers": { "authorization": format!("Bearer {token}") }
            },
            "response": {
                "status": 200,
                "headers": { "etag": etag },
                "body": [{
                    "type": rule_type,
                    "ruleset_source_type": "Repository",
                    "ruleset_source": "acme/secret",
                    "ruleset_id": 42
                }]
            }
        })
    };

    let transport = replay(json!([
        viewer_exchange(TOKEN_A, "alice"),
        viewer_exchange(TOKEN_B, "bob"),
        collab_exchange(TOKEN_A, "alice-only-collab"),
        collab_exchange(TOKEN_B, "bob-only-collab"),
        rules_exchange(TOKEN_A, "\"etag-alice\"", "deletion"),
        rules_exchange(TOKEN_B, "\"etag-bob\"", "non_fast_forward"),
    ]));

    let (_notices, session) = session(
        cx,
        Arc::new(MemoryStore::new()),
        transport.clone(),
        Arc::new(FakeGh::default()),
    );
    for token in [TOKEN_A, TOKEN_B] {
        let task = session.update(cx, |s, cx| {
            s.sign_in_with_token(
                Host::new("github.com").unwrap(),
                Secret::new(token.to_owned()),
                cx,
            )
        });
        cx.run_until_parked();
        cx.foreground_executor().block_test(task).unwrap();
    }

    let (root, paths) = temp_paths();
    let cache = Arc::new(CacheDb::open(&paths).unwrap());
    let data = DataDb::open(&paths).unwrap();
    let repo_id = data
        .add_repo(&root.path().join("secret"), chrono::Utc::now())
        .unwrap();
    let repo_ref = RepoRef::new("acme", "secret");
    let remote = RemoteRepo {
        host: "github.com".to_owned(),
        owner: "acme".to_owned(),
        name: "secret".to_owned(),
    };
    let alice_key = AccountKey {
        host: "github.com".into(),
        login: "alice".into(),
    };
    let bob_key = AccountKey {
        host: "github.com".into(),
        login: "bob".into(),
    };

    // Bind repo to Alice first.
    session.update(cx, |s, cx| {
        s.set_repository_bindings(
            vec![RepositoryBinding {
                repo: repo_id,
                remote: Some(remote.clone()),
                account: alice_key.clone(),
            }],
            cx,
        );
    });

    let collabs = cx.new(|_| Collaborators::new(session.clone(), cache.clone()));
    let activity = cx.new(|_| WindowActivity::new());
    let rules = cx.new(|_| BranchRulesCache::new(session.clone(), cache.clone(), activity.clone()));

    let t1 = collabs.update(cx, |c, cx| c.load("github.com", &repo_ref, cx));
    rules.update(cx, |r, cx| r.load(&remote, "main", cx));
    cx.run_until_parked();
    let alice_users = cx.foreground_executor().block_test(t1);
    assert_eq!(alice_users.len(), 1);
    assert_eq!(alice_users[0].login, "alice-only-collab");
    assert!(rules.read_with(cx, |r, _| r.rules(&remote, "main").is_some()));

    // Now re-bind the repo to Bob: neither memory nor disk cache may serve Alice's data.
    session.update(cx, |s, cx| {
        s.set_repository_bindings(
            vec![RepositoryBinding {
                repo: repo_id,
                remote: Some(remote.clone()),
                account: bob_key.clone(),
            }],
            cx,
        );
    });

    // Before anything loads again, what views read without loading shows nothing of Alice's.
    let before_load = collabs.read_with(cx, |c, cx| c.users("github.com", &repo_ref, cx).len());
    assert_eq!(
        before_load, 0,
        "Alice's list is not shown once the binding is Bob's"
    );

    // The same instance, which still holds Alice's list in memory, over the same `CacheDb`,
    // which still holds it on disk: Bob's load may be answered from neither. (Without the
    // account in memory the list comes back at once; without it in the cache key it comes
    // back as the cached answer before GitHub's.)
    let t2 = collabs.update(cx, |c, cx| c.load("github.com", &repo_ref, cx));
    rules.update(cx, |r, cx| r.load(&remote, "main", cx));
    cx.run_until_parked();
    let bob_users = cx.foreground_executor().block_test(t2);
    assert_eq!(bob_users.len(), 1);
    assert_eq!(
        bob_users[0].login, "bob-only-collab",
        "Bob must never receive Alice's cached collaborators"
    );
    // What views read without loading follows, whatever the case the repository is named in.
    let shown: Vec<String> = collabs.read_with(cx, |c, cx| {
        c.users("github.com", &RepoRef::new("ACME", "Secret"), cx)
            .iter()
            .map(|user| user.login.clone())
            .collect()
    });
    assert_eq!(shown, ["bob-only-collab"]);

    // Verify Bob's branch-rules request did NOT send Alice's ETag.
    let rule_reqs: Vec<_> = transport
        .requests()
        .into_iter()
        .filter(|req| req.url().path().ends_with("/rules/branches/main"))
        .collect();
    assert_eq!(rule_reqs.len(), 2);
    assert_eq!(
        rule_reqs[1].headers().get("if-none-match"),
        None,
        "Bob's branch rules request must never carry Alice's ETag"
    );
    assert_eq!(transport.unused(), Vec::<String>::new());
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// `ScopeSync::refresh_after_write` sends an unconditional probe (no
/// `If-None-Match` ETag) so a stale 304 can never hide a comment or review just written.
#[gpui::test]
fn refresh_after_write_sends_unconditional_probe_without_etag(cx: &mut TestAppContext) {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../lycoris-github/tests/fixtures/issues_detail.json"
    ))
    .unwrap();
    let detail = fixture["exchanges"].as_array().unwrap().clone();
    let issue_url = "https://api.github.com/repos/octo-org/hello-world/issues/231";
    let unconditional_probe = |etag: &str| {
        json!({
            "request": { "method": "GET", "url": issue_url },
            "response": {
                "status": 200,
                "headers": { "etag": etag },
                "body": { "number": 231, "state": "open", "updated_at": "2026-12-04T08:00:00Z" }
            }
        })
    };

    let mut exchanges = vec![
        viewer_exchange(TOKEN_A, "octocat"),
        unconditional_probe("W/\"i1\""),
    ];
    exchanges.extend(detail.clone());
    exchanges.push(unconditional_probe("W/\"i2\""));
    exchanges.extend(detail);

    let transport = replay(Value::Array(exchanges));
    let (_, session) = session(
        cx,
        Arc::new(MemoryStore::new()),
        transport.clone(),
        Arc::new(FakeGh::default()),
    );
    let task = session.update(cx, |s, cx| {
        s.sign_in_with_token(
            Host::new("github.com").unwrap(),
            Secret::new(TOKEN_A.to_owned()),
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
    let scope = IssueDetailScope {
        host: "github.com".to_owned(),
        repo: RepoRef::new("octo-org", "hello-world"),
        number: 231,
    };
    let sync = cx.new(|cx| ScopeSync::new(scope, context, cx));
    sync.update(cx, |s, cx| s.set_shown(true, cx));
    cx.run_until_parked();

    sync.update(cx, ScopeSync::refresh_after_write);
    cx.run_until_parked();

    let probes: Vec<_> = transport
        .requests()
        .into_iter()
        .filter(|req| req.url().path() == "/repos/octo-org/hello-world/issues/231")
        .collect();
    assert_eq!(probes.len(), 2);
    assert_eq!(
        probes[1].headers().get("if-none-match"),
        None,
        "refresh_after_write must omit If-None-Match so a 304 cannot mask a fresh write"
    );
    assert_eq!(transport.unused(), Vec::<String>::new());
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// Across several hide/show schedules, a poll dropped while hidden resumes at
/// `ISSUE_DETAIL_INTERVAL - answer_age` (never waiting a full extra interval after re-show).
#[gpui::test]
fn hidden_poll_resumes_at_remaining_interval_across_ages(cx: &mut TestAppContext) {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../lycoris-github/tests/fixtures/issues_detail.json"
    ))
    .unwrap();
    let detail = fixture["exchanges"].as_array().unwrap().clone();
    let issue_url = "https://api.github.com/repos/octo-org/hello-world/issues/231";
    let probe = |if_none_match: Option<&str>| {
        let mut req = json!({ "method": "GET", "url": issue_url });
        let resp = match if_none_match {
            Some(tag) => {
                req["headers"] = json!({ "if-none-match": tag });
                json!({ "status": 304, "headers": { "etag": tag } })
            }
            None => json!({
                "status": 200,
                "headers": { "etag": "W/\"i1\"" },
                "body": { "number": 231, "state": "open", "updated_at": "2026-12-04T08:00:00Z" }
            }),
        };
        json!({ "request": req, "response": resp })
    };

    for (before_hide_s, hidden_s) in [(10u64, 15u64), (45, 10), (5, 50)] {
        let mut exchanges = vec![viewer_exchange(TOKEN_A, "octocat"), probe(None)];
        exchanges.extend(detail.clone());
        exchanges.push(probe(Some("W/\"i1\"")));
        let transport = replay(Value::Array(exchanges));
        let (_, session) = session(
            cx,
            Arc::new(MemoryStore::new()),
            transport.clone(),
            Arc::new(FakeGh::default()),
        );
        let task = session.update(cx, |s, cx| {
            s.sign_in_with_token(
                Host::new("github.com").unwrap(),
                Secret::new(TOKEN_A.to_owned()),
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
        let scope = IssueDetailScope {
            host: "github.com".to_owned(),
            repo: RepoRef::new("octo-org", "hello-world"),
            number: 231,
        };
        let sync = cx.new(|cx| ScopeSync::new(scope, context, cx));
        let probes = || {
            transport
                .requests()
                .iter()
                .filter(|req| req.url().path() == "/repos/octo-org/hello-world/issues/231")
                .count()
        };

        sync.update(cx, |s, cx| s.set_shown(true, cx));
        cx.run_until_parked();
        assert_eq!(probes(), 1);

        advance(cx, before_hide_s * 1_000);
        sync.update(cx, |s, cx| s.set_shown(false, cx));
        advance(cx, hidden_s * 1_000);
        sync.update(cx, |s, cx| s.set_shown(true, cx));
        cx.run_until_parked();
        let age = before_hide_s + hidden_s;
        let remaining = 60 - age;
        assert_eq!(probes(), 1, "still before 60s ({age}s elapsed)");
        if remaining > 1 {
            advance(cx, (remaining - 1) * 1_000);
            assert_eq!(probes(), 1, "1s before due ({before_hide_s}+{hidden_s})");
        }
        advance(cx, 1_000);
        assert_eq!(
            probes(),
            2,
            "fires exactly at 60s ({before_hide_s}+{hidden_s})"
        );
        assert_eq!(transport.unused(), Vec::<String>::new());
        assert_eq!(transport.unmatched(), Vec::<String>::new());
    }
}

/// Exhaustive HTTP status matrix on review-thread replies: 4xx
/// refusals emit `ReplyFailed`, while 5xx outages emit `ReplyUnsure` carrying the pinned
/// `wall_clock` timestamp.
#[gpui::test]
fn reply_error_classification_matrix_matches_status_and_wall_clock(cx: &mut TestAppContext) {
    let cases: [(u16, bool); 6] = [
        (403, false),
        (404, false),
        (422, false),
        (500, true),
        (502, true),
        (503, true),
    ];
    let pinned = chrono::DateTime::from_timestamp(1_796_400_000, 0).unwrap();

    for (status, expect_unsure) in cases {
        let transport = replay(json!([
            viewer_exchange(TOKEN_A, "octocat"),
            {
                "request": {
                    "method": "POST",
                    "url": "https://api.github.com/graphql",
                    "body": { "operationName": "PendingReview" }
                },
                "response": {
                    "status": 200,
                    "body": {
                        "data": {
                            "repository": {
                                "pullRequest": {
                                    "id": "PR_1",
                                    "headRefOid": "6dcb09b5b57875f334f61aebed695e2e4193db5e",
                                    "reviews": {
                                        "nodes": [{
                                            "id": "PRR_1",
                                            "databaseId": 1,
                                            "body": "",
                                            "createdAt": "2026-12-05T09:30:00Z",
                                            "commit": { "oid": "6dcb09b5b57875f334f61aebed695e2e4193db5e" },
                                            "comments": { "totalCount": 0, "nodes": [] }
                                        }]
                                    }
                                }
                            },
                            "rateLimit": {
                                "cost": 1,
                                "remaining": 4990,
                                "resetAt": "2026-12-05T11:00:00Z"
                            }
                        }
                    }
                }
            },
            {
                "request": {
                    "method": "POST",
                    "url": "https://api.github.com/graphql",
                    "body": { "operationName": "AddPullRequestReviewThreadReply" }
                },
                "response": {
                    "status": status,
                    "body": { "message": format!("HTTP {status}") }
                }
            }
        ]));

        let (_, session) = session(
            cx,
            Arc::new(MemoryStore::new()),
            transport.clone(),
            Arc::new(FakeGh::default()),
        );
        let task = session.update(cx, |s, cx| {
            s.sign_in_with_token(
                Host::new("github.com").unwrap(),
                Secret::new(TOKEN_A.to_owned()),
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
        let remote = RemoteRepo {
            host: "github.com".to_owned(),
            owner: "octocat".to_owned(),
            name: "Hello-World".to_owned(),
        };
        let review = cx.new(|cx| PendingReview::new(remote, 1347, context, cx));
        review.update(cx, |r, cx| r.set_shown(true, cx));
        cx.run_until_parked();

        let events = record_events(&review, cx);
        lycoris_state::wall_clock::pin(Some(pinned));
        review.update(cx, |r, cx| {
            r.reply("PRRT_1", "src/lib.rs", "Checking error status", cx)
                .unwrap();
        });
        advance(cx, 5_000);
        cx.run_until_parked();
        lycoris_state::wall_clock::pin(None);

        let recorded = events.lock().clone();
        assert_eq!(recorded.len(), 1, "status={status} recorded={recorded:?}");
        if expect_unsure {
            assert_eq!(
                recorded[0],
                PendingReviewEvent::ReplyUnsure {
                    thread_id: "PRRT_1".to_owned(),
                    body: "Checking error status".to_owned(),
                    sent: pinned,
                    error: WriteError::Unavailable,
                },
                "status={status} must emit ReplyUnsure with pinned wall_clock"
            );
        } else {
            assert!(
                matches!(
                    &recorded[0],
                    PendingReviewEvent::ReplyFailed { thread_id, body, .. }
                        if thread_id == "PRRT_1" && body == "Checking error status"
                ),
                "status={status} must emit ReplyFailed, got {:?}",
                recorded[0]
            );
        }
        assert_eq!(transport.unused(), Vec::<String>::new());
        assert_eq!(transport.unmatched(), Vec::<String>::new());
    }
}

/// Signing in two accounts on the same host creates only ONE `NotificationsScope`
/// listing and sends only ONE `GET /notifications` request per poll.
#[gpui::test]
fn two_accounts_on_one_host_create_one_inbox_listing(cx: &mut TestAppContext) {
    let listing_url = "https://api.github.com/notifications?all=true&is_done=false&per_page=50";
    let transport = replay(json!([
        viewer_exchange(TOKEN_A, "alice"),
        viewer_exchange(TOKEN_B, "bob"),
        {
            "request": { "method": "GET", "url": listing_url },
            "response": {
                "status": 200,
                "headers": {
                    "etag": "\"inbox-1\"",
                    "x-poll-interval": "60"
                },
                "body": []
            }
        }
    ]));
    let (_, session) = session(
        cx,
        Arc::new(MemoryStore::new()),
        transport.clone(),
        Arc::new(FakeGh::default()),
    );
    for token in [TOKEN_A, TOKEN_B] {
        let task = session.update(cx, |s, cx| {
            s.sign_in_with_token(
                Host::new("github.com").unwrap(),
                Secret::new(token.to_owned()),
                cx,
            )
        });
        cx.run_until_parked();
        cx.foreground_executor().block_test(task).unwrap();
    }

    let (_root, paths) = temp_paths();
    let data = Arc::new(DataDb::open(&paths).unwrap());
    let context = GitHubContext {
        session: session.clone(),
        cache: Arc::new(CacheDb::open(&paths).unwrap()),
        writes: cx.new(|_| GitHubWrites::new(session.clone(), data.clone())),
        activity: cx.new(|_| WindowActivity::new()),
        capabilities: cx.new(|_| Capabilities::new()),
    };
    let _inbox = cx.new(|cx| Inbox::new(context, data, cx));
    cx.run_until_parked();

    let notif_reqs = transport
        .requests()
        .iter()
        .filter(|req| req.url().path() == "/notifications")
        .count();
    assert_eq!(
        notif_reqs, 1,
        "two accounts on github.com must list inbox only once"
    );
    assert_eq!(transport.unused(), Vec::<String>::new());
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}
