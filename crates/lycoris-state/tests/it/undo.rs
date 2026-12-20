//! Undo and redo through the repository model: a commit, a discard, a branch
//! delete and a rebase, each undone and redone; refusals after outside changes; operations
//! that stop (the held entry), across continues, a restart, a terminal and an abort; stage
//! actions (recorded after the job, folded within the window, forgotten once stale).

use gpui::{AppContext as _, Entity, TestAppContext};
use lycoris_git::{
    CaptureScope, CommitRequest, Discard, IntegrationOutcome, MergeRequest, Oid, OpKind,
    RebaseRequest, TodoItem, TodoList, UndoBlocked, Verb,
};
use lycoris_state::{Job, JobFailure, JobOutcome, RepositoryModel, STAGE_FOLD_WINDOW, UndoOutcome};
use lycoris_testkit::TestRepo;

use crate::support::RepoServices;

async fn run<T: Send + 'static, E: JobFailure>(
    model: &Entity<RepositoryModel>,
    job: Job<T, E>,
    cx: &mut TestAppContext,
) -> JobOutcome<T> {
    let outcome = model.update(cx, |model, cx| model.enqueue(job, cx));
    outcome.await.unwrap()
}

async fn undo(model: &Entity<RepositoryModel>, cx: &mut TestAppContext) -> UndoOutcome {
    let outcome = model.update(cx, RepositoryModel::undo);
    let outcome = outcome.await.unwrap().value;
    cx.run_until_parked();
    outcome
}

async fn redo(model: &Entity<RepositoryModel>, cx: &mut TestAppContext) -> UndoOutcome {
    let outcome = model.update(cx, RepositoryModel::redo);
    let outcome = outcome.await.unwrap().value;
    cx.run_until_parked();
    outcome
}

fn commit_job(message: &str) -> Job<lycoris_git::CommitOutcome> {
    let message = message.to_owned();
    Job::local("Committing", move |job| {
        job.repository().create_commit(&CommitRequest {
            message: message.clone(),
            ..CommitRequest::default()
        })
    })
    .destructive(OpKind::Commit, CaptureScope::new())
}

fn assert_undone(outcome: &UndoOutcome, expected: OpKind) {
    assert!(
        matches!(outcome, UndoOutcome::Undone { kind, .. } if *kind == expected),
        "{outcome:?}"
    );
}

fn can_redo(model: &Entity<RepositoryModel>, cx: &mut TestAppContext) -> bool {
    model.read_with(cx, |model, _| model.can_redo())
}

#[gpui::test]
async fn a_commit_is_undone_and_redone(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first\nwrite a.txt two\nadd a.txt");
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let first = repo.rev_parse("HEAD");

    let outcome = run(&model, commit_job("second"), cx).await;
    assert!(outcome.oplog.is_some(), "a commit is recorded for undo");
    let second = repo.rev_parse("HEAD");

    assert_undone(&undo(&model, cx).await, OpKind::Commit);
    assert_eq!(repo.rev_parse("HEAD"), first);
    assert_eq!(repo.read("a.txt"), b"two\n", "the committed change is kept");
    assert!(can_redo(&model, cx));

    assert_undone(&redo(&model, cx).await, OpKind::Commit);
    assert_eq!(repo.rev_parse("HEAD"), second);
    assert!(!can_redo(&model, cx));

    // The redone commit is an operation again: Ctrl+Z undoes it.
    assert_undone(&undo(&model, cx).await, OpKind::Commit);
    assert_eq!(repo.rev_parse("HEAD"), first);
    let head = model.read_with(cx, |model, _| model.snapshot().unwrap().head.clone());
    assert_eq!(head.oid().map(|oid| oid.to_string()), Some(first));
}

