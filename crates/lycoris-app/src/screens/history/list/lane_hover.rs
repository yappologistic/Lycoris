//! Lane hover: the graph lane under the pointer is drawn heavier, at
//! `HEAD`'s line width, over every drawn row.
//!
//! Each shown column of a row's graph cell carries an invisible hover target. Entering one
//! takes the lane drawn in that column of that row ([`GraphRow::lane_at`]); leaving it
//! clears the lane unless another target was entered first. The lane's tip, its topmost
//! loaded commit, has its ref chips ringed in the lane's colour when it has any. Paint-only: the lanes are the
//! drawn rows' own, nothing is laid out again and nothing is read from git, and the list is
//! drawn once per change of lane (gpui calls the hover listener only when the hover state
//! of a target changes, so moving within a column costs nothing).
//!
//! # Threading
//!
//! UI thread.

use gpui::{
    AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _, ScrollEvent,
    StatefulInteractiveElement as _, Styled as _, div,
};
use lycoris_git::Oid;

use super::CommitList;
use crate::screens::history::graph::{GraphCell, GraphSpacing};
use crate::screens::history::lanes::{GraphRow, LaneId};

/// Which target the pointer is over, and the lane it highlights.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct LaneHover {
    hovered: Option<Hovered>,
    /// The row of the hovered lane's topmost loaded commit, found when the lane changes.
    tip: Option<usize>,
    /// How many times a hover drew the list again (tests: once per change of lane).
    redraws: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Hovered {
    row: usize,
    column: u16,
    lane: LaneId,
}

impl CommitList {
    /// The lane drawn heavier because the pointer is over it.
    pub(super) fn hovered_lane(&self) -> Option<LaneId> {
        self.lane_hover.hovered.map(|hovered| hovered.lane)
    }

    /// The row whose chips are ringed: the hovered lane's tip.
    pub(super) fn lane_tip(&self) -> Option<usize> {
        self.lane_hover.tip
    }

    /// The loaded commits whose dot sits on the hovered lane, newest first (tests).
    pub(crate) fn hovered_lane_commits(&self) -> Option<Vec<Oid>> {
        let lane = self.hovered_lane()?;
        Some(
            self.log
                .rows()
                .iter()
                .filter(|row| row.graph.lane == lane)
                .map(|row| row.commit.oid)
                .collect(),
        )
    }

    /// How many rows the lane layout has placed since the list was made (tests).
    pub(crate) fn rows_laid_out(&self) -> usize {
        self.rows_laid_out
    }

    /// How many times the pointer's moves over the graph drew the list again (tests).
    pub(crate) fn lane_redraws(&self) -> usize {
        self.lane_hover.redraws
    }

    /// The pointer entered (`entered`) or left column `column` of row `row`, where `lane` is
    /// drawn (`None`: an empty column). Draws again only when the highlighted lane changes.
    fn hover_lane(
        &mut self,
        row: usize,
        column: u16,
        lane: Option<LaneId>,
        entered: bool,
        cx: &mut Context<'_, Self>,
    ) {
        let before = self.hovered_lane();
        if entered {
            self.lane_hover.hovered = lane.map(|lane| Hovered { row, column, lane });
        } else if self
            .lane_hover
            .hovered
            .is_some_and(|hovered| hovered.row == row && hovered.column == column)
        {
            self.lane_hover.hovered = None;
        }
        if self.hovered_lane() != before {
            self.lane_hover.tip = self.hovered_lane().and_then(|lane| {
                self.log
                    .rows()
                    .iter()
                    .position(|row| row.graph.lane == lane)
            });
            self.lane_hover.redraws += 1;
            cx.notify();
        }
    }

    /// `cell` with a hover target over each of its shown columns, where `passing` are the
    /// lanes passing through the row; the wheel over it moves the gutter's window of lanes
    /// (`list/graph_scroll.rs`).
    pub(super) fn with_lane_hover(
        index: usize,
        graph: &GraphRow,
        passing: &[(u16, LaneId)],
        cell: GraphCell,
        spacing: GraphSpacing,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let pitch = spacing.pitch();
        let targets = spacing.shown().map(|column| {
            let lane = graph.lane_at(column, passing);
            div()
                .id((
                    "lane-hover",
                    index * usize::from(u16::MAX) + usize::from(column),
                ))
                .debug_selector(move || format!("lane-hover {index} {column}"))
                .absolute()
                .top_0()
                .bottom_0()
                .left(spacing.center(column) - pitch / 2.)
                .w(pitch)
                .on_hover(cx.listener(move |this, entered: &bool, _, cx| {
                    this.hover_lane(index, column, lane, *entered, cx);
                }))
        });
        div()
            .relative()
            .flex_none()
            .h_full()
            .on_scroll(cx.listener(|this, event: &ScrollEvent, window, cx| {
                if this.graph_wheel(event, window, cx) {
                    cx.stop_propagation();
                }
            }))
            .child(cell)
            .children(targets)
            .into_any_element()
    }
}
