//! Counterexamples for restore jumps and state caches:
//! - `store_jump` keeps `head_before`/`head_after` of `reversals[1..]` alive, so the
//!   intermediate detached-`HEAD` commits stay protected by the `Restore` entry's
//!   `refs/lycoris/oplog/<id>/*` refs.
//! - `restore_to` checks the rewound record's branch upstream, not the current
//!   `HEAD@{upstream}`, so `RestoreOutcome::Pushed` holds across a branch switch.
//! - `RepositoryModel::diff(DiffTarget::Staged)` does not return a stale staged diff after a
//!   `RefreshScope::HEAD`-only refresh.
//! - `SyncService::refresh_open_pulls` deduplicates by pull request number when one shifts
//!   across pages under `UPDATED_AT DESC`.

use std::collections::BTreeSet;
use std::sync::Arc;

use gpui::{AppContext as _, Entity, TestAppContext};
use lycoris_git::{
    CaptureScope, CarryChanges, CheckoutTarget, CommitRequest, DiffRequest, DiffTarget, Oid, OpKind,
};
use lycoris_github::{Host, RepoRef, Secret, Transport};
use lycoris_state::{
    Job, JobFailure, JobOutcome, RefreshScope, RepositoryModel, RestoreOutcome, SyncService,
};
use lycoris_store::{CacheDb, MemoryStore};
use lycoris_testkit::TestRepo;
use serde_json::{Value, json};

use crate::support::{FakeGh, RepoServices, replay, session, temp_paths, viewer_exchange};

async fn run<T: Send + 'static, E: JobFailure>(
    model: &Entity<RepositoryModel>,
    job: Job<T, E>,
    cx: &mut TestAppContext,
) -> JobOutcome<T> {
    let outcome = model.update(cx, |model, cx| model.enqueue(job, cx));
    let outcome = outcome.await.unwrap();
    cx.run_until_parked();
    outcome
}

async fn commit(model: &Entity<RepositoryModel>, message: &str, cx: &mut TestAppContext) {
    let message = message.to_owned();
    let job = Job::local("Committing", move |job| {
        job.repository().create_commit(&CommitRequest {
            message: message.clone(),
            ..CommitRequest::default()
        })
    })
    .destructive(OpKind::Commit, CaptureScope::new());
    run(model, job, cx).await;
}

async fn checkout(
    model: &Entity<RepositoryModel>,
    target: CheckoutTarget,
    cx: &mut TestAppContext,
) {
    let scope = CaptureScope::checkout(&target, CarryChanges::Carry);
    let job = Job::local("Switching", move |job| {
        job.repository().checkout(&target, CarryChanges::Carry)
    })
    .destructive(OpKind::Checkout, scope);
    run(model, job, cx).await;
}

/// Counterexample: `store_jump` clones `reversals[0]` into `named` and copies only
/// `step.refs` and `step.snapshots` from `reversals[1..]`, dropping `step.head_before` and
/// `step.head_after`. An intermediate detached-`HEAD` commit in `reversals[1..]` gets no
/// `refs/lycoris/oplog/<restore_id>/*` keep-alive ref.
#[gpui::test]
async fn restore_jump_keeps_alive_intermediate_detached_head(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt c0\ncommit c0");
    let c0: Oid = repo.rev_parse("HEAD").trim().parse().unwrap();
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);

    // Step 1: detach HEAD at c0.
    checkout(&model, CheckoutTarget::Detached(c0), cx).await;

    // Step 2: commit orphan_1 on detached HEAD.
    repo.write("a.txt", "orphan-1\n");
    repo.run("git add -A");
    commit(&model, "orphan-1", cx).await;
    let orphan_1 = repo.rev_parse("HEAD").trim().to_owned();

    // Step 3: commit orphan_2 on detached HEAD.
    repo.write("a.txt", "orphan-2\n");
    repo.run("git add -A");
    commit(&model, "orphan-2", cx).await;

    // Step 4: switch back to main.
    checkout(&model, CheckoutTarget::Branch("main".into()), cx).await;

    let entries = model.read_with(cx, |model, _| model.undo_history().to_vec());
    // entries[0]=checkout main, entries[1]=commit orphan-2, entries[2]=commit orphan-1
    let target_id = entries[2].id;
    let outcome = model
        .update(cx, |model, cx| model.restore_to(target_id, cx))
        .await
        .unwrap()
        .value;
    cx.run_until_parked();
    assert!(
        matches!(outcome, RestoreOutcome::Restored { steps: 3, .. }),
        "{outcome:?}"
    );

    let after_entries = model.read_with(cx, |model, _| model.undo_history().to_vec());
    let restore_id = after_entries[0].id.get();
    let prefix = format!("refs/lycoris/oplog/{restore_id}/");
    let keep_alive_oids: Vec<String> = repo
        .git(&["for-each-ref", "--format=%(objectname)", &prefix])
        .lines()
        .map(str::to_owned)
        .collect();
    assert!(
        keep_alive_oids.contains(&orphan_1),
        "Restore jump {restore_id} must keep alive intermediate detached HEAD {orphan_1}, \
         but refs under {prefix} only pin {keep_alive_oids:?}"
    );
}

