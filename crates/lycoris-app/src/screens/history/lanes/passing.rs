//! The lanes passing straight through rows, rebuilt for the rows being drawn instead of
//! stored with every row (`lanes` module docs).
//!
//! A lane passes through a row when it is open above the row and does not end in the
//! row's dot. The open lanes change only at the rows' own lines: a line from above into a
//! dot closes its column, and a line from a dot down to a parent opens (or continues) the
//! column it ends in, in its lane. So the open lanes above any row follow from the open
//! lanes above an earlier row and the stored rows between them. [`Checkpoints`] records
//! them every [`CHECKPOINT_ROWS`] rows as the rows are laid out; [`Checkpoints::passing`]
//! starts at the nearest checkpoint above the drawn rows and replays at most
//! `CHECKPOINT_ROWS - 1` rows to reach them.
//!
//! **Cost.** A checkpoint takes 8 bytes per open lane, so with `n` lanes open the list
//! keeps `8 n / CHECKPOINT_ROWS` bytes per row for them (about 3 bytes per row with 100
//! lanes, 31 with 1,000), against `12 n` bytes per row if every row stored its lanes
//! passing by. Rebuilding is a replay of a few lines per row plus one pass over the shown
//! columns of each drawn row.
//!
//! # Threading
//!
//! UI thread, while drawing; no allocation beyond the returned rows.

use std::ops::Range;

use super::{EdgeKind, GraphRow, LaneId};

/// Rows between two checkpoints.
pub(crate) const CHECKPOINT_ROWS: usize = 256;

/// The lanes open above every [`CHECKPOINT_ROWS`]th row of a list.
#[derive(Clone, Debug, Default)]
pub(crate) struct Checkpoints {
    /// Entry `k`: the lanes open above row `k * CHECKPOINT_ROWS`, as (column, lane) by
    /// column.
    open: Vec<Box<[(u16, LaneId)]>>,
}

impl Checkpoints {
    /// Records the lanes open above row `row` when it is the next checkpoint row. Called
    /// before each row is laid out, with the layout's open lanes (read only when needed).
    pub(crate) fn note(&mut self, row: usize, open: impl FnOnce() -> Box<[(u16, LaneId)]>) {
        if row.is_multiple_of(CHECKPOINT_ROWS) && row / CHECKPOINT_ROWS == self.open.len() {
            self.open.push(open());
        }
    }

    /// The bytes the checkpoints keep (the measurements of the tests).
    #[cfg(test)]
    pub(crate) fn bytes(&self) -> usize {
        self.open
            .iter()
            .map(|open| size_of_val(open.as_ref()) + size_of::<Box<[(u16, LaneId)]>>())
            .sum()
    }

    /// The lanes passing through each row of `rows` in `columns`, where `row` reads a
    /// stored row. Rows past the last stored one are left out.
    pub(crate) fn passing<'a>(
        &self,
        rows: Range<usize>,
        columns: Range<u16>,
        row: impl Fn(usize) -> Option<&'a GraphRow>,
    ) -> Passing {
        let mut passing = Passing {
            first: rows.start,
            starts: Vec::with_capacity(rows.len() + 1),
            lanes: Vec::new(),
        };
        let checkpoint = rows.start / CHECKPOINT_ROWS;
        let Some(open) = self.open.get(checkpoint) else {
            passing.starts.push(0);
            return passing;
        };
        let mut state = Open::default();
        for &(column, lane) in &**open {
            state.set(column, Some(lane));
        }
        for index in checkpoint * CHECKPOINT_ROWS..rows.start {
            let Some(graph) = row(index) else {
                passing.starts.push(0);
                return passing;
            };
            state.apply(graph);
        }
        for index in rows {
            let Some(graph) = row(index) else {
                break;
            };
            passing.starts.push(passing.lanes.len());
            let incoming = |column: u16| {
                graph
                    .edges
                    .iter()
                    .any(|edge| edge.kind == EdgeKind::Up && edge.from == column)
            };
            passing.lanes.extend(
                state
                    .within(columns.clone())
                    .filter(|&(column, _)| !incoming(column)),
            );
            state.apply(graph);
        }
        passing.starts.push(passing.lanes.len());
        passing
    }
}

/// The open lanes while replaying rows: the lane in each column, or none.
#[derive(Default)]
struct Open {
    columns: Vec<Option<LaneId>>,
}

impl Open {
    fn set(&mut self, column: u16, lane: Option<LaneId>) {
        let index = usize::from(column);
        if self.columns.len() <= index {
            if lane.is_none() {
                return;
            }
            self.columns.resize(index + 1, None);
        }
        if let Some(slot) = self.columns.get_mut(index) {
            *slot = lane;
        }
    }

    /// Moves past `row`: its lines from above close their columns, then its lines to its
    /// parents open theirs.
    fn apply(&mut self, row: &GraphRow) {
        for edge in &row.edges {
            if edge.kind == EdgeKind::Up {
                self.set(edge.from, None);
            }
        }
        for edge in &row.edges {
            if edge.kind == EdgeKind::Down {
                self.set(edge.to, Some(edge.lane));
            }
        }
    }

    /// The open lanes in `columns`, by column.
    fn within(&self, columns: Range<u16>) -> impl Iterator<Item = (u16, LaneId)> + '_ {
        let start = usize::from(columns.start).min(self.columns.len());
        let end = usize::from(columns.end).clamp(start, self.columns.len());
        self.columns
            .get(start..end)
            .unwrap_or_default()
            .iter()
            .zip(columns.start..)
            .filter_map(|(lane, column)| lane.map(|lane| (column, lane)))
    }
}

/// The lanes passing through consecutive rows, from [`Checkpoints::passing`].
#[derive(Clone, Debug, Default)]
pub(crate) struct Passing {
    /// The first row.
    first: usize,
    /// Where each row's lanes start in `lanes`, and one past the last row's end.
    starts: Vec<usize>,
    /// Every row's lanes, as (column, lane) by column.
    lanes: Vec<(u16, LaneId)>,
}

impl Passing {
    /// The lanes passing through row `index`; none for a row outside the range read.
    pub(crate) fn row(&self, index: usize) -> &[(u16, LaneId)] {
        let Some(at) = index.checked_sub(self.first) else {
            return &[];
        };
        match (self.starts.get(at), self.starts.get(at + 1)) {
            (Some(&start), Some(&end)) => self.lanes.get(start..end).unwrap_or_default(),
            _ => &[],
        }
    }
}
