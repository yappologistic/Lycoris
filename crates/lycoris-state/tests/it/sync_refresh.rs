//! The refresh after a fetch or a push: it reads the refs the job can move and
//! what the watcher reported while it ran, not the working tree, so the status and every
//! diff keyed on it survive a fetch; and refs that read back unchanged keep their
//! generation, so the history survives a fetch that brought nothing.

use std::sync::Arc;

use gpui::{Entity, TestAppContext};
use lycoris_git::{ConfigScope, FetchRequest, GitError, Invalidation};
use lycoris_state::{
    Job, RefreshScope, RepoSnapshot, RepositoryEvent, RepositoryModel, WatchEvent,
};
use lycoris_testkit::TestRepo;
use parking_lot::Mutex;

use crate::support::{RepoServices, record_events};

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

fn snapshot(model: &Entity<RepositoryModel>, cx: &mut TestAppContext) -> Arc<RepoSnapshot> {
    model.read_with(cx, |model, _| model.snapshot().cloned().unwrap())
}

/// A bare remote with `main`, a clone of it with an uncommitted change, and a commit pushed
/// to the remote from elsewhere that the clone has not fetched.
fn behind_with_a_dirty_tree() -> (TestRepo, TestRepo) {
    let origin = TestRepo::new_bare();
    let seed = TestRepo::script("write a.txt one\ncommit first");
    seed.git(&["push", "-q", origin.path().to_str().unwrap(), "main"]);
    let clone = TestRepo::clone_of(&origin);
    clone.write("a.txt", "edited\n");
    let other = TestRepo::clone_of(&origin);
    other.run("write b.txt two\ncommit second");
    other.git(&["push", "-q", "origin", "main"]);
    (origin, clone)
}

fn fetch_job() -> Job<lycoris_git::FetchOutcome, GitError> {
    Job::network("Fetching", |job| {
        job.repository().fetch(
            &FetchRequest::all(),
            job.repository().env(),
            |progress| job.report(progress),
            job.interrupt(),
        )
    })
    .refreshes(RefreshScope::REFS)
}

#[gpui::test]
async fn a_fetch_refreshes_the_refs_and_leaves_the_status_and_its_diffs_alone(
    cx: &mut TestAppContext,
) {
    let (origin, clone) = behind_with_a_dirty_tree();
    let fixture = RepoServices::new(clone.home(), cx);
    let model = fixture.open(clone.path(), cx);
    let before = snapshot(&model, cx);
    assert_eq!(before.status.entries.len(), 1, "a.txt is modified");
    let events = record_events(&model, cx);

    let outcome = model.update(cx, |model, cx| model.enqueue(fetch_job(), cx));
    let outcome = outcome.await.unwrap();

    assert_eq!(outcome.value.updates.len(), 1, "{:?}", outcome.value);
    let after = snapshot(&model, cx);
    let tracking = after
        .branches
        .iter()
        .find(|branch| branch.name == "origin/main")
        .unwrap();
    assert_eq!(tracking.oid.to_string(), origin.rev_parse("main"));
    assert_eq!(
        after.current_upstream().map(|upstream| upstream.state),
        Some(lycoris_git::UpstreamState::Tracking(
            lycoris_git::AheadBehind {
                ahead: 0,
                behind: 1
            }
        )),
        "the counts the sync button shows are fresh when the job reports"
    );
    assert_eq!(refreshes(&events), [RefreshScope::REFS]);
    assert_eq!(after.status_generation, before.status_generation);
    assert!(Arc::ptr_eq(&after.status, &before.status), "not read again");
    assert_eq!(after.refs_generation, before.refs_generation + 1);
}

#[gpui::test]
async fn what_the_watcher_reports_during_a_fetch_is_still_read_after_it(cx: &mut TestAppContext) {
    let (_origin, clone) = behind_with_a_dirty_tree();
    let fixture = RepoServices::new(clone.home(), cx);
    let model = fixture.open(clone.path(), cx);
    let events = record_events(&model, cx);

    // The user saves a file while the fetch runs; the watcher's report is held until the
    // job's refresh, which then reads the status too.
    let outcome = model.update(cx, |model, cx| model.enqueue(fetch_job(), cx));
    while fixture
        .services
        .tasks
        .read_with(cx, |tasks, _| tasks.running().count())
        == 0
    {
        assert!(cx.executor().tick(), "the job never started");
    }
    clone.write("c.txt", "new\n");
    model.update(cx, |model, cx| {
        model.on_watch_event(
            WatchEvent::Changed(vec![(clone.path().join("c.txt"), Invalidation::Status)]),
            cx,
        );
    });
    outcome.await.unwrap();
    cx.run_until_parked();

    assert_eq!(
        refreshes(&events),
        [RefreshScope::REFS | RefreshScope::STATUS]
    );
    let paths: Vec<String> = snapshot(&model, cx)
        .status
        .entries
        .iter()
        .map(|entry| entry.path.to_string())
        .collect();
    assert_eq!(paths, ["a.txt", "c.txt"]);
}

#[gpui::test]
async fn a_job_that_rewrites_the_config_also_reads_the_remotes(cx: &mut TestAppContext) {
    let (_origin, clone) = behind_with_a_dirty_tree();
    let fixture = RepoServices::new(clone.home(), cx);
    let model = fixture.open(clone.path(), cx);
    let events = record_events(&model, cx);

    // Like `push --set-upstream`: a ref job whose git run also writes `.git/config`.
    let job = Job::network("Pushing", |job| {
        job.repository()
            .config_set("remote.mirror.url", Some("/nowhere"), ConfigScope::Local)
    })
    .refreshes(RefreshScope::REFS);
    model
        .update(cx, |model, cx| model.enqueue(job, cx))
        .await
        .unwrap();

    assert_eq!(
        refreshes(&events),
        [RefreshScope::REFS | RefreshScope::from(Invalidation::Config)]
    );
    let remotes: Vec<String> = snapshot(&model, cx)
        .remotes
        .iter()
        .map(|remote| remote.name.to_string())
        .collect();
    assert_eq!(remotes, ["mirror", "origin"]);
}

#[gpui::test]
fn refs_read_back_unchanged_keep_their_generation(cx: &mut TestAppContext) {
    let (_origin, clone) = behind_with_a_dirty_tree();
    let fixture = RepoServices::new(clone.home(), cx);
    let model = fixture.open(clone.path(), cx);
    let before = snapshot(&model, cx);

    // A fetch that brought nothing ends in a refresh like this one.
    model.update(cx, |model, cx| model.refresh(RefreshScope::REFS, cx));
    cx.run_until_parked();
    let same = snapshot(&model, cx);
    assert_eq!(same.refs_generation, before.refs_generation);
    assert!(Arc::ptr_eq(&same.branches, &before.branches));
    assert!(Arc::ptr_eq(&same.tags, &before.tags));

    clone.git(&["tag", "v1"]);
    model.update(cx, |model, cx| model.refresh(RefreshScope::REFS, cx));
    cx.run_until_parked();
    let tagged = snapshot(&model, cx);
    assert_eq!(tagged.refs_generation, before.refs_generation + 1);
    assert_eq!(tagged.tags.len(), 1);
    assert!(Arc::ptr_eq(&tagged.branches, &before.branches));
}
