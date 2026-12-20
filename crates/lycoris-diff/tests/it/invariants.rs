//! Core invariants for `lycoris-diff`:
//! - `apply ∘ reverse` is the identity on arbitrary unified diffs (forward/reverse & stage/unstage);
//! - patch staging of arbitrary line selections produces exact selected lines and closes to `new`
//!   with the residual patch;
//! - ASCII byte-prefix/suffix fast-path `intraline` matches an independent naive full-line LCS
//!   oracle bit-for-bit.

use std::ops::Range;

use bstr::ByteSlice as _;
use lycoris_diff::{LineId, LineKind, LineSelection, PatchMode, intraline, parse, selection_patch};
use proptest::prelude::*;

use crate::support::{apply, pick, show, text};

fn config(default: u32) -> ProptestConfig {
    ProptestConfig::with_cases(default)
}

/// Runs `git diff --no-index` on two byte slices (via testkit/tempdir) to obtain a real
/// unified diff from `old` to `new`.
fn unified_diff(old: &[u8], new: &[u8]) -> Vec<u8> {
    let dir = lycoris_testkit::TestRepo::new();
    let a = dir.path().join("a.txt");
    let b = dir.path().join("b.txt");
    std::fs::write(&a, old).unwrap();
    std::fs::write(&b, new).unwrap();
    let output = dir.git_output(&[
        "diff",
        "--no-index",
        "--no-color",
        "--src-prefix=a/",
        "--dst-prefix=b/",
        "-U3",
        a.to_str().unwrap(),
        b.to_str().unwrap(),
    ]);
    output.stdout
}

/// Independent naive full-line tokenizing LCS reference implementation of `intraline`, used as
/// an exact oracle for the ASCII fast path.
fn reference_intraline(old: &[u8], new: &[u8]) -> (Vec<Range<usize>>, Vec<Range<usize>>) {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Class {
        Word,
        Space,
        Other,
    }
    struct Tok {
        range: Range<usize>,
        space: bool,
    }
    fn tok(line: &[u8]) -> Vec<Tok> {
        let mut out: Vec<Tok> = Vec::new();
        let mut prev = None;
        for (s, e, ch) in line.char_indices() {
            let cls = if ch.is_alphanumeric() || ch == '_' {
                Class::Word
            } else if ch.is_whitespace() {
                Class::Space
            } else {
                Class::Other
            };
            match out.last_mut() {
                Some(last) if prev == Some(cls) && cls != Class::Other => last.range.end = e,
                _ => out.push(Tok {
                    range: s..e,
                    space: cls == Class::Space,
                }),
            }
            prev = Some(cls);
        }
        out
    }

    if old == new {
        return (Vec::new(), Vec::new());
    }

    let ot = tok(old);
    let nt = tok(new);
    let same = |a: &Tok, b: &Tok| old[a.range.clone()] == new[b.range.clone()];

    let prefix = ot.iter().zip(&nt).take_while(|(a, b)| same(a, b)).count();
    let suffix = ot
        .iter()
        .skip(prefix)
        .rev()
        .zip(nt.iter().skip(prefix).rev())
        .take_while(|(a, b)| same(a, b))
        .count();
    let om = &ot[prefix..ot.len() - suffix];
    let nm = &nt[prefix..nt.len() - suffix];

    let (n, m) = (om.len(), nm.len());
    if n.saturating_mul(m) > 16_384 {
        let span = |ts: &[Tok]| -> Vec<Range<usize>> {
            ts.first()
                .zip(ts.last())
                .map(|(f, l)| f.range.start..l.range.end)
                .into_iter()
                .collect()
        };
        return (span(om), span(nm));
    }

    let width = m + 1;
    let mut table = vec![0u32; (n + 1) * width];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            table[i * width + j] = if same(&om[i], &nm[j]) {
                table[(i + 1) * width + j + 1] + 1
            } else {
                table[(i + 1) * width + j].max(table[i * width + j + 1])
            };
        }
    }
    let mut omatch = vec![false; n];
    let mut nmatch = vec![false; m];
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if same(&om[i], &nm[j]) {
            omatch[i] = true;
            nmatch[j] = true;
            i += 1;
            j += 1;
        } else if table[(i + 1) * width + j] >= table[i * width + j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }

    let common: usize = ot[..prefix]
        .iter()
        .chain(&ot[ot.len() - suffix..])
        .chain(om.iter().zip(&omatch).filter(|(_, m)| **m).map(|(t, _)| t))
        .filter(|t| !t.space)
        .map(|t| t.range.len())
        .sum();
    let content =
        |ts: &[Tok]| -> usize { ts.iter().filter(|t| !t.space).map(|t| t.range.len()).sum() };
    if common * 3 < content(&ot).max(content(&nt)) {
        return (Vec::new(), Vec::new());
    }

    let ranges = |ts: &[Tok], matched: &[bool]| -> Vec<Range<usize>> {
        let mut out: Vec<Range<usize>> = Vec::new();
        let mut only_space = true;
        for (t, &m) in ts.iter().zip(matched) {
            if m {
                only_space &= t.space;
                continue;
            }
            match out.last_mut() {
                Some(last) if only_space => last.end = t.range.end,
                _ => out.push(t.range.clone()),
            }
            only_space = true;
        }
        out
    };
    (ranges(om, &omatch), ranges(nm, &nmatch))
}

