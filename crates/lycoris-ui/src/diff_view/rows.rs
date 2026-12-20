//! The diff view's rows: a file's diff flattened into the list the view scrolls, for either
//! layout, with the context lines the caller supplied between hunks.
//!
//! Pure data, no GPUI: building rows is linear in the number of lines and runs whenever the
//! file, the layout or the revealed context changes.

use std::ops::Range;

use gpui::SharedString;
use lycoris_diff::{FileDiff, Hunk, LineId, LineKind};

use super::annotations::AnnotationId;

/// How many hidden lines one click on an expand affordance reveals.
pub(crate) const CONTEXT_STEP: u32 = 20;

/// Unified (one column) or split (old and new side by side).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DiffLayout {
    /// One column; removed lines above their added replacements.
    #[default]
    Unified,
    /// Old on the left, new on the right; changed lines paired up.
    Split,
}

/// One row of the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Row {
    /// A one-line notice above the first hunk (index into the view's notices).
    Notice(usize),
    /// A hunk header.
    Hunk(usize),
    /// Unified layout: one line of a hunk.
    Line(LineId),
    /// Split layout: the old and new line shown side by side (indices into the hunk's
    /// lines; a context line fills both sides with the same index).
    Pair {
        hunk: usize,
        old: Option<usize>,
        new: Option<usize>,
    },
    /// A revealed context line of a gap (index into the gap's lines).
    Context { gap: usize, index: usize },
    /// The expand affordance after the last hunk.
    TrailingExpand,
    /// A line of content the parser kept raw (index into its lines).
    Raw(usize),
    /// An annotation's block below the line before it (the caller's annotation id).
    Block(AnnotationId),
}

impl Row {
    /// Whether the keyboard cursor can rest on this row.
    pub(crate) fn is_line(self) -> bool {
        matches!(self, Row::Line(_) | Row::Pair { .. } | Row::Context { .. })
    }

    /// The changed lines this row shows (none for context and non-line rows).
    pub(crate) fn changed_lines(self, file: &FileDiff) -> impl Iterator<Item = LineId> {
        let ids: [Option<LineId>; 2] = match self {
            Row::Line(id) => [Some(id), None],
            Row::Pair { hunk, old, new } if old != new => [
                old.map(|line| LineId { hunk, line }),
                new.map(|line| LineId { hunk, line }),
            ],
            _ => [None, None],
        };
        let hunks = file.hunks();
        ids.into_iter().flatten().filter(move |id| {
            hunks
                .get(id.hunk)
                .and_then(|hunk| hunk.lines.get(id.line))
                .is_some_and(|line| line.kind.is_change())
        })
    }

    /// The hunk this row belongs to, for line rows and headers.
    pub(crate) fn hunk(self) -> Option<usize> {
        match self {
            Row::Hunk(hunk) | Row::Pair { hunk, .. } => Some(hunk),
            Row::Line(id) => Some(id.hunk),
            _ => None,
        }
    }
}

/// The unchanged lines between two hunks (or before the first, or after the last) that the
/// diff does not show, and the ones the caller revealed so far.
///
/// Gap `i` lies before hunk `i`; gap `hunks.len()` follows the last hunk. Lines of a gap
/// before a hunk are revealed upwards from that hunk; lines of the trailing gap downwards
/// from the last hunk.
#[derive(Clone, Debug, Default)]
pub(crate) struct Gap {
    /// The revealed lines, top to bottom.
    pub(crate) lines: Vec<SharedString>,
    /// New-side line number of `lines[0]` (or where it will be).
    pub(crate) first_new: u32,
    /// Old-side line number minus new-side line number, constant across the gap.
    pub(crate) old_offset: i64,
    /// Lines still hidden; `None` when unknown (the end of the file was never reported).
    pub(crate) hidden: Option<u32>,
}

impl Gap {
    /// The old-side line number of revealed line `index`.
    pub(crate) fn old_line(&self, index: usize) -> u32 {
        let new = i64::from(self.new_line(index));
        u32::try_from(new + self.old_offset).unwrap_or(0)
    }

