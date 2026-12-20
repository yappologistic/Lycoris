//! What the lane layout costs on histories with many lanes open at once: the time to lay
//! out a page of 500 commits, and the bytes the list keeps per row. Ignored by default; run
//! with `--ignored --nocapture` to print the numbers.
//!
//! The history is `lanes` feature branches forked from consecutive commits of main and
//! merged one after another, repeated until it has `ROWS` commits: every branch's line
//! runs from its merge down to its own fork point, so `lanes` lines run side by side
//! through most rows.

use std::time::{Duration, Instant};

use bstr::BString;
use lycoris_git::{CommitSummary, Oid, Signature};

use super::passing::CHECKPOINT_ROWS;
use super::{Checkpoints, Edge, GraphRow, LaneLayout};

/// Commits in each measured history.
const ROWS: usize = 20_000;
/// Commits per page, as the list reads them.
const PAGE: usize = 500;
/// Commits on each feature branch.
const BRANCH_COMMITS: usize = 3;

fn id(n: usize) -> Oid {
    format!("{n:040x}").parse().unwrap()
}

fn commit(oid: usize, parents: &[usize]) -> CommitSummary {
    CommitSummary {
        oid: id(oid),
        parents: parents.iter().map(|&parent| id(parent)).collect(),
        summary: BString::from("work"),
        author: Signature {
            name: "A".into(),
            email: "a@example.invalid".into(),
            time: 0,
            offset_seconds: 0,
        },
        refs: Vec::new(),
    }
}

/// `lanes` parallel branches per block, blocks stacked until `ROWS` commits, in the
/// order `git log --topo-order` shows them (each merge, then its branch, then main's
/// fork points below every merge).
pub(super) fn parallel_branches(lanes: usize) -> Vec<CommitSummary> {
    let mut next = 1usize;
    let mut take = || {
        next += 1;
        next
    };
    let mut rows = Vec::with_capacity(ROWS + lanes * (BRANCH_COMMITS + 2));
    // The commit the current block's newest merge continues from: allocated before it
    // is shown, since children come first.
    let mut top = take();
    while rows.len() < ROWS {
        let bases: Vec<usize> = (0..lanes).map(|_| take()).collect();
        let below = take();
        let mut merge = top;
        for branch in (0..lanes).rev() {
            let first_parent = if branch == 0 {
                bases[lanes - 1]
            } else {
                take()
            };
            let mut tip = take();
            rows.push(commit(merge, &[first_parent, tip]));
            for step in 0..BRANCH_COMMITS {
                let parent = if step + 1 == BRANCH_COMMITS {
                    bases[branch]
                } else {
                    take()
                };
                rows.push(commit(tip, &[parent]));
                tip = parent;
            }
            merge = first_parent;
        }
        for index in (0..lanes).rev() {
            let parent = if index == 0 { below } else { bases[index - 1] };
            rows.push(commit(bases[index], &[parent]));
        }
        top = below;
    }
    rows.push(commit(top, &[]));
    rows
}

#[test]
#[ignore = "prints measurements; run with --ignored --nocapture"]
#[expect(
    clippy::cast_precision_loss,
    reason = "averages printed for a person; counts far below 2^52"
)]
fn measure_layout_cost_with_many_lanes() {
    for lanes in [20, 100, 1_000] {
        let commits = parallel_branches(lanes);
        // As the list lays rows out outside the tests: only the rows' own lines are built.
        let mut layout = LaneLayout::new(None);
        let mut checkpoints = Checkpoints::default();
        let mut rows: Vec<GraphRow> = Vec::with_capacity(commits.len());
        let started = Instant::now();
        let mut slowest = Duration::ZERO;
        for page in commits.chunks(PAGE) {
            let page_started = Instant::now();
            for commit in page {
                checkpoints.note(rows.len(), || layout.open_lanes());
                rows.push(GraphRow::from(&layout.push(commit)));
            }
            slowest = slowest.max(page_started.elapsed());
        }
        let elapsed = started.elapsed();
        let pages = commits.len().div_ceil(PAGE);
        let edges: usize = rows.iter().map(|row| row.edges.len()).sum();
        let kept = edges * size_of::<Edge>() + checkpoints.bytes();
        // Every line crossing every row, and what the old rule kept of them: the lines
        // with an end in the first 12 columns.
        let mut full = LaneLayout::keeping_all(None);
        let (mut all_lines, mut old_kept) = (0, 0);
        for commit in &commits {
            let row = full.push(commit);
            all_lines += row.edges.len();
            old_kept += row.edges.iter().filter(|e| e.from.min(e.to) < 12).count();
        }
        // Rebuilding the lanes passing through a screenful of rows, as each frame does,
        // at the start of a checkpoint's rows and at their end (the longest replay).
        let mut frame = Duration::ZERO;
        for start in [CHECKPOINT_ROWS * 4, CHECKPOINT_ROWS * 5 - 41] {
            let frame_started = Instant::now();
            let passing = checkpoints.passing(start..start + 40, 0..40, |index| rows.get(index));
            frame = frame.max(frame_started.elapsed());
            assert_ne!(passing.row(start + 10), []);
        }
        let per_row = |bytes: usize| bytes as f64 / rows.len() as f64;
        println!(
            "lanes {lanes:>5}: {count} rows, layout {avg:.2} ms/page (slowest {slow:.2} ms), \
             frame rebuild {frame_us} us; graph lines kept {kept} B ({kept_row:.1} B/row) vs \
             all lines stored {full_bytes} B ({full_row:.1} B/row); the old 12-column rule \
             kept {old_kept} of {all_lines} lines ({old_row:.1} B/row)",
            count = rows.len(),
            avg = elapsed.as_secs_f64() * 1_000. / pages as f64,
            slow = slowest.as_secs_f64() * 1_000.,
            frame_us = frame.as_micros(),
            kept_row = per_row(kept),
            full_bytes = all_lines * size_of::<Edge>(),
            full_row = per_row(all_lines * size_of::<Edge>()),
            old_row = per_row(old_kept * size_of::<Edge>()),
        );
    }
}