#[gpui::test]
async fn a_discard_is_undone_and_redone(cx: &mut TestAppContext) {
    let repo =
        TestRepo::script("write a.txt one\ncommit first\nwrite a.txt edited\nwrite new.txt new");
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);

    let what = Discard::All;
    let job = Job::local("Discarding changes", {
        let what = what.clone();
        move |job| job.repository().discard(&what)
    })
    .destructive(OpKind::Discard, CaptureScope::discard(&what));
    run(&model, job, cx).await;
    assert_eq!(repo.read("a.txt"), b"one\n");
    assert!(!repo.path().join("new.txt").exists());

    assert_undone(&undo(&model, cx).await, OpKind::Discard);
    assert_eq!(repo.read("a.txt"), b"edited\n");
    assert_eq!(repo.read("new.txt"), b"new\n");
    let changed = model.read_with(cx, |model, _| {
        model.snapshot().unwrap().status.entries.len()
    });
    assert_eq!(changed, 2, "the snapshot shows the restored changes");

    assert_undone(&redo(&model, cx).await, OpKind::Discard);
    assert_eq!(repo.read("a.txt"), b"one\n");
    assert!(!repo.path().join("new.txt").exists());
}

#[gpui::test]
async fn a_branch_delete_is_undone_and_redone(cx: &mut TestAppContext) {
    let repo = TestRepo::script(
        "write a.txt one
         commit first
         switch -c topic
         write b.txt topic
         commit topic work
         switch main",
    );
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let tip = repo.rev_parse("topic");

    let job = Job::local("Deleting topic", |job| {
        job.repository()
            .delete_branch("topic", lycoris_git::Unmerged::Delete)
    })
    .destructive(
        OpKind::BranchDelete,
        CaptureScope::new().with_branch("topic"),
    );
    run(&model, job, cx).await;
    assert!(
        !repo
            .git_output(&["rev-parse", "--verify", "topic"])
            .status
            .success()
    );

    assert_undone(&undo(&model, cx).await, OpKind::BranchDelete);
    assert_eq!(repo.rev_parse("topic"), tip);
    let branches = model.read_with(cx, |model, _| model.snapshot().unwrap().branches.clone());
    assert!(branches.iter().any(|branch| branch.name == "topic"));

    assert_undone(&redo(&model, cx).await, OpKind::BranchDelete);
    assert!(
        !repo
            .git_output(&["rev-parse", "--verify", "topic"])
            .status
            .success()
    );
}

#[gpui::test]
async fn a_rebase_is_undone_and_redone(cx: &mut TestAppContext) {
    let repo = TestRepo::script(
        "write a.txt one
         commit first
         switch -c topic
         write b.txt topic
         commit topic work
         switch main
         write c.txt main
         commit main work
         switch topic",
    );
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let before = repo.rev_parse("topic");
    let onto: Oid = repo.rev_parse("main").parse().unwrap();

    let job = Job::local("Rebasing topic", move |job| {
        job.repository().rebase(&RebaseRequest {
            onto,
            update_refs: false,
            autostash: false,
        })
    })
    .destructive(OpKind::Rebase, CaptureScope::new());
    run(&model, job, cx).await;
    let rebased = repo.rev_parse("topic");
    assert_ne!(rebased, before);
    assert_eq!(repo.rev_parse("topic~1"), onto.to_string());

    assert_undone(&undo(&model, cx).await, OpKind::Rebase);
    assert_eq!(repo.rev_parse("topic"), before);
    assert!(!repo.path().join("c.txt").exists());

    assert_undone(&redo(&model, cx).await, OpKind::Rebase);
    assert_eq!(repo.rev_parse("topic"), rebased);
    assert!(repo.path().join("c.txt").exists());
}

#[gpui::test]
async fn undo_after_an_outside_change_is_refused_with_the_reason(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first\nwrite a.txt two\nadd a.txt");
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    run(&model, commit_job("second"), cx).await;
    let second = repo.rev_parse("HEAD");

    // Another tool commits on top.
    repo.git(&["commit", "-q", "--allow-empty", "-m", "outside"]);
    let outside = repo.rev_parse("HEAD");
    let outcome = undo(&model, cx).await;

    assert!(
        matches!(outcome, UndoOutcome::Blocked(UndoBlocked::HeadMoved)),
        "{outcome:?}"
    );
    assert_eq!(repo.rev_parse("HEAD"), outside, "nothing changed");
    assert_ne!(outside, second);
    assert_eq!(
        fixture.notice_titles(cx),
        [UndoBlocked::HeadMoved.to_string()]
    );
    assert!(!can_redo(&model, cx));
}