/// Counterexample: `drops_pushed_commits` resolves `"HEAD@{upstream}"` (the
/// *current* branch's upstream) instead of the rewound record's branch upstream. When a restore
/// span starts on an unpushed `topic` branch and crosses a `Checkout` back onto `main` to
/// rewind a pushed commit on `main`, `restore_to` silently rewinds the pushed commit instead of
/// returning `RestoreOutcome::Pushed`.
#[gpui::test]
async fn restore_detects_pushed_commits_across_branch_switch(cx: &mut TestAppContext) {
    let origin = TestRepo::new_bare();
    let repo = TestRepo::clone_of(&origin);
    repo.write("a.txt", "first\n");
    repo.run("git add -A\ngit commit -qm first\ngit push -q -u origin HEAD");
    repo.run("git branch topic");

    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);

    // Push a second commit on main.
    repo.write("a.txt", "second-pushed\n");
    repo.run("git add -A");
    commit(&model, "second-pushed", cx).await;
    repo.run("git push -q origin HEAD");

    // Switch to unpushed `topic` (which has no upstream).
    checkout(&model, CheckoutTarget::Branch("topic".into()), cx).await;

    let entries = model.read_with(cx, |model, _| model.undo_history().to_vec());
    // entries[0] = Checkout topic, entries[1] = pushed Commit on main.
    let pushed_entry = entries[1].id;
    let outcome = model
        .update(cx, |model, cx| model.restore_to(pushed_entry, cx))
        .await
        .unwrap()
        .value;
    cx.run_until_parked();

    assert!(
        matches!(outcome, RestoreOutcome::Pushed),
        "restore_to spanning a branch switch must refuse with RestoreOutcome::Pushed when \
         rewinding pushed commits on main, got {outcome:?}"
    );
}

/// Counterexample: `RepositoryModel::diff` keys `DiffTarget::Staged` only on
/// `snapshot.status_generation`. A `RefreshScope::HEAD`-only refresh (as triggered by
/// `Invalidation::Refs`) advances `refs_generation` without touching `status_generation`, so
/// `model.diff(DiffTarget::Staged)` returns the stale cached diff against the old `HEAD`.
#[gpui::test]
async fn staged_diff_cache_invalidates_when_head_moves(cx: &mut TestAppContext) {
    let repo = TestRepo::script(
        "write a.txt v1\n\
         commit first\n\
         write a.txt v2\n\
         commit second",
    );
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);

    // Prime the cache: HEAD == index, so staged diff is empty.
    let first = model
        .update(cx, |model, cx| {
            model.diff(DiffRequest::new(DiffTarget::Staged), cx)
        })
        .await
        .unwrap();
    assert!(first.files.is_empty(), "initially nothing is staged");

    // Move HEAD back one commit while keeping the index at `v2`, then refresh HEAD only.
    repo.run("git reset --soft HEAD~1");
    model.update(cx, |model, cx| model.refresh(RefreshScope::HEAD, cx));
    cx.run_until_parked();

    let after = model
        .update(cx, |model, cx| {
            model.diff(DiffRequest::new(DiffTarget::Staged), cx)
        })
        .await
        .unwrap();
    assert!(
        !after.files.is_empty(),
        "DiffTarget::Staged must not serve a stale cached empty diff after HEAD moved"
    );
}

