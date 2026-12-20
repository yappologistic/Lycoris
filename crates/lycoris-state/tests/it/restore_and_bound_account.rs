//! Restore jumps and the account bound to a repository: a restore across a branch switch
//! and an undo onto a pushed branch warn about pushed commits, a jump keeps its
//! intermediate detached heads from garbage collection, and downloads use the account bound
//! to the repository, not the host's default.

use std::sync::Arc;

use gpui::{AppContext as _, Entity, TestAppContext};
use lycoris_git::{CaptureScope, CarryChanges, CheckoutTarget, CommitRequest, OpKind, RemoteRepo};
use lycoris_github::{Host, Secret};
use lycoris_state::{
    ArtifactRequest, Capabilities, Downloads, GitHubContext, GitHubWrites, Job, JobFailure,
    JobOutcome, RepositoryBinding, RepositoryModel, RestoreOutcome, TaskCenter, UndoOutcome,
    WindowActivity,
};
use lycoris_store::{AccountKey, CacheDb, DataDb, MemoryStore};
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

/// Commit on `main`, push `main` to `origin`, switch to untracked `topic`,
/// then `restore_to` before the pushed commit. Must return `RestoreOutcome::Pushed`, NOT
/// silently rewind pushed `main`.
#[gpui::test]
async fn restore_to_across_branch_switch_warns_about_pushed_commits(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let bare = TestRepo::new_bare();
    repo.git(&["remote", "add", "origin", &bare.path().to_string_lossy()]);
    repo.git(&["push", "-u", "origin", "main"]);

    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);

    // Commit C1 on main and push it.
    repo.write("a.txt", "two\n");
    repo.run("git add -A");
    commit(&model, "pushed commit", cx).await;
    let pushed_tip = repo.rev_parse("main");
    repo.git(&["push", "origin", "main"]);

    // Create and switch to an untracked branch `topic` via the undoable write queue.
    let create = Job::local("Creating topic", |job| {
        job.repository().create_branch("topic", None)
    })
    .destructive(
        OpKind::BranchCreate,
        CaptureScope::new().with_branch("topic"),
    );
    run(&model, create, cx).await;

    let switch = Job::local("Switching to topic", |job| {
        job.repository()
            .checkout(&CheckoutTarget::Branch("topic".into()), CarryChanges::Carry)
    })
    .destructive(OpKind::Checkout, CaptureScope::new());
    run(&model, switch, cx).await;

    // Entries newest first: [Checkout, BranchCreate, Commit(pushed)].
    let entries = model.read_with(cx, |model, _| model.undo_history().to_vec());
    let pushed_entry = entries
        .iter()
        .find(|entry| entry.kind == OpKind::Commit)
        .expect("commit entry exists")
        .id;

    let outcome = model
        .update(cx, |model, cx| model.restore_to(pushed_entry, cx))
        .await
        .unwrap()
        .value;
    cx.run_until_parked();

    assert!(
        matches!(outcome, RestoreOutcome::Pushed),
        "restore_to past a pushed commit on main must return Pushed even while HEAD is on topic; got {outcome:?} and main is now {} (was {pushed_tip})",
        repo.rev_parse("main")
    );
}

/// On untracked `topic`, `pick_onto` a commit onto `release` (tracking
/// `origin/release`), push `release`, then `undo()`. Must return `UndoOutcome::Pushed`.
#[gpui::test]
async fn undo_pick_onto_pushed_branch_warns_about_pushed_commits(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let bare = TestRepo::new_bare();
    repo.git(&["remote", "add", "origin", &bare.path().to_string_lossy()]);
    repo.git(&["branch", "release"]);
    repo.git(&["push", "-u", "origin", "release"]);
    repo.git(&["checkout", "-b", "topic"]);
    repo.write("b.txt", "feature\n");
    repo.run("git add -A");
    repo.git(&["commit", "-m", "feature commit"]);
    let picked: lycoris_git::Oid = repo.rev_parse("HEAD").parse().unwrap();

    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);

    let job = Job::local("Cherry-picking onto release", move |job| {
        job.repository()
            .pick_onto(&[picked], "release".into(), false)
    })
    .destructive(
        OpKind::CherryPick,
        CaptureScope::new().with_branch("release"),
    );
    run(&model, job, cx).await;

    // Push the cherry-picked commit on `release`.
    let pushed_release = repo.rev_parse("release");
    repo.git(&["push", "origin", "release"]);

    let outcome = model.update(cx, RepositoryModel::undo).await.unwrap().value;
    cx.run_until_parked();

    assert!(
        matches!(outcome, UndoOutcome::Pushed { .. }),
        "undo of pick_onto onto pushed branch release must return Pushed; got {outcome:?} and release is now {} (was {pushed_release})",
        repo.rev_parse("release")
    );
}