/// Computes the exact expected staged file directly from a parsed `FileDiff`'s hunks and a
/// closed `LineSelection`, independent of `selection_patch`.
fn expected_staged_file(
    old: &[u8],
    file: &lycoris_diff::FileDiff,
    selection: &LineSelection,
) -> Vec<u8> {
    let source: Vec<&[u8]> = old.lines_with_terminator().collect();
    let mut out = Vec::new();
    let mut cursor = 0usize;
    for (hunk_idx, hunk) in file.hunks().iter().enumerate() {
        let before = usize::try_from(if hunk.old.count == 0 {
            hunk.old.start
        } else {
            hunk.old.start - 1
        })
        .unwrap();
        for line in &source[cursor..before] {
            out.extend_from_slice(line);
        }
        let mut consumed = 0usize;
        for (line_idx, line) in hunk.lines.iter().enumerate() {
            let picked = selection.contains(LineId {
                hunk: hunk_idx,
                line: line_idx,
            });
            let mut emit = |line: &lycoris_diff::Line| {
                out.extend_from_slice(&line.text);
                if !line.no_newline_at_eof {
                    out.push(b'\n');
                }
            };
            match line.kind {
                LineKind::Context => {
                    emit(line);
                    consumed += 1;
                }
                LineKind::Removed => {
                    consumed += 1;
                    if !picked {
                        emit(line);
                    }
                }
                LineKind::Added => {
                    if picked {
                        emit(line);
                    }
                }
            }
        }
        cursor = before + consumed;
    }
    for line in &source[cursor..] {
        out.extend_from_slice(line);
    }
    out
}