    /// The new-side line number of revealed line `index`.
    pub(crate) fn new_line(&self, index: usize) -> u32 {
        self.first_new
            .saturating_add(u32::try_from(index).unwrap_or(u32::MAX))
    }

    /// Whether more lines can be revealed.
    pub(crate) fn can_expand(&self) -> bool {
        self.hidden != Some(0)
    }
}

/// What the caller is asked for when the user expands a gap.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextRequest {
    /// The gap: `i` is the gap before hunk `i`, the hunk count is the gap after the last.
    pub gap: usize,
    /// The 1-based new-side line numbers wanted.
    pub new_lines: Range<u32>,
    /// The same lines' 1-based old-side numbers (context is the same on both sides).
    pub old_lines: Range<u32>,
}

/// First and last new-side line numbers a hunk covers. A hunk without new lines covers
/// nothing and sits after line `start`: `first` is then `start + 1` and `last` is `start`.
pub(crate) fn new_bounds(hunk: &Hunk) -> (u32, u32) {
    side_bounds(hunk.new.start, hunk.new.count)
}

fn old_bounds(hunk: &Hunk) -> (u32, u32) {
    side_bounds(hunk.old.start, hunk.old.count)
}

fn side_bounds(start: u32, count: u32) -> (u32, u32) {
    if count == 0 {
        (start.saturating_add(1), start)
    } else {
        (start, start.saturating_add(count - 1))
    }
}

/// The gaps of `file`, nothing revealed. `new_line_count` (the new side's length, when the
/// caller knows it) sizes the trailing gap.
pub(crate) fn gaps(file: &FileDiff, new_line_count: Option<u32>) -> Vec<Gap> {
    let hunks = file.hunks();
    let mut gaps = Vec::with_capacity(hunks.len() + 1);
    let mut previous_last = 0;
    for hunk in hunks {
        let (first_new, last_new) = new_bounds(hunk);
        let (first_old, _) = old_bounds(hunk);
        gaps.push(Gap {
            lines: Vec::new(),
            first_new,
            old_offset: i64::from(first_old) - i64::from(first_new),
            hidden: Some(first_new.saturating_sub(previous_last + 1)),
        });
        previous_last = last_new.max(previous_last);
    }
    let trailing = hunks.last().map_or(
        Gap {
            hidden: Some(0),
            ..Gap::default()
        },
        |last| {
            let (_, last_new) = new_bounds(last);
            let (_, last_old) = old_bounds(last);
            Gap {
                lines: Vec::new(),
                first_new: last_new + 1,
                old_offset: i64::from(last_old) - i64::from(last_new),
                hidden: trailing_hidden(last, new_line_count),
            }
        },
    );
    gaps.push(trailing);
    gaps
}

/// How many lines follow `last`, the file's last hunk, on the new side: known from
/// `new_line_count`, or zero when the old side was empty (a created file, or one that had no
/// lines), because then the hunk holds every line of the new file. `None` when unknown.
pub(crate) fn trailing_hidden(last: &Hunk, new_line_count: Option<u32>) -> Option<u32> {
    let (_, last_new) = new_bounds(last);
    match new_line_count {
        Some(count) => Some(count.saturating_sub(last_new)),
        None if last.old.start == 0 && last.old.count == 0 => Some(0),
        None => None,
    }
}

/// The request that reveals the next [`CONTEXT_STEP`] lines of gap `index`, or `None` when
/// nothing is left to reveal.
pub(crate) fn next_request(gaps: &[Gap], index: usize) -> Option<ContextRequest> {
    let gap = gaps.get(index)?;
    if !gap.can_expand() {
        return None;
    }
    let trailing = index + 1 == gaps.len();
    let new_lines = if trailing {
        let start = gap.new_line(gap.lines.len());
        let count = gap
            .hidden
            .map_or(CONTEXT_STEP, |hidden| hidden.min(CONTEXT_STEP));
        start..start + count
    } else {
        // Revealed lines sit directly above the hunk; reveal upwards from the topmost one.
        let end = gap.first_new;
        let count = gap.hidden?.min(CONTEXT_STEP);
        end.saturating_sub(count)..end
    };
    if new_lines.is_empty() {
        return None;
    }
    let shift = |line: u32| u32::try_from(i64::from(line) + gap.old_offset).unwrap_or(0);
    Some(ContextRequest {
        gap: index,
        old_lines: shift(new_lines.start)..shift(new_lines.end),
        new_lines,
    })
}

