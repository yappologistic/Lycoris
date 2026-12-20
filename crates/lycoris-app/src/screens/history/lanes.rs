//! Graph lanes for the commit list: which column each commit's dot sits in
//! and which lines cross its row.
//!
//! The layout is incremental, so it runs page by page as the list loads: commits arrive in
//! topological order (children before parents), and the layout keeps the open lanes, each
//! waiting for the commit it leads to. A commit takes the leftmost lane waiting for it (the
//! others end there), and its first parent continues that lane, unless a lane further left
//! already waits for the parent: then the line bends into that one. A first parent's line
//! never moves right, so a branch's line stays in its column down to where it forked. Every
//! further parent of a merge joins the lane already waiting for it or opens one in the first
//! free column. Columns never shift, so a lane is a straight vertical line between the rows
//! that bend into it, and the layout does not depend on where pages end.
//!
//! Column 0 belongs to `HEAD`: when the walk is sure to reach `HEAD`, the
//! column stays empty until it does, `HEAD` takes it even when lines of newer branches lead
//! to it from the right, and since nothing lies left of column 0, its first-parent line
//! stays there all the way down.
//!
//! **Every line is kept, in any column.** A row stores its own lines ([`GraphRow`]): the
//! lines from above into its dot and from its dot to its parents, a handful however many
//! lanes are open. The lanes passing straight through a row are not stored with it: they
//! follow from the rows above, so [`Checkpoints`] records the open lanes every few hundred
//! rows ([`passing::CHECKPOINT_ROWS`]) and rebuilds the lanes passing through the rows on
//! screen from the nearest checkpoint ([`Passing`]). On a history with hundreds or
//! thousands of lanes open at once (a team's with every remote-tracking branch), storing
//! every line passing by would cost tens of megabytes or more for the whole list; the
//! stored rows and checkpoints take a few bytes per row. The gutter decides which columns
//! it shows (`graph.rs`); the layout never drops a line.
//!
//! **Cost.** Laying out a commit is independent of how many lanes are open: the lanes
//! waiting for each commit are indexed by its id and the free columns are kept in order, so
//! nothing scans the open lanes, and the lines passing by are never built while laying out
//! (their number only widens the row, which is counted, not listed). With thousands of
//! remote-tracking branches open at once, a page of 500 commits would otherwise build
//! millions of such lines on the UI thread. The tests' layouts list every line
//! ([`LaneLayout::keeping_all`]) so the oracle can check the stored rows and the rebuilt
//! lanes against them.
//!
//! A row also records the line that joins it to the row right above it ([`Link`]), when
//! the commit above is its child: a clipped lane's consecutive commits are then drawn
//! joined at the gutter's edge, without drawing anything for lines the rows do not share.
//!
//! The lane of `HEAD`, from its dot down its first parents, is remembered
//! ([`LaneLayout::head_lane`]) so the graph can draw it a little heavier.
//!
//! Colours: the current branch's lane is lane colour 2 (index 1), the default
//! branch's (`main` or `master`, local or remote) lane colour 1 (index 0), and other lanes
//! take colours 3 to 6 in turn. A lane opened by a merge learns its colour from the refs on
//! the first commit it reaches.

use std::collections::{BTreeSet, HashMap};

use bstr::ByteSlice as _;
use lycoris_git::{CommitSummary, Oid, RefKind, RefLabel};

mod passing;

pub(crate) use passing::{Checkpoints, Passing};

/// Identifies a lane for its colour: rows refer to lanes by id, and a lane's colour may be
/// settled after the rows above its first commit were laid out.
pub(crate) type LaneId = u32;

/// The colour index of the current branch's lane.
const CURRENT_COLOR: u8 = 1;
/// The colour index of the default branch's lane.
const DEFAULT_COLOR: u8 = 0;
/// The colour indices other lanes take in turn.
const OTHER_COLORS: [u8; 4] = [2, 3, 4, 5];

/// Which part of a row a line crosses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum EdgeKind {
    /// From the top of the row (`from`) into the dot (`to`): a child above leads here.
    Up,
    /// From the dot (`from`) to the bottom of the row (`to`): towards a parent below.
    Down,
    /// Straight through the row in one column (`from` = `to`): a lane passing by.
    Through,
}

