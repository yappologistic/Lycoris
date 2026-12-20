//! Long-line highlighting, masking vs truncating to the drawn width.
//!
//! `ionice -c3 nice -n 19 cargo test --profile profiling -p lycoris-syntax --test it
//! long_line_masking -- --ignored --nocapture`

#![expect(
    clippy::disallowed_methods,
    reason = "opt-in check; reads LYCORIS_BENCH_REPO"
)]

use std::time::Instant;

use lycoris_syntax::{Language, highlight, highlight_lines};

/// Lines are drawn cut at 2,000 characters (`lycoris-ui/src/code_text.rs` `MAX_DRAWN_CHARS`);
/// 4 bytes a character at most.
const KEEP: usize = 8_000;

fn lines_of(text: &[u8]) -> Vec<&[u8]> {
    text.split(|&b| b == b'\n').collect()
}

#[test]
#[ignore = "opt-in check on large repositories"]
fn long_lines_truncate_vs_mask() {
    let Some(repo) = std::env::var_os("LYCORIS_BENCH_REPO") else {
        return;
    };
    let path = std::path::Path::new(&repo).join("patches/@cursor__sdk@1.5.5.patch");
    let Ok(text) = std::fs::read(path) else {
        return;
    };
    let _ = highlight(Language::Diff, b"+a\n-b\n");
    let lines = lines_of(&text);
    let long = lines.iter().filter(|l| l.len() > 4096).count();
    let t = Instant::now();
    let full = highlight_lines(Language::Diff, &lines);
    let full_ms = t.elapsed().as_secs_f64() * 1000.0;
    let mut times = Vec::new();
    let mut truncated_spans = Vec::new();
    for _ in 0..5 {
        let t = Instant::now();
        let cut: Vec<&[u8]> = lines.iter().map(|l| &l[..l.len().min(KEEP)]).collect();
        truncated_spans = highlight_lines(Language::Diff, &cut);
        times.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    times.sort_by(f64::total_cmp);
    // What the user sees: spans inside the first 2,000 bytes of each long line.
    let visible = |spans: &Vec<Vec<lycoris_syntax::Span>>| -> usize {
        lines
            .iter()
            .zip(spans)
            .filter(|(l, _)| l.len() > 4096)
            .map(|(_, s)| s.iter().filter(|sp| sp.range.start < 2000).count())
            .sum()
    };
    let mut equal_visible = 0;
    for ((l, a), b) in lines.iter().zip(&full).zip(&truncated_spans) {
        if l.len() <= 4096 {
            continue;
        }
        let clip = |s: &Vec<lycoris_syntax::Span>| -> Vec<(usize, usize)> {
            s.iter()
                .filter(|sp| sp.range.start < 2000)
                .map(|sp| (sp.range.start, sp.range.end.min(2000)))
                .collect()
        };
        if clip(a) == clip(b) {
            equal_visible += 1;
        }
    }
    println!(
        "=== long lines (Diff grammar, {} lines, {long} over 4 KB) ===",
        lines.len()
    );
    println!(
        "highlight_lines full: {full_ms:.1} ms | truncated to {KEEP} B: {:.2} ms | spans in the visible 2,000 B of long lines: full {} / truncated {} / prototype mask 0 | long lines whose visible spans equal full: {equal_visible}/{long}",
        times[2],
        visible(&full),
        visible(&truncated_spans)
    );
}