#[gpui::test]
async fn undo_with_an_empty_history_does_nothing(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);

    assert!(matches!(undo(&model, cx).await, UndoOutcome::Nothing));
    assert!(matches!(redo(&model, cx).await, UndoOutcome::Nothing));
    assert_eq!(fixture.notice_titles(cx), Vec::<String>::new());
}

#[gpui::test]
async fn a_new_operation_after_an_undo_clears_redo(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first\nwrite a.txt two\nadd a.txt");
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let repo_id = model.read_with(cx, |model, _| model.id);
    run(&model, commit_job("second"), cx).await;
    undo(&model, cx).await;
    assert!(can_redo(&model, cx));

    run(&model, commit_job("another second"), cx).await;

    assert!(!can_redo(&model, cx));
    assert!(matches!(redo(&model, cx).await, UndoOutcome::Nothing));
    let kinds: Vec<String> = fixture
        .services
        .db
        .oplog(repo_id, 10)
        .unwrap()
        .into_iter()
        .map(|entry| entry.kind)
        .collect();
    assert_eq!(
        kinds,
        [OpKind::Commit.name()],
        "the stale undo entry is gone"
    );
}

#[gpui::test]
async fn clearing_the_history_leaves_nothing_to_undo(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first\nwrite a.txt two\nadd a.txt");
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let repo_id = model.read_with(cx, |model, _| model.id);
    run(&model, commit_job("second"), cx).await;

    let cleared = model.update(cx, RepositoryModel::clear_undo_history);
    cleared.await.unwrap();

    assert_eq!(fixture.services.db.oplog(repo_id, 10).unwrap().len(), 0);
    let kept = repo.git(&["for-each-ref", "--format=%(refname)", "refs/lycoris"]);
    assert_eq!(kept, "", "no oplog refs keep objects alive");
    assert!(matches!(undo(&model, cx).await, UndoOutcome::Nothing));
}

/// A destructive job that fails halfway keeps its entry, so what it did change can be undone;
/// one that fails before changing anything leaves no entry.
#[gpui::test]
async fn a_destructive_job_that_fails_halfway_can_still_be_undone(cx: &mut TestAppContext) {
    let repo = TestRepo::script(
        "write a.txt one
         commit first
         branch topic",
    );
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let repo_id = model.read_with(cx, |model, _| model.id);
    let tip = repo.rev_parse("topic");

    let scope = CaptureScope::new().with_branch("topic").with_branch("nope");
    let job = Job::local("Deleting topic and nope", |job| {
        job.repository()
            .delete_branch("topic", lycoris_git::Unmerged::Delete)?;
        job.repository()
            .delete_branch("nope", lycoris_git::Unmerged::Delete)
    })
    .destructive(OpKind::BranchDelete, scope);
    let outcome = model.update(cx, |model, cx| model.enqueue(job, cx));
    assert!(outcome.await.is_err());
    cx.run_until_parked();
    assert_eq!(fixture.services.db.oplog(repo_id, 10).unwrap().len(), 1);

    assert_undone(&undo(&model, cx).await, OpKind::BranchDelete);
    assert_eq!(repo.rev_parse("topic"), tip, "the half that ran is undone");

    let job = Job::local("Deleting nope", |job| {
        job.repository()
            .delete_branch("nope", lycoris_git::Unmerged::Delete)
    })
    .destructive(
        OpKind::BranchDelete,
        CaptureScope::new().with_branch("nope"),
    );
    let outcome = model.update(cx, |model, cx| model.enqueue(job, cx));
    assert!(outcome.await.is_err());
    cx.run_until_parked();
    let kinds: Vec<String> = fixture
        .services
        .db
        .oplog(repo_id, 10)
        .unwrap()
        .into_iter()
        .map(|entry| entry.kind)
        .collect();
    assert_eq!(
        kinds,
        [OpKind::Undo.name()],
        "a failure that changed nothing leaves no entry"
    );
}