/// One line drawn in a row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Edge {
    /// Which part of the row it crosses.
    pub(crate) kind: EdgeKind,
    /// The column it starts in (at the top of the row, or at the dot for `Down`).
    pub(crate) from: u16,
    /// The column it ends in (at the dot for `Up`, or at the bottom of the row).
    pub(crate) to: u16,
    /// The lane whose colour it is drawn in.
    pub(crate) lane: LaneId,
}

/// The line joining a row to the row right above it: the commit above is a child of this
/// one, and its line to this commit runs in `column` across the boundary between them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Link {
    /// The column the line crosses the boundary in.
    pub(crate) column: u16,
    /// The lane whose colour it is drawn in.
    pub(crate) lane: LaneId,
}

/// One row as the layout computes it: the commit's dot and the lines crossing the row
/// (with [`LaneLayout::keeping_all`] every open lane's too, otherwise only the row's own).
/// Short-lived: the list keeps the [`GraphRow`] made from it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RowLayout {
    /// The column of the commit's dot.
    pub(crate) column: u16,
    /// The lane the dot belongs to (its colour).
    pub(crate) lane: LaneId,
    /// The lines crossing the row.
    pub(crate) edges: Vec<Edge>,
    /// The line from the row above, when that row's commit is a child of this one.
    pub(crate) link: Option<Link>,
    /// How many columns the row uses, its lines left out included.
    width: u16,
}

impl RowLayout {
    /// How many columns the row uses: one past the rightmost end of any of its lines (built
    /// or not) and of its dot.
    pub(crate) fn width(&self) -> u16 {
        self.width
    }
}

/// The graph cell of one commit row, as the list keeps it: the dot and the row's own lines
/// (into the dot from above and from it to the parents), in whatever columns they are.
/// The lanes passing straight through the row are rebuilt when drawn ([`Passing`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GraphRow {
    /// The column of the commit's dot.
    pub(crate) column: u16,
    /// The lane the dot belongs to (its colour).
    pub(crate) lane: LaneId,
    /// The row's [`EdgeKind::Up`] and [`EdgeKind::Down`] lines, never a lane passing by.
    pub(crate) edges: Box<[Edge]>,
    /// The line from the row above, when that row's commit is a child of this one.
    pub(crate) link: Option<Link>,
}

impl GraphRow {
    /// The lane drawn in `column` of this row (lane hover), where `passing` are the
    /// lanes passing through the row ([`Passing::row`]): the dot's, else a lane running
    /// straight down that column, else any line that starts or ends there; `None` for an
    /// empty column.
    pub(crate) fn lane_at(&self, column: u16, passing: &[(u16, LaneId)]) -> Option<LaneId> {
        if self.column == column {
            return Some(self.lane);
        }
        let straight = self
            .edges
            .iter()
            .find(|edge| edge.from == column && edge.to == column)
            .map(|edge| edge.lane)
            .or_else(|| {
                passing
                    .iter()
                    .find(|&&(at, _)| at == column)
                    .map(|&(_, lane)| lane)
            });
        straight.or_else(|| {
            self.edges
                .iter()
                .find(|edge| edge.from == column || edge.to == column)
                .map(|edge| edge.lane)
        })
    }
}

impl From<&RowLayout> for GraphRow {
    fn from(layout: &RowLayout) -> Self {
        Self {
            column: layout.column,
            lane: layout.lane,
            edges: layout
                .edges
                .iter()
                .filter(|edge| edge.kind != EdgeKind::Through)
                .copied()
                .collect(),
            link: layout.link,
        }
    }
}

/// A lane waiting for the commit it leads to.
#[derive(Clone, Copy, Debug)]
struct Open {
    expects: Oid,
    lane: LaneId,
}

/// Where a lane starts.
#[derive(Clone, Copy, Debug)]
enum LaneStart {
    /// At a branch tip, with the colour its refs call for, if any.
    Tip(Option<u8>),
    /// Below a merge, before its first commit is known.
    Merge,
}

/// The colour of a lane, and whether it is settled.
#[derive(Clone, Copy, Debug)]
struct LaneColor {
    index: u8,
    /// Set once the lane reached its first commit; a tentative colour may still change to
    /// the one that commit's refs call for.
    settled: bool,
}

