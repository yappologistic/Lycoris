//! The loaded part of a history list: the commits of the pages read so far, each with its
//! graph cell and two marks the row and the menus need.
//!
//! - *On the current branch*: reachable from `HEAD`. Only these commits can be rewritten
//!   (reword, squash, move, drop), reset to, or amended; only the others can be cherry-picked.
//! - *Unpushed*: on the current branch but not on its upstream; the row shows an `arrow-up`.
//!
//! Both are exact over the loaded rows because pages arrive in topological order: a commit's
//! children are always loaded before it, so a single pass that hands each mark from a commit
//! to its parents has seen every path by the time it reaches a commit. The upstream mark is
//! exact while the upstream tip is an ancestor of `HEAD` (nothing to pull). When the branch
//! has diverged, the upstream tip is not in the walk, so the arrows go to the first
//! `ahead` commits of the branch, which is exact for a linear run of local commits.
//!
//! The list also keeps, per row, the pull request the commit's summary names
//! ([`summary_pull`]: `(#123)` at its end, as squash merges are titled, or `Merge pull request
//! #123 from …`), read once when the row's page is appended. The row shows it as a badge that
//! opens the pull request; no request is made for it.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use lycoris_git::{CommitSummary, LogPage, Oid};

#[cfg(test)]
use super::lanes::RowLayout;
use super::lanes::{Checkpoints, GraphRow, LaneId, LaneLayout, Passing};

/// What the marks are measured against, read from the snapshot when the list starts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct LogContext {
    /// The commit `HEAD` points at; `None` on an unborn branch.
    pub(crate) head: Option<Oid>,
    /// The current branch's upstream, when it has one that still exists.
    pub(crate) upstream: Option<UpstreamTip>,
    /// Whether the walk starts at `HEAD` (every scope but one other branch), so `HEAD` is
    /// sure to come: the graph then keeps column 0 for its lane.
    pub(crate) head_in_walk: bool,
}

/// The current branch's upstream: its tip and how many commits the branch is ahead of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct UpstreamTip {
    /// The commit the remote-tracking branch points at.
    pub(crate) oid: Oid,
    /// Commits of the branch the upstream does not have.
    pub(crate) ahead: usize,
}

/// The pull request a commit summary names: `(#123)` at its end (a squash merge's title) or
/// `Merge pull request #123 from …` at its start. `None` for anything else, a number that
/// is zero, and digits too many to be a number.
pub(crate) fn summary_pull(summary: &[u8]) -> Option<u32> {
    // Digits only: `parse` alone would take a sign.
    let number = |digits: &[u8]| -> Option<u32> {
        if !digits.iter().all(u8::is_ascii_digit) {
            return None;
        }
        let number: u32 = std::str::from_utf8(digits).ok()?.parse().ok()?;
        (number > 0).then_some(number)
    };
    if let Some(rest) = summary.strip_prefix(b"Merge pull request #") {
        let end = rest
            .iter()
            .position(|byte| !byte.is_ascii_digit())
            .unwrap_or(rest.len());
        let ends_the_word = rest.get(end).is_none_or(|byte| *byte == b' ');
        return number(rest.get(..end)?).filter(|_| ends_the_word);
    }
    let inner = summary.trim_ascii_end().strip_suffix(b")")?;
    let start = inner.windows(2).rposition(|pair| pair == b"(#")?;
    number(inner.get(start + 2..)?)
}

/// One loaded commit.
#[derive(Clone, Debug)]
pub(crate) struct Row {
    /// The commit as the list shows it.
    pub(crate) commit: CommitSummary,
    /// Its graph cell.
    pub(crate) graph: GraphRow,
    /// Whether it is reachable from `HEAD`.
    pub(crate) on_head: bool,
    /// Whether it is on the current branch but not on its upstream.
    pub(crate) unpushed: bool,
}