proptest! {
    #![proptest_config(config(24))]

    /// Invariant: for arbitrary text pairs `(old, new)`, `apply ∘ reverse` is the identity in
    /// both directions (`reverse(forward(old)) == old` and `forward(reverse(new)) == new`), and
    /// staging a selection then unstaging it returns `old` byte-for-byte.
    #[test]
    fn diff_apply_compose_reverse_is_identity(
        old in text(),
        new in text(),
        mask in prop::collection::vec(any::<bool>(), 0..32),
    ) {
        prop_assume!(old != new);
        let raw = unified_diff(&old, &new);
        let diff = parse(&raw);
        prop_assert_eq!(diff.files.len(), 1);
        let file = &diff.files[0];
        let all = LineSelection::all(file);
        let forward_patch = selection_patch(file, &all, PatchMode::Stage).unwrap();
        let reverse_patch = selection_patch(file, &all, PatchMode::Unstage).unwrap();

        let applied = apply(&old, &forward_patch, false).unwrap();
        prop_assert_eq!(show(&applied), show(&new));
        let round_tripped_old = apply(&applied, &reverse_patch, true).unwrap();
        prop_assert_eq!(show(&round_tripped_old), show(&old));

        let applied_rev = apply(&new, &reverse_patch, true).unwrap();
        prop_assert_eq!(show(&applied_rev), show(&old));
        let round_tripped_new = apply(&applied_rev, &forward_patch, false).unwrap();
        prop_assert_eq!(show(&round_tripped_new), show(&new));

        // Partial selection stage -> unstage is also an identity on `old`.
        let selected = pick(file, &mask).with_eof_partners(file, PatchMode::Stage);
        if let Some(stage_patch) = selection_patch(file, &selected, PatchMode::Stage) {
            let staged = apply(&old, &stage_patch, false).unwrap();
            let unstaged = apply(&staged, &stage_patch, true).unwrap();
            prop_assert_eq!(show(&unstaged), show(&old));
        }
    }

    /// Invariant: staging any line selection `S` produces a file containing exactly the chosen
    /// additions, omitting exactly the chosen removals, and keeping every unchosen line of
    /// `old`; discarding the complement selection `all \ S` from `new` meets at the exact same
    /// file byte-for-byte.
    #[test]
    fn patch_staging_selected_lines_matches_model_and_complement_discard_meets_at_staged(
        old in text(),
        new in text(),
        mask in prop::collection::vec(any::<bool>(), 0..32),
    ) {
        prop_assume!(old != new);
        let raw = unified_diff(&old, &new);
        let diff = parse(&raw);
        let file = &diff.files[0];
        let selected = pick(file, &mask).with_eof_partners(file, PatchMode::Stage);
        let expected_staged = expected_staged_file(&old, file, &selected);

        let staged = match selection_patch(file, &selected, PatchMode::Stage) {
            Some(patch) => apply(&old, &patch, false).unwrap(),
            None => old,
        };
        prop_assert_eq!(show(&staged), show(&expected_staged));

        let unselected: LineSelection = LineSelection::all(file)
            .iter()
            .filter(|id| !selected.contains(*id))
            .collect();
        let from_new = match selection_patch(file, &unselected, PatchMode::Discard) {
            Some(discard_patch) => apply(&new, &discard_patch, true).unwrap(),
            None => new,
        };
        prop_assert_eq!(show(&from_new), show(&staged));
    }

    /// Invariant: `lycoris_diff::intraline` (including the zero-allocation ASCII byte-prefix/
    /// suffix fast path and 1-token middle fast path) produces byte-for-byte identical output
    /// to the independent naive full-line tokenizing LCS reference implementation, including
    /// when a shared prefix or suffix splits inside an identifier or whitespace token.
    #[test]
    fn intraline_fast_path_matches_naive_lcs_reference(
        shared_prefix in "[a-zA-Z0-9_ \t.,;:()+-]{0,20}",
        mid_old in "[a-zA-Z0-9_ \t.,;:()+-]{0,30}",
        mid_new in "[a-zA-Z0-9_ \t.,;:()+-]{0,30}",
        shared_suffix in "[a-zA-Z0-9_ \t.,;:()+-]{0,20}",
    ) {
        let old = format!("{shared_prefix}{mid_old}{shared_suffix}");
        let new = format!("{shared_prefix}{mid_new}{shared_suffix}");
        let fast = intraline(old.as_bytes(), new.as_bytes());
        let expected = reference_intraline(old.as_bytes(), new.as_bytes());
        prop_assert_eq!(fast, expected, "old={:?} new={:?}", old, new);
    }

    /// Same exactness oracle for mixed ASCII + multi-byte UTF-8 lines.
    #[test]
    fn intraline_utf8_matches_naive_lcs_reference(
        old in "[a-z0-9_ éñ日本語\t.,+-]{0,40}",
        new in "[a-z0-9_ éñ日本語\t.,+-]{0,40}",
    ) {
        let fast = intraline(old.as_bytes(), new.as_bytes());
        let expected = reference_intraline(old.as_bytes(), new.as_bytes());
        prop_assert_eq!(fast, expected, "old={:?} new={:?}", old, new);
    }
}

/// Short pieces of a line: words, runs of spaces, a tab, a carriage return, punctuation,
/// multi-byte letters, whitespace outside ASCII and bytes that are not UTF-8. Lines built
/// from so few pieces repeat their tokens often, which is what the single-token paths of
/// `intraline` turn on.
const PIECES: &[&[u8]] = &[
    b"a",
    b"b",
    b"ab",
    b"_",
    b" ",
    b"  ",
    b"\t",
    b"\r",
    b".",
    b",",
    b"(",
    "é".as_bytes(),
    "日".as_bytes(),
    "\u{a0}".as_bytes(),
    "\u{3000}".as_bytes(),
    b"\xff",
    b"\xc3",
];

/// Up to `max` of [`PIECES`], joined.
fn pieces(max: usize) -> impl Strategy<Value = Vec<u8>> {
    prop::collection::vec(prop::sample::select(PIECES), 0..=max).prop_map(|parts| parts.concat())
}