/// The incremental lane layout of one history list.
#[derive(Clone, Debug, Default)]
pub(crate) struct LaneLayout {
    columns: Vec<Option<Open>>,
    /// The columns waiting for each commit, leftmost first: what a commit and its parents
    /// look up instead of scanning every open lane.
    waiting: HashMap<Oid, Vec<usize>>,
    /// The empty columns left of the last open one, so the leftmost is found at once.
    free: BTreeSet<usize>,
    /// Whether rows list the lanes passing through them too (the tests' oracle).
    keep_all: bool,
    colors: Vec<LaneColor>,
    next_other: usize,
    /// The most columns a row used, for the tests.
    #[cfg(test)]
    width: u16,
    /// `HEAD` while column 0 is kept for it; cleared when it arrives.
    head: Option<Oid>,
    /// The lane `HEAD`'s dot opened, once it arrived in the column kept for it.
    head_lane: Option<LaneId>,
    /// The columns the last row's lines to its parents went into.
    last_downs: Vec<usize>,
}

impl LaneLayout {
    /// An empty layout. `head` is `HEAD`'s commit when the walk is sure to reach it (its
    /// tips include `HEAD`): column 0 is then kept for `HEAD`'s lane. `None` lays out the
    /// commits as they come.
    pub(crate) fn new(head: Option<Oid>) -> Self {
        Self {
            head,
            ..Self::default()
        }
    }

    /// The same layout whose rows list every line crossing them, each open lane included,
    /// for the oracle that checks the stored rows and the rebuilt [`Passing`] lanes.
    #[cfg(test)]
    pub(crate) fn keeping_all(head: Option<Oid>) -> Self {
        Self {
            keep_all: true,
            ..Self::new(head)
        }
    }

    /// Lays out the next commit of the walk and returns its row.
    pub(crate) fn push(&mut self, commit: &CommitSummary) -> RowLayout {
        // Every column waiting for this commit ends here, so its entry leaves the index now
        // (taken, not copied); `vacate` below finds nothing more to remove for it.
        let incoming: Vec<usize> = self.waiting.remove(&commit.oid).unwrap_or_default();
        // The rightmost open column before this row: an incoming line or a lane passing by.
        let rightmost_open = self.columns.len().checked_sub(1);
        let (column, lane) = if self.head == Some(commit.oid) {
            // HEAD takes the column kept for it; lines of newer branches bend into it.
            self.head = None;
            let lane = self.open_lane(LaneStart::Tip(Some(CURRENT_COLOR)));
            self.head_lane = Some(lane);
            (0, lane)
        } else if let Some(&first) = incoming.first() {
            let lane = self.lane_at(first);
            self.settle(lane, &commit.refs);
            (first, lane)
        } else {
            // A branch tip: a new lane, coloured by its refs.
            let lane = self.open_lane(LaneStart::Tip(ref_color(&commit.refs)));
            (self.free_column(), lane)
        };

        let link = incoming
            .iter()
            .find(|index| self.last_downs.contains(index))
            .map(|&index| Link {
                column: to_column(index),
                lane: self.lane_at(index),
            });
        let mut edges: Vec<Edge> = incoming
            .iter()
            .map(|&index| edge(EdgeKind::Up, index, column, self.lane_at(index)))
            .collect();
        for &index in &incoming {
            self.vacate(index);
        }
        // Lanes passing by are rebuilt when drawn ([`Passing`]); only the oracle's layout
        // lists them.
        if self.keep_all {
            for (index, open) in self.columns.iter().enumerate() {
                if let Some(open) = open {
                    edges.push(edge(EdgeKind::Through, index, index, open.lane));
                }
            }
        }

        let mut rightmost = rightmost_open.unwrap_or(0).max(column);
        let mut downs = Vec::with_capacity(commit.parents.len());
        let mut parents = commit.parents.iter().copied();
        if let Some(first) = parents.next() {
            match self.waiting_for(first) {
                // A lane further left already leads to the parent: bend into it.
                Some(target) if target < column => {
                    downs.push(edge(EdgeKind::Down, column, target, self.lane_at(target)));
                }
                // Otherwise the lane goes straight on; a lane on the right that waits for the
                // same parent ends in it there.
                _ => {
                    self.occupy(column, first, lane);
                    downs.push(edge(EdgeKind::Down, column, column, lane));
                }
            }
        }
        for parent in parents {
            if let Some(target) = self.waiting_for(parent) {
                downs.push(edge(EdgeKind::Down, column, target, self.lane_at(target)));
            } else {
                let merged = self.open_lane(LaneStart::Merge);
                let target = self.free_column();
                self.occupy(target, parent, merged);
                downs.push(edge(EdgeKind::Down, column, target, merged));
            }
        }
        self.last_downs.clear();
        for down in downs {
            let target = usize::from(down.to);
            rightmost = rightmost.max(target);
            self.last_downs.push(target);
            edges.push(down);
        }
        while self.columns.last().is_some_and(Option::is_none) {
            self.columns.pop();
            self.free.remove(&self.columns.len());
        }

        let row = RowLayout {
            column: to_column(column),
            lane,
            edges,
            link,
            width: to_column(rightmost).saturating_add(1),
        };
        #[cfg(test)]
        {
            if self.keep_all {
                let listed = row
                    .edges
                    .iter()
                    .map(|edge| edge.from.max(edge.to))
                    .fold(row.column, u16::max)
                    + 1;
                debug_assert_eq!(row.width, listed, "the counted width matches the lines");
            }
            self.width = self.width.max(row.width());
        }
        row
    }