impl Row {
    /// Whether the commit is a merge (its summary is drawn in `text.secondary`).
    pub(crate) fn is_merge(&self) -> bool {
        self.commit.parents.len() > 1
    }
}

/// Rows per block of [`HistoryLog::graph_width_in`]: the graph's width is kept per block,
/// so it changes at most once per this many rows while the list scrolls.
pub(crate) const WIDTH_BLOCK: usize = 32;

/// The loaded rows of one history list, in walk order.
#[derive(Clone, Debug, Default)]
pub(crate) struct HistoryLog {
    context: LogContext,
    rows: Vec<Row>,
    index: HashMap<Oid, usize>,
    has_more: bool,
    lanes: LaneLayout,
    /// The lanes open every few hundred rows, to rebuild the lanes passing through the rows
    /// being drawn ([`HistoryLog::passing`]).
    checkpoints: Checkpoints,
    /// The most graph columns a row uses, per block of [`WIDTH_BLOCK`] rows.
    block_widths: Vec<u16>,
    /// Commits not loaded yet that are reachable from `HEAD` through a loaded child.
    head_frontier: HashSet<Oid>,
    /// The same for the upstream tip.
    upstream_frontier: HashSet<Oid>,
    /// Arrows still to hand out.
    unpushed_left: usize,
    /// The pull request each row's summary names, row for row; 0 for none.
    pulls: Vec<u32>,
    /// Every row's full layout, for the lane oracle (`lanes/oracle.rs`), which checks the
    /// lines the stored rows leave out too.
    #[cfg(test)]
    layouts: Vec<RowLayout>,
}

impl HistoryLog {
    /// An empty list measured against `context`; more pages are expected.
    pub(crate) fn new(context: LogContext) -> Self {
        Self {
            head_frontier: context.head.into_iter().collect(),
            upstream_frontier: context.upstream.map(|tip| tip.oid).into_iter().collect(),
            unpushed_left: context.upstream.map_or(0, |tip| tip.ahead),
            lanes: Self::lane_layout(context.head.filter(|_| context.head_in_walk)),
            context,
            has_more: true,
            ..Self::default()
        }
    }

    /// The lane layout: rows with the lines a gutter can draw; in the tests, every line, so
    /// the oracle can check the ones a stored row leaves out.
    fn lane_layout(head: Option<Oid>) -> LaneLayout {
        #[cfg(test)]
        return LaneLayout::keeping_all(head);
        #[cfg(not(test))]
        LaneLayout::new(head)
    }

    /// Appends the next page of the walk.
    pub(crate) fn append(&mut self, page: &LogPage) {
        self.rows.reserve(page.commits.len());
        for commit in &page.commits {
            let on_head = self.head_frontier.remove(&commit.oid);
            if on_head {
                self.head_frontier.extend(commit.parents.iter().copied());
            }
            let on_upstream = self.upstream_frontier.remove(&commit.oid);
            if on_upstream {
                self.upstream_frontier
                    .extend(commit.parents.iter().copied());
            }
            let unpushed = on_head
                && self.context.upstream.is_some()
                && !on_upstream
                && self.unpushed_left > 0;
            if unpushed {
                self.unpushed_left -= 1;
            }
            let row = self.rows.len();
            self.checkpoints.note(row, || self.lanes.open_lanes());
            let layout = self.lanes.push(commit);
            let width = layout.width();
            match self.block_widths.get_mut(self.rows.len() / WIDTH_BLOCK) {
                Some(block) => *block = (*block).max(width),
                None => self.block_widths.push(width),
            }
            let graph = GraphRow::from(&layout);
            #[cfg(test)]
            self.layouts.push(layout);
            self.index.insert(commit.oid, self.rows.len());
            self.pulls
                .push(summary_pull(&commit.summary).unwrap_or_default());
            self.rows.push(Row {
                commit: commit.clone(),
                graph,
                on_head,
                unpushed,
            });
        }
        self.has_more = page.has_more;
    }

