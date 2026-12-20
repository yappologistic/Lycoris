//! Micro benchmark of the diff view's data for a 50,000-line diff (parse plus
//! view-model ≤ 50 ms): parsing, the size tier, and pairing and word-diffing every changed
//! line as split view and intraline highlighting do.
//!
//! `cargo bench --profile profiling -p lycoris-diff --bench diff`

use std::fmt::Write as _;
use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use lycoris_diff::{Diff, intraline, parse, size_class};

/// Lines on the old side; every fourth one is replaced, so the diff has 50,000 lines.
const OLD_LINES: usize = 40_000;

/// A unified diff of one file with `OLD_LINES` lines, every fourth replaced, in one hunk.
fn fifty_thousand_line_diff() -> Vec<u8> {
    let mut text = String::from("diff --git a/src/big.rs b/src/big.rs\n");
    text.push_str("index 1111111..2222222 100644\n--- a/src/big.rs\n+++ b/src/big.rs\n");
    let _ = writeln!(text, "@@ -1,{OLD_LINES} +1,{OLD_LINES} @@");
    for line in 0..OLD_LINES {
        if line % 4 == 0 {
            let _ = writeln!(
                text,
                "-    let item_{line} = compute({line}, \"{}\");",
                line * 7
            );
            let _ = writeln!(
                text,
                "+    let item_{line} = compute_fast({line}, \"{}\");",
                line * 7
            );
        } else {
            let _ = writeln!(
                text,
                "     let item_{line} = compute({line}, \"{}\");",
                line * 7
            );
        }
    }
    text.into_bytes()
}

/// Sorts every file into its size tier and word-diffs every paired change.
fn view_model(diff: &Diff) -> usize {
    let mut words = 0;
    for file in &diff.files {
        black_box(size_class(file));
        for hunk in file.hunks() {
            for row in hunk.split_rows() {
                let (Some(old), Some(new)) = (row.old, row.new) else {
                    continue;
                };
                if old == new {
                    continue;
                }
                if let (Some(old), Some(new)) = (hunk.lines.get(old), hunk.lines.get(new)) {
                    let (removed, added) = intraline(&old.text, &new.text);
                    words += removed.len() + added.len();
                }
            }
        }
    }
    words
}

fn benches(c: &mut Criterion) {
    let bytes = fifty_thousand_line_diff();
    let mut group = c.benchmark_group("diff 50k lines");
    group.sample_size(20);
    group.bench_function("parse", |b| b.iter(|| parse(black_box(&bytes))));
    group.bench_function("parse and view-model", |b| {
        b.iter(|| view_model(&parse(black_box(&bytes))));
    });
    group.finish();
}

criterion_group!(diff, benches);
criterion_main!(diff);
