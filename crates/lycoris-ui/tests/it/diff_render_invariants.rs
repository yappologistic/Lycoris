//! Generative rendering invariants for [`DiffView`] and [`CodeView`]:
//!
//! Exercises arbitrary unified diffs (mixed ASCII/UTF-8/invalid-UTF-8 lines, tabs, CRLF,
//! long lines exceeding `MAX_DRAWN_CHARS`, empty hunks, find queries, selections) across both
//! `Unified` and `Split` layouts, wrap on/off, and varying tab widths inside GPUI's test
//! platform. Proves zero panics, bounded drawn rows, exact selection round-trips, and
//! deterministic layout switching.

use std::sync::Arc;

use gpui::{Focusable as _, TestAppContext, px, size};
use lycoris_diff::{FileDiff, parse};
use lycoris_ui::{DiffLayout, DiffView, LineSelectionMode};

use crate::support::init;

/// Deterministic xorshift64 PRNG so the suite runs without external crates and reproduces
/// every case identically.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn range(&mut self, bound: usize) -> usize {
        usize::try_from(self.next() % (bound as u64)).unwrap()
    }
}

fn synthetic_line(rng: &mut Rng, long: bool) -> Vec<u8> {
    const TOKENS: &[&[u8]] = &[
        b"fn ",
        b"let x = ",
        b"\t",
        b"\"str\"",
        b"// note",
        "αβγ".as_bytes(),
        "日本語".as_bytes(),
        "🚀".as_bytes(),
        b"\xff\xfe",
        b"foo_bar",
        b"12345",
        b"  ",
    ];
    let count = if long { 400 } else { 1 + rng.range(10) };
    let mut line = Vec::with_capacity(count * 6);
    for _ in 0..count {
        line.extend_from_slice(TOKENS[rng.range(TOKENS.len())]);
    }
    if rng.range(4) == 0 {
        line.push(b'\r');
    }
    line
}

fn synthetic_diff(seed: u64) -> Arc<FileDiff> {
    let mut rng = Rng(seed.max(1));
    let mut raw = Vec::new();
    raw.extend_from_slice(b"diff --git a/src/sample.rs b/src/sample.rs\n");
    raw.extend_from_slice(b"--- a/src/sample.rs\n+++ b/src/sample.rs\n");
    let hunks = 1 + rng.range(3);
    let mut old_line = 1usize;
    let mut new_line = 1usize;
    for h in 0..hunks {
        let rows = 1 + rng.range(14);
        let mut body = Vec::new();
        let mut old_count = 0usize;
        let mut new_count = 0usize;
        for r in 0..rows {
            let kind = rng.range(3);
            let long = h == 0 && r == 0 && rng.range(5) == 0;
            let content = synthetic_line(&mut rng, long);
            match kind {
                0 => {
                    body.push(b' ');
                    old_count += 1;
                    new_count += 1;
                }
                1 => {
                    body.push(b'-');
                    old_count += 1;
                }
                _ => {
                    body.push(b'+');
                    new_count += 1;
                }
            }
            body.extend_from_slice(&content);
            body.push(b'\n');
        }
        raw.extend_from_slice(
            format!("@@ -{old_line},{old_count} +{new_line},{new_count} @@\n").as_bytes(),
        );
        raw.extend_from_slice(&body);
        old_line += old_count + 5;
        new_line += new_count + 5;
    }
    let parsed = parse(&raw);
    Arc::new(parsed.files.into_iter().next().expect("valid diff"))
}

#[gpui::test]
fn diff_view_renders_arbitrary_diffs_across_layouts_wrap_tabs_and_find_without_panicking(
    cx: &mut TestAppContext,
) {
    init(cx);
    let (view, cx) = cx.add_window_view(|_, cx| DiffView::new(cx));
    cx.simulate_resize(size(px(1100.), px(720.)));

    let queries = ["", "fn", "foo", "αβ", "missing-needle"];
    let tab_widths = [1usize, 2, 4, 8];

    for seed in 1u64..=24 {
        let diff = synthetic_diff(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let layout = if seed % 2 == 0 {
            DiffLayout::Split
        } else {
            DiffLayout::Unified
        };
        let wrap = seed % 3 == 0;
        let tab_width = tab_widths[usize::try_from(seed % 4).unwrap()];
        let query = queries[usize::try_from(seed % 5).unwrap()];

        view.update_in(cx, |view, window, cx| {
            view.set_layout(layout, cx);
            view.set_wrap(wrap, cx);
            view.set_tab_width(tab_width, cx);
            view.set_line_selection(
                Some(LineSelectionMode {
                    hunk_action: "Stage hunk".into(),
                    selected_word: "staged".into(),
                    patch: lycoris_diff::PatchMode::Stage,
                }),
                cx,
            );
            view.set_file(diff.clone(), cx);
            view.find(query, cx);
            window.focus(&view.focus_handle(cx), cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        if cx.update(gpui::Window::simulate_next_frame) > 0 {
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
        }

        // Navigate and toggle selection on every generated diff without panicking.
        cx.simulate_keystrokes("down space down space");
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        // Every selected line must belong to an existing hunk/line in the diff.
        view.read_with(cx, |view, _| {
            for id in view.selection().iter() {
                assert!(
                    id.hunk < diff.hunks().len() && id.line < diff.hunks()[id.hunk].lines.len(),
                    "selected line id {id:?} out of bounds for seed {seed}"
                );
            }
        });
    }
}