proptest! {
    #![proptest_config(config(1024))]

    /// Invariant: `intraline` equals the reference on lines that share a head and a tail and
    /// repeat their tokens: a head or tail that ends inside a word or a run of spaces, a
    /// carriage return before the end, whitespace outside ASCII, and bytes that are not UTF-8.
    #[test]
    fn intraline_matches_the_reference_on_repetitive_lines(
        head in pieces(4),
        old_middle in pieces(6),
        new_middle in pieces(6),
        tail in pieces(4),
    ) {
        let old = [head.as_slice(), old_middle.as_slice(), tail.as_slice()].concat();
        let new = [head.as_slice(), new_middle.as_slice(), tail.as_slice()].concat();
        let fast = intraline(&old, &new);
        let expected = reference_intraline(&old, &new);
        prop_assert_eq!(fast, expected, "old={:?} new={:?}", old.as_bstr(), new.as_bstr());
    }

    /// Invariant: the same where one side's middle is a single token that the other side
    /// holds twice. Which of the two it pairs with decides the ranges, and the short cut for
    /// a one-token middle must choose as the full comparison does.
    #[test]
    fn intraline_matches_the_reference_when_one_side_repeats_the_other_sides_token(
        head in pieces(3),
        token in prop::sample::select(REPEATED),
        before in pieces(2),
        between in pieces(2),
        after in pieces(2),
        tail in pieces(3),
        token_is_old in any::<bool>(),
    ) {
        let one = [head.as_slice(), token, tail.as_slice()].concat();
        let two = [
            head.as_slice(),
            before.as_slice(),
            token,
            between.as_slice(),
            token,
            after.as_slice(),
            tail.as_slice(),
        ]
        .concat();
        let (old, new) = if token_is_old { (one, two) } else { (two, one) };
        let fast = intraline(&old, &new);
        let expected = reference_intraline(&old, &new);
        prop_assert_eq!(fast, expected, "old={:?} new={:?}", old.as_bstr(), new.as_bstr());
    }
}

/// Tokens for the side that holds one: punctuation (always a token of its own), a word, a
/// space and a multi-byte letter.
const REPEATED: &[&[u8]] = &[b".", b",", b"(", b"a", b" ", "é".as_bytes()];

/// One side's middle is a single token that the other side holds twice: it pairs with the
/// first of the two, as the full comparison does, on the byte path and on the token path, and
/// whichever side holds the single token.
#[test]
fn a_token_the_other_side_repeats_pairs_with_its_first_occurrence() {
    for head in ["abab", "abéb"] {
        let one = format!("{head}(.)");
        let two = format!("{head}(a.b.a)");
        // `a.b.a` starts after the head and the bracket: the first `a` changed alone, then
        // `b.a` as one range, and the first `.` is the one that stayed.
        let start = head.len() + 1;
        let first_dot = start + 1;
        let in_two = vec![start..first_dot, start + 2..start + 5];

        let forward = intraline(one.as_bytes(), two.as_bytes());
        assert_eq!(forward, (Vec::new(), in_two.clone()), "{one:?} → {two:?}");
        assert_eq!(forward, reference_intraline(one.as_bytes(), two.as_bytes()));

        let backward = intraline(two.as_bytes(), one.as_bytes());
        assert_eq!(backward, (in_two, Vec::new()), "{two:?} → {one:?}");
        assert_eq!(
            backward,
            reference_intraline(two.as_bytes(), one.as_bytes())
        );
    }
}

/// A middle too large to compare token by token is reported as one range per side. The
/// byte-prefix path must cut it where the token path does, with and without a multi-byte
/// character in the line.
#[test]
fn intraline_matches_the_reference_past_the_comparison_cap() {
    let words = |stem: &str| -> String {
        let mut line = String::new();
        for index in 0..200 {
            line.push_str(stem);
            line.push_str(&index.to_string());
            line.push(' ');
        }
        line
    };
    for accent in ["", "é"] {
        let old = format!("let head{accent} = [{}]; // tail", words("old"));
        let new = format!("let head{accent} = [{}]; // tail", words("new"));
        let fast = intraline(old.as_bytes(), new.as_bytes());
        let expected = reference_intraline(old.as_bytes(), new.as_bytes());
        assert_eq!(fast, expected, "accent={accent:?}");
        assert_eq!(fast.0.len(), 1, "one range covers the whole middle");
    }
}

/// A hunk header's counts are untrusted (patches come from the network): a hunk that claims
/// tens of thousands of lines and holds two keeps room for two, not for what it claimed.
#[test]
fn a_hunk_that_claims_more_lines_than_it_holds_keeps_no_spare_room() {
    let raw = b"diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1,60000 +1,60000 @@\n-a\n+b\n";
    let diff = parse(raw);
    let hunk = &diff.files[0].hunks()[0];
    assert_eq!(hunk.lines.len(), 2);
    assert!(
        hunk.lines.capacity() <= 4,
        "room for {} lines kept for a hunk of two",
        hunk.lines.capacity()
    );
}
