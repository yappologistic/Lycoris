//! Line selection patches.
//!
//! The examples pin the patch text for each header rule (partial additions and deletions,
//! renames, end-of-file pairs, quoting). The properties generate random texts, diff them with
//! a small line diff written here (so the oracle does not share code with the crate), and
//! check the patches against the strict applier in `main.rs`: every hunk header must be exact.

use std::time::{Duration, Instant};

use bstr::{BString, ByteSlice};
use expect_test::{Expect, expect};
use lycoris_diff::{FileDiff, LineId, LineKind, LineSelection, PatchMode, parse, selection_patch};
use proptest::prelude::*;

use crate::support::{apply, pick, show, text};

fn file(diff: &[u8]) -> FileDiff {
    let mut files = parse(diff).files;
    assert_eq!(files.len(), 1, "expected one file in {:?}", show(diff));
    files.remove(0)
}

fn ids(pairs: &[(usize, usize)]) -> LineSelection {
    pairs
        .iter()
        .map(|&(hunk, line)| LineId { hunk, line })
        .collect()
}

#[track_caller]
#[expect(
    clippy::needless_pass_by_value,
    reason = "the expect-test idiom: each call site writes its `expect![[...]]` inline"
)]
fn check(diff: &[u8], selected: &[(usize, usize)], mode: PatchMode, expect: Expect) {
    let patch = selection_patch(&file(diff), &ids(selected), mode);
    let shown = patch.map_or_else(
        || "no patch".to_owned(),
        |patch| patch.to_str_lossy().into_owned(),
    );
    expect.assert_eq(&shown);
}

/// Two hunks; the first adds a line, so staging the second alone must not shift it, while
/// staging both must.
const TWO_HUNKS: &[u8] = b"diff --git a/f b/f\n--- a/f\n+++ b/f\n\
@@ -1,3 +1,4 @@ top\n a\n+new\n b\n c\n\
@@ -10,3 +11,3 @@ bottom\n x\n-y\n+Y\n z\n";