/// `main` with three commits that each rewrite `f.txt`; swapping the last two makes an
/// interactive rebase stop on a conflict at each of them.
const THREE_EDITS: &str = "write f.txt base
     write g.txt kept
     commit base
     write f.txt first
     commit first
     write f.txt second
     commit second";

/// The history edit of `main` that swaps its last two commits, as a job that records
/// `OpKind::HistoryEdit` (the way the app runs it).
fn swap_last_two(
    repo: &TestRepo,
    scratch: &std::path::Path,
) -> Job<IntegrationOutcome, lycoris_git::PlanError> {
    let base: Oid = repo.rev_parse("HEAD~2").parse().unwrap();
    let head: Oid = repo.rev_parse("HEAD").parse().unwrap();
    let first: Oid = repo.rev_parse("HEAD~1").parse().unwrap();
    let pick = |commit| TodoItem {
        verb: Verb::Pick,
        commit,
        summary: "".into(),
    };
    let plan = TodoList {
        base: Some(base),
        head,
        items: vec![pick(head), pick(first)],
    };
    let scratch = scratch.to_owned();
    Job::local("Editing history", move |job| {
        job.repository().edit_history(&plan, &scratch)
    })
    .destructive(OpKind::HistoryEdit, CaptureScope::new())
}

/// Continue, as the banner runs it while the operation's entry is held: no entry of its own.
fn continue_job() -> Job<IntegrationOutcome> {
    Job::local("Continuing", |job| job.repository().continue_operation())
}

fn holds_entry(model: &Entity<RepositoryModel>, cx: &mut TestAppContext) -> bool {
    model.read_with(cx, |model, _| model.holds_operation_entry())
}

/// Resolves the conflict in `f.txt` with `content` and marks it resolved.
fn resolve(repo: &TestRepo, content: &str) {
    repo.write("f.txt", format!("{content}\n"));
    repo.git(&["add", "f.txt"]);
}

#[gpui::test]
async fn an_interactive_rebase_stopped_twice_is_undone_whole_with_one_undo(
    cx: &mut TestAppContext,
) {
    let repo = TestRepo::script(THREE_EDITS);
    let scratch = tempfile::tempdir().unwrap();
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let original = repo.rev_parse("main");

    let outcome = run(&model, swap_last_two(&repo, scratch.path()), cx).await;
    assert!(matches!(outcome.value, IntegrationOutcome::Stopped { .. }));
    assert!(outcome.oplog.is_none(), "no undo while the edit is stopped");
    assert!(holds_entry(&model, cx));
    assert!(
        matches!(
            undo(&model, cx).await,
            UndoOutcome::Blocked(UndoBlocked::OperationInProgress)
        ),
        "Ctrl+Z during the edit says why it can't"
    );
    assert_eq!(
        repo.rev_parse("main"),
        original,
        "the refused undo changed nothing"
    );

    // A job recorded while the edit is stopped does not hide the edit from Ctrl+Z later.
    repo.write("g.txt", "scratch\n");
    let discard = Job::local("Discarding", |job| {
        job.repository()
            .discard(&Discard::Paths(vec!["g.txt".into()]))
    })
    .destructive(
        OpKind::Discard,
        CaptureScope::discard(&Discard::Paths(vec!["g.txt".into()])),
    );
    run(&model, discard, cx).await;
    assert_eq!(repo.read("g.txt"), b"kept\n");

    resolve(&repo, "second");
    let outcome = run(&model, continue_job(), cx).await;
    assert!(
        matches!(outcome.value, IntegrationOutcome::Stopped { .. }),
        "stops again at the next commit"
    );
    assert!(holds_entry(&model, cx));

    resolve(&repo, "first then second");
    let outcome = run(&model, continue_job(), cx).await;
    assert!(
        matches!(outcome.value, IntegrationOutcome::Done { .. }),
        "{:?}",
        outcome.value
    );
    assert!(
        outcome.oplog.is_some(),
        "the continue that finished offers Undo"
    );
    assert!(!holds_entry(&model, cx));
    let edited = repo.rev_parse("main");
    assert_ne!(edited, original);

    assert_undone(&undo(&model, cx).await, OpKind::HistoryEdit);
    assert_eq!(
        repo.rev_parse("main"),
        original,
        "one undo restores the branch"
    );
    assert_eq!(repo.git(&["symbolic-ref", "HEAD"]), "refs/heads/main\n");
    assert_eq!(repo.git(&["status", "--porcelain"]), "");
    assert_eq!(repo.read("f.txt"), b"second\n");

    assert_undone(&redo(&model, cx).await, OpKind::HistoryEdit);
    assert_eq!(repo.rev_parse("main"), edited);
}