/// Adds lines the caller supplied for gap `index` starting at new-side line `first_new`.
/// Lines that are not adjacent to what is already revealed are ignored, as are lines past
/// what the gap can hold. Returns whether anything changed.
///
/// For the trailing gap, fewer lines than `requested` means the file ended there.
pub(crate) fn reveal(
    gaps: &mut [Gap],
    index: usize,
    first_new: u32,
    lines: Vec<SharedString>,
    requested: u32,
) -> bool {
    let count = gaps.len();
    let Some(gap) = gaps.get_mut(index) else {
        return false;
    };
    if lines.is_empty() && index + 1 != count {
        return false;
    }
    let supplied = u32::try_from(lines.len()).unwrap_or(u32::MAX);
    if index + 1 == count {
        if first_new != gap.new_line(gap.lines.len()) {
            return false;
        }
        let take = gap.hidden.map_or(supplied, |hidden| hidden.min(supplied));
        gap.lines.extend(lines.into_iter().take(take as usize));
        gap.hidden = match gap.hidden {
            _ if supplied < requested => Some(0),
            Some(hidden) => Some(hidden - take),
            None => None,
        };
        true
    } else {
        let Some(hidden) = gap.hidden else {
            return false;
        };
        if first_new.saturating_add(supplied) != gap.first_new || supplied > hidden {
            return false;
        }
        let mut revealed = lines;
        revealed.append(&mut gap.lines);
        gap.lines = revealed;
        gap.first_new = first_new;
        gap.hidden = Some(hidden - supplied);
        true
    }
}

/// The rows of `file` in `layout`. `notices` is how many notice rows go first.
pub(crate) fn build(file: &FileDiff, layout: DiffLayout, gaps: &[Gap], notices: usize) -> Vec<Row> {
    let hunks = file.hunks();
    let lines: usize = hunks.iter().map(|hunk| hunk.lines.len() + 1).sum();
    let revealed: usize = gaps.iter().map(|gap| gap.lines.len()).sum();
    let mut rows = Vec::with_capacity(notices + lines + revealed + 1);
    rows.extend((0..notices).map(Row::Notice));
    for (index, hunk) in hunks.iter().enumerate() {
        if let Some(gap) = gaps.get(index) {
            rows.extend((0..gap.lines.len()).map(|line| Row::Context {
                gap: index,
                index: line,
            }));
        }
        rows.push(Row::Hunk(index));
        match layout {
            DiffLayout::Unified => rows
                .extend((0..hunk.lines.len()).map(|line| Row::Line(LineId { hunk: index, line }))),
            DiffLayout::Split => rows.extend(hunk.split_rows().into_iter().map(|row| Row::Pair {
                hunk: index,
                old: row.old,
                new: row.new,
            })),
        }
    }
    if !hunks.is_empty()
        && let Some(trailing) = gaps.last()
    {
        let gap = gaps.len() - 1;
        rows.extend((0..trailing.lines.len()).map(|index| Row::Context { gap, index }));
        if trailing.can_expand() {
            rows.push(Row::TrailingExpand);
        }
    }
    rows
}

/// For each hunk, the row index that shows each of its lines (in split layout a removed and
/// an added line share a row).
pub(crate) fn line_rows(rows: &[Row], file: &FileDiff) -> Vec<Vec<usize>> {
    let mut map: Vec<Vec<usize>> = file
        .hunks()
        .iter()
        .map(|hunk| vec![usize::MAX; hunk.lines.len()])
        .collect();
    for (index, row) in rows.iter().enumerate() {
        let (hunk, lines) = match *row {
            Row::Line(id) => (id.hunk, [Some(id.line), None]),
            Row::Pair { hunk, old, new } => (hunk, [old, new]),
            _ => continue,
        };
        if let Some(slots) = map.get_mut(hunk) {
            for line in lines.into_iter().flatten() {
                if let Some(slot) = slots.get_mut(line) {
                    *slot = index;
                }
            }
        }
    }
    map
}