    /// The pull request `commit`'s summary names: kept for a loaded row, read from the
    /// summary for a commit the list has not loaded (a search match beyond its pages).
    pub(crate) fn pull_named(&self, commit: &CommitSummary) -> Option<u64> {
        match self
            .index
            .get(&commit.oid)
            .and_then(|&row| self.pulls.get(row))
        {
            Some(&number) => (number > 0).then_some(u64::from(number)),
            None => summary_pull(&commit.summary).map(u64::from),
        }
    }

    /// What the marks are measured against.
    pub(crate) fn context(&self) -> &LogContext {
        &self.context
    }

    /// The loaded rows.
    pub(crate) fn rows(&self) -> &[Row] {
        &self.rows
    }

    /// The loaded row at `index`.
    pub(crate) fn row(&self, index: usize) -> Option<&Row> {
        self.rows.get(index)
    }

    /// How many rows are loaded.
    pub(crate) fn len(&self) -> usize {
        self.rows.len()
    }

    /// Whether more pages follow.
    pub(crate) fn has_more(&self) -> bool {
        self.has_more
    }

    /// The row of `oid`, if it is loaded.
    pub(crate) fn position(&self, oid: Oid) -> Option<usize> {
        self.index.get(&oid).copied()
    }

    /// The colour index (0 to 5) of a graph lane.
    pub(crate) fn lane_color(&self, lane: LaneId) -> usize {
        self.lanes.color(lane)
    }

    /// The most graph columns any loaded row uses.
    #[cfg(test)]
    pub(crate) fn graph_width(&self) -> u16 {
        self.lanes.width()
    }

    /// The most graph columns the rows in `rows` need, measured per block of
    /// [`WIDTH_BLOCK`] rows: every row of a block that `rows` touches counts, so the result
    /// only changes when `rows` reaches another block. At least 1, so the gutter always has
    /// a lane for the dots.
    pub(crate) fn graph_width_in(&self, rows: Range<usize>) -> u16 {
        let first = rows.start / WIDTH_BLOCK;
        let end = rows.end.div_ceil(WIDTH_BLOCK).max(first + 1);
        self.block_widths
            .get(first..end.min(self.block_widths.len()))
            .unwrap_or_default()
            .iter()
            .copied()
            .fold(1, u16::max)
    }

    /// The lanes passing straight through each loaded row of `rows`, in `columns` (the
    /// gutter's shown ones): rebuilt from the nearest checkpoint, since rows do not store
    /// them (`lanes` module docs). For the rows being drawn, once per frame.
    pub(crate) fn passing(&self, rows: Range<usize>, columns: Range<u16>) -> Passing {
        self.checkpoints.passing(rows, columns, |index| {
            self.rows.get(index).map(|row| &row.graph)
        })
    }

    /// The lane of `HEAD` and its first parents, which the graph emphasises; `None` until
    /// `HEAD` is loaded in the column kept for it.
    pub(crate) fn head_lane(&self) -> Option<LaneId> {
        self.lanes.head_lane()
    }

    /// Every loaded row's full layout, in row order.
    #[cfg(test)]
    pub(crate) fn layouts(&self) -> &[RowLayout] {
        &self.layouts
    }
}

#[cfg(test)]
mod tests {
    use bstr::BString;
    use lycoris_git::Signature;

    use super::*;

    fn oid(n: u8) -> Oid {
        format!("{n:02x}").repeat(20).parse().unwrap()
    }

