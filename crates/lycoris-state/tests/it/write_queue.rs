//! The write queue: order, reads around it, watcher events held during a job, the oplog
//! entry recorded before a destructive job, and failures reported once.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui::{Entity, TestAppContext};
use lycoris_git::{CaptureScope, GitError, Invalidation, LogQuery, LogScope, OpKind, RefError};
use lycoris_state::{
    Job, JobError, NoticeAction, RefreshScope, RepositoryEvent, RepositoryModel, TaskEntry,
    TaskState, WatchEvent,
};
use lycoris_testkit::TestRepo;
use parking_lot::Mutex;

use crate::support::{RepoServices, advance, record_events};

fn refreshes(events: &Mutex<Vec<RepositoryEvent>>) -> Vec<RefreshScope> {
    events
        .lock()
        .iter()
        .filter_map(|event| match event {
            RepositoryEvent::SnapshotChanged(scope) => Some(*scope),
            _ => None,
        })
        .collect()
}

/// Runs one task at a time until a job is running.
fn run_until_a_job_runs(fixture: &RepoServices, cx: &mut TestAppContext) {
    for _ in 0..10_000 {
        let running = fixture
            .services
            .tasks
            .read_with(cx, |tasks, _| tasks.running().count());
        if running > 0 {
            return;
        }
        assert!(cx.executor().tick(), "the queue went idle before a job ran");
    }
    panic!("no job started");
}

fn deliver(model: &Entity<RepositoryModel>, event: WatchEvent, cx: &mut TestAppContext) {
    model.update(cx, |model, cx| model.on_watch_event(event, cx));
}

#[gpui::test(iterations = 50)]
async fn jobs_run_one_at_a_time_in_the_order_they_were_enqueued(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let order = Arc::new(Mutex::new(Vec::new()));

    let outcomes: Vec<_> = (0..5)
        .map(|number| {
            let order = order.clone();
            let job = Job::local(format!("Job {number}"), move |_| {
                order.lock().push(number);
                Ok::<_, GitError>(number)
            });
            model.update(cx, |model, cx| model.enqueue(job, cx))
        })
        .collect();
    let mut values = Vec::new();
    for outcome in outcomes {
        values.push(outcome.await.unwrap().value);
    }

    assert_eq!(*order.lock(), [0, 1, 2, 3, 4]);
    assert_eq!(values, [0, 1, 2, 3, 4]);
    let labels: Vec<String> = fixture
        .tasks(cx)
        .iter()
        .map(|task| task.label.to_string())
        .collect();
    assert_eq!(labels, ["Job 4", "Job 3", "Job 2", "Job 1", "Job 0"]);
    assert!(
        fixture
            .tasks(cx)
            .iter()
            .all(|task| task.state == TaskState::Succeeded)
    );
}

/// The single-threaded test executor cannot run a read while a job's engine call is on the
/// stack, so this checks the structure instead: reads asked for while the queue is busy are
/// not queued behind it and never become tasks.
#[gpui::test]
async fn reads_go_around_the_queue(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);

    let job = Job::local("Waiting", |_| Ok::<_, GitError>(()));
    let outcome = model.update(cx, |model, cx| model.enqueue(job, cx));
    run_until_a_job_runs(&fixture, cx);
    assert!(model.read_with(cx, |model, _| model.is_busy()));

    let query = LogQuery {
        scope: LogScope::Head,
        offset: 0,
        limit: 5,
    };
    let page = model.update(cx, |model, cx| {
        model.refresh(RefreshScope::STATUS, cx);
        model.log(query, cx)
    });
    let page = page.await.unwrap();
    outcome.await.unwrap();

    assert_eq!(page.commits.len(), 1);
    assert_eq!(fixture.tasks(cx).len(), 1, "only the job is a task");
}

