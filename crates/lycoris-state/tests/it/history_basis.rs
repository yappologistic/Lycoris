//! The history's basis beside the refs: a fetch that deepens a shallow clone, or a
//! replacement (`git replace`), changes the history and moves no ref. It must still advance
//! `refs_generation`, which History's pages key on, while a fetch that brought nothing still
//! leaves it alone. Before, History kept the cut-off history after "Fetch more".

use std::fmt::Write as _;
use std::sync::Arc;

use gpui::{Entity, TestAppContext};
use lycoris_git::{DeepenOutcome, FetchRequest, GitError};
use lycoris_state::{Job, RefreshScope, RepoSnapshot, RepositoryModel};
use lycoris_testkit::TestRepo;

use crate::support::RepoServices;

fn snapshot(model: &Entity<RepositoryModel>, cx: &mut TestAppContext) -> Arc<RepoSnapshot> {
    model.read_with(cx, |model, _| model.snapshot().cloned().unwrap())
}

/// Twelve commits, and a clone of the newest five: what `git clone --depth 5` sets up.
fn shallow_clone() -> (TestRepo, TestRepo) {
    let mut script = String::new();
    for index in 1..=12 {
        let _ = writeln!(script, "write a.txt {index}\ncommit Change {index}");
    }
    let origin = TestRepo::script(script.trim_end());
    let clone = TestRepo::new();
    let url = format!("file://{}", origin.path().display());
    clone.git(&["remote", "add", "origin", &url]);
    clone.git(&["fetch", "-q", "--depth", "5", "origin"]);
    clone.git(&["checkout", "-q", "-B", "main", "--track", "origin/main"]);
    (origin, clone)
}

/// History's "Fetch more" (`all` false) or "Fetch all" job, with the default refresh.
fn deepen_job(all: bool) -> Job<DeepenOutcome, GitError> {
    Job::network("Fetching more history", move |job| {
        let repository = job.repository();
        if all {
            repository.unshallow("origin", repository.env(), |_| {}, job.interrupt())
        } else {
            repository.deepen("origin", 3, repository.env(), |_| {}, job.interrupt())
        }
    })
}

fn fetch_job() -> Job<lycoris_git::FetchOutcome, GitError> {
    Job::network("Fetching", |job| {
        job.repository().fetch(
            &FetchRequest::all(),
            job.repository().env(),
            |_| {},
            job.interrupt(),
        )
    })
    .refreshes(RefreshScope::REFS)
}

#[gpui::test]
async fn deepening_a_shallow_clone_advances_the_refs_generation_and_a_fetch_of_nothing_does_not(
    cx: &mut TestAppContext,
) {
    let (_origin, clone) = shallow_clone();
    let fixture = RepoServices::new(clone.home(), cx);
    let model = fixture.open(clone.path(), cx);
    let before = snapshot(&model, cx);

    let deepened = model.update(cx, |model, cx| model.enqueue(deepen_job(false), cx));
    assert_eq!(deepened.await.unwrap().value, DeepenOutcome::StillShallow);
    let deeper = snapshot(&model, cx);
    assert!(
        Arc::ptr_eq(&deeper.branches, &before.branches),
        "no ref moved"
    );
    assert_eq!(deeper.refs_generation, before.refs_generation + 1);

    let fetched = model.update(cx, |model, cx| model.enqueue(fetch_job(), cx));
    fetched.await.unwrap();
    assert_eq!(
        snapshot(&model, cx).refs_generation,
        deeper.refs_generation,
        "a fetch that brought nothing reloads nothing"
    );

    // "Fetch all", here under the scope of a fetch: the refs only.
    let job = deepen_job(true).refreshes(RefreshScope::REFS);
    let completed = model.update(cx, |model, cx| model.enqueue(job, cx));
    assert_eq!(completed.await.unwrap().value, DeepenOutcome::Complete);
    assert_eq!(
        snapshot(&model, cx).refs_generation,
        deeper.refs_generation + 1
    );
}

/// What the watcher reports (`shallow`, `refs/replace/…`: a refresh of the refs) after git ran
/// in a terminal.
#[gpui::test]
fn a_deepening_or_a_replacement_made_outside_advances_the_refs_generation(cx: &mut TestAppContext) {
    let (_origin, clone) = shallow_clone();
    let fixture = RepoServices::new(clone.home(), cx);
    let model = fixture.open(clone.path(), cx);
    let refresh = |cx: &mut TestAppContext| {
        model.update(cx, |model, cx| model.refresh(RefreshScope::REFS, cx));
        cx.run_until_parked();
        snapshot(&model, cx).refs_generation
    };
    let before = snapshot(&model, cx).refs_generation;

    clone.git(&["fetch", "-q", "--deepen", "2", "origin"]);
    assert_eq!(refresh(cx), before + 1, "deepened");
    assert_eq!(refresh(cx), before + 1, "nothing changed since");

    clone.git(&["replace", "HEAD~1", "HEAD~2"]);
    assert_eq!(refresh(cx), before + 2, "replaced");
    assert_eq!(refresh(cx), before + 2);
}