#[gpui::test]
async fn the_held_entry_survives_a_restart_mid_operation(cx: &mut TestAppContext) {
    let repo = TestRepo::script(THREE_EDITS);
    let scratch = tempfile::tempdir().unwrap();
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let original = repo.rev_parse("main");
    run(&model, swap_last_two(&repo, scratch.path()), cx).await;
    assert!(holds_entry(&model, cx));

    // A new session: a fresh model of the same repository over the same database.
    let id = model.read_with(cx, |model, _| model.id);
    let services = fixture.services.clone();
    let path = repo.path().to_owned();
    let restarted = cx.new(|_| RepositoryModel::new(id, path, services));
    restarted.update(cx, RepositoryModel::load);
    cx.run_until_parked();
    assert!(
        holds_entry(&restarted, cx),
        "the entry is found again once the repository opens"
    );

    resolve(&repo, "second");
    run(&restarted, continue_job(), cx).await;
    resolve(&repo, "first then second");
    run(&restarted, continue_job(), cx).await;
    assert_undone(&undo(&restarted, cx).await, OpKind::HistoryEdit);
    assert_eq!(repo.rev_parse("main"), original);
}

#[gpui::test]
async fn an_operation_finished_in_a_terminal_completes_its_entry_before_the_next_job(
    cx: &mut TestAppContext,
) {
    let repo = TestRepo::script(THREE_EDITS);
    let scratch = tempfile::tempdir().unwrap();
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let original = repo.rev_parse("main");
    run(&model, swap_last_two(&repo, scratch.path()), cx).await;

    let continue_in_terminal = |repo: &TestRepo| {
        let output = repo.git_output(&["-c", "core.editor=true", "rebase", "--continue"]);
        String::from_utf8_lossy(&output.stderr).into_owned()
    };
    resolve(&repo, "second");
    continue_in_terminal(&repo);
    resolve(&repo, "first then second");
    continue_in_terminal(&repo);
    assert_eq!(repo.git(&["symbolic-ref", "HEAD"]), "refs/heads/main\n");

    assert_undone(&undo(&model, cx).await, OpKind::HistoryEdit);
    assert_eq!(repo.rev_parse("main"), original);
}

#[gpui::test]
async fn an_aborted_merge_leaves_nothing_to_undo(cx: &mut TestAppContext) {
    let repo = TestRepo::script(
        "write f.txt base
         commit base
         switch -c topic
         write f.txt topic
         commit topic
         switch main
         write f.txt main
         commit main",
    );
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let job = Job::local("Merging topic", |job| {
        job.repository().merge(&MergeRequest {
            theirs: "topic".into(),
            no_ff: false,
            squash: false,
        })
    })
    .destructive(OpKind::Merge, CaptureScope::new());
    let outcome = run(&model, job, cx).await;
    assert!(matches!(outcome.value, IntegrationOutcome::Stopped { .. }));
    assert!(holds_entry(&model, cx));

    run(
        &model,
        Job::local("Aborting", |job| job.repository().abort_operation()),
        cx,
    )
    .await;
    assert!(!holds_entry(&model, cx));
    assert!(matches!(undo(&model, cx).await, UndoOutcome::Nothing));
    assert!(
        repo.git(&["for-each-ref", "refs/lycoris/oplog"]).is_empty(),
        "the entry and its refs are gone"
    );
}