    #[test]
    fn a_summary_names_its_pull_request_at_its_end_or_as_a_merge() {
        for (summary, pull) in [
            ("Fix the parser (#12)", Some(12)),
            ("Fix the parser (#12)  ", Some(12)),
            ("Revert \"Fix (#3)\" (#44)", Some(44)),
            ("Merge pull request #123 from ada/topic", Some(123)),
            ("Merge pull request #7", Some(7)),
            // Not at the end, not a number, or not this shape.
            ("Fix (#12) for real", None),
            ("Fix the parser #12", None),
            ("Fix the parser (#12", None),
            ("Fix the parser (#)", None),
            ("Fix the parser (#1a)", None),
            ("Fix the parser (#+12)", None),
            ("Fix the parser (#0)", None),
            ("Fix the parser (#99999999999)", None),
            ("Merge pull request #12a from ada/topic", None),
            ("Merge pull request # from ada/topic", None),
            ("Merge pull request 12 from ada/topic", None),
            ("merge pull request #12 from ada/topic", None),
            ("Merge branch 'main' into topic", None),
            ("", None),
            (")", None),
        ] {
            assert_eq!(summary_pull(summary.as_bytes()), pull, "{summary:?}");
        }
    }

    #[test]
    fn a_loaded_row_keeps_the_pull_request_its_summary_names() {
        let mut named = commit(2, &[1]);
        named.summary = "Add the cache (#31)".into();
        let plain = commit(1, &[]);
        let mut log = HistoryLog::new(LogContext::default());
        log.append(&LogPage {
            commits: vec![named.clone(), plain.clone()],
            has_more: false,
        });
        assert_eq!(log.pull_named(&named), Some(31));
        assert_eq!(log.pull_named(&plain), None);
        // A commit the list has not loaded is read from its summary.
        let mut elsewhere = commit(9, &[]);
        elsewhere.summary = "Merge pull request #8 from ada/topic".into();
        assert_eq!(log.pull_named(&elsewhere), Some(8));
    }

    fn commit(n: u8, parents: &[u8]) -> CommitSummary {
        CommitSummary {
            oid: oid(n),
            parents: parents.iter().map(|&p| oid(p)).collect(),
            summary: BString::from(format!("commit {n}")),
            author: Signature {
                name: "A".into(),
                email: "a@example.invalid".into(),
                time: 0,
                offset_seconds: 0,
            },
            refs: Vec::new(),
        }
    }

    fn page(commits: Vec<CommitSummary>, has_more: bool) -> LogPage {
        LogPage { commits, has_more }
    }

    fn marks(log: &HistoryLog) -> Vec<(bool, bool)> {
        log.rows()
            .iter()
            .map(|row| (row.on_head, row.unpushed))
            .collect()
    }

    #[test]
    fn the_graph_width_of_a_range_is_the_widest_block_it_touches() {
        // A merge opens a second column near the top; the long first-parent line below it
        // needs one column.
        let mut log = HistoryLog::new(LogContext::default());
        let mut commits = vec![commit(200, &[199, 150]), commit(150, &[199])];
        commits.extend((2..=199).rev().map(|n| commit(n, &[n - 1])));
        commits.push(commit(1, &[]));
        log.append(&page(commits, false));
        assert_eq!(log.graph_width(), 2);
        assert_eq!(log.graph_width_in(0..10), 2);
        // Rows 1 and 31 share the merge's block; row 32 starts the next one.
        assert_eq!(log.graph_width_in(31..40), 2);
        assert_eq!(log.graph_width_in(WIDTH_BLOCK..WIDTH_BLOCK + 40), 1);
        assert_eq!(
            log.graph_width_in(150..150),
            1,
            "an empty range still has a lane"
        );
        assert_eq!(
            log.graph_width_in(5_000..5_028),
            1,
            "beyond the loaded rows"
        );
    }

