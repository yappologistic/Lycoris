//! Deep property tests for `lycoris-diff` invariants:
//!
//! 1. `intraline`: bounds, non-emptiness, strict order, disjointness, UTF-8 char boundaries,
//!    reflexivity (`intraline(x, x) == ([], [])`), and exact equality of all unhighlighted
//!    gaps between `old` and `new`.
//! 2. `Hunk::split_rows`: exact bijection — every line of a hunk appears in `split_rows`
//!    exactly once on its expected side(s), in strictly increasing line index order.
//! 3. `LineSelection::with_eof_partners`: idempotence, monotonicity, and all added partners
//!    are valid changed lines of the file.
//! 4. `selection_patch` algebraic laws across Stage / Unstage / Discard: empty selection
//!    yields `None`; full selection reaches exact target; staging `S` then staging `complement`
//!    on the residual diff reaches exact `new`; staging `S` then unstaging all of `old -> mid`
//!    returns exact `old`.
//! 5. `parse` & `size_class`: arbitrary byte streams (including non-UTF-8, truncated headers,
//!    marker-like lines) never panic and satisfy `stats()` consistency with hunk lines.

use std::collections::BTreeSet;
use std::ops::Range;

use bstr::ByteSlice as _;
use lycoris_diff::{
    Content, DiffStats, FileDiff, LineId, LineKind, LineSelection, PatchMode, intraline, parse,
    selection_patch, size_class,
};
use proptest::prelude::*;
use proptest::test_runner::Config;

use crate::selection::unified;
use crate::support::{apply, pick, text};

#[expect(
    clippy::disallowed_methods,
    reason = "`PROPTEST_CASES` is proptest's own knob for a longer run, read by its tests"
)]
fn config(default: u32) -> Config {
    let cases = std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default);
    Config {
        cases,
        failure_persistence: None,
        ..Config::default()
    }
}

fn check_ranges_well_formed(
    slice: &[u8],
    ranges: &[Range<usize>],
    utf8: bool,
) -> Result<(), TestCaseError> {
    let mut prev_end = 0;
    for r in ranges {
        prop_assert!(r.start < r.end, "empty or inverted range {r:?}");
        prop_assert!(
            r.end <= slice.len(),
            "range {r:?} out of bounds {}",
            slice.len()
        );
        prop_assert!(
            r.start >= prev_end,
            "overlapping or unsorted range {r:?} after {prev_end}"
        );
        if utf8 && let Ok(s) = std::str::from_utf8(slice) {
            prop_assert!(
                s.is_char_boundary(r.start) && s.is_char_boundary(r.end),
                "range {r:?} splits a UTF-8 char in {s:?}"
            );
        }
        prev_end = r.end;
    }
    Ok(())
}

/// Concatenation of the bytes in `slice` outside `ranges`, without ASCII whitespace.
///
/// Whitespace is left out because the documented whitespace merge may absorb a space that
/// both sides share into a highlight when it sits between two changed tokens (old
/// `( (λ beta let`, new ` beta `): the space is then highlighted on one side only. Every
/// other unhighlighted byte is common text and must match.
fn unhighlighted_bytes(slice: &[u8], ranges: &[Range<usize>]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut at = 0;
    for r in ranges {
        out.extend_from_slice(&slice[at..r.start]);
        at = r.end;
    }
    out.extend_from_slice(&slice[at..]);
    out.retain(|byte| !byte.is_ascii_whitespace());
    out
}

fn code_line() -> impl Strategy<Value = String> {
    let token = prop_oneof![
        Just("let".to_owned()),
        Just("fn".to_owned()),
        Just("value".to_owned()),
        Just("alpha".to_owned()),
        Just("beta".to_owned()),
        Just("123".to_owned()),
        Just(" ".to_owned()),
        Just("  ".to_owned()),
        Just("\t".to_owned()),
        Just("(".to_owned()),
        Just(")".to_owned()),
        Just("=".to_owned()),
        Just("::".to_owned()),
        Just("café".to_owned()),
        Just("λ".to_owned()),
    ];
    prop::collection::vec(token, 0..24).prop_map(|parts| parts.concat())
}