#[test]
fn stage_second_hunk_alone_keeps_its_position() {
    check(
        TWO_HUNKS,
        &[(1, 1), (1, 2)],
        PatchMode::Stage,
        expect![[r"
        diff --git a/f b/f
        --- a/f
        +++ b/f
        @@ -10,3 +10,3 @@ bottom
         x
        -y
        +Y
         z
    "]],
    );
}

#[test]
fn stage_both_hunks_shifts_the_second() {
    check(
        TWO_HUNKS,
        &[(0, 1), (1, 2)],
        PatchMode::Stage,
        expect![[r"
        diff --git a/f b/f
        --- a/f
        +++ b/f
        @@ -1,3 +1,4 @@ top
         a
        +new
         b
         c
        @@ -10,3 +11,4 @@ bottom
         x
         y
        +Y
         z
    "]],
    );
}

#[test]
fn unstage_neutralises_the_other_way() {
    // Unselected `+` lines become context and unselected `-` lines disappear; the new side
    // keeps its position because the patch is applied in reverse.
    check(
        TWO_HUNKS,
        &[(1, 1)],
        PatchMode::Unstage,
        expect![[r"
        diff --git a/f b/f
        --- a/f
        +++ b/f
        @@ -11,4 +11,3 @@ bottom
         x
        -y
         Y
         z
    "]],
    );
}

const NEW_FILE: &[u8] = b"diff --git a/n b/n\nnew file mode 100755\nindex 0000000..1111111\n\
--- /dev/null\n+++ b/n\n@@ -0,0 +1,3 @@\n+one\n+two\n+three\n";

#[test]
fn staging_part_of_a_new_file_keeps_the_creation_header() {
    check(
        NEW_FILE,
        &[(0, 0), (0, 2)],
        PatchMode::Stage,
        expect![[r"
        diff --git a/n b/n
        new file mode 100755
        --- /dev/null
        +++ b/n
        @@ -0,0 +1,2 @@
        +one
        +three
    "]],
    );
}

#[test]
fn unstaging_part_of_a_new_file_is_a_modification() {
    check(
        NEW_FILE,
        &[(0, 1)],
        PatchMode::Unstage,
        expect![[r"
        diff --git a/n b/n
        --- a/n
        +++ b/n
        @@ -1,2 +1,3 @@
         one
        +two
         three
    "]],
    );
}

#[test]
fn unstaging_all_of_a_new_file_removes_it() {
    check(
        NEW_FILE,
        &[(0, 0), (0, 1), (0, 2)],
        PatchMode::Unstage,
        expect![[r"
        diff --git a/n b/n
        new file mode 100755
        --- /dev/null
        +++ b/n
        @@ -0,0 +1,3 @@
        +one
        +two
        +three
    "]],
    );
}

const DELETED_FILE: &[u8] =
    b"diff --git a/d b/d\ndeleted file mode 100644\nindex 1111111..0000000\n\
--- a/d\n+++ /dev/null\n@@ -1,2 +0,0 @@\n-one\n-two\n";

#[test]
fn staging_part_of_a_deletion_is_a_modification() {
    check(
        DELETED_FILE,
        &[(0, 1)],
        PatchMode::Stage,
        expect![[r"
        diff --git a/d b/d
        --- a/d
        +++ b/d
        @@ -1,2 +1,1 @@
         one
        -two
    "]],
    );
}

#[test]
fn staging_all_of_a_deletion_deletes() {
    check(
        DELETED_FILE,
        &[(0, 0), (0, 1)],
        PatchMode::Stage,
        expect![[r"
        diff --git a/d b/d
        deleted file mode 100644
        --- a/d
        +++ /dev/null
        @@ -1,2 +0,0 @@
        -one
        -two
    "]],
    );
}

const RENAME: &[u8] = b"diff --git a/old name b/new name\nsimilarity index 80%\n\
rename from old name\nrename to new name\n--- a/old name\t\n+++ b/new name\t\n\
@@ -1,2 +1,2 @@\n keep\n-old\n+new\n";

#[test]
fn staging_lines_of_a_rename_keeps_the_rename() {
    check(
        RENAME,
        &[(0, 2)],
        PatchMode::Stage,
        expect![[r"
        diff --git a/old name b/new name
        similarity index 80%
        rename from old name
        rename to new name
        --- a/old name	
        +++ b/new name	
        @@ -1,2 +1,3 @@
         keep
         old
        +new
    "]],
    );
}

#[test]
fn discarding_lines_of_a_rename_patches_the_new_path() {
    check(
        RENAME,
        &[(0, 1)],
        PatchMode::Discard,
        expect![[r"
        diff --git a/new name b/new name
        --- a/new name	
        +++ b/new name	
        @@ -1,3 +1,2 @@
         keep
        -old
         new
    "]],
    );
}

#[test]
fn quoted_paths_survive_the_round_trip() {
    let diff = include_bytes!("../fixtures/non_utf8.diff");
    for original in parse(diff).files {
        let patch = selection_patch(&original, &LineSelection::all(&original), PatchMode::Stage)
            .expect("text change");
        let reparsed = file(&patch);
        assert_eq!(reparsed.old_path, original.old_path, "{}", show(&patch));
        assert_eq!(reparsed.new_path, original.new_path, "{}", show(&patch));
    }
}

#[test]
fn eof_pair_is_staged_together() {
    // `b` gains its final newline: `-b` / `\ No newline` / `+b`. Staging `+b` alone would put a
    // line after one that has no newline, so `-b` joins.
    let file = file(include_bytes!("../fixtures/no_newline_added.diff"));
    assert_eq!(
        ids(&[(0, 2)]).with_eof_partners(&file, PatchMode::Stage),
        ids(&[(0, 1), (0, 2)])
    );
    // Removing the unterminated line alone is a valid change and needs no partner.
    assert_eq!(
        ids(&[(0, 1)]).with_eof_partners(&file, PatchMode::Stage),
        ids(&[(0, 1)])
    );
    // Unstaging `-b` alone would leave the re-added `b` after the unterminated one.
    assert_eq!(
        ids(&[(0, 1)]).with_eof_partners(&file, PatchMode::Unstage),
        ids(&[(0, 1), (0, 2)])
    );
}

#[test]
fn appending_after_an_unterminated_line_stages_only_what_was_picked() {
    // a, b⏎̸ → a, b, c, d: staging `+d` needs `-b` (the line that lacked a newline goes), but
    // not `+b` or `+c`.
    let diff = include_bytes!("../fixtures/no_newline_append.diff");
    let patch = selection_patch(&file(diff), &ids(&[(0, 4)]), PatchMode::Stage).expect("patch");
    assert_eq!(
        show(&apply(b"a\nb", &patch, false).unwrap()),
        show(b"a\nd\n")
    );
}

#[test]
fn nothing_to_patch() {
    let none = |file: &FileDiff, selection: &LineSelection| {
        [PatchMode::Stage, PatchMode::Unstage, PatchMode::Discard]
            .into_iter()
            .all(|mode| selection_patch(file, selection, mode).is_none())
    };
    let text = file(TWO_HUNKS);
    assert!(none(&text, &LineSelection::new()));
    // Context lines and ids past the end are not changes.
    assert!(none(&text, &ids(&[(0, 0), (0, 2), (5, 0), (1, 9)])));
    // No lines to select: binary and raw content, and hunks without a path to name.
    let binary = file(include_bytes!("../fixtures/binary.diff"));
    let combined = file(include_bytes!("../fixtures/combined.diff"));
    let bare = file(b"@@ -1 +1 @@\n-a\n+b\n");
    for file in [binary, combined, bare] {
        assert!(none(&file, &LineSelection::all(&file)));
    }
}

// Properties.

/// A line diff of two texts as a unified diff with `context` lines around changes, built by
/// a longest common subsequence over whole lines (terminators included, so a last line that
/// lacks its newline differs from the same line with one, exactly as git sees it).
pub(crate) fn unified(old: &[u8], new: &[u8], context: usize) -> Vec<u8> {
    #[derive(Clone, Copy, PartialEq)]
    enum Op {
        Same,
        Del,
        Add,
    }
    let old_lines: Vec<&[u8]> = old.lines_with_terminator().collect();
    let new_lines: Vec<&[u8]> = new.lines_with_terminator().collect();
    let mut lcs = vec![vec![0usize; new_lines.len() + 1]; old_lines.len() + 1];
    for i in (0..old_lines.len()).rev() {
        for j in (0..new_lines.len()).rev() {
            lcs[i][j] = if old_lines[i] == new_lines[j] {
                lcs[i + 1][j + 1] + 1
            } else {
                lcs[i + 1][j].max(lcs[i][j + 1])
            };
        }
    }
    let mut ops: Vec<(Op, &[u8])> = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < old_lines.len() || j < new_lines.len() {
        if i < old_lines.len() && j < new_lines.len() && old_lines[i] == new_lines[j] {
            ops.push((Op::Same, old_lines[i]));
            (i, j) = (i + 1, j + 1);
        } else if j == new_lines.len() || (i < old_lines.len() && lcs[i + 1][j] >= lcs[i][j + 1]) {
            ops.push((Op::Del, old_lines[i]));
            i += 1;
        } else {
            ops.push((Op::Add, new_lines[j]));
            j += 1;
        }
    }
    let changes: Vec<usize> = (0..ops.len()).filter(|&k| ops[k].0 != Op::Same).collect();
    let near = |k: usize| changes.iter().any(|&c| c.abs_diff(k) <= context);

    let mut out = b"diff --git a/f b/f\n--- a/f\n+++ b/f\n".to_vec();
    let (mut old_seen, mut new_seen) = (0usize, 0usize);
    let mut k = 0;
    while k < ops.len() {
        if !near(k) {
            // Far from every change, so an unchanged line.
            (old_seen, new_seen) = (old_seen + 1, new_seen + 1);
            k += 1;
            continue;
        }
        let end = (k..ops.len()).find(|&e| !near(e)).unwrap_or(ops.len());
        let hunk = &ops[k..end];
        let old_count = hunk.iter().filter(|(op, _)| *op != Op::Add).count();
        let new_count = hunk.iter().filter(|(op, _)| *op != Op::Del).count();
        let start = |seen: usize, count: usize| if count == 0 { seen } else { seen + 1 };
        out.extend_from_slice(
            format!(
                "@@ -{},{old_count} +{},{new_count} @@\n",
                start(old_seen, old_count),
                start(new_seen, new_count)
            )
            .as_bytes(),
        );
        for &(op, line) in hunk {
            out.push(match op {
                Op::Same => b' ',
                Op::Del => b'-',
                Op::Add => b'+',
            });
            if let Some(text) = line.strip_suffix(b"\n") {
                out.extend_from_slice(text);
                out.push(b'\n');
            } else {
                out.extend_from_slice(line);
                out.extend_from_slice(b"\n\\ No newline at end of file\n");
            }
        }
        old_seen += old_count;
        new_seen += new_count;
        k = end;
    }
    out
}

/// Two different texts, their diff with 0–3 context lines, and a mask picking changed lines.
fn case() -> impl Strategy<Value = (Vec<u8>, Vec<u8>, FileDiff, Vec<bool>)> {
    (
        text(),
        text(),
        0..=3usize,
        prop::collection::vec(any::<bool>(), 0..40),
    )
        .prop_filter("texts differ", |(old, new, _, _)| old != new)
        .prop_map(|(old, new, context, mask)| {
            let file = file(&unified(&old, &new, context));
            (old, new, file, mask)
        })
}

/// Applies an optional patch (no patch changes nothing).
fn apply_some(text: &[u8], patch: Option<Vec<u8>>, reverse: bool) -> Vec<u8> {
    match patch {
        Some(patch) => apply(text, &patch, reverse).unwrap_or_else(|error| {
            panic!("{error}\npatch:\n{}text: {:?}", show(&patch), show(text))
        }),
        None => text.to_vec(),
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn selecting_everything_reproduces_the_diff((old, new, file, _mask) in case()) {
        let all = LineSelection::all(&file);
        let staged = selection_patch(&file, &all, PatchMode::Stage);
        prop_assert_eq!(BString::from(apply_some(&old, staged, false)), BString::from(new.as_slice()));
        let unstaged = selection_patch(&file, &all, PatchMode::Unstage);
        let discarded = selection_patch(&file, &all, PatchMode::Discard);
        prop_assert_eq!(&unstaged, &discarded);
        prop_assert_eq!(BString::from(apply_some(&new, unstaged, true)), BString::from(old.as_slice()));
    }

    #[test]
    fn selecting_nothing_yields_no_patch((_old, _new, file, mask) in case()) {
        // The complement of everything is nothing, and context lines select nothing either.
        let nothing = LineSelection::all(&file).complement(&file);
        let context: LineSelection = file
            .hunks()
            .iter()
            .enumerate()
            .flat_map(|(hunk, h)| {
                h.lines
                    .iter()
                    .enumerate()
                    .filter(|(_, line)| !line.kind.is_change())
                    .map(move |(line, _)| LineId { hunk, line })
            })
            .zip(mask.iter().chain(std::iter::repeat(&true)))
            .filter(|(_, picked)| **picked)
            .map(|(id, _)| id)
            .collect();
        for mode in [PatchMode::Stage, PatchMode::Unstage, PatchMode::Discard] {
            prop_assert!(selection_patch(&file, &nothing, mode).is_none());
            prop_assert!(selection_patch(&file, &context, mode).is_none());
        }
    }

    #[test]
    fn any_selection_yields_a_patch_that_applies((old, new, file, mask) in case()) {
        // Whatever the user picks, the patch must apply where it is meant to: forward to the
        // old text when staging, in reverse to the new text otherwise. `apply_some` panics
        // with the patch on any mismatch.
        let picked = pick(&file, &mask);
        apply_some(&old, selection_patch(&file, &picked, PatchMode::Stage), false);
        apply_some(&new, selection_patch(&file, &picked, PatchMode::Unstage), true);
    }

    #[test]
    fn a_selection_then_its_complement_reaches_the_other_side((old, new, file, mask) in case()) {
        // Staging S, then moving the rest of the changes (the complement), lands on the new
        // text: the staged state is exactly where the complement's patch starts.
        let staged = pick(&file, &mask).with_eof_partners(&file, PatchMode::Stage);
        let middle = apply_some(&old, selection_patch(&file, &staged, PatchMode::Stage), false);
        let rest = selection_patch(&file, &staged.complement(&file), PatchMode::Unstage);
        prop_assert_eq!(BString::from(apply_some(&middle, rest, false)), BString::from(new.as_slice()));

        // The mirror: unstaging S from the new text, then the complement, reaches the old.
        let unstaged = pick(&file, &mask).with_eof_partners(&file, PatchMode::Unstage);
        let middle = apply_some(&new, selection_patch(&file, &unstaged, PatchMode::Unstage), true);
        let rest = selection_patch(&file, &unstaged.complement(&file), PatchMode::Stage);
        prop_assert_eq!(BString::from(apply_some(&middle, rest, true)), BString::from(old.as_slice()));
    }
}

/// Which lines [`LineSelection::with_eof_partners`] adds, found the slow way: one line at a
/// time, reading the hunk again after each.
fn partners_one_by_one(file: &FileDiff, picked: &LineSelection, mode: PatchMode) -> LineSelection {
    let (leaves, joins) = match mode {
        PatchMode::Stage => (LineKind::Removed, LineKind::Added),
        PatchMode::Unstage | PatchMode::Discard => (LineKind::Added, LineKind::Removed),
    };
    let mut selection = picked.clone();
    for (hunk, h) in file.hunks().iter().enumerate() {
        loop {
            // The lines on the side the patch changes, and which of them can still leave it.
            let side: Vec<(LineId, bool, bool)> = h
                .lines
                .iter()
                .enumerate()
                .map(|(line, l)| (LineId { hunk, line }, l))
                .filter(|(id, l)| {
                    l.kind == LineKind::Context || (l.kind == joins) == selection.contains(*id)
                })
                .map(|(id, l)| (id, l.no_newline_at_eof, l.kind == leaves))
                .collect();
            let Some(at) = side
                .iter()
                .enumerate()
                .position(|(at, (_, unterminated, _))| *unterminated && at + 1 < side.len())
            else {
                break;
            };
            let partner = side.iter().skip(at).find(|(_, _, can_leave)| *can_leave);
            let Some((id, _, _)) = partner else { break };
            selection.insert(*id);
        }
    }
    selection
}

/// A one-hunk file of `lines`: each its kind and whether it lacks a final newline.
fn hunk_of(lines: &[(LineKind, bool)]) -> FileDiff {
    let mut text = b"--- a/f\n+++ b/f\n".to_vec();
    let on = |kind| {
        lines
            .iter()
            .filter(|(k, _)| *k == LineKind::Context || *k == kind)
            .count()
    };
    text.extend(
        format!(
            "@@ -1,{} +1,{} @@\n",
            on(LineKind::Removed),
            on(LineKind::Added)
        )
        .bytes(),
    );
    for (kind, unterminated) in lines {
        text.extend_from_slice(match kind {
            LineKind::Context => b" x\n",
            LineKind::Added => b"+x\n",
            LineKind::Removed => b"-x\n",
        });
        if *unterminated {
            text.extend_from_slice(b"\\ No newline at end of file\n");
        }
    }
    file(&text)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(4096))]

    #[test]
    fn eof_partners_are_those_found_one_by_one(
        lines in prop::collection::vec(
            (
                prop::sample::select(vec![LineKind::Context, LineKind::Added, LineKind::Removed]),
                prop::bool::weighted(0.2),
                any::<bool>(),
            ),
            1..14,
        ),
    ) {
        let diff = hunk_of(&lines.iter().map(|&(kind, end, _)| (kind, end)).collect::<Vec<_>>());
        prop_assert_eq!(diff.hunks()[0].lines.len(), lines.len());
        let picked: LineSelection = lines
            .iter()
            .enumerate()
            .filter(|(_, (kind, _, picked))| *picked && *kind != LineKind::Context)
            .map(|(line, _)| LineId { hunk: 0, line })
            .collect();
        for mode in [PatchMode::Stage, PatchMode::Unstage, PatchMode::Discard] {
            prop_assert_eq!(
                picked.with_eof_partners(&diff, mode),
                partners_one_by_one(&diff, &picked, mode),
                "{:?}", mode
            );
        }
    }
}

/// Discarding the last line of a file without a final newline takes every line that came
/// after it along. The diff view does this on each click, and it read the whole hunk again
/// for each of them (minutes for 20,000 lines).
#[test]
fn a_rewritten_file_without_a_final_newline_completes_in_linear_time() {
    const ADDED: usize = 20_000;
    let mut lines = vec![(LineKind::Removed, true)];
    lines.resize(1 + ADDED, (LineKind::Added, false));
    let diff = hunk_of(&lines);
    let started = Instant::now();
    let completed = ids(&[(0, 0)]).with_eof_partners(&diff, PatchMode::Discard);
    let took = started.elapsed();
    assert_eq!(completed.len(), 1 + ADDED);
    assert!(took < Duration::from_secs(2), "{ADDED} lines took {took:?}");
}