#[gpui::test]
fn an_unfinished_entry_of_another_operation_is_not_taken_for_the_held_one(cx: &mut TestAppContext) {
    let repo = TestRepo::script(
        "write f.txt base
         commit base
         switch -c topic
         write f.txt topic
         commit topic
         switch main",
    );
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let id = model.read_with(cx, |model, _| model.id);
    // An entry a crash left unfinished, recorded on an older commit.
    let engine = model.read_with(cx, |model, _| model.repository().cloned().unwrap());
    let stale = engine.capture(OpKind::Merge, &CaptureScope::new()).unwrap();
    fixture
        .services
        .db
        .record_op(&lycoris_store::NewOplogEntry {
            repo: id,
            kind: OpKind::Merge.name(),
            recorded_at: chrono::Utc::now(),
            record: &stale.encode(),
        })
        .unwrap();
    // Since then: a new commit, and a merge started in a terminal that stopped.
    repo.run("write f.txt main\ncommit main\ngit! merge topic");

    let services = fixture.services.clone();
    let path = repo.path().to_owned();
    let restarted = cx.new(|_| RepositoryModel::new(id, path, services));
    restarted.update(cx, RepositoryModel::load);
    cx.run_until_parked();
    assert!(
        !holds_entry(&restarted, cx),
        "the stale entry did not start this merge"
    );
}

/// An undo that fails part-way keeps what it already changed
/// undoable. Here restoring `b/c.txt` fails (its folder is read-only) after `a.txt` was
/// restored; the next Ctrl+Z puts `a.txt` back, and once the folder is writable again the
/// discard is undone whole.
#[gpui::test]
async fn an_undo_that_fails_part_way_can_itself_be_undone(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt as _;

    let repo = TestRepo::script(
        "write a.txt one\nwrite b/c.txt one\ncommit first\nwrite a.txt edited\nwrite b/c.txt edited",
    );
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let job = Job::local("Discarding changes", |job| {
        job.repository().discard(&Discard::All)
    })
    .destructive(OpKind::Discard, CaptureScope::discard(&Discard::All));
    run(&model, job, cx).await;
    assert_eq!(repo.read("a.txt"), b"one\n");

    let folder = repo.path().join("b");
    let mode = |bits| std::fs::Permissions::from_mode(bits);
    std::fs::set_permissions(&folder, mode(0o555)).unwrap();
    let failed = model.update(cx, RepositoryModel::undo).await;
    cx.run_until_parked();
    std::fs::set_permissions(&folder, mode(0o755)).unwrap();
    assert!(failed.is_err(), "restoring into a read-only folder fails");
    assert_eq!(
        repo.read("a.txt"),
        b"edited\n",
        "a.txt was restored before the failure"
    );

    let back = undo(&model, cx).await;
    assert!(matches!(back, UndoOutcome::Undone { .. }), "{back:?}");
    assert_eq!(
        repo.read("a.txt"),
        b"one\n",
        "the partial undo was put back"
    );
    assert_undone(&undo(&model, cx).await, OpKind::Discard);
    assert_eq!(repo.read("a.txt"), b"edited\n");
    assert_eq!(repo.read("b/c.txt"), b"edited\n");
}

/// Undoing a commit the upstream already has changes nothing and answers `Pushed` (the app
/// asks first); `undo_pushed` then undoes it locally. A commit that was not pushed undoes
/// directly.
#[gpui::test]
async fn undoing_a_pushed_commit_asks_first(cx: &mut TestAppContext) {
    let origin = TestRepo::new_bare();
    let repo = TestRepo::clone_of(&origin);
    repo.write("a.txt", "one\n");
    repo.run("git add -A\ngit commit -qm first\ngit push -q -u origin HEAD");
    repo.write("a.txt", "two\n");
    repo.run("git add -A");
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let first = repo.rev_parse("HEAD");

    run(&model, commit_job("second"), cx).await;
    let second = repo.rev_parse("HEAD");
    repo.run("git push -q origin HEAD");

    let outcome = undo(&model, cx).await;
    assert!(
        matches!(
            outcome,
            UndoOutcome::Pushed {
                kind: OpKind::Commit
            }
        ),
        "{outcome:?}"
    );
    assert_eq!(
        repo.rev_parse("HEAD"),
        second,
        "nothing changed before the answer"
    );

    let outcome = model.update(cx, RepositoryModel::undo_pushed);
    assert_undone(&outcome.await.unwrap().value, OpKind::Commit);
    cx.run_until_parked();
    assert_eq!(repo.rev_parse("HEAD"), first);

    // Redone, it is the same pushed commit again; a new local commit is not pushed.
    assert_undone(&redo(&model, cx).await, OpKind::Commit);
    repo.write("a.txt", "three\n");
    repo.run("git add -A");
    run(&model, commit_job("third"), cx).await;
    assert_undone(&undo(&model, cx).await, OpKind::Commit);
    assert_eq!(repo.rev_parse("HEAD"), second);
}

