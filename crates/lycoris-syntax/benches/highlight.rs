//! Micro benchmark of highlighting a 5,000-line Rust file (≤ 150 ms on the
//! background executor), whole-file and line by line as the diff view asks.
//!
//! `cargo bench --profile profiling -p lycoris-syntax --bench highlight`

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use lycoris_syntax::{Language, highlight, highlight_lines};

/// Lines in the benchmark file.
const LINES: usize = 5_000;

/// This crate's own sources, repeated up to `LINES` lines: real, varied Rust.
fn five_thousand_lines() -> String {
    let sources = [
        include_str!("../src/lib.rs"),
        include_str!("../src/language.rs"),
        include_str!("../src/highlight.rs"),
        include_str!("../src/highlighter.rs"),
    ];
    sources
        .iter()
        .flat_map(|source| source.lines())
        .cycle()
        .take(LINES)
        .fold(String::new(), |mut text, line| {
            text.push_str(line);
            text.push('\n');
            text
        })
}

fn benches(c: &mut Criterion) {
    let source = five_thousand_lines();
    let lines: Vec<&[u8]> = source.lines().map(str::as_bytes).collect();
    let mut group = c.benchmark_group("highlight 5k lines");
    group.sample_size(10);
    group.bench_function("whole file", |b| {
        b.iter(|| highlight(Language::Rust, black_box(source.as_bytes())));
    });
    group.bench_function("lines", |b| {
        b.iter(|| highlight_lines(Language::Rust, black_box(&lines)));
    });
    group.finish();
}

criterion_group!(highlight_bench, benches);
criterion_main!(highlight_bench);