fn open_pulls_page(numbers: &[u64], first: u32, after: Option<&str>, next: Option<&str>) -> Value {
    let nodes: Vec<Value> = numbers
        .iter()
        .map(|number| {
            json!({
                "number": number,
                "title": format!("Pull request {number}"),
                "isDraft": false,
                "url": format!("https://github.com/octocat/hello/pull/{number}"),
                "updatedAt": "2026-12-03T10:00:00Z",
                "maintainerCanModify": false,
                "author": { "login": "octocat" },
                "baseRefName": "main",
                "headRefName": format!("branch-{number}"),
                "headRefOid": format!("{number:040x}"),
                "commits": { "nodes": [] }
            })
        })
        .collect();
    json!({
        "request": {
            "method": "POST",
            "url": "https://api.github.com/graphql",
            "body": { "variables": {
                "owner": "octocat", "name": "hello", "first": first, "after": after
            } }
        },
        "response": { "status": 200, "body": { "data": { "repository": { "pullRequests": {
            "pageInfo": { "endCursor": next, "hasNextPage": next.is_some() },
            "nodes": nodes
        } } } } }
    })
}

/// Counterexample: when a PR shifts across pages between page 1 and page 2 of
/// `SyncService::refresh_open_pulls` (ordered by `UPDATED_AT DESC`), `read.extend(page.pulls)`
/// appends without deduplicating and exposes duplicate PR numbers in `sync.open_pulls()`.
#[gpui::test]
async fn refresh_open_pulls_deduplicates_across_pages(cx: &mut TestAppContext) {
    const TOKEN: &str = "ghp_FAKEtest7token";
    let scenario = Value::Array(vec![
        viewer_exchange(TOKEN, "octocat"),
        open_pulls_page(&[10, 9], 25, None, Some("cursor-1")),
        open_pulls_page(&[9, 8], 50, Some("cursor-1"), None),
    ]);
    let transport: Arc<dyn Transport> = replay(scenario);

    let (_root, paths) = temp_paths();
    let cache = Arc::new(CacheDb::open(&paths).unwrap());
    let (_notices, session_entity) = session(
        cx,
        Arc::new(MemoryStore::new()),
        transport,
        Arc::new(FakeGh::default()),
    );
    let sign_in = session_entity.update(cx, |session, cx| {
        session.sign_in_with_token(
            Host::new("github.com").unwrap(),
            Secret::new(TOKEN.to_owned()),
            cx,
        )
    });
    cx.run_until_parked();
    sign_in.await.unwrap();

    let sync = cx.new(|cx| SyncService::new(session_entity, cache, cx));
    sync.update(cx, |sync, cx| {
        sync.set_repository(
            Some(("github.com".to_owned(), RepoRef::new("octocat", "hello"))),
            cx,
        );
    });
    cx.run_until_parked();
    sync.update(cx, SyncService::refresh_open_pulls);
    cx.run_until_parked();

    let numbers: Vec<u64> = sync.read_with(cx, |sync, _| {
        sync.open_pulls().pulls.iter().map(|p| p.number).collect()
    });
    let unique: BTreeSet<u64> = numbers.iter().copied().collect();
    assert_eq!(
        unique,
        BTreeSet::from([8, 9, 10]),
        "both pages must have loaded: {numbers:?}"
    );
    assert_eq!(
        numbers.len(),
        unique.len(),
        "SyncService::open_pulls must not contain duplicate PR numbers across pages: {numbers:?}"
    );
}
