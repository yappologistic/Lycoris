//! The undo history and "Restore to before this": a jump back across several
//! operations is one entry that `Ctrl+Z` takes back whole; a refusal on the way changes
//! nothing; a pushed span asks first; the history is kept in memory.

use gpui::{AppContext as _, Entity, TestAppContext};
use lycoris_git::{CaptureScope, CommitRequest, Discard, OpKind, UndoBlocked};
use lycoris_state::{
    Job, JobFailure, JobOutcome, RepositoryModel, RestoreOutcome, UndoHistoryEntry, UndoOutcome,
};
use lycoris_store::OplogId;
use lycoris_testkit::TestRepo;

use crate::support::RepoServices;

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

async fn create_branch(model: &Entity<RepositoryModel>, cx: &mut TestAppContext) {
    let job = Job::local("Creating topic", |job| {
        job.repository().create_branch("topic", None)
    })
    .destructive(
        OpKind::BranchCreate,
        CaptureScope::new().with_branch("topic"),
    );
    run(model, job, cx).await;
}

async fn restore(
    model: &Entity<RepositoryModel>,
    entry: OplogId,
    cx: &mut TestAppContext,
) -> RestoreOutcome {
    let outcome = model.update(cx, |model, cx| model.restore_to(entry, cx));
    let outcome = outcome.await.unwrap().value;
    cx.run_until_parked();
    outcome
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

fn history(model: &Entity<RepositoryModel>, cx: &mut TestAppContext) -> Vec<UndoHistoryEntry> {
    model.read_with(cx, |model, _| model.undo_history().to_vec())
}

fn kinds(model: &Entity<RepositoryModel>, cx: &mut TestAppContext) -> Vec<OpKind> {
    history(model, cx).iter().map(|entry| entry.kind).collect()
}

/// `HEAD` and every ref the user has (the keep-alive refs of the log aside).
fn refs(repo: &TestRepo) -> String {
    let head = repo.git(&["rev-parse", "--symbolic-full-name", "HEAD"]);
    let refs: Vec<String> = repo
        .git(&["for-each-ref", "--format=%(refname) %(objectname)"])
        .lines()
        .filter(|line| !line.starts_with("refs/lycoris/"))
        .map(str::to_owned)
        .collect();
    format!("{head}\n{}", refs.join("\n"))
}

/// Everything a restore may change: refs, index, working tree.
fn state(repo: &TestRepo) -> String {
    format!(
        "{}\n{}\n{}\n{}",
        refs(repo),
        repo.git(&["ls-files", "-s"]),
        repo.git(&["status", "--porcelain"]),
        repo.git(&["diff"]),
    )
}

/// Five operations of four kinds; returns the ref state before each, oldest first.
async fn five_operations(
    repo: &TestRepo,
    model: &Entity<RepositoryModel>,
    cx: &mut TestAppContext,
) -> Vec<String> {
    let mut before = Vec::new();

    before.push(refs(repo));
    commit(model, "second", cx).await;

    before.push(refs(repo));
    create_branch(model, cx).await;

    before.push(refs(repo));
    repo.write("a.txt", "three\n");
    repo.run("git add -A");
    commit(model, "third", cx).await;

    before.push(refs(repo));
    repo.write("a.txt", "edited\n");
    repo.write("new.txt", "new\n");
    let what = Discard::All;
    let job = Job::local("Discarding changes", {
        let what = what.clone();
        move |job| job.repository().discard(&what)
    })
    .destructive(OpKind::Discard, CaptureScope::discard(&what));
    run(model, job, cx).await;

    before.push(refs(repo));
    let job = Job::local("Deleting topic", |job| {
        job.repository()
            .delete_branch("topic", lycoris_git::Unmerged::Delete)
    })
    .destructive(
        OpKind::BranchDelete,
        CaptureScope::new().with_branch("topic"),
    );
    run(model, job, cx).await;
    before
}

#[gpui::test]
async fn restoring_across_four_entries_is_one_jump_that_undo_takes_back(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first\nwrite a.txt two\nadd a.txt");
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let before = five_operations(&repo, &model, cx).await;
    assert_eq!(
        kinds(&model, cx),
        [
            OpKind::BranchDelete,
            OpKind::Discard,
            OpKind::Commit,
            OpKind::BranchCreate,
            OpKind::Commit
        ]
    );
    let end = state(&repo);

    // "Restore to before this" on the fourth entry from the top: creating the branch.
    let target = history(&model, cx)[3].id;
    let outcome = restore(&model, target, cx).await;
    assert!(
        matches!(outcome, RestoreOutcome::Restored { steps: 4, .. }),
        "{outcome:?}"
    );
    assert_eq!(refs(&repo), before[1], "every ref is as before the fourth");
    // The discarded edits are back, and the third commit's change is staged again.
    assert_eq!(repo.read("a.txt"), b"edited\n");
    assert_eq!(repo.read("new.txt"), b"new\n");
    assert_eq!(repo.git(&["show", ":a.txt"]).trim_end(), "three");
    let entries = history(&model, cx);
    assert_eq!(
        entries.iter().map(|entry| entry.kind).collect::<Vec<_>>(),
        [OpKind::Restore, OpKind::Commit],
        "the four entries became one"
    );
    assert_eq!(entries[0].steps, 4);
    let restored = state(&repo);

    // Ctrl+Z takes the whole jump back; redo jumps again; and that is an operation too.
    let outcome = undo(&model, cx).await;
    assert!(
        matches!(
            outcome,
            UndoOutcome::Undone {
                kind: OpKind::Restore,
                ..
            }
        ),
        "{outcome:?}"
    );
    assert_eq!(state(&repo), end, "exactly the state before the restore");
    assert_eq!(kinds(&model, cx), [OpKind::Commit]);

    let outcome = redo(&model, cx).await;
    assert!(matches!(outcome, UndoOutcome::Undone { .. }), "{outcome:?}");
    assert_eq!(state(&repo), restored);
    let entries = history(&model, cx);
    assert_eq!(entries[0].kind, OpKind::Undo);
    assert_eq!(entries[0].redid, Some(OpKind::Restore));

    let outcome = undo(&model, cx).await;
    assert!(matches!(outcome, UndoOutcome::Undone { .. }), "{outcome:?}");
    assert_eq!(state(&repo), end);
}

#[gpui::test]
async fn a_jump_is_still_undoable_after_a_restart(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first\nwrite a.txt two\nadd a.txt");
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    five_operations(&repo, &model, cx).await;
    let end = state(&repo);
    let target = history(&model, cx)[2].id;
    let outcome = restore(&model, target, cx).await;
    assert!(
        matches!(outcome, RestoreOutcome::Restored { steps: 3, .. }),
        "{outcome:?}"
    );

    // A new session: a fresh model of the same repository over the same database.
    let id = model.read_with(cx, |model, _| model.id);
    let services = fixture.services.clone();
    let path = repo.path().to_owned();
    let restarted = cx.new(|_| RepositoryModel::new(id, path, services));
    restarted.update(cx, RepositoryModel::load);
    cx.run_until_parked();
    assert_eq!(
        kinds(&restarted, cx),
        [OpKind::Restore, OpKind::BranchCreate, OpKind::Commit],
        "the history is read when the repository opens"
    );

    let outcome = undo(&restarted, cx).await;
    assert!(matches!(outcome, UndoOutcome::Undone { .. }), "{outcome:?}");
    assert_eq!(state(&repo), end);
}

#[gpui::test]
async fn an_entry_that_refuses_stops_the_restore_and_changes_nothing(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first\nwrite a.txt two\nadd a.txt");
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let first = repo.rev_parse("HEAD");
    commit(&model, "second", cx).await;
    create_branch(&model, cx).await;
    repo.write("a.txt", "three\n");
    repo.run("git add -A");
    commit(&model, "third", cx).await;
    // Another tool moves the branch the middle entry created: that entry cannot be undone.
    repo.git(&["branch", "-f", "topic", &first]);
    let before = state(&repo);
    let entries = history(&model, cx);

    let outcome = restore(&model, entries[2].id, cx).await;

    let RestoreOutcome::Blocked {
        entry,
        kind,
        reason,
    } = outcome
    else {
        panic!("{outcome:?}");
    };
    assert_eq!(entry, entries[1].id, "the entry that refused is named");
    assert_eq!(kind, OpKind::BranchCreate);
    assert!(matches!(reason, UndoBlocked::RefMoved { .. }), "{reason:?}");
    assert_eq!(state(&repo), before, "the step already taken was put back");
    assert_eq!(history(&model, cx), entries, "the history is as it was");
    assert!(!model.read_with(cx, |model, _| model.can_redo()));

    // Each entry is still undoable by itself.
    let outcome = undo(&model, cx).await;
    assert!(
        matches!(
            outcome,
            UndoOutcome::Undone {
                kind: OpKind::Commit,
                ..
            }
        ),
        "{outcome:?}"
    );
}

#[gpui::test]
async fn a_restore_that_drops_pushed_commits_asks_first(cx: &mut TestAppContext) {
    let origin = TestRepo::new_bare();
    let repo = TestRepo::clone_of(&origin);
    repo.write("a.txt", "one\n");
    repo.run("git add -A\ngit commit -qm first\ngit push -q -u origin HEAD");
    repo.write("a.txt", "two\n");
    repo.run("git add -A");
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let first = repo.rev_parse("HEAD");
    commit(&model, "second", cx).await;
    repo.run("git push -q origin HEAD");
    repo.write("a.txt", "three\n");
    repo.run("git add -A");
    commit(&model, "third", cx).await;
    let before = state(&repo);
    // The marks cost git calls: the jobs left them out, and a want reads them once.
    let marks = |cx: &mut TestAppContext| {
        history(&model, cx)
            .iter()
            .map(|entry| entry.pushed)
            .collect::<Vec<_>>()
    };
    assert_eq!(marks(cx), [false, false], "no job paid for the marks");
    let reads = model.read_with(cx, |model, _| model.undo_history_reads());
    model.update(cx, |model, cx| model.want_undo_marks(true, cx));
    cx.run_until_parked();
    assert_eq!(
        model.read_with(cx, |model, _| model.undo_history_reads()),
        reads + 1
    );
    let entries = history(&model, cx);
    assert_eq!(
        marks(cx),
        [false, true],
        "the history marks the pushed commit"
    );
    model.update(cx, |model, cx| {
        model.want_undo_marks(false, cx);
        model.want_undo_marks(true, cx);
    });
    cx.run_until_parked();
    assert_eq!(
        model.read_with(cx, |model, _| model.undo_history_reads()),
        reads + 1,
        "marks still current: no second read"
    );

    let outcome = restore(&model, entries[1].id, cx).await;
    assert!(matches!(outcome, RestoreOutcome::Pushed), "{outcome:?}");
    assert_eq!(state(&repo), before, "nothing changed before the answer");
    assert_eq!(history(&model, cx), entries);

    let outcome = model.update(cx, |model, cx| model.restore_to_pushed(entries[1].id, cx));
    let outcome = outcome.await.unwrap().value;
    cx.run_until_parked();
    assert!(
        matches!(outcome, RestoreOutcome::Restored { steps: 2, .. }),
        "{outcome:?}"
    );
    assert_eq!(repo.rev_parse("HEAD"), first);
}

#[gpui::test]
async fn the_history_is_read_when_the_log_changes_never_when_shown(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first\nwrite a.txt two\nadd a.txt");
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let reads =
        |cx: &mut TestAppContext| model.read_with(cx, |model, _| model.undo_history_reads());
    assert_eq!(reads(cx), 1, "once when the repository opens");
    assert_eq!(history(&model, cx), []);

    let first = repo.rev_parse("HEAD");
    commit(&model, "second", cx).await;
    assert_eq!(reads(cx), 2, "once for the job that added an entry");
    for _ in 0..50 {
        assert_eq!(history(&model, cx).len(), 1);
    }
    assert_eq!(reads(cx), 2, "showing the history reads nothing");

    let entry = &history(&model, cx)[0];
    assert_eq!(entry.kind, OpKind::Commit);
    assert_eq!(entry.branch.as_deref(), Some("main"));
    assert_eq!(entry.head_before.map(|oid| oid.to_string()), Some(first));
    assert_eq!(
        entry.head_after.map(|oid| oid.to_string()),
        Some(repo.rev_parse("HEAD"))
    );
    assert!(!entry.pushed);

    // A job that changes nothing in the log reads nothing either.
    let job = Job::local("Reading", |job| job.repository().head());
    run(&model, job, cx).await;
    assert_eq!(reads(cx), 2);

    // An entry that is gone is not restored to.
    let gone = entry.id;
    undo(&model, cx).await;
    assert_eq!(history(&model, cx), []);
    let outcome = restore(&model, gone, cx).await;
    assert!(matches!(outcome, RestoreOutcome::Gone), "{outcome:?}");
}

/// When the jump cannot be stored (here its keep-alive refs cannot be written),
/// the steps already taken are put back, so the entries still listed match the repository
/// and `Ctrl+Z` keeps working.
#[gpui::test]
async fn a_restore_whose_jump_cannot_be_stored_puts_every_step_back(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first\nwrite a.txt two\nadd a.txt");
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    commit(&model, "second", cx).await;
    repo.write("a.txt", "three\n");
    repo.run("git add -A");
    commit(&model, "third", cx).await;
    let before = state(&repo);
    let entries = history(&model, cx);
    // A plain ref at `refs/lycoris/oplog/<id>` for the next few ids: the jump's refs under
    // `<id>/` then clash with it and cannot be written.
    let last = entries.iter().map(|entry| entry.id.get()).max().unwrap();
    for id in last + 1..=last + 4 {
        repo.git(&["update-ref", &format!("refs/lycoris/oplog/{id}"), "HEAD"]);
    }

    let outcome = model.update(cx, |model, cx| model.restore_to(entries[1].id, cx));
    let outcome = outcome.await;
    cx.run_until_parked();
    assert!(outcome.is_err(), "storing the jump failed");
    assert_eq!(state(&repo), before, "every step was put back");
    assert_eq!(history(&model, cx), entries, "the entries are as they were");

    for id in last + 1..=last + 4 {
        repo.git(&["update-ref", "-d", &format!("refs/lycoris/oplog/{id}")]);
    }
    let outcome = undo(&model, cx).await;
    assert!(
        matches!(
            outcome,
            UndoOutcome::Undone {
                kind: OpKind::Commit,
                ..
            }
        ),
        "{outcome:?}"
    );
}

/// `Ctrl+Z` on a jump asks first too. The amend of a pushed commit and a commit
/// on it are restored away (nothing pushed is dropped: the branch goes back to the pushed
/// commit); taking the jump back would move the branch off the pushed commit again.
#[gpui::test]
async fn undoing_a_jump_that_leaves_a_pushed_commit_asks_first(cx: &mut TestAppContext) {
    let origin = TestRepo::new_bare();
    let repo = TestRepo::clone_of(&origin);
    repo.write("a.txt", "one\n");
    repo.run("git add -A\ngit commit -qm first\ngit push -q -u origin HEAD");
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let pushed = repo.rev_parse("HEAD");
    let amend = Job::local("Amending", |job| {
        job.repository().create_commit(&CommitRequest {
            message: "first, amended".to_owned(),
            amend: true,
            ..CommitRequest::default()
        })
    })
    .destructive(OpKind::Amend, CaptureScope::new());
    run(&model, amend, cx).await;
    repo.write("a.txt", "two\n");
    repo.run("git add -A");
    commit(&model, "second", cx).await;
    let entries = history(&model, cx);
    assert_eq!(kinds(&model, cx), [OpKind::Commit, OpKind::Amend]);

    let outcome = restore(&model, entries[1].id, cx).await;
    assert!(
        matches!(outcome, RestoreOutcome::Restored { steps: 2, .. }),
        "{outcome:?}"
    );
    assert_eq!(repo.rev_parse("HEAD"), pushed);
    let restored = state(&repo);

    let outcome = undo(&model, cx).await;
    assert!(
        matches!(
            outcome,
            UndoOutcome::Pushed {
                kind: OpKind::Amend
            }
        ),
        "{outcome:?}"
    );
    assert_eq!(state(&repo), restored, "nothing changed before the answer");
}

/// A resolution made during a merge that ended while Lycoris was
/// closed is not listed after the restart: it can never be undone, and nothing in the new
/// session tracks it to settle it.
#[gpui::test]
async fn a_resolution_whose_merge_ended_while_closed_is_not_listed(cx: &mut TestAppContext) {
    let repo = TestRepo::script(
        "write f.txt base
         commit first
         switch -c topic
         write f.txt theirs
         commit theirs
         switch main
         write f.txt ours
         commit ours
         git! merge -q topic",
    );
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let resolve = Job::local("Resolving f.txt", |job| {
        job.repository()
            .resolve("f.txt".into(), lycoris_git::Resolution::Ours)
    })
    .destructive(
        OpKind::Resolve,
        CaptureScope::new().with_paths(lycoris_git::PathScope::Paths(vec!["f.txt".into()])),
    );
    run(&model, resolve, cx).await;
    assert_eq!(kinds(&model, cx).first(), Some(&OpKind::Resolve));

    // Lycoris closes; the merge is aborted in a terminal; Lycoris opens again.
    repo.run("git merge --abort");
    let id = model.read_with(cx, |model, _| model.id);
    let path = repo.path().to_owned();
    let services = fixture.services.clone();
    let restarted = cx.new(|_| RepositoryModel::new(id, path, services));
    restarted.update(cx, RepositoryModel::load);
    cx.run_until_parked();
    assert!(
        !kinds(&restarted, cx).contains(&OpKind::Resolve),
        "{:?}",
        kinds(&restarted, cx)
    );
}