    #[test]
    fn a_widening_history_changes_the_graph_width_once_per_block() {
        // 300 branch tips, newest first, each forked from its own commit of one long line
        // below them: row n needs n + 1 columns.
        let mut log = HistoryLog::new(LogContext::default());
        let id = |n: usize| -> Oid { format!("{n:040x}").parse().unwrap() };
        let tip = |n: usize| CommitSummary {
            oid: id(1_000 + n),
            parents: vec![id(n + 1)],
            ..commit(1, &[])
        };
        let base = |n: usize| CommitSummary {
            oid: id(n + 1),
            parents: if n == 0 { vec![] } else { vec![id(n)] },
            ..commit(1, &[])
        };
        let mut commits: Vec<CommitSummary> = (0..300).map(tip).collect();
        commits.extend((0..300).rev().map(base));
        log.append(&page(commits, false));
        let widths: Vec<u16> = (0..300)
            .map(|start| log.graph_width_in(start..start + 28))
            .collect();
        let changes = widths.windows(2).filter(|pair| pair[0] != pair[1]).count();
        assert_eq!(widths[0], 32, "the first block's widest row");
        assert!(
            changes <= 300 / WIDTH_BLOCK + 1,
            "{changes} changes in 300 rows"
        );
    }

    #[test]
    fn marks_carry_across_pages() {
        // HEAD = 4 -> 3 -> 2 -> 1, upstream at 2: 4 and 3 are unpushed.
        let mut log = HistoryLog::new(LogContext {
            head: Some(oid(4)),
            upstream: Some(UpstreamTip {
                oid: oid(2),
                ahead: 2,
            }),
            head_in_walk: true,
        });
        log.append(&page(vec![commit(4, &[3]), commit(3, &[2])], true));
        assert!(log.has_more());
        log.append(&page(vec![commit(2, &[1]), commit(1, &[])], false));
        assert!(!log.has_more());
        assert_eq!(
            marks(&log),
            [(true, true), (true, true), (true, false), (true, false)]
        );
        assert_eq!(log.position(oid(2)), Some(2));
        assert_eq!(log.row(3).map(|row| row.commit.oid), Some(oid(1)));
    }

    #[test]
    fn commits_of_other_branches_are_not_on_head() {
        // All branches: topic (5 -> 2) is walked before HEAD's own commit 4.
        let mut log = HistoryLog::new(LogContext {
            head: Some(oid(4)),
            upstream: None,
            head_in_walk: true,
        });
        log.append(&page(
            vec![
                commit(5, &[2]),
                commit(4, &[3]),
                commit(3, &[2]),
                commit(2, &[1]),
                commit(1, &[]),
            ],
            false,
        ));
        assert_eq!(
            marks(&log),
            [
                (false, false),
                (true, false),
                (true, false),
                (true, false),
                (true, false)
            ],
            "without an upstream nothing is marked unpushed"
        );
    }

    #[test]
    fn a_merged_side_branch_is_unpushed_only_where_the_upstream_lacks_it() {
        // HEAD 6 merges 5 (first parent, pushed line) and 4 (local side branch on 3).
        // Upstream at 5. The walk may put 5 before 4: the mark must still find 4 unpushed.
        let mut log = HistoryLog::new(LogContext {
            head: Some(oid(6)),
            upstream: Some(UpstreamTip {
                oid: oid(5),
                ahead: 2,
            }),
            head_in_walk: true,
        });
        log.append(&page(
            vec![
                commit(6, &[5, 4]),
                commit(5, &[3]),
                commit(4, &[3]),
                commit(3, &[]),
            ],
            false,
        ));
        assert_eq!(
            marks(&log),
            [(true, true), (true, false), (true, true), (true, false)]
        );
    }

    #[test]
    fn a_diverged_branch_marks_its_first_ahead_commits() {
        // Upstream tip 9 is not in HEAD's walk (the branch is behind it too).
        let mut log = HistoryLog::new(LogContext {
            head: Some(oid(3)),
            upstream: Some(UpstreamTip {
                oid: oid(9),
                ahead: 1,
            }),
            head_in_walk: true,
        });
        log.append(&page(
            vec![commit(3, &[2]), commit(2, &[1]), commit(1, &[])],
            false,
        ));
        assert_eq!(marks(&log), [(true, true), (true, false), (true, false)]);
    }
}