#[gpui::test]
fn watcher_events_during_a_job_cause_exactly_one_refresh_after_it(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let events = record_events(&model, cx);
    let path = repo.path().join("a.txt");

    let write = {
        let path = path.clone();
        Job::local("Writing", move |_| {
            std::fs::write(&path, "two\n").map_err(|source| GitError::WriteFile {
                path: path.clone(),
                source,
            })
        })
    };
    let outcome = model.update(cx, |model, cx| model.enqueue(write, cx));
    run_until_a_job_runs(&fixture, cx);
    // What the watcher reports about the job's own changes, while it runs.
    deliver(
        &model,
        WatchEvent::Changed(vec![(path, Invalidation::Status)]),
        cx,
    );
    deliver(
        &model,
        WatchEvent::Changed(vec![(repo.path().join(".git/index"), Invalidation::Status)]),
        cx,
    );
    deliver(
        &model,
        WatchEvent::Changed(vec![(repo.path().join(".git/HEAD"), Invalidation::Head)]),
        cx,
    );
    cx.run_until_parked();
    advance(cx, 5_000);
    drop(outcome);

    // Everything but the configuration, which the job did not touch.
    assert_eq!(
        refreshes(&events),
        [RefreshScope::ALL.without(RefreshScope::CONFIG)]
    );
    let status = model.read_with(cx, |model, _| model.snapshot().unwrap().status.clone());
    assert_eq!(status.entries.len(), 1, "the refresh saw the job's change");
}

#[gpui::test]
async fn a_destructive_job_records_its_oplog_entry_before_it_runs(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first\nbranch topic");
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let repo_id = model.read_with(cx, |model, _| model.id);
    let db = fixture.services.db.clone();
    let entries_while_running = Arc::new(Mutex::new(None));

    let seen = entries_while_running.clone();
    let job = Job::local("Deleting topic", move |job| {
        *seen.lock() = Some(db.oplog(repo_id, 10).unwrap().len());
        job.repository()
            .delete_branch("topic", lycoris_git::Unmerged::Refuse)
    })
    .destructive(
        OpKind::BranchDelete,
        CaptureScope::new().with_branch("topic"),
    );
    let outcome = model.update(cx, |model, cx| model.enqueue(job, cx));
    let outcome = outcome.await.unwrap();

    assert_eq!(
        *entries_while_running.lock(),
        Some(1),
        "recorded before running"
    );
    let entries = fixture.services.db.oplog(repo_id, 10).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].kind, OpKind::BranchDelete.name());
    assert_eq!(outcome.oplog, Some(entries[0].id));
    let branches = model.read_with(cx, |model, _| model.snapshot().unwrap().branches.clone());
    assert!(branches.iter().all(|branch| branch.name != "topic"));
}

#[gpui::test]
async fn a_destructive_job_whose_entry_cannot_be_recorded_does_not_run(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first\nbranch topic");
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let repo_id = model.read_with(cx, |model, _| model.id);
    // Without its repository row, the database refuses the entry.
    fixture.services.db.remove_repo(repo_id).unwrap();
    let ran = Arc::new(AtomicBool::new(false));

    let flag = ran.clone();
    let job = Job::local("Deleting topic", move |job| {
        flag.store(true, Ordering::SeqCst);
        job.repository()
            .delete_branch("topic", lycoris_git::Unmerged::Refuse)
    })
    .destructive(
        OpKind::BranchDelete,
        CaptureScope::new().with_branch("topic"),
    );
    let outcome = model.update(cx, |model, cx| model.enqueue(job, cx));
    let outcome = outcome.await;
    cx.run_until_parked();

    assert!(matches!(outcome, Err(JobError::Record(_))), "{outcome:?}");
    assert!(
        !ran.load(Ordering::SeqCst),
        "the job must not run unrecorded"
    );
    assert_eq!(
        repo.rev_parse("topic"),
        repo.rev_parse("main"),
        "topic still exists"
    );
    assert_eq!(fixture.notice_titles(cx), ["Deleting topic didn't run"]);
    let detail = fixture.services.notices.read_with(cx, |notices, _| {
        notices.notices()[0].detail.clone().unwrap().to_string()
    });
    assert!(
        detail.contains("couldn't record the operation for undo"),
        "{detail}"
    );
    assert!(matches!(
        fixture.tasks(cx)[0].state,
        TaskState::Failed { .. }
    ));
}