    /// The colour index (0 to 5) of `lane`.
    pub(crate) fn color(&self, lane: LaneId) -> usize {
        self.colors
            .get(lane as usize)
            .map_or(0, |color| usize::from(color.index))
    }

    /// The most columns any row laid out so far uses.
    #[cfg(test)]
    pub(crate) fn width(&self) -> u16 {
        self.width
    }

    /// The lane of `HEAD` and its first parents, once `HEAD` was laid out in the column
    /// kept for it (`None` while it has not come, or when no column was kept).
    pub(crate) fn head_lane(&self) -> Option<LaneId> {
        self.head_lane
    }

    /// The lanes open above the next row, as (column, lane) by column: what a
    /// [`Checkpoints`] entry records.
    pub(crate) fn open_lanes(&self) -> Box<[(u16, LaneId)]> {
        self.columns
            .iter()
            .enumerate()
            .filter_map(|(index, open)| open.map(|open| (to_column(index), open.lane)))
            .collect()
    }

    fn lane_at(&self, column: usize) -> LaneId {
        self.columns
            .get(column)
            .copied()
            .flatten()
            .map_or(0, |open| open.lane)
    }

    /// The leftmost column waiting for `oid`.
    fn waiting_for(&self, oid: Oid) -> Option<usize> {
        self.waiting
            .get(&oid)
            .and_then(|columns| columns.first().copied())
    }

    /// The leftmost free column (never column 0 while it is kept for `HEAD`), or the next
    /// one at the right when all are taken.
    fn free_column(&self) -> usize {
        let first = usize::from(self.head.is_some());
        self.free
            .range(first..)
            .next()
            .copied()
            .unwrap_or_else(|| self.columns.len().max(first))
    }

    /// Opens `column` for a lane waiting for `expects`.
    fn occupy(&mut self, column: usize, expects: Oid, lane: LaneId) {
        if self.columns.len() <= column {
            let old_len = self.columns.len();
            self.columns.resize(column + 1, None);
            self.free.extend(old_len..column);
        }
        self.vacate(column);
        if let Some(slot) = self.columns.get_mut(column) {
            *slot = Some(Open { expects, lane });
            self.free.remove(&column);
            let waiting = self.waiting.entry(expects).or_default();
            let at = waiting.partition_point(|&other| other < column);
            waiting.insert(at, column);
        }
    }

    /// Empties `column`: its lane ended in the commit it waited for.
    fn vacate(&mut self, column: usize) {
        let Some(slot) = self.columns.get_mut(column) else {
            return;
        };
        if let Some(open) = slot.take() {
            if let Some(waiting) = self.waiting.get_mut(&open.expects) {
                waiting.retain(|&other| other != column);
                if waiting.is_empty() {
                    self.waiting.remove(&open.expects);
                }
            }
            self.free.insert(column);
        }
    }

