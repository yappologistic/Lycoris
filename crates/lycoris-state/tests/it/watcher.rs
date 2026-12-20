//! The file watcher on real repositories: inotify through `notify`, events classified per
//! repository, ignored folders left unwatched, new folders picked up, submodule commits.
//!
//! These are plain tests, not GPUI tests: inotify delivers on its own thread, which the
//! deterministic executor would reject. Waits are bounded (`recv_timeout`), never sleeps, and
//! "nothing arrived" is proven with a sentinel: inotify keeps one queue in order, so once the
//! event for a file written afterwards arrives, an earlier event would have arrived first.

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use futures::StreamExt as _;
use lycoris_git::{GitEnv, Invalidation, Repository, RepositoryOptions};
use lycoris_state::{FsWatcher, RepoWatcher, WatchEvent};
use lycoris_testkit::TestRepo;

/// How long one wait may take before the test fails.
const PATIENCE: Duration = Duration::from_secs(10);
/// How long to wait for a probe file's event before writing the next one.
const PROBE: Duration = Duration::from_millis(100);

/// A repository being watched; events arrive on `events`.
struct Watched {
    events: mpsc::Receiver<WatchEvent>,
    _registration: RepoWatcher,
    _watcher: FsWatcher,
}

fn watch(repo: &TestRepo) -> Watched {
    let options = RepositoryOptions {
        env: GitEnv::hermetic(repo.home()),
        ..RepositoryOptions::default()
    };
    let repository = Repository::discover_with(repo.path(), options).unwrap();
    let watcher = FsWatcher::start().unwrap();
    let (registration, mut stream) =
        watcher.watch(repository.layout().clone(), repository.env().clone());
    let (sender, events) = mpsc::channel();
    std::thread::spawn(move || {
        futures::executor::block_on(async move {
            while let Some(event) = stream.next().await {
                if sender.send(event).is_err() {
                    break;
                }
            }
        });
    });
    Watched {
        events,
        _registration: registration,
        _watcher: watcher,
    }
}

/// Every changed path of an event, with its invalidation.
fn changes(event: WatchEvent) -> Vec<(PathBuf, Invalidation)> {
    match event {
        WatchEvent::Changed(changes) => changes,
        WatchEvent::Overflow | WatchEvent::WatchLimitReached => Vec::new(),
    }
}

/// Collects changes until one matches `wanted`; returns everything seen before it too.
fn wait_for(
    watched: &Watched,
    wanted: impl Fn(&Path, Invalidation) -> bool,
) -> Vec<(PathBuf, Invalidation)> {
    let mut seen = Vec::new();
    loop {
        let event = watched
            .events
            .recv_timeout(PATIENCE)
            .unwrap_or_else(|_| panic!("no matching event; saw {seen:?}"));
        for (path, invalidation) in changes(event) {
            let found = wanted(&path, invalidation);
            seen.push((path, invalidation));
            if found {
                return seen;
            }
        }
    }
}

/// Writes probe files into `dir` until the watcher reports one: proves `dir` is watched,
/// however long installing the watches takes.
fn probe(watched: &Watched, dir: &Path) {
    for attempt in 0..(PATIENCE.as_millis() / PROBE.as_millis()) {
        let path = dir.join(format!("probe-{attempt}.txt"));
        std::fs::write(&path, "probe\n").unwrap();
        let deadline = std::time::Instant::now() + PROBE;
        while let Some(left) = deadline.checked_duration_since(std::time::Instant::now()) {
            match watched.events.recv_timeout(left) {
                Ok(event) => {
                    if changes(event).iter().any(|(changed, _)| changed == &path) {
                        return;
                    }
                }
                Err(_) => break,
            }
        }
    }
    panic!("{} is not watched", dir.display());
}

#[test]
fn changes_in_the_work_tree_and_the_git_dir_arrive_classified() {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let watched = watch(&repo);
    probe(&watched, repo.path());

    repo.write("a.txt", "two\n");
    let a = repo.path().join("a.txt");
    wait_for(&watched, |path, invalidation| {
        path == a && invalidation == Invalidation::Status
    });

    repo.git(&["tag", "v2"]);
    let tag = repo.path().join(".git/refs/tags/v2");
    wait_for(&watched, |path, invalidation| {
        path == tag && invalidation == Invalidation::Refs
    });
}

#[test]
fn ignored_folders_are_not_watched() {
    let repo = TestRepo::script(
        "write .gitignore target/
         write target/old.txt build output
         commit ignore the build",
    );
    let watched = watch(&repo);
    probe(&watched, repo.path());

    repo.write("target/new.txt", "more output\n");
    repo.write("sentinel.txt", "after\n");
    let sentinel = repo.path().join("sentinel.txt");
    let seen = wait_for(&watched, |path, _| path == sentinel);

    let target = repo.path().join("target");
    assert!(
        seen.iter().all(|(path, _)| !path.starts_with(&target)),
        "events from an ignored folder: {seen:?}"
    );
}

#[test]
fn a_folder_created_later_is_watched() {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let watched = watch(&repo);
    probe(&watched, repo.path());

    let fresh = repo.path().join("fresh");
    std::fs::create_dir(&fresh).unwrap();

    probe(&watched, &fresh);
}

#[test]
fn a_commit_inside_a_submodule_refreshes_the_superproject_status() {
    let inner = TestRepo::script("write s.txt one\ncommit first");
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let source = inner.path().to_string_lossy().into_owned();
    repo.git(&[
        "-c",
        "protocol.file.allow=always",
        "submodule",
        "add",
        "-q",
        &source,
        "sub",
    ]);
    repo.git(&["commit", "-q", "-m", "add sub"]);
    let watched = watch(&repo);
    probe(&watched, repo.path());

    repo.git(&[
        "-C",
        "sub",
        "commit",
        "-q",
        "--allow-empty",
        "-m",
        "inner change",
    ]);

    let modules = repo.path().join(".git/modules/sub");
    wait_for(&watched, |path, invalidation| {
        path.starts_with(&modules) && invalidation == Invalidation::Status
    });
}