#[gpui::test]
async fn a_failed_job_reports_its_typed_error_once_and_can_be_retried(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);

    let job = Job::local("Deleting nope", |job| {
        job.repository()
            .delete_branch("nope", lycoris_git::Unmerged::Refuse)
    });
    let outcome = model.update(cx, |model, cx| model.enqueue(job, cx));
    let outcome = outcome.await;
    cx.run_until_parked();

    assert!(
        matches!(&outcome, Err(JobError::Failed(RefError::NotFound { name })) if name == "nope"),
        "{outcome:?}"
    );
    assert_eq!(fixture.notice_titles(cx), ["Deleting nope failed"]);
    let task = fixture.tasks(cx)[0].clone();
    assert!(matches!(task.state, TaskState::Failed { .. }));
    assert!(
        fixture
            .services
            .tasks
            .read_with(cx, |tasks, _| tasks.can_retry(task.id))
    );

    let retried = fixture
        .services
        .tasks
        .update(cx, |tasks, cx| tasks.retry(task.id, cx));
    cx.run_until_parked();

    assert!(retried);
    let tasks = fixture.tasks(cx);
    assert_eq!(tasks.len(), 2, "the retry is a new task");
    assert_ne!(tasks[0].id, task.id);
    assert!(matches!(tasks[0].state, TaskState::Failed { .. }));
    assert!(
        !fixture
            .services
            .tasks
            .read_with(cx, |tasks, _| tasks.can_retry(task.id)),
        "each finished task is retried once"
    );
    // The same failure again counts a repeat of the one notice, whose Retry now runs the
    // newest task.
    assert_eq!(fixture.notice_titles(cx), ["Deleting nope failed"]);
    let actions = fixture
        .services
        .notices
        .read_with(cx, |notices, _| notices.notices()[0].actions.clone());
    assert_eq!(actions, [NoticeAction::Retry(tasks[0].id)]);
}

/// A toast draws only its notice's title: "Switching branch failed" left out why.
#[gpui::test]
async fn a_refused_job_says_why_in_the_title(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);

    let job = Job::local("Switching branch", |_| {
        Err::<(), _>(GitError::Refused {
            reason: "Finish the merge first.".to_owned(),
        })
    });
    let outcome = model.update(cx, |model, cx| model.enqueue(job, cx));
    assert!(outcome.await.is_err());
    cx.run_until_parked();

    assert_eq!(fixture.notice_titles(cx), ["Finish the merge first."]);
    let state = &fixture.tasks(cx)[0].state;
    assert!(
        matches!(state, TaskState::Failed { message, output: None } if message == "Finish the merge first."),
        "{state:?}"
    );
}

#[gpui::test]
async fn a_quiet_job_fails_without_a_notice(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);

    let job = Job::local("Deleting nope", |job| {
        job.repository()
            .delete_branch("nope", lycoris_git::Unmerged::Refuse)
    })
    .quiet();
    let outcome = model.update(cx, |model, cx| model.enqueue(job, cx));
    assert!(outcome.await.is_err());
    cx.run_until_parked();

    assert_eq!(fixture.notice_titles(cx), Vec::<String>::new());
    assert!(matches!(
        fixture.tasks(cx)[0].state,
        TaskState::Failed { .. }
    ));
}

#[gpui::test]
async fn a_repository_that_is_not_open_refuses_jobs(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.model(repo.path(), cx);

    let job = Job::local("Anything", |_| Ok::<_, GitError>(()));
    let outcome = model.update(cx, |model, cx| model.enqueue(job, cx));

    assert!(matches!(outcome.await, Err(JobError::NotOpen)));
    assert_eq!(fixture.tasks(cx), Vec::<TaskEntry>::new());
}