// Stage actions (`Job::staging`, `OpKind::Stage`).

/// A stage action on `path`, made now by the executor's clock.
fn stage_job(path: &'static str, cx: &mut TestAppContext) -> Job {
    Job::local("Staging", move |job| job.repository().stage(&[path.into()]))
        .staging(cx.executor().now())
}

/// An unstage action on `path`, made now by the executor's clock.
fn unstage_job(path: &'static str, cx: &mut TestAppContext) -> Job {
    Job::local("Unstaging", move |job| {
        job.repository().unstage(&[path.into()])
    })
    .staging(cx.executor().now())
}

/// The keep-alive refs in `repo`, one name per line.
fn oplog_refs(repo: &TestRepo) -> String {
    repo.git(&["for-each-ref", "--format=%(refname)", "refs/lycoris/oplog"])
}

fn ls_files(repo: &TestRepo) -> String {
    repo.git(&["ls-files", "-s"])
}

fn history(model: &Entity<RepositoryModel>, cx: &mut TestAppContext) -> Vec<OpKind> {
    model.read_with(cx, |model, _| {
        model
            .undo_history()
            .iter()
            .map(|entry| entry.kind)
            .collect()
    })
}

#[gpui::test]
async fn a_stage_is_recorded_after_the_job_and_takes_refs_only_for_an_unstage(
    cx: &mut TestAppContext,
) {
    let repo = TestRepo::script("write a.txt one\ncommit first\nwrite a.txt two");
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let clean = ls_files(&repo);

    // A plain stage: an entry, and not one ref written for it.
    let staged = run(&model, stage_job("a.txt", cx), cx).await;
    assert!(staged.oplog.is_some(), "the stage has an entry");
    assert_eq!(history(&model, cx), [OpKind::Stage]);
    assert_eq!(oplog_refs(&repo), "", "a plain stage needs no refs");
    let index = ls_files(&repo);
    assert_ne!(index, clean);

    // A stage that changes nothing leaves the log alone.
    cx.executor().advance_clock(STAGE_FOLD_WINDOW * 2);
    let again = run(&model, stage_job("a.txt", cx), cx).await;
    assert_eq!(again.oplog, None);
    assert_eq!(history(&model, cx), [OpKind::Stage]);

    // The unstage replaces content only the index held: its entry keeps it alive.
    cx.executor().advance_clock(STAGE_FOLD_WINDOW * 2);
    let unstaged = run(&model, unstage_job("a.txt", cx), cx).await;
    let entry = unstaged.oplog.expect("the unstage has an entry");
    assert_eq!(history(&model, cx), [OpKind::Stage, OpKind::Stage]);
    assert!(
        oplog_refs(&repo).contains(&format!("refs/lycoris/oplog/{}/", entry.get())),
        "{}",
        oplog_refs(&repo)
    );
    assert_eq!(ls_files(&repo), clean);

    // Each is one undo, and each undo one redo; the working tree is never written.
    repo.write("a.txt", "three\n");
    assert_undone(&undo(&model, cx).await, OpKind::Stage);
    assert_eq!(ls_files(&repo), index, "the unstage is taken back");
    assert_undone(&undo(&model, cx).await, OpKind::Stage);
    assert_eq!(ls_files(&repo), clean, "the stage is taken back");
    assert_undone(&redo(&model, cx).await, OpKind::Stage);
    assert_eq!(ls_files(&repo), index);
    assert_undone(&redo(&model, cx).await, OpKind::Stage);
    assert_eq!(ls_files(&repo), clean);
    assert_eq!(repo.read("a.txt"), b"three\n");
}

