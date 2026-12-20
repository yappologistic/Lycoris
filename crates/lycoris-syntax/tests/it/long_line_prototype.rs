//! Long-line highlighting prototype benchmark (`#[ignore]`).
//!
//! Run with:
//! `ionice -c3 nice -n 19 cargo test --profile profiling -p lycoris-syntax --test it long_line_prototype -- --ignored --nocapture`

use std::path::PathBuf;
use std::time::Instant;

use lycoris_syntax::{Language, Span, highlight};

const MAX_LINE_BYTES: usize = 4096;

/// Fast safe word-at-a-time newline search (SWAR, mirrors memchr).
#[inline]
fn find_nl(bytes: &[u8]) -> Option<usize> {
    const LO: u64 = 0x0101_0101_0101_0101;
    const HI: u64 = 0x8080_8080_8080_8080;
    const NL: u64 = 0x0a0a_0a0a_0a0a_0a0a;
    let mut i = 0;
    let (chunks, rem) = bytes.as_chunks::<8>();
    for ch in chunks {
        let w = u64::from_le_bytes(*ch);
        let x = w ^ NL;
        let has_zero = x.wrapping_sub(LO) & !x & HI;
        if has_zero != 0 {
            return Some(i + (has_zero.trailing_zeros() as usize / 8));
        }
        i += 8;
    }
    rem.iter().position(|&b| b == b'\n').map(|o| i + o)
}

/// Masks lines longer than `MAX_LINE_BYTES` to empty placeholders before running tree-sitter,
/// then maps every resulting span byte range back to the original buffer offsets.
fn highlight_capped(language: Language, source: &[u8]) -> Vec<Span> {
    // Single-pass scan with SWAR newline search.
    let mut compact = Vec::new();
    let mut map: Vec<(usize, usize, usize)> = Vec::new();
    let mut pos = 0;
    let mut any_long = false;
    while pos <= source.len() {
        let nl = find_nl(&source[pos..]).map_or(source.len(), |off| pos + off);
        let line_len = nl - pos;
        if line_len > MAX_LINE_BYTES {
            if !any_long {
                any_long = true;
                compact.reserve(source.len().min(65536));
                compact.extend_from_slice(&source[..pos]);
                // Record prefix as a single identity-mapped chunk
                if pos > 0 {
                    map.push((0, 0, pos));
                }
            }
            map.push((compact.len(), pos, 0));
        } else if any_long {
            let c_start = compact.len();
            compact.extend_from_slice(&source[pos..nl]);
            map.push((c_start, pos, line_len));
        }
        if nl < source.len() {
            if any_long {
                compact.push(b'\n');
            }
            pos = nl + 1;
        } else {
            break;
        }
    }
    if !any_long {
        return highlight(language, source);
    }

    let raw_spans = highlight(language, &compact);
    let mut mapped = Vec::with_capacity(raw_spans.len());
    let mut idx = 0usize;
    for span in raw_spans {
        while idx + 1 < map.len() && map[idx].0 + map[idx].2 < span.range.start {
            idx += 1;
        }
        let (c_start, o_start, len) = map[idx];
        let c_end = c_start + len;
        if span.range.start >= c_start && span.range.end <= c_end {
            let delta = o_start - c_start;
            mapped.push(Span {
                range: (span.range.start + delta)..(span.range.end + delta),
                class: span.class,
            });
        }
    }
    mapped
}

#[test]
#[ignore = "prototype benchmark"]
#[expect(
    clippy::disallowed_methods,
    reason = "opt-in prototype benchmark; reads LYCORIS_BENCH_REPO"
)]
fn long_line_highlight_on_t3() {
    let Some(repo) = std::env::var_os("LYCORIS_BENCH_REPO") else {
        println!("SKIP: LYCORIS_BENCH_REPO is not set");
        return;
    };
    let path = PathBuf::from(repo).join("patches/@cursor__sdk@1.5.5.patch");
    if !path.exists() {
        println!("SKIP: patch file not found");
        return;
    }
    let text = std::fs::read(&path).unwrap();

    // Warm up grammar query compilation
    let _ = highlight(Language::Diff, b"+hello\n-world\n");

    let t0 = Instant::now();
    let base_spans = highlight(Language::Diff, &text);
    let base_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let mut proto_times = Vec::new();
    let mut proto_spans = Vec::new();
    for _ in 0..5 {
        let t1 = Instant::now();
        proto_spans = highlight_capped(Language::Diff, &text);
        proto_times.push(t1.elapsed().as_secs_f64() * 1000.0);
    }
    proto_times.sort_by(f64::total_cmp);
    let proto_ms = proto_times[proto_times.len() / 2];

    println!("=== PROTO 5: LONG-LINE SYNTAX HIGHLIGHTING ON T3 18 MB PATCH ===");
    println!(
        "Baseline highlight():    {base_ms:.2} ms ({} spans)",
        base_spans.len()
    );
    println!(
        "Proto highlight_capped:  {proto_ms:.3} ms ({} spans on the 137 readable lines)",
        proto_spans.len()
    );
    println!("Speedup: {:.0}x", base_ms / proto_ms);
    assert!(
        !proto_spans.is_empty(),
        "readable lines must still be highlighted"
    );
}
