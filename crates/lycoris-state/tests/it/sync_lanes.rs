//! The fetch lane: a fetch runs beside the local writes, never together with a
//! pull or push, and a pull or push asked for while a fetch waits goes first.

use std::sync::Arc;

use gpui::TestAppContext;
use lycoris_git::GitError;
use lycoris_state::Job;
use lycoris_testkit::TestRepo;
use parking_lot::Mutex;

use crate::support::RepoServices;

fn step(label: &'static str, order: &Arc<Mutex<Vec<&'static str>>>) -> Job<(), GitError> {
    let order = order.clone();
    Job::network(label, move |_| {
        order.lock().push(label);
        Ok(())
    })
}

#[gpui::test(iterations = 20)]
async fn a_pull_asked_for_behind_a_waiting_fetch_goes_first(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let order = Arc::new(Mutex::new(Vec::new()));

    // The automatic fetch is queued, and before it starts the user pulls: in one queue the
    // pull would wait for the whole fetch, and then fetch again itself.
    let (fetched, pulled) = model.update(cx, |model, cx| {
        let fetch = model.enqueue(step("Fetching", &order).beside_writes(), cx);
        let pull = model.enqueue(step("Pulling", &order), cx);
        (fetch, pull)
    });
    pulled.await.unwrap();
    fetched.await.unwrap();

    assert_eq!(*order.lock(), ["Pulling", "Fetching"]);
}

/// The labels of the tasks running now.
fn running(fixture: &RepoServices, cx: &mut TestAppContext) -> Vec<String> {
    fixture.services.tasks.read_with(cx, |tasks, _| {
        tasks.running().map(|task| task.label.to_string()).collect()
    })
}

/// Starts a fetch, queues `second` (labelled `label`) once the fetch runs, and steps the
/// scheduler one task at a time until both ended, failing if `second` started before the
/// fetch's git run was over. (The lane is free once git ends; the fetch's own task stays
/// running a little longer, through its refresh.) Returns the order the two engine calls
/// ran in.
fn queued_while_a_fetch_runs(
    label: &str,
    second: impl FnOnce(&Arc<Mutex<Vec<&'static str>>>) -> Job<(), GitError>,
    cx: &mut TestAppContext,
) -> Vec<&'static str> {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let order = Arc::new(Mutex::new(Vec::new()));

    let fetched = model.update(cx, |model, cx| {
        model.enqueue(step("Fetching", &order).beside_writes(), cx)
    });
    while !running(&fixture, cx).contains(&"Fetching".to_owned()) {
        assert!(cx.executor().tick(), "the fetch never started");
    }
    let job = second(&order);
    let second_done = model.update(cx, |model, cx| model.enqueue(job, cx));
    while cx.executor().tick() {
        if running(&fixture, cx).iter().any(|running| running == label) {
            assert!(
                order.lock().contains(&"Fetching"),
                "{label} started while the fetch's git still ran"
            );
        }
    }
    cx.foreground_executor().block_test(fetched).unwrap();
    cx.foreground_executor().block_test(second_done).unwrap();
    order.lock().clone()
}

/// A pull or push queued while a fetch runs waits for it; together, the two
/// git runs fail on "cannot lock ref" for the tracking branch both move.
#[gpui::test(iterations = 20)]
fn a_pull_queued_while_a_fetch_runs_waits_for_it(cx: &mut TestAppContext) {
    let order = queued_while_a_fetch_runs("Pulling", |order| step("Pulling", order), cx);
    assert_eq!(order, ["Fetching", "Pulling"]);
}

/// Removing a remote is a local job, yet it waits for a running fetch: run
/// beside it, the fetch would leave tracking branches of a remote that no longer exists.
#[gpui::test(iterations = 20)]
fn removing_a_remote_while_a_fetch_runs_waits_for_it(cx: &mut TestAppContext) {
    let order = queued_while_a_fetch_runs(
        "Removing remote origin",
        |order| {
            let order = order.clone();
            Job::local("Removing remote origin", move |_| {
                order.lock().push("Removing remote");
                Ok::<_, GitError>(())
            })
            .waits_for_fetch()
        },
        cx,
    );
    assert_eq!(order, ["Fetching", "Removing remote"]);
}