    /// A new lane. A branch tip's lane is settled at once, in the colour its refs call for
    /// or the next of the other colours; a lane a merge opens takes the next other colour
    /// tentatively, until it reaches its first commit.
    fn open_lane(&mut self, start: LaneStart) -> LaneId {
        let lane = LaneId::try_from(self.colors.len()).unwrap_or(LaneId::MAX);
        let color = match start {
            LaneStart::Tip(Some(index)) => LaneColor {
                index,
                settled: true,
            },
            LaneStart::Tip(None) => LaneColor {
                index: self.take_other_color(),
                settled: true,
            },
            LaneStart::Merge => LaneColor {
                index: self.take_other_color(),
                settled: false,
            },
        };
        self.colors.push(color);
        lane
    }

    fn take_other_color(&mut self) -> u8 {
        let index = OTHER_COLORS
            .get(self.next_other % OTHER_COLORS.len())
            .copied()
            .unwrap_or_default();
        self.next_other += 1;
        index
    }

    /// Settles a tentative colour when the lane reaches its first commit.
    fn settle(&mut self, lane: LaneId, refs: &[RefLabel]) {
        let Some(color) = self.colors.get_mut(lane as usize) else {
            return;
        };
        if !color.settled {
            if let Some(index) = ref_color(refs) {
                color.index = index;
            }
            color.settled = true;
        }
    }
}

fn edge(kind: EdgeKind, from: usize, to: usize, lane: LaneId) -> Edge {
    Edge {
        kind,
        from: to_column(from),
        to: to_column(to),
        lane,
    }
}

fn to_column(index: usize) -> u16 {
    u16::try_from(index).unwrap_or(u16::MAX)
}

/// The colour a commit's refs call for: the current branch (or a detached HEAD), then the
/// default branch.
fn ref_color(refs: &[RefLabel]) -> Option<u8> {
    if refs
        .iter()
        .any(|label| matches!(label.kind, RefKind::CurrentBranch | RefKind::DetachedHead))
    {
        return Some(CURRENT_COLOR);
    }
    refs.iter()
        .any(|label| {
            matches!(label.kind, RefKind::Branch | RefKind::RemoteBranch)
                && is_default_branch(label.name.as_bstr())
        })
        .then_some(DEFAULT_COLOR)
}

/// Whether a branch name is a default branch: `main` or `master`, or a remote's.
fn is_default_branch(name: &bstr::BStr) -> bool {
    let short = name.rsplit_str("/").next().unwrap_or(name.as_bytes());
    short == b"main" || short == b"master"
}

#[cfg(test)]
mod oracle;

#[cfg(test)]
mod measure;

#[cfg(test)]
mod tests {
    use bstr::BString;
    use lycoris_git::Signature;

    use super::passing::CHECKPOINT_ROWS;
    use super::*;

    fn oid(n: u8) -> Oid {
        let hex = format!("{n:02x}").repeat(20);
        hex.parse().unwrap()
    }