#[gpui::test]
async fn stage_actions_fold_only_within_the_window_on_the_same_paths(cx: &mut TestAppContext) {
    let repo = TestRepo::script(
        "write a.txt one\nwrite b.txt one\ncommit first\nwrite a.txt two\nwrite b.txt two",
    );
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let clean = ls_files(&repo);

    // Two actions on one path inside the window: the first entry, now ending where the
    // second ended.
    let first = run(&model, stage_job("a.txt", cx), cx).await.oplog;
    repo.write("a.txt", "three\n");
    cx.executor().advance_clock(STAGE_FOLD_WINDOW);
    let second = run(&model, stage_job("a.txt", cx), cx).await.oplog;
    assert!(first.is_some());
    assert_eq!(second, first, "folded into the first entry");
    assert_eq!(history(&model, cx), [OpKind::Stage]);
    assert_eq!(repo.git(&["show", ":a.txt"]), "three\n");

    // Another path inside the window is an entry of its own.
    let other = run(&model, stage_job("b.txt", cx), cx).await.oplog;
    assert_ne!(other, first);
    assert_eq!(history(&model, cx), [OpKind::Stage, OpKind::Stage]);

    // The same path a moment past the window is one too.
    repo.write("b.txt", "three\n");
    cx.executor()
        .advance_clock(STAGE_FOLD_WINDOW + std::time::Duration::from_millis(1));
    let late = run(&model, stage_job("b.txt", cx), cx).await.oplog;
    assert_ne!(late, other);
    assert_eq!(
        history(&model, cx),
        [OpKind::Stage, OpKind::Stage, OpKind::Stage]
    );

    // A fold that ends where it began drops its entry: nothing of it is left to undo.
    cx.executor().advance_clock(STAGE_FOLD_WINDOW * 2);
    let staged = ls_files(&repo);
    run(&model, unstage_job("a.txt", cx), cx).await;
    let back = run(&model, stage_job("a.txt", cx), cx).await;
    assert_eq!(back.oplog, None);
    assert_eq!(ls_files(&repo), staged);
    assert_eq!(
        history(&model, cx),
        [OpKind::Stage, OpKind::Stage, OpKind::Stage]
    );

    // Three presses take the three entries back, the folded one whole.
    assert_undone(&undo(&model, cx).await, OpKind::Stage);
    assert_eq!(repo.git(&["show", ":b.txt"]), "two\n");
    assert_undone(&undo(&model, cx).await, OpKind::Stage);
    assert_undone(&undo(&model, cx).await, OpKind::Stage);
    assert_eq!(ls_files(&repo), clean);
    assert!(matches!(undo(&model, cx).await, UndoOutcome::Nothing));
}

#[gpui::test]
async fn a_stage_staged_differently_outside_refuses_once_and_is_then_forgotten(
    cx: &mut TestAppContext,
) {
    let repo = TestRepo::script(
        "write a.txt one\nwrite b.txt one\ncommit first\nwrite a.txt two\nwrite b.txt two\n\
         add b.txt",
    );
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let first = repo.rev_parse("HEAD");
    run(&model, commit_job("second"), cx).await;
    run(&model, stage_job("a.txt", cx), cx).await;

    // Unstaged in a terminal: the entry no longer describes the index.
    repo.git(&["restore", "--staged", "a.txt"]);
    let outside = ls_files(&repo);
    let outcome = undo(&model, cx).await;
    assert!(
        matches!(
            &outcome,
            UndoOutcome::Blocked(UndoBlocked::StagedSince { paths }) if *paths == ["a.txt"]
        ),
        "{outcome:?}"
    );
    assert_eq!(ls_files(&repo), outside, "nothing was written");
    assert_eq!(
        history(&model, cx),
        [OpKind::Commit],
        "the entry is forgotten"
    );

    // So the next press reaches the commit before it.
    assert_undone(&undo(&model, cx).await, OpKind::Commit);
    assert_eq!(repo.rev_parse("HEAD"), first);
}