/// One step of turning one row list into another: rows `old` (indices into the old list)
/// are replaced by `inserted` new rows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Splice {
    pub(crate) old: Range<usize>,
    pub(crate) inserted: usize,
}

/// The splices that turn `old` into `new`, in order, touching as few rows as it can.
///
/// The common prefix and suffix are kept. Between them, block rows are free to come and go
/// (each one removed or inserted on its own), so changing annotations never replaces the
/// code rows around a block, and the list keeps their measured heights and the scroll
/// position on them. Any other difference (context revealed between hunks) replaces the
/// rest of the middle in one splice.
pub(crate) fn splice_ops(old: &[Row], new: &[Row]) -> Vec<Splice> {
    let prefix = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let max_suffix = old.len().min(new.len()) - prefix;
    let suffix = old
        .iter()
        .rev()
        .zip(new.iter().rev())
        .take(max_suffix)
        .take_while(|(a, b)| a == b)
        .count();
    let old_middle = old.get(prefix..old.len() - suffix).unwrap_or_default();
    let new_middle = new.get(prefix..new.len() - suffix).unwrap_or_default();

    let mut ops: Vec<Splice> = Vec::new();
    let mut push = |at: usize, removed: usize, inserted: usize| {
        if let Some(last) = ops.last_mut()
            && last.old.end == at
        {
            last.old.end += removed;
            last.inserted += inserted;
        } else {
            ops.push(Splice {
                old: at..at + removed,
                inserted,
            });
        }
    };
    let (mut i, mut j) = (0, 0);
    while i < old_middle.len() || j < new_middle.len() {
        match (old_middle.get(i), new_middle.get(j)) {
            (Some(a), Some(b)) if a == b => {
                i += 1;
                j += 1;
            }
            (Some(Row::Block(_)), _) => {
                push(prefix + i, 1, 0);
                i += 1;
            }
            (_, Some(Row::Block(_))) => {
                push(prefix + i, 0, 1);
                j += 1;
            }
            _ => {
                push(prefix + i, old_middle.len() - i, new_middle.len() - j);
                break;
            }
        }
    }
    ops
}

/// Where row `row` of the old list is after `ops` ([`splice_ops`]): moved by the rows
/// inserted and removed before it (rows inserted at its index go before it), or, when it
/// was removed, the first row that replaced it.
pub(crate) fn shift_row(ops: &[Splice], row: usize) -> usize {
    let mut delta: isize = 0;
    for op in ops {
        if op.old.end <= row {
            delta += op.inserted.cast_signed() - op.old.len().cast_signed();
        } else if op.old.contains(&row) {
            return (op.old.start.cast_signed() + delta).max(0).cast_unsigned();
        } else {
            break;
        }
    }
    (row.cast_signed() + delta).max(0).cast_unsigned()
}

