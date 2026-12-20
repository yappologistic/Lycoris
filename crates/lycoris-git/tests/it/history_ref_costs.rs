//! Measurements and regression tests for History's reads of refs. The measurements are
//! opt-in (`#[ignore]`d); the shallow-clone check is a regression test.
//!
//! The large-repository measurement needs `LYCORIS_BENCH_REPO` naming the clone. The clone
//! is never written or opened: a refs-only mirror reads its objects as an alternate and
//! copies its refs, `HEAD` and commit-graph chain (about 6 MB).

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use lycoris_git::{Interrupt, LogScope, Oid};
use lycoris_testkit::TestRepo;

use crate::support::open;

/// The clone named by `LYCORIS_BENCH_REPO`, when set.
#[expect(
    clippy::disallowed_methods,
    reason = "the repository to measure is the caller's choice"
)]
pub(crate) fn bench_repo() -> Option<PathBuf> {
    std::env::var_os("LYCORIS_BENCH_REPO").map(PathBuf::from)
}

/// Copies the directory tree `from` into `to`.
fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// A repository with the clone's objects (as an alternate), refs, `HEAD` and commit-graph,
/// and an empty working tree. Reads only from `source`.
pub(crate) fn refs_mirror(source: &Path) -> TestRepo {
    let git_dir = std::fs::canonicalize(source).unwrap().join(".git");
    let repo = TestRepo::new();
    let ours = repo.path().join(".git");
    std::fs::write(
        ours.join("objects/info/alternates"),
        format!("{}\n", git_dir.join("objects").display()),
    )
    .unwrap();
    let graphs = git_dir.join("objects/info/commit-graphs");
    if graphs.is_dir() {
        copy_tree(&graphs, &ours.join("objects/info/commit-graphs"));
    }
    for file in ["packed-refs", "HEAD"] {
        std::fs::copy(git_dir.join(file), ours.join(file)).unwrap();
    }
    copy_tree(&git_dir.join("refs"), &ours.join("refs"));
    repo
}

/// The median of `runs` timings of `sample`.
fn median(runs: usize, mut sample: impl FnMut()) -> Duration {
    let mut samples: Vec<Duration> = (0..runs)
        .map(|_| {
            let started = Instant::now();
            sample();
            started.elapsed()
        })
        .collect();
    samples.sort();
    samples[runs / 2]
}

/// On the T3 Code clone: what reading the refs costs, what selecting a
/// commit costs with and without that read, and what the tips of the All scope add to
/// starting a walk.
#[test]
#[ignore = "needs LYCORIS_BENCH_REPO; measurement"]
fn t3_history_ref_costs() {
    let Some(source) = bench_repo() else {
        eprintln!("LYCORIS_BENCH_REPO is not set");
        return;
    };
    let mirror = refs_mirror(&source);
    let repository = open(&mirror);
    let refs = repository.log_refs().unwrap();
    let head: Oid = mirror.rev_parse("HEAD").parse().unwrap();
    let log_refs = median(7, || {
        repository.log_refs().unwrap();
    });
    let commit = median(7, || {
        repository.commit(head).unwrap();
    });
    let walk = |scope: LogScope| {
        median(7, || {
            let mut walk = repository.log_walk_with(&scope, refs.clone()).unwrap();
            assert!(walk.uses_commit_graph(), "{scope:?} walks objects");
            walk.next_page(1, &Interrupt::new()).unwrap();
        })
    };
    let head_walk = walk(LogScope::Head);
    let all_walk = walk(LogScope::All);
    eprintln!(
        "T3 Code: log_refs {log_refs:?}; commit(HEAD) {commit:?} (no ref scan since 1.2; was ≈ \
         {log_refs:?}); first row, Head scope {head_walk:?}, All scope {all_walk:?}"
    );
}

/// A shallow clone that has a commit-graph must not walk the graph (git and gix
/// ignore the graph in shallow repositories), and the walk must stop at the boundary.
#[test]
fn a_shallow_clone_with_a_commit_graph_walks_objects() {
    let repo = TestRepo::script(
        "write a.txt one\ncommit first\nwrite a.txt two\ncommit second\nwrite a.txt three\ncommit third",
    );
    repo.git(&["commit-graph", "write", "--reachable"]);
    let boundary = repo.rev_parse("HEAD~1");
    std::fs::write(repo.path().join(".git/shallow"), format!("{boundary}\n")).unwrap();
    let repository = open(&repo);
    let mut walk = repository.log_walk(&LogScope::Head).unwrap();
    assert!(!walk.uses_commit_graph());
    let page = walk.next_page(10, &Interrupt::new()).unwrap();
    assert_eq!(
        page.commits.len(),
        2,
        "the walk stops at the shallow boundary"
    );
}