    fn commit(n: u8, parents: &[u8], refs: &[(RefKind, &str)]) -> CommitSummary {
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
            refs: refs
                .iter()
                .map(|&(kind, name)| RefLabel {
                    kind,
                    name: name.into(),
                })
                .collect(),
        }
    }

    /// Lays out `commits` and renders each row as text: the dot's column, then the edges as
    /// `U`/`D`/`T` with their columns (`D0>1` goes from column 0 down to column 1).
    fn draw(commits: &[CommitSummary]) -> Vec<String> {
        let mut layout = LaneLayout::keeping_all(None);
        commits
            .iter()
            .map(|commit| {
                let row = layout.push(commit);
                let edges: Vec<String> = row
                    .edges
                    .iter()
                    .map(|edge| {
                        let kind = match edge.kind {
                            EdgeKind::Up => 'U',
                            EdgeKind::Down => 'D',
                            EdgeKind::Through => 'T',
                        };
                        format!("{kind}{}>{}", edge.from, edge.to)
                    })
                    .collect();
                format!("{} {}", row.column, edges.join(" "))
            })
            .collect()
    }

    #[test]
    fn a_linear_history_is_one_lane() {
        let rows = draw(&[
            commit(3, &[2], &[]),
            commit(2, &[1], &[]),
            commit(1, &[], &[]),
        ]);
        assert_eq!(rows, ["0 D0>0", "0 U0>0 D0>0", "0 U0>0"]);
    }

    #[test]
    fn a_merge_opens_a_lane_that_joins_back_at_the_fork() {
        // 5 merges 4 (first parent) and 3; both come from 2.
        let rows = draw(&[
            commit(5, &[4, 3], &[]),
            commit(4, &[2], &[]),
            commit(3, &[2], &[]),
            commit(2, &[1], &[]),
            commit(1, &[], &[]),
        ]);
        assert_eq!(
            rows,
            [
                "0 D0>0 D0>1",
                "0 U0>0 T1>1 D0>0",
                // 3 waits in column 1; its parent 2 is already awaited in column 0: join it.
                "1 U1>1 T0>0 D1>0",
                "0 U0>0 D0>0",
                "0 U0>0",
            ]
        );
    }

    #[test]
    fn an_octopus_merge_opens_a_lane_per_extra_parent() {
        // 5 merges 4, 3 and 2, which all come from 1.
        let rows = draw(&[
            commit(5, &[4, 3, 2], &[]),
            commit(4, &[1], &[]),
            commit(3, &[1], &[]),
            commit(2, &[1], &[]),
            commit(1, &[], &[]),
        ]);
        assert_eq!(
            rows,
            [
                "0 D0>0 D0>1 D0>2",
                "0 U0>0 T1>1 T2>2 D0>0",
                "1 U1>1 T0>0 T2>2 D1>0",
                // Column 1 freed above; the lane in column 2 stays put until its commit.
                "2 U2>2 T0>0 D2>0",
                "0 U0>0",
            ]
        );
    }

    #[test]
    fn criss_cross_merges_join_the_lanes_already_waiting() {
        // 6 merges 5 and 4; 5 merges 3 and 2, 4 merges 2 and 3 (the criss-cross); 3 and 2
        // both come from 1.
        let commits = [
            commit(6, &[5, 4], &[]),
            commit(5, &[3, 2], &[]),
            commit(4, &[2, 3], &[]),
            commit(3, &[1], &[]),
            commit(2, &[1], &[]),
            commit(1, &[], &[]),
        ];
        assert_eq!(
            draw(&commits),
            [
                "0 D0>0 D0>1",
                "0 U0>0 T1>1 D0>0 D0>2",
                // Both parents of 4 are awaited already. The first goes straight on (the lane
                // waiting for it is further right), the second bends into column 0.
                "1 U1>1 T0>0 T2>2 D1>1 D1>0",
                "0 U0>0 T1>1 T2>2 D0>0",
                // Columns 1 and 2 both lead to 2: it takes the leftmost, column 2 ends there.
                "1 U1>1 U2>1 T0>0 D1>0",
                "0 U0>0",
            ]
        );
        let mut layout = LaneLayout::default();
        for commit in &commits {
            layout.push(commit);
        }
        assert_eq!(layout.width(), 3);
    }

    #[test]
    fn two_branch_tips_take_separate_columns_and_end_in_their_fork() {
        let rows = draw(&[
            commit(4, &[2], &[(RefKind::Branch, "topic")]),
            commit(3, &[2], &[(RefKind::CurrentBranch, "main")]),
            commit(2, &[1], &[]),
            commit(1, &[], &[]),
        ]);
        assert_eq!(
            rows,
            [
                "0 D0>0",
                // A second tip in the next free column; its parent is awaited: join column 0.
                "1 T0>0 D1>0",
                "0 U0>0 D0>0",
                "0 U0>0",
            ]
        );
    }

    #[test]
    fn freed_columns_are_reused() {
        // 6 merges 5 and 4; 4 is a root of its own, so column 1 frees after it and the
        // next tip (3) takes it again.
        let commits = [
            commit(6, &[5, 4], &[]),
            commit(4, &[], &[]),
            commit(5, &[1], &[]),
            commit(3, &[1], &[]),
            commit(1, &[], &[]),
        ];
        let rows = draw(&commits);
        assert_eq!(rows[1], "1 U1>1 T0>0");
        assert_eq!(rows[3], "1 T0>0 D1>0");
        let mut layout = LaneLayout::default();
        for commit in &commits {
            layout.push(commit);
        }
        assert_eq!(layout.width(), 2);
    }

    #[test]
    fn lanes_take_the_colours_of_their_refs() {
        let mut layout = LaneLayout::default();
        let head = layout.push(&commit(4, &[3, 2], &[(RefKind::CurrentBranch, "topic")]));
        let first = layout.push(&commit(3, &[1], &[]));
        // The merged lane was opened before its commit was seen: it settles on `origin/main`.
        let merged = layout.push(&commit(2, &[1], &[(RefKind::RemoteBranch, "origin/main")]));
        let fork = layout.push(&commit(1, &[], &[]));
        assert_eq!(layout.color(head.lane), usize::from(CURRENT_COLOR));
        assert_eq!(first.lane, head.lane, "the first parent continues the lane");
        assert_eq!(layout.color(merged.lane), usize::from(DEFAULT_COLOR));
        assert_eq!(
            fork.lane, head.lane,
            "the leftmost lane continues past the fork"
        );

        let mut layout = LaneLayout::default();
        let tip = layout.push(&commit(9, &[8], &[(RefKind::Branch, "topic")]));
        let other = layout.push(&commit(7, &[8], &[(RefKind::Tag, "v1")]));
        let base = layout.push(&commit(8, &[], &[(RefKind::Branch, "main")]));
        assert_eq!(
            layout.color(tip.lane),
            2,
            "other branches take colours 3 to 6"
        );
        assert_eq!(layout.color(other.lane), 3);
        assert_eq!(base.lane, tip.lane);
        assert_eq!(
            layout.color(tip.lane),
            2,
            "a tip's lane keeps its colour when it reaches the default branch"
        );
    }

    #[test]
    fn a_stored_row_keeps_its_own_lines_in_any_column_and_no_lane_passing_by() {
        use EdgeKind::{Down, Through, Up};
        let line = |kind, from, to| Edge {
            kind,
            from,
            to,
            lane: 0,
        };
        let layout = RowLayout {
            link: None,
            column: 1,
            lane: 0,
            edges: vec![
                line(Up, 1, 1),
                line(Through, 0, 0),
                line(Through, 40, 40),
                line(Down, 1, 30),
                line(Up, 500, 1),
                line(Down, 1, 1),
            ],
            width: 501,
        };
        let stored = GraphRow::from(&layout);
        assert_eq!(stored.column, 1);
        assert_eq!(
            stored.edges.as_ref(),
            [
                line(Up, 1, 1),
                line(Down, 1, 30),
                line(Up, 500, 1),
                line(Down, 1, 1),
            ],
            "far columns are kept; lanes passing by are rebuilt, not stored"
        );
    }

    /// The lanes passing through each row: `(column, lane)` pairs, row by row.
    type PassingRows = Vec<Vec<(u16, LaneId)>>;

    /// The lanes passing through every row of `commits`, as a layout listing every line
    /// gives them, and as the stored rows and checkpoints rebuild them, for `rows` and
    /// `columns`.
    fn passing_both_ways(
        commits: &[CommitSummary],
        rows: std::ops::Range<usize>,
        columns: std::ops::Range<u16>,
    ) -> (PassingRows, PassingRows) {
        let mut full = LaneLayout::keeping_all(None);
        let mut checkpoints = Checkpoints::default();
        let mut stored = Vec::new();
        let mut expected = Vec::new();
        for (index, commit) in commits.iter().enumerate() {
            checkpoints.note(index, || full.open_lanes());
            let layout = full.push(commit);
            expected.push(
                layout
                    .edges
                    .iter()
                    .filter(|edge| edge.kind == EdgeKind::Through)
                    .filter(|edge| columns.contains(&edge.from))
                    .map(|edge| (edge.from, edge.lane))
                    .collect::<Vec<_>>(),
            );
            stored.push(GraphRow::from(&layout));
        }
        let passing = checkpoints.passing(rows.clone(), columns, |index| stored.get(index));
        let rebuilt = rows
            .clone()
            .map(|index| passing.row(index).to_vec())
            .collect();
        (expected[rows].to_vec(), rebuilt)
    }

    #[test]
    fn lanes_passing_by_are_rebuilt_exactly_from_the_stored_rows() {
        // 100 branches open side by side, stacked over several checkpoints.
        let commits = measure::parallel_branches(100);
        assert!(commits.len() > 4 * CHECKPOINT_ROWS);
        let last = commits.len();
        let wide = 0..u16::MAX;
        let mut compared = 0;
        for rows in [
            0..40,
            CHECKPOINT_ROWS - 3..CHECKPOINT_ROWS + 30,
            3 * CHECKPOINT_ROWS + 17..3 * CHECKPOINT_ROWS + 80,
            last - 10..last,
        ] {
            for columns in [wide.clone(), 0..12, 37..61, 95..400] {
                let (expected, rebuilt) =
                    passing_both_ways(&commits, rows.clone(), columns.clone());
                compared += expected.iter().map(Vec::len).sum::<usize>();
                assert_eq!(rebuilt, expected, "rows {rows:?}, columns {columns:?}");
            }
        }
        assert!(
            compared > 10_000,
            "only {compared} lanes passing by were compared"
        );
        // The fork points of the first 100 branches, below all their merges.
        let (expected, _) = passing_both_ways(&commits, 402..403, wide);
        assert!(
            expected[0].len() >= 95,
            "about 100 lanes pass through a row"
        );
    }

    #[test]
    fn rows_past_the_stored_ones_pass_nothing() {
        let commits = measure::parallel_branches(3);
        let (_, rebuilt) = passing_both_ways(&commits, 0..2, 0..10);
        assert_eq!(rebuilt.len(), 2);
        let mut checkpoints = Checkpoints::default();
        checkpoints.note(0, || Box::new([(0, 0)]));
        let passing = checkpoints.passing(5..9, 0..10, |_| None);
        assert!(passing.row(5).is_empty() && passing.row(100).is_empty());
    }

    #[test]
    fn the_lane_under_a_column_is_found_among_the_lanes_passing_by() {
        let row = GraphRow {
            column: 2,
            lane: 7,
            edges: Box::new([Edge {
                kind: EdgeKind::Down,
                from: 2,
                to: 0,
                lane: 3,
            }]),
            link: None,
        };
        let passing = [(0, 3), (1, 9), (40, 11)];
        assert_eq!(row.lane_at(2, &passing), Some(7), "the dot's own lane");
        assert_eq!(row.lane_at(1, &passing), Some(9));
        assert_eq!(row.lane_at(40, &passing), Some(11), "far columns too");
        assert_eq!(row.lane_at(0, &passing), Some(3));
        assert_eq!(row.lane_at(5, &passing), None);
    }

    #[test]
    fn a_row_links_to_the_row_above_only_through_a_child_line() {
        // 5 merges 4 and 3; 4 and 3 come from 2. Rows: 5, 4, 3, 2.
        let mut layout = LaneLayout::default();
        let merge = layout.push(&commit(5, &[4, 3], &[]));
        let first = layout.push(&commit(4, &[2], &[]));
        let side = layout.push(&commit(3, &[2], &[]));
        let base = layout.push(&commit(2, &[], &[]));
        assert_eq!(merge.link, None, "nothing above the first row");
        assert_eq!(
            first.link,
            Some(Link {
                column: 0,
                lane: merge.lane
            })
        );
        // 3 is a child of 5 too, but 4 lies between them.
        assert_eq!(side.link, None);
        assert_eq!(
            base.link,
            Some(Link {
                column: 0,
                lane: first.lane
            }),
            "3's line bent into column 0, the line 2 is reached through"
        );
    }

    #[test]
    fn head_lane_is_the_lane_of_the_column_kept_for_head() {
        // topic (4) is newer than HEAD (3); both come from 1.
        let mut layout = LaneLayout::new(Some(oid(3)));
        let topic = layout.push(&commit(4, &[1], &[(RefKind::Branch, "topic")]));
        assert_eq!(layout.head_lane(), None, "HEAD has not come yet");
        let head = layout.push(&commit(3, &[1], &[(RefKind::CurrentBranch, "main")]));
        let base = layout.push(&commit(1, &[], &[]));
        assert_eq!(layout.head_lane(), Some(head.lane));
        assert_ne!(topic.lane, head.lane);
        assert_eq!(
            base.lane, head.lane,
            "HEAD's first parent continues its lane"
        );
        assert_eq!(LaneLayout::default().head_lane(), None);
    }

    #[test]
    fn default_branches_are_recognised_by_their_last_component() {
        assert!(is_default_branch(b"main".as_bstr()));
        assert!(is_default_branch(b"upstream/master".as_bstr()));
        assert!(!is_default_branch(b"maintenance".as_bstr()));
        assert!(!is_default_branch(b"origin/main-old".as_bstr()));
    }
}