/// The number of changed lines in each hunk.
pub(crate) fn changed_counts(file: &FileDiff) -> Vec<usize> {
    file.hunks()
        .iter()
        .map(|hunk| {
            hunk.lines
                .iter()
                .filter(|line| line.kind != LineKind::Context)
                .count()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use lycoris_diff::parse;

    use super::*;

    fn file(diff: &str) -> FileDiff {
        parse(diff.as_bytes()).files.remove(0)
    }

    const TWO_HUNKS: &str = "\
diff --git a/f b/f
--- a/f
+++ b/f
@@ -10,3 +10,3 @@ fn a
 one
-two
+TWO
 three
@@ -40,2 +40,3 @@
 four
+five
 six
";

    #[test]
    fn unified_rows_put_headers_before_lines() {
        let file = file(TWO_HUNKS);
        let gaps = gaps(&file, None);
        let rows = build(&file, DiffLayout::Unified, &gaps, 1);
        assert_eq!(rows.len(), 1 + 1 + 4 + 1 + 3 + 1);
        assert_eq!(rows[0], Row::Notice(0));
        assert_eq!(rows[1], Row::Hunk(0));
        assert_eq!(rows[3], Row::Line(LineId { hunk: 0, line: 1 }));
        assert_eq!(rows[6], Row::Hunk(1));
        assert_eq!(*rows.last().unwrap(), Row::TrailingExpand);
    }

    #[test]
    fn split_rows_pair_changes() {
        let file = file(TWO_HUNKS);
        let rows = build(&file, DiffLayout::Split, &gaps(&file, Some(42)), 0);
        assert_eq!(
            rows[2],
            Row::Pair {
                hunk: 0,
                old: Some(1),
                new: Some(2)
            }
        );
        let ids: Vec<_> = rows[2].changed_lines(&file).collect();
        assert_eq!(
            ids,
            [LineId { hunk: 0, line: 1 }, LineId { hunk: 0, line: 2 }]
        );
        assert_eq!(rows[1].changed_lines(&file).count(), 0, "context pair");
        assert_ne!(
            *rows.last().unwrap(),
            Row::TrailingExpand,
            "file ends at 42"
        );
        let map = line_rows(&rows, &file);
        assert_eq!(map[0][1], map[0][2], "removed and added share a row");
    }

    #[test]
    fn a_created_file_has_nothing_to_expand_below() {
        let file = file(
            "\
diff --git a/new.rs b/new.rs
new file mode 100644
--- /dev/null
+++ b/new.rs
@@ -0,0 +1,2 @@
+one
+two
",
        );
        let gaps = gaps(&file, None);
        assert_eq!(gaps[1].hidden, Some(0), "the hunk is the whole file");
        let rows = build(&file, DiffLayout::Unified, &gaps, 0);
        assert_ne!(*rows.last().unwrap(), Row::TrailingExpand);
    }

    #[test]
    fn gaps_count_hidden_lines_on_the_new_side() {
        let file = file(TWO_HUNKS);
        let gaps = gaps(&file, Some(50));
        assert_eq!(gaps.len(), 3);
        assert_eq!(gaps[0].hidden, Some(9), "lines 1-9 before the first hunk");
        assert_eq!(gaps[1].hidden, Some(27), "lines 13-39 between the hunks");
        assert_eq!(gaps[2].hidden, Some(8), "lines 43-50 after the last hunk");
        assert_eq!(gaps[2].first_new, 43);
        assert_eq!(gaps[2].old_offset, -1, "old side is one line shorter");
    }

    #[test]
    fn expanding_a_gap_reveals_upwards_from_its_hunk() {
        let file = file(TWO_HUNKS);
        let mut gaps = gaps(&file, None);
        let request = next_request(&gaps, 1).unwrap();
        assert_eq!(request.new_lines, 20..40);
        assert_eq!(request.old_lines, 20..40);
        let lines: Vec<SharedString> = (20..40).map(|n| n.to_string().into()).collect();
        assert!(reveal(&mut gaps, 1, 20, lines, 20));
        assert_eq!(gaps[1].hidden, Some(7));
        assert_eq!(gaps[1].new_line(0), 20);
        let request = next_request(&gaps, 1).unwrap();
        assert_eq!(request.new_lines, 13..20, "only what is left");
        assert!(
            !reveal(&mut gaps, 1, 12, vec!["x".into()], 1),
            "not adjacent"
        );
        let rest: Vec<SharedString> = (13..20).map(|n| n.to_string().into()).collect();
        assert!(reveal(&mut gaps, 1, 13, rest, 7));
        assert!(next_request(&gaps, 1).is_none());

        let rows = build(&file, DiffLayout::Unified, &gaps, 0);
        assert_eq!(rows[5], Row::Context { gap: 1, index: 0 });
        assert_eq!(
            rows[5 + 27],
            Row::Hunk(1),
            "revealed lines sit above the header"
        );
    }

    #[test]
    fn the_trailing_gap_ends_when_the_caller_runs_out_of_lines() {
        let file = file(TWO_HUNKS);
        let mut gaps = gaps(&file, None);
        let request = next_request(&gaps, 2).unwrap();
        assert_eq!(request.new_lines, 43..63);
        assert!(reveal(&mut gaps, 2, 43, vec!["a".into(), "b".into()], 20));
        assert_eq!(gaps[2].hidden, Some(0));
        assert!(next_request(&gaps, 2).is_none());
        let rows = build(&file, DiffLayout::Unified, &gaps, 0);
        assert_eq!(*rows.last().unwrap(), Row::Context { gap: 2, index: 1 });
        assert_eq!(gaps[2].old_line(1), 43);
    }

    /// Code rows `0..n` of hunk 0 with blocks after the given rows.
    fn with_blocks(n: usize, blocks: &[(usize, AnnotationId)]) -> Vec<Row> {
        let mut rows = Vec::new();
        for line in 0..n {
            rows.push(Row::Line(LineId { hunk: 0, line }));
            rows.extend(
                blocks
                    .iter()
                    .filter(|(after, _)| *after == line)
                    .map(|(_, id)| Row::Block(*id)),
            );
        }
        rows
    }

    /// Applies `ops` to `old` the way the list applies them (from the end), standing in new
    /// rows from `new` (so the result must equal `new`).
    fn apply(old: &[Row], new: &[Row], ops: &[Splice]) -> Vec<Row> {
        let mut starts = Vec::new();
        let mut delta = 0_isize;
        for op in ops {
            starts.push(op.old.start.checked_add_signed(delta).unwrap());
            delta += op.inserted.cast_signed() - op.old.len().cast_signed();
        }
        let mut rows = old.to_vec();
        for (op, start) in ops.iter().zip(starts).rev() {
            rows.splice(op.old.clone(), new[start..start + op.inserted].to_vec());
        }
        rows
    }

    #[test]
    fn scattered_blocks_splice_alone_and_leave_the_code_rows() {
        let old = with_blocks(100, &[(10, 1), (50, 2)]);
        let new = with_blocks(100, &[(5, 7), (10, 1), (60, 8), (90, 9)]);
        let ops = splice_ops(&old, &new);
        // Block 2 (old row 52) goes, three blocks come; nothing else is touched.
        assert_eq!(
            ops,
            [
                Splice {
                    old: 6..6,
                    inserted: 1
                },
                Splice {
                    old: 52..53,
                    inserted: 0
                },
                Splice {
                    old: 63..63,
                    inserted: 1
                },
                Splice {
                    old: 93..93,
                    inserted: 1
                },
            ]
        );
        assert_eq!(apply(&old, &new, &ops), new);
        assert_eq!(shift_row(&ops, 3), 3, "before every splice");
        assert_eq!(
            shift_row(&ops, 6),
            7,
            "a block inserted at its index goes before it"
        );
        assert_eq!(shift_row(&ops, 60), 60, "one in, one out before it");
        assert_eq!(shift_row(&ops, 99), 101);
    }

    #[test]
    fn a_block_replaced_on_the_same_line_is_one_splice() {
        let old = with_blocks(20, &[(4, 1)]);
        let new = with_blocks(20, &[(4, 2)]);
        let ops = splice_ops(&old, &new);
        assert_eq!(
            ops,
            [Splice {
                old: 5..6,
                inserted: 1
            }]
        );
        assert_eq!(apply(&old, &new, &ops), new);
        assert_eq!(
            shift_row(&ops, 5),
            5,
            "a removed row maps to what replaced it"
        );
        assert!(splice_ops(&new, &new).is_empty(), "nothing changed");
    }

    #[test]
    fn other_changes_replace_the_middle_in_one_splice() {
        let file = file(TWO_HUNKS);
        let mut gaps = gaps(&file, None);
        let old = build(&file, DiffLayout::Unified, &gaps, 0);
        let lines: Vec<SharedString> = (20..40).map(|n| n.to_string().into()).collect();
        assert!(reveal(&mut gaps, 1, 20, lines, 20));
        let new = build(&file, DiffLayout::Unified, &gaps, 0);
        let ops = splice_ops(&old, &new);
        assert_eq!(
            ops,
            [Splice {
                old: 5..5,
                inserted: 20
            }],
            "context above hunk 1"
        );
        assert_eq!(apply(&old, &new, &ops), new);
        assert_eq!(shift_row(&ops, 5), 25, "hunk 1's header moves down");
    }

    #[test]
    fn a_hunk_without_new_lines_sits_after_its_start() {
        let file = file("--- a/f\n+++ b/f\n@@ -5,2 +4,0 @@\n-x\n-y\n");
        let gaps = gaps(&file, Some(10));
        assert_eq!(new_bounds(&file.hunks()[0]), (5, 4));
        assert_eq!(gaps[0].hidden, Some(4));
        assert_eq!(gaps[1].hidden, Some(6));
        assert_eq!(gaps[1].first_new, 5);
        assert_eq!(gaps[1].old_line(0), 7);
    }

    mod proptests {
        use std::fmt::Write as _;

        use proptest::prelude::*;

        use super::*;

        /// Generates a valid multi-hunk unified diff with arbitrary gaps and line kinds.
        fn multi_hunk_spec() -> impl Strategy<Value = (FileDiff, u32)> {
            prop::collection::vec((0u32..=25, prop::collection::vec(0u8..3, 1..=14)), 1..=5)
                .prop_map(|hunk_specs| {
                    let mut raw =
                        String::from("diff --git a/f.rs b/f.rs\n--- a/f.rs\n+++ b/f.rs\n");
                    let mut old_cur = 1u32;
                    let mut new_cur = 1u32;
                    for (h, (gap_len, kinds)) in hunk_specs.into_iter().enumerate() {
                        let step = if h == 0 { gap_len } else { gap_len.max(1) };
                        old_cur += step;
                        new_cur += step;
                        let mut old_count = 0u32;
                        let mut new_count = 0u32;
                        let mut body = String::new();
                        for (idx, kind) in kinds.into_iter().enumerate() {
                            match kind {
                                0 => {
                                    old_count += 1;
                                    new_count += 1;
                                    writeln!(body, " ctx_{h}_{idx}").unwrap();
                                }
                                1 => {
                                    old_count += 1;
                                    writeln!(body, "-del_{h}_{idx}").unwrap();
                                }
                                _ => {
                                    new_count += 1;
                                    writeln!(body, "+add_{h}_{idx}").unwrap();
                                }
                            }
                        }
                        let old_start = if old_count == 0 { old_cur - 1 } else { old_cur };
                        let new_start = if new_count == 0 { new_cur - 1 } else { new_cur };
                        writeln!(
                            raw,
                            "@@ -{old_start},{old_count} +{new_start},{new_count} @@"
                        )
                        .unwrap();
                        raw.push_str(&body);
                        old_cur += old_count;
                        new_cur += new_count;
                    }
                    let total_new = new_cur + 10;
                    (parse(raw.as_bytes()).files.remove(0), total_new)
                })
        }

        proptest! {
            #![proptest_config(ProptestConfig {
                cases: 64,
                failure_persistence: None,
                ..ProptestConfig::default()
            })]

            #[test]
            fn diff_row_mapping_keeps_old_and_new_line_numbers_consistent_across_layouts_and_gaps(
                (file, total_new) in multi_hunk_spec(),
                expands in prop::collection::vec(0usize..8, 0..=6),
            ) {
                let mut g = gaps(&file, Some(total_new));
                for &idx in &expands {
                    let gap_idx = idx % g.len();
                    if let Some(req) = next_request(&g, gap_idx) {
                        let count = req.new_lines.end - req.new_lines.start;
                        let supplied: Vec<SharedString> = (req.new_lines.start..req.new_lines.end)
                            .map(|n| SharedString::from(format!("ctx {n}")))
                            .collect();
                        let old_rows = build(&file, DiffLayout::Unified, &g, 0);
                        prop_assert!(reveal(&mut g, gap_idx, req.new_lines.start, supplied, count));
                        let new_rows = build(&file, DiffLayout::Unified, &g, 0);
                        let ops = splice_ops(&old_rows, &new_rows);
                        prop_assert_eq!(apply(&old_rows, &new_rows, &ops), new_rows);
                    }
                }

                for layout in [DiffLayout::Unified, DiffLayout::Split] {
                    let rows = build(&file, layout, &g, 0);
                    let map = line_rows(&rows, &file);

                    // Every hunk line is mapped to an exact row showing it.
                    for (h_idx, hunk) in file.hunks().iter().enumerate() {
                        for (l_idx, line) in hunk.lines.iter().enumerate() {
                            let row_idx = map[h_idx][l_idx];
                            prop_assert!(row_idx < rows.len());
                            match rows[row_idx] {
                                Row::Line(id) => {
                                    prop_assert_eq!(id, LineId { hunk: h_idx, line: l_idx });
                                }
                                Row::Pair { hunk: ph, old, new } => {
                                    prop_assert_eq!(ph, h_idx);
                                    match line.kind {
                                        LineKind::Context => {
                                            prop_assert_eq!(old, Some(l_idx));
                                            prop_assert_eq!(new, Some(l_idx));
                                        }
                                        LineKind::Removed => {
                                            prop_assert_eq!(old, Some(l_idx));
                                        }
                                        LineKind::Added => {
                                            prop_assert_eq!(new, Some(l_idx));
                                        }
                                    }
                                }
                                other => prop_assert!(false, "unexpected row {other:?}"),
                            }
                        }
                    }

                    // Walking rows top-to-bottom: old and new line numbers are strictly ascending.
                    let mut prev_old: Option<u32> = None;
                    let mut prev_new: Option<u32> = None;
                    for &row in &rows {
                        let (old_n, new_n) = match row {
                            Row::Line(id) => {
                                let l = &file.hunks()[id.hunk].lines[id.line];
                                (l.old_line, l.new_line)
                            }
                            Row::Pair { hunk, old, new } => (
                                old.and_then(|l| file.hunks()[hunk].lines[l].old_line),
                                new.and_then(|l| file.hunks()[hunk].lines[l].new_line),
                            ),
                            Row::Context { gap, index } => {
                                (Some(g[gap].old_line(index)), Some(g[gap].new_line(index)))
                            }
                            _ => (None, None),
                        };
                        if let Some(o) = old_n {
                            if let Some(po) = prev_old {
                                prop_assert!(o > po, "old line numbers must strictly increase: {po} -> {o}");
                            }
                            prev_old = Some(o);
                        }
                        if let Some(n) = new_n {
                            if let Some(pn) = prev_new {
                                prop_assert!(n > pn, "new line numbers must strictly increase: {pn} -> {n}");
                            }
                            prev_new = Some(n);
                        }
                    }
                }
            }

            #[test]
            fn splice_ops_and_shift_row_preserve_surviving_code_rows_across_block_changes(
                n in 1usize..=40,
                old_blocks in prop::collection::vec((0usize..40, 1u64..10), 0..=8),
                new_blocks in prop::collection::vec((0usize..40, 1u64..10), 0..=8),
            ) {
                let norm = |blocks: Vec<(usize, u64)>| -> Vec<(usize, AnnotationId)> {
                    let mut seen = std::collections::HashSet::new();
                    blocks
                        .into_iter()
                        .filter(|(_, id)| seen.insert(*id))
                        .map(|(after, id)| (after % n, id))
                        .collect()
                };
                let old = with_blocks(n, &norm(old_blocks));
                let new = with_blocks(n, &norm(new_blocks));
                let ops = splice_ops(&old, &new);
                let applied = apply(&old, &new, &ops);
                prop_assert_eq!(applied.as_slice(), new.as_slice());
                // Every code row survives and shifts to its exact position in `new`.
                for (old_idx, row) in old.iter().enumerate() {
                    if matches!(row, Row::Line(_)) {
                        let shifted = shift_row(&ops, old_idx);
                        prop_assert_eq!(new.get(shifted), Some(row));
                    }
                }
            }
        }
    }
}
