//! Micro benchmark of classifying file-system events into refreshes (`classify`): what the
//! watcher does for every path of a burst, such as a checkout touching 10,000 files.
//!
//! `cargo bench --profile profiling -p lycoris-git --bench classify`

use std::hint::black_box;
use std::path::PathBuf;

use criterion::{Criterion, criterion_group, criterion_main};
use lycoris_git::{RepoLayout, classify};

/// A checkout's burst: working-tree files, the index, refs, logs and `HEAD`.
fn burst(layout: &RepoLayout) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = (0..10_000)
        .map(|index| {
            layout.work_dir.join(format!(
                "src{:02}/module{:02}/file{index}.rs",
                index % 20,
                index % 25
            ))
        })
        .collect();
    for name in [
        "index",
        "index.lock",
        "HEAD",
        "ORIG_HEAD",
        "logs/HEAD",
        "config",
    ] {
        paths.push(layout.git_dir.join(name));
    }
    for branch in 0..200 {
        paths.push(layout.common_dir.join(format!("refs/heads/topic/{branch}")));
        paths.push(
            layout
                .common_dir
                .join(format!("logs/refs/heads/topic/{branch}")),
        );
    }
    paths
}

fn benches(c: &mut Criterion) {
    let layout = RepoLayout {
        work_dir: PathBuf::from("/home/user/project"),
        git_dir: PathBuf::from("/home/user/project/.git"),
        common_dir: PathBuf::from("/home/user/project/.git"),
    };
    let paths = burst(&layout);
    c.bench_function("classify a 10k-path burst", |b| {
        b.iter(|| {
            paths
                .iter()
                .map(|path| classify(black_box(path), &layout))
                .filter(|invalidation| *invalidation != lycoris_git::Invalidation::None)
                .count()
        });
    });
}

criterion_group!(classify_bench, benches);
criterion_main!(classify_bench);