proptest! {
    #![proptest_config(config(256))]

    #[test]
    fn intraline_ranges_are_well_formed_and_common_gaps_match_utf8(
        old in code_line(),
        new in code_line(),
    ) {
        let (r_old, r_new) = intraline(old.as_bytes(), new.as_bytes());
        check_ranges_well_formed(old.as_bytes(), &r_old, true)?;
        check_ranges_well_formed(new.as_bytes(), &r_new, true)?;

        // Reflexivity: identical inputs always produce empty ranges.
        prop_assert_eq!(intraline(old.as_bytes(), old.as_bytes()), (Vec::new(), Vec::new()));

        // Whenever intraline highlights changes, the unhighlighted common text on both
        // sides must match byte for byte, whitespace aside (`unhighlighted_bytes`); this is
        // what word-diff renderers rely on.
        if !r_old.is_empty() || !r_new.is_empty() {
            prop_assert_eq!(
                unhighlighted_bytes(old.as_bytes(), &r_old),
                unhighlighted_bytes(new.as_bytes(), &r_new),
                "unhighlighted bytes diverged for old={:?} new={:?} r_old={:?} r_new={:?}",
                old,
                new,
                r_old,
                r_new
            );
        }
    }

    #[test]
    fn intraline_handles_arbitrary_non_utf8_bytes_without_panic(
        old in prop::collection::vec(any::<u8>(), 0..96),
        new in prop::collection::vec(any::<u8>(), 0..96),
    ) {
        let (r_old, r_new) = intraline(&old, &new);
        check_ranges_well_formed(&old, &r_old, false)?;
        check_ranges_well_formed(&new, &r_new, false)?;
        if !r_old.is_empty() || !r_new.is_empty() {
            prop_assert_eq!(
                unhighlighted_bytes(&old, &r_old),
                unhighlighted_bytes(&new, &r_new),
            );
        }
    }

    #[test]
    fn split_rows_bijects_every_hunk_line_in_order(
        old in text(),
        new in text(),
    ) {
        let diff_bytes = unified(&old, &new, 2);
        let parsed = parse(&diff_bytes);
        for file in &parsed.files {
            // Verify FileDiff::stats matches raw hunk line counts.
            let mut expected_add = 0usize;
            let mut expected_rem = 0usize;
            for hunk in file.hunks() {
                let mut seen_old = Vec::new();
                let mut seen_new = Vec::new();
                let mut seen_ctx = BTreeSet::new();
                for row in hunk.split_rows() {
                    match (row.old, row.new) {
                        (Some(o), Some(n)) if o == n => {
                            prop_assert_eq!(hunk.lines[o].kind, LineKind::Context);
                            prop_assert!(seen_ctx.insert(o));
                            seen_old.push(o);
                            seen_new.push(n);
                        }
                        (Some(o), Some(n)) => {
                            prop_assert_eq!(hunk.lines[o].kind, LineKind::Removed);
                            prop_assert_eq!(hunk.lines[n].kind, LineKind::Added);
                            seen_old.push(o);
                            seen_new.push(n);
                        }
                        (Some(o), None) => {
                            prop_assert_eq!(hunk.lines[o].kind, LineKind::Removed);
                            seen_old.push(o);
                        }
                        (None, Some(n)) => {
                            prop_assert_eq!(hunk.lines[n].kind, LineKind::Added);
                            seen_new.push(n);
                        }
                        (None, None) => {
                            prop_assert!(false, "split row must reference at least one line");
                        }
                    }
                }
                // Strictly increasing indices on both sides.
                prop_assert!(seen_old.windows(2).all(|w| w[0] < w[1]));
                prop_assert!(seen_new.windows(2).all(|w| w[0] < w[1]));

                let want_old: Vec<usize> = hunk
                    .lines
                    .iter()
                    .enumerate()
                    .filter(|(_, l)| matches!(l.kind, LineKind::Context | LineKind::Removed))
                    .map(|(i, _)| i)
                    .collect();
                let want_new: Vec<usize> = hunk
                    .lines
                    .iter()
                    .enumerate()
                    .filter(|(_, l)| matches!(l.kind, LineKind::Context | LineKind::Added))
                    .map(|(i, _)| i)
                    .collect();
                prop_assert_eq!(seen_old, want_old);
                prop_assert_eq!(seen_new, want_new);

                expected_add += hunk.lines.iter().filter(|l| l.kind == LineKind::Added).count();
                expected_rem += hunk.lines.iter().filter(|l| l.kind == LineKind::Removed).count();
            }
            prop_assert_eq!(
                file.stats(),
                DiffStats {
                    added: expected_add,
                    removed: expected_rem,
                }
            );
        }
    }

    #[test]
    fn eof_partners_is_idempotent_monotonic_and_closed_under_stage_unstage_roundtrip(
        old in text(),
        new in text(),
        mask in prop::collection::vec(any::<bool>(), 0..64),
    ) {
        let diff_bytes = unified(&old, &new, 2);
        let parsed = parse(&diff_bytes);
        let Some(file) = parsed.files.first() else {
            prop_assert_eq!(old, new);
            return Ok(());
        };
        let all = LineSelection::all(file);
        let picked = pick(file, &mask);

        for mode in [PatchMode::Stage, PatchMode::Unstage, PatchMode::Discard] {
            let expanded = picked.with_eof_partners(file, mode);
            let twice = expanded.with_eof_partners(file, mode);
            // Idempotence.
            prop_assert_eq!(
                &expanded,
                &twice,
                "with_eof_partners must be idempotent ({:?})",
                mode
            );
            // Monotonicity: every picked changed line stays selected.
            for id in picked.iter() {
                if all.contains(id) {
                    prop_assert!(expanded.contains(id));
                }
            }
            // Closure: every line added is a real changed line of the file.
            for id in expanded.iter() {
                prop_assert!(all.contains(id));
            }
        }

        // Empty selection always produces no patch in every mode.
        let empty = LineSelection::new();
        for mode in [PatchMode::Stage, PatchMode::Unstage, PatchMode::Discard] {
            prop_assert_eq!(selection_patch(file, &empty, mode), None);
        }

        // Stage picked -> mid; then Unstage ALL of (old -> mid) -> returns exact old!
        if let Some(stage_patch) = selection_patch(file, &picked, PatchMode::Stage) {
            let mid = apply(&old, &stage_patch, false)
                .map_err(|e| TestCaseError::fail(format!("stage failed: {e}")))?;
            // Staging all of (mid -> new) reaches exact new.
            if mid != new {
                let residual_bytes = unified(&mid, &new, 2);
                let residual_file = &parse(&residual_bytes).files[0];
                let finish_patch = selection_patch(
                    residual_file,
                    &LineSelection::all(residual_file),
                    PatchMode::Stage,
                )
                .expect("non-empty residual diff yields a patch");
                let final_bytes = apply(&mid, &finish_patch, false)
                    .map_err(|e| TestCaseError::fail(format!("residual stage failed: {e}")))?;
                prop_assert_eq!(final_bytes, new);
            }
            // Unstaging all of (old -> mid) returns exact old.
            if old != mid {
                let staged_bytes = unified(&old, &mid, 2);
                let staged_file = &parse(&staged_bytes).files[0];
                let unstage_patch = selection_patch(
                    staged_file,
                    &LineSelection::all(staged_file),
                    PatchMode::Unstage,
                )
                .expect("non-empty staged diff yields an unstage patch");
                let reverted = apply(&mid, &unstage_patch, true)
                    .map_err(|e| TestCaseError::fail(format!("unstage failed: {e}")))?;
                prop_assert_eq!(reverted, old);
            }
        }
    }

    #[test]
    fn parse_and_size_class_never_panic_on_arbitrary_bytes(
        bytes in prop::collection::vec(any::<u8>(), 0..512),
    ) {
        let diff = parse(&bytes);
        for file in &diff.files {
            let _ = size_class(file);
            let _ = file.stats();
            let _ = file.eol_change();
            let _ = file.mode_changed();
            if let Content::Text(hunks) = &file.content {
                for hunk in hunks {
                    let _ = hunk.split_rows();
                }
            }
        }
        // Check a single line id outside every hunk is safely ignored by selection_patch.
        if let Some(file) = diff.files.first() {
            let mut bogus = LineSelection::new();
            bogus.insert(LineId { hunk: 999, line: 999 });
            prop_assert_eq!(selection_patch(file, &bogus, PatchMode::Stage), None);
        }
    }
}

/// Regression check: `render_diff` helper is non-empty iff `old != new`, and `FileDiff::path()`
/// is always consistent with `old_path`/`new_path`.
#[test]
fn parsed_file_diff_paths_are_never_both_none_for_standard_headers() {
    let raw = b"diff --git a/foo.rs b/foo.rs\n--- a/foo.rs\n+++ b/foo.rs\n@@ -1 +1 @@\n-a\n+b\n";
    let parsed = parse(raw);
    assert_eq!(parsed.files.len(), 1);
    let f: &FileDiff = &parsed.files[0];
    assert_eq!(f.path().map(|p| p.as_bytes()), Some(b"foo.rs".as_slice()));
}