/// `store_jump` only passes `reversals[0]`'s `head_before`/`head_after` to `keep_alive`,
/// omitting detached `HEAD` commits from steps 2..N so `git gc` can prune them and break undo
/// of the `Restore` jump.
#[gpui::test]
async fn store_jump_pins_intermediate_detached_heads_for_gc(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let first: lycoris_git::Oid = repo.rev_parse("HEAD").parse().unwrap();
    repo.git(&["checkout", "--detach", "HEAD"]);

    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);

    // Op 1 on detached HEAD: commit C2 (C1 -> C2).
    repo.write("a.txt", "two\n");
    repo.run("git add -A");
    commit(&model, "detached two", cx).await;
    let c2 = repo.rev_parse("HEAD");

    // Op 2: detach back to C1 (C2 -> C1), making C2 an unreferenced commit.
    let detach = Job::local("Detaching to C1", move |job| {
        job.repository()
            .checkout(&CheckoutTarget::Detached(first), CarryChanges::Carry)
    })
    .destructive(OpKind::Checkout, CaptureScope::new());
    run(&model, detach, cx).await;

    // Op 3 on detached HEAD: commit C3 (C1 -> C3), divergent from C2.
    repo.write("b.txt", "three\n");
    repo.run("git add -A");
    commit(&model, "detached three", cx).await;

    let entries = model.read_with(cx, |model, _| model.undo_history().to_vec());
    let oldest = entries.last().expect("oldest commit entry").id;

    let outcome = model
        .update(cx, |model, cx| model.restore_to(oldest, cx))
        .await
        .unwrap()
        .value;
    cx.run_until_parked();

    let RestoreOutcome::Restored { entry: jump_id, .. } = outcome else {
        panic!("expected Restored, got {outcome:?}");
    };
    assert_eq!(repo.rev_parse("HEAD"), first.to_string());

    // Check which OIDs are pinned under refs/lycoris/oplog/<jump_id>/
    let prefix = format!("refs/lycoris/oplog/{}/", jump_id.get());
    let pinned: Vec<String> = repo
        .git(&["for-each-ref", "--format=%(objectname)", &prefix])
        .lines()
        .map(str::to_owned)
        .collect();

    assert!(
        pinned.contains(&c2),
        "jump keep_alive refs under {prefix} must pin intermediate detached commit {c2}, but only pinned: {pinned:?}"
    );
}

/// `Downloads::start` calls `session.client_for(&request.repo.host)` instead of
/// `client_for_repo(&request.repo)`, sending the host default account's bearer token on a repo
/// bound to a second account.
#[gpui::test]
fn downloads_uses_bound_repo_account_not_host_default(cx: &mut TestAppContext) {
    const DEFAULT_TOKEN: &str = "ghp_FAKEdefaultaccounttoken";
    const BOUND_TOKEN: &str = "ghp_FAKEboundaccounttoken";

    let redirect = json!({
        "request": {
            "method": "GET",
            "url": "https://api.github.com/repos/octo/widgets/actions/artifacts/1/zip"
        },
        "response": {
            "status": 404,
            "headers": { "content-type": "application/json" },
            "body": { "message": "Not Found" }
        }
    });
    let transport = replay(Value::Array(vec![
        viewer_exchange(DEFAULT_TOKEN, "octocat"),
        viewer_exchange(BOUND_TOKEN, "hubot"),
        redirect,
    ]));
    let (_, session_entity) = session(
        cx,
        Arc::new(MemoryStore::new()),
        transport.clone(),
        Arc::new(FakeGh::default()),
    );
    for (token, login) in [(DEFAULT_TOKEN, "octocat"), (BOUND_TOKEN, "hubot")] {
        let task = session_entity.update(cx, |session, cx| {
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

    let (root, paths) = temp_paths();
    let data = Arc::new(DataDb::open(&paths).unwrap());
    let repo_id = data
        .add_repo(&root.path().join("widgets"), chrono::Utc::now())
        .unwrap();
    let repo = RemoteRepo {
        host: "github.com".to_owned(),
        owner: "octo".to_owned(),
        name: "widgets".to_owned(),
    };
    session_entity.update(cx, |session, cx| {
        session.set_repository_bindings(
            vec![RepositoryBinding {
                repo: repo_id,
                remote: Some(repo.clone()),
                account: AccountKey::new("github.com", "hubot"),
            }],
            cx,
        );
    });
    cx.run_until_parked();

    let context = GitHubContext {
        session: session_entity.clone(),
        cache: Arc::new(CacheDb::open(&paths).unwrap()),
        writes: cx.new(|_| GitHubWrites::new(session_entity.clone(), data)),
        activity: cx.new(|_| WindowActivity::new()),
        capabilities: cx.new(|_| Capabilities::new()),
    };
    let tasks = cx.new(|_| TaskCenter::new());
    let downloads = cx.new(|_| Downloads::new(context, tasks));
    let folder = tempfile::tempdir().unwrap();
    downloads.update(cx, |downloads, cx| {
        downloads.start(
            ArtifactRequest {
                repo,
                artifact_id: 1,
                name: "logs".to_owned(),
                size: 16,
                target: folder.path().join("logs.zip"),
            },
            cx,
        );
    });
    cx.run_until_parked();

    let requests = transport.requests();
    let artifact_req = requests
        .iter()
        .find(|req| req.url().path().ends_with("/actions/artifacts/1/zip"))
        .expect("artifact request was sent");
    let auth = artifact_req
        .headers()
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    assert_eq!(
        auth,
        format!("Bearer {BOUND_TOKEN}"),
        "Downloads::start must use hubot's bound token, not octocat's host-default token"
    );
}
