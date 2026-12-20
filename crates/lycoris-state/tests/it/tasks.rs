//! The task centre: cancel, retry, progress and how many finished tasks it keeps.

use std::sync::Arc;

use gpui::TestAppContext;
use lycoris_git::{GitError, Progress};
use lycoris_state::{FINISHED_KEPT, Job, JobError, TaskState};
use lycoris_testkit::TestRepo;
use parking_lot::Mutex;

use crate::support::RepoServices;

/// A network job as the engine runs one: it stops when its interrupt is set.
fn fetch_job() -> Job {
    Job::network("Fetching origin", |job| {
        if job.interrupt().is_interrupted() {
            return Err(GitError::Cancelled {
                what: "git fetch".to_owned(),
            });
        }
        Ok(())
    })
}

#[gpui::test]
async fn a_network_task_can_be_cancelled_and_then_retried(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);

    // The fetch waits behind a local job, so it can be cancelled before it starts.
    let local = Job::local("Staging", |_| Ok::<_, GitError>(()));
    let local = model.update(cx, |model, cx| model.enqueue(local, cx));
    let fetch = model.update(cx, |model, cx| model.enqueue(fetch_job(), cx));
    let tasks = fixture.tasks(cx);
    let (staging, fetching) = (tasks[0].id, tasks[1].id);
    assert_eq!(tasks[1].state, TaskState::Queued);

    let centre = fixture.services.tasks.clone();
    assert!(
        !centre.read_with(cx, |tasks, _| tasks.can_cancel(staging)),
        "local writes run to the end"
    );
    assert!(centre.read_with(cx, |tasks, _| tasks.can_cancel(fetching)));
    assert!(centre.update(cx, |tasks, _| tasks.cancel(fetching)));
    local.await.unwrap();
    let fetch = fetch.await;
    cx.run_until_parked();

    assert!(matches!(fetch, Err(JobError::Cancelled)), "{fetch:?}");
    let task = centre.read_with(cx, |tasks, _| tasks.get(fetching).cloned().unwrap());
    assert_eq!(task.state, TaskState::Cancelled);
    assert!(task.finished_at.is_some());
    assert!(
        fixture.notice_titles(cx).is_empty(),
        "a cancel is not a failure"
    );
    assert!(!centre.read_with(cx, |tasks, _| tasks.can_cancel(fetching)));

    assert!(centre.update(cx, |tasks, cx| tasks.retry(fetching, cx)));
    cx.run_until_parked();
    let newest = fixture.tasks(cx)[0].clone();
    assert_eq!(newest.label.as_ref(), "Fetching origin");
    assert_ne!(newest.id, fetching);
    assert_eq!(
        newest.state,
        TaskState::Succeeded,
        "the retry runs with a fresh interrupt"
    );
    assert!(
        !centre.read_with(cx, |tasks, _| tasks.can_retry(newest.id)),
        "it succeeded"
    );
}

/// The queue itself stops a network job cancelled while it waited: the job never starts,
/// even when its engine call would not look at the interrupt.
#[gpui::test]
async fn a_network_task_cancelled_while_queued_never_starts(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let ran = Arc::new(Mutex::new(false));

    let local = Job::local("Staging", |_| Ok::<_, GitError>(()));
    let local = model.update(cx, |model, cx| model.enqueue(local, cx));
    let flag = ran.clone();
    let push = Job::network("Pushing", move |_| {
        *flag.lock() = true;
        Ok::<_, GitError>(())
    });
    let push = model.update(cx, |model, cx| model.enqueue(push, cx));
    let pushing = fixture.tasks(cx)[1].id;
    assert!(
        fixture
            .services
            .tasks
            .update(cx, |tasks, _| tasks.cancel(pushing))
    );
    local.await.unwrap();
    let push = push.await;
    cx.run_until_parked();

    assert!(matches!(push, Err(JobError::Cancelled)), "{push:?}");
    assert!(!*ran.lock(), "a cancelled job must not start");
    let task = fixture
        .services
        .tasks
        .read_with(cx, |tasks, _| tasks.get(pushing).cloned().unwrap());
    assert_eq!(task.state, TaskState::Cancelled);
    assert_eq!(task.started_at, None);
}

#[gpui::test]
async fn a_running_task_shows_the_latest_progress(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    let centre = fixture.services.tasks.clone();
    cx.update(|cx| {
        cx.observe(&centre, move |centre, cx| {
            for task in centre.read(cx).running() {
                if let TaskState::Running {
                    progress: Some(progress),
                } = &task.state
                {
                    sink.lock().push(progress.done);
                }
            }
        })
        .detach();
    });

    let job = Job::network("Fetching origin", |job| {
        for done in [10, 50, 100] {
            job.report(Progress {
                phase: "Receiving objects".to_owned(),
                done,
                total: Some(100),
                bytes: None,
                finished: done == 100,
            });
        }
        Ok::<_, GitError>(())
    });
    let outcome = model.update(cx, |model, cx| model.enqueue(job, cx));
    outcome.await.unwrap();

    let seen = seen.lock().clone();
    assert_eq!(seen.last(), Some(&100), "{seen:?}");
    assert!(seen.windows(2).all(|pair| pair[0] <= pair[1]), "{seen:?}");
    assert_eq!(fixture.tasks(cx)[0].state, TaskState::Succeeded);
}

#[gpui::test]
async fn the_centre_keeps_the_newest_finished_tasks(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);

    let outcomes: Vec<_> = (0..FINISHED_KEPT + 5)
        .map(|number| {
            let job = Job::local(format!("Job {number}"), |_| Ok::<_, GitError>(()));
            model.update(cx, |model, cx| model.enqueue(job, cx))
        })
        .collect();
    for outcome in outcomes {
        outcome.await.unwrap();
    }

    let tasks = fixture.tasks(cx);
    assert_eq!(tasks.len(), FINISHED_KEPT);
    assert_eq!(
        tasks[0].label.to_string(),
        format!("Job {}", FINISHED_KEPT + 4)
    );
    assert_eq!(tasks[FINISHED_KEPT - 1].label.as_ref(), "Job 5");
    assert!(
        fixture
            .services
            .tasks
            .read_with(cx, |tasks, _| tasks.running().count() == 0)
    );
}
