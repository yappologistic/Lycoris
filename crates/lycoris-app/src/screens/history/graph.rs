//! The graph cell at the left of a commit row: the lines of [`GraphRow`],
//! the lanes passing through it, and the commit's dot, painted on a canvas.
//!
//! Lines are 1.5 px (2 px on `HEAD`'s lane); a line that changes column bends with a smooth
//! curve inside its half of the row. The dot is an 8 px circle with a 1.5 px outline in its
//! lane's colour, filled with the row's background (so lines end at its edge), or filled
//! solid for `HEAD`.
//!
//! **Width.** The gutter is sized for the lanes the rows around the viewport need
//! (measured per block of rows by `HistoryLog::graph_width_in`, so it changes only every
//! few dozen rows while scrolling, never row by row), within [`MAX_SHARE`] of the list's
//! width ([`GraphSpacing::fit`]), so the subject, author and date keep the rest:
//!
//! 1. lanes [`metrics::GRAPH_LANE_PITCH`] apart while they fit;
//! 2. otherwise closer together, down to [`min_pitch`] (a dot and a line apart), so
//!    every lane is still shown;
//! 3. otherwise at the narrowest pitch with the graph scrolled sideways by whole lanes
//!    (`CommitList` scrolls it on a horizontal wheel or Shift and the wheel over the
//!    gutter, and shows the selected commit's lane on its own). The lanes out of view on
//!    either side are *clipped*, and a fade slot at that side of the gutter stands for
//!    them.
//!
//! The cell keeps [`metrics::GRAPH_TEXT_GAP`] free on its right, so no glyph of the graph
//! touches the row's text.
//!
//! **Clipping never drops a line.** A row draws every line that reaches the shown lanes:
//!
//! - a line between a shown lane and a clipped one is drawn up to the gutter's edge on the
//!   clipped lane's side and fades out from the middle of the outermost shown lane to that
//!   edge, so a merge from, or a fork into, a lane out of view leaves the gutter softly and
//!   comes back the same way where that lane returns;
//! - a line between lanes clipped on opposite sides crosses the shown lanes, faint;
//! - lines between lanes clipped on the same side are not drawn (they are drawn once the
//!   graph is scrolled to them);
//! - a commit on a clipped lane draws its dot faded in the middle of that side's fade slot,
//!   with its lines to shown lanes; no line of another commit is drawn there in that row,
//!   so the dot never sits on a line it does not belong to;
//! - two such dots on the same side in consecutive rows are joined by a faded line through
//!   the fade slot when the upper commit is a child of the lower one and their line is
//!   clipped on that side too ([`Link`]), so a clipped branch still reads as a line; dots
//!   that are not joined that way never touch.
//!
//! Nothing is drawn outside the gutter, and there are no markers in the text.

use std::ops::Range;

use gpui::{
    App, BorderStyle, Bounds, ContentMask, Corners, Edges, Hsla, IntoElement, ParentElement as _,
    PathBuilder, Pixels, Point, RenderOnce, Styled as _, Window, canvas, div, fill,
    linear_color_stop, linear_gradient, point, quad, size,
};
use lycoris_theme::metrics;

use super::lanes::{EdgeKind, GraphRow, LaneId, Link};

/// The largest share of the list's width the gutter takes.
pub(crate) const MAX_SHARE: f32 = 0.4;
/// The fewest slots a scrolled gutter has: a fade slot on each side and two lanes.
const MIN_SLOTS: u16 = 4;
/// Opacity of a dot on a clipped lane, about what its lines have faded to there, and of a
/// line crossing the shown lanes between lanes clipped on opposite sides.
const CLIPPED_OPACITY: f32 = 0.5;

/// The narrowest lane pitch: a dot and a line apart, in whole pixels, so a dot never
/// touches the lines of the lanes beside it.
pub(crate) fn min_pitch() -> Pixels {
    (metrics::GRAPH_DOT + metrics::GRAPH_LINE_WIDTH).floor()
}

/// The rows whose lanes size the gutter while `visible` rows are on screen: from half a
/// screenful above to half a screenful below, so the gutter has widened before wider rows
/// scroll in.
pub(crate) fn rows_around(visible: Range<usize>) -> Range<usize> {
    let margin = visible.len() / 2;
    visible.start.saturating_sub(margin)..visible.end.saturating_add(margin)
}

/// A side of the gutter, where lanes out of view are clipped.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Side {
    /// The columns left of the first shown one.
    Left,
    /// The columns right of the last shown one.
    Right,
}

/// How the graph column is spaced, the same for every row on screen so lanes line up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct GraphSpacing {
    /// The distance between two lanes.
    pitch: Pixels,
    /// The columns the rows need.
    needed: u16,
    /// The first column shown in its own slot.
    first: u16,
    /// How many columns are shown in their own slot, from `first` on.
    lanes: u16,
    /// Whether the columns left of `first` are clipped: the gutter then starts with a fade
    /// slot.
    left: bool,
    /// Whether the columns from `first + lanes` on are clipped: the gutter then ends with a
    /// fade slot.
    right: bool,
}

impl Default for GraphSpacing {
    fn default() -> Self {
        Self::unclipped(1, metrics::GRAPH_LANE_PITCH)
    }
}

/// Where one end of a line, or a dot, is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum End {
    /// In the slot of shown column `0`.
    Lane(u16),
    /// A clipped commit's dot, faded in the middle of that side's fade slot.
    ClippedDot(Side),
    /// The gutter's edge on that side, where a line to a clipped lane fades out.
    Edge(Side),
}

impl End {
    fn shown(self) -> bool {
        matches!(self, End::Lane(_))
    }

    /// The side a clipped end is on.
    fn side(self) -> Option<Side> {
        match self {
            End::Lane(_) => None,
            End::ClippedDot(side) | End::Edge(side) => Some(side),
        }
    }
}

impl GraphSpacing {
    /// Every column of `needed` shown, `pitch` apart.
    fn unclipped(needed: u16, pitch: Pixels) -> Self {
        let needed = needed.max(1);
        Self {
            pitch,
            needed,
            first: 0,
            lanes: needed,
            left: false,
            right: false,
        }
    }

    /// The most room the gutter takes in a list `list_width` wide.
    pub(crate) fn room(list_width: Pixels) -> Pixels {
        list_width * MAX_SHARE
    }

    /// The spacing for rows that need `needed` columns in a list `list_width` wide, scrolled
    /// to show column `first` first when not every lane fits (clamped to the columns
    /// there are; ignored when every lane fits). See the module docs for the order of
    /// resorts.
    pub(crate) fn fit(needed: u16, list_width: Pixels, first: u16) -> Self {
        let needed = needed.max(1);
        let room = Self::room(list_width);
        let full = metrics::GRAPH_LANE_PITCH;
        if full * f32::from(needed) <= room {
            return Self::unclipped(needed, full);
        }
        let narrowest = min_pitch();
        let tight = (room / f32::from(needed)).floor();
        if tight >= narrowest {
            return Self::unclipped(needed, tight);
        }
        let mut slots = MIN_SLOTS;
        while slots < needed && narrowest * f32::from(slots + 1) <= room {
            slots += 1;
        }
        if slots >= needed {
            return Self::unclipped(needed, narrowest);
        }
        let last_first = needed - (slots - 1);
        let first = first.min(last_first);
        let (left, right, lanes) = if first == 0 {
            (false, true, slots - 1)
        } else if first == last_first {
            (true, false, slots - 1)
        } else {
            (true, true, slots - 2)
        };
        Self {
            pitch: narrowest,
            needed,
            first,
            lanes,
            left,
            right,
        }
    }

    /// The gutter's width, without the gap to the text.
    pub(crate) fn width(self) -> Pixels {
        self.pitch * f32::from(self.slots())
    }

    /// The slots of the gutter: the shown lanes and the fade slots.
    fn slots(self) -> u16 {
        self.lanes + u16::from(self.left) + u16::from(self.right)
    }

    /// The distance between two lanes.
    pub(crate) fn pitch(self) -> Pixels {
        self.pitch
    }

    /// The columns shown in their own slot.
    pub(crate) fn shown(self) -> Range<u16> {
        self.first..self.first + self.lanes
    }

    /// Whether `column` is shown in its own slot (otherwise it is clipped).
    pub(crate) fn shows(self, column: u16) -> bool {
        self.shown().contains(&column)
    }

    /// The first column shown in its own slot.
    pub(crate) fn first(self) -> u16 {
        self.first
    }

    /// Whether some columns are out of view, so the graph scrolls sideways.
    pub(crate) fn scrolls(self) -> bool {
        self.left || self.right
    }

    /// The first shown column when the graph is scrolled as far right as it goes.
    pub(crate) fn last_first(self) -> u16 {
        if self.scrolls() {
            self.needed - (self.slots() - 1)
        } else {
            0
        }
    }

    /// The first column to show so that `column` is shown: the current one when it is
    /// already, otherwise the least scroll that brings it into view.
    pub(crate) fn reveal(self, column: u16) -> u16 {
        if !self.scrolls() || self.shows(column) {
            self.first
        } else if column < self.first {
            column
        } else {
            // In a window with a fade slot on each side, `slots - 2` lanes are shown.
            column.saturating_add(3).saturating_sub(self.slots())
        }
    }

    /// The distance from the gutter's left edge to the middle of shown column `column`.
    pub(crate) fn center(self, column: u16) -> Pixels {
        let slot = column.saturating_sub(self.first) + u16::from(self.left);
        self.pitch * (f32::from(slot) + 0.5)
    }

    /// The side `column` is clipped on, or `None` when it is shown.
    pub(crate) fn side(self, column: u16) -> Option<Side> {
        if column < self.first {
            Some(Side::Left)
        } else if column >= self.first + self.lanes {
            Some(Side::Right)
        } else {
            None
        }
    }

    /// The distance from the gutter's left edge to the middle of a dot in `column`: its
    /// lane's, or the middle of the fade slot when the column is clipped.
    pub(crate) fn dot_center(self, column: u16) -> Pixels {
        self.x(self.dot(column))
    }

    /// Where the row's own dot in `column` is drawn.
    fn dot(self, column: u16) -> End {
        self.side(column).map_or(End::Lane(column), End::ClippedDot)
    }

    /// Where a line end in `column` that is not the row's dot is drawn.
    fn line_end(self, column: u16) -> End {
        self.side(column).map_or(End::Lane(column), End::Edge)
    }

    /// The distance from the gutter's left edge to `end`.
    fn x(self, end: End) -> Pixels {
        match end {
            End::Lane(column) => self.center(column),
            End::ClippedDot(Side::Left) => self.pitch / 2.,
            End::ClippedDot(Side::Right) => self.width() - self.pitch / 2.,
            End::Edge(Side::Left) => Pixels::ZERO,
            End::Edge(Side::Right) => self.width(),
        }
    }

    /// Where a line leaving the shown lanes towards `side` fades: fully drawn at the first
    /// position (the middle of the outermost shown lane on that side), gone at the second
    /// (the edge).
    fn fade(self, side: Side) -> (Pixels, Pixels) {
        match side {
            Side::Left => (self.center(self.first), Pixels::ZERO),
            Side::Right => (
                self.center(self.first + self.lanes.saturating_sub(1)),
                self.width(),
            ),
        }
    }
}

/// One line with its colour resolved.
#[derive(Clone, Copy, Debug)]
struct Line {
    kind: EdgeKind,
    from: u16,
    to: u16,
    color: Hsla,
    /// Whether it is drawn heavier: on `HEAD`'s lane or the hovered one.
    head: bool,
}

/// The graph cell of one row.
#[derive(IntoElement)]
pub(crate) struct GraphCell {
    lines: Vec<Line>,
    column: u16,
    dot: Hsla,
    /// What fills the dot: the row's background, or the lane colour for `HEAD`.
    dot_fill: Hsla,
    background: Hsla,
    /// The colours of the faded lines joining a clipped dot to the rows above and below.
    joins: Joins<Hsla>,
    spacing: GraphSpacing,
}

/// The faded lines through a fade slot that join a clipped dot to the clipped dots of the
/// rows above and below it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Joins<T> {
    /// To the row above, in this colour.
    pub(crate) up: Option<T>,
    /// To the row below, in this colour.
    pub(crate) down: Option<T>,
}

impl<T> Default for Joins<T> {
    fn default() -> Self {
        Self {
            up: None,
            down: None,
        }
    }
}

impl Joins<Link> {
    /// The joins of `row`, whose next row is `next`, when the row's dot is clipped: up when
    /// its link to the row above is clipped on the dot's side (the line came from a clipped
    /// dot there, or from a shown one and faded towards that edge), down when the row below
    /// has a dot clipped on the same side and such a link.
    fn of(row: &GraphRow, next: Option<&GraphRow>, spacing: GraphSpacing) -> Self {
        let Some(side) = spacing.side(row.column) else {
            return Self::default();
        };
        let on_side = |link: &Link| spacing.side(link.column) == Some(side);
        Self {
            up: row.link.filter(on_side),
            down: next
                .filter(|next| spacing.side(next.column) == Some(side))
                .and_then(|next| next.link)
                .filter(on_side),
        }
    }
}

impl GraphCell {
    /// The cell for `row`, through which the lanes `passing` run (`HistoryLog::passing`),
    /// followed by `next`. `color` resolves a lane to its colour; `head` fills the dot;
    /// lines of the lanes `heavy` picks (`HEAD`'s, and the hovered one) are drawn heavier;
    /// `background` is the row's fill under the cell.
    pub(crate) fn new(
        row: &GraphRow,
        passing: &[(u16, LaneId)],
        next: Option<&GraphRow>,
        color: impl Fn(LaneId) -> Hsla,
        head: bool,
        heavy: impl Fn(LaneId) -> bool,
        background: Hsla,
        spacing: GraphSpacing,
    ) -> Self {
        let dot = color(row.lane);
        let joins = Joins::of(row, next, spacing);
        let line = |kind, from, to, lane| Line {
            kind,
            from,
            to,
            color: color(lane),
            head: heavy(lane),
        };
        let mut lines: Vec<Line> = row
            .edges
            .iter()
            .map(|edge| line(edge.kind, edge.from, edge.to, edge.lane))
            .collect();
        lines.extend(
            passing
                .iter()
                .map(|&(column, lane)| line(EdgeKind::Through, column, column, lane)),
        );
        Self {
            joins: Joins {
                up: joins.up.map(|link| color(link.lane)),
                down: joins.down.map(|link| color(link.lane)),
            },
            lines,
            column: row.column,
            dot,
            dot_fill: if head { dot } else { background },
            background,
            spacing,
        }
    }

    /// The lines that are painted, with where they start and end: a line reaching a shown
    /// lane, or crossing them between lanes clipped on opposite sides.
    fn drawn_lines(&self) -> impl Iterator<Item = (&Line, End, End)> {
        let spacing = self.spacing;
        self.lines.iter().filter_map(move |line| {
            let (from, to) = match line.kind {
                EdgeKind::Up => (spacing.line_end(line.from), spacing.dot(line.to)),
                EdgeKind::Down => (spacing.dot(line.from), spacing.line_end(line.to)),
                EdgeKind::Through => (spacing.line_end(line.from), spacing.line_end(line.to)),
            };
            let crosses = from.side().is_some() && to.side().is_some() && from.side() != to.side();
            (from.shown() || to.shown() || crosses).then_some((line, from, to))
        })
    }

    /// What the cell for `row` (with the lanes `passing` through it), followed by `next`,
    /// paints, colours aside: each line as its kind and ends, where the dot is, and its
    /// joins to the rows around.
    #[cfg(test)]
    pub(crate) fn drawing(
        row: &GraphRow,
        passing: &[(u16, LaneId)],
        next: Option<&GraphRow>,
        spacing: GraphSpacing,
    ) -> Drawing {
        let cell = Self::new(
            row,
            passing,
            next,
            |_| Hsla::default(),
            false,
            |_| false,
            Hsla::default(),
            spacing,
        );
        let mut lines: Vec<(EdgeKind, End, End)> = cell
            .drawn_lines()
            .map(|(line, from, to)| (line.kind, from, to))
            .collect();
        lines.sort_unstable();
        Drawing {
            lines,
            dot: spacing.dot(cell.column),
            joins: (cell.joins.up.is_some(), cell.joins.down.is_some()),
        }
    }
}

/// What a graph cell paints, colours aside ([`GraphCell::drawing`]).
#[cfg(test)]
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Drawing {
    /// Each line as its kind and the ends it runs between, sorted.
    pub(crate) lines: Vec<(EdgeKind, End, End)>,
    /// Where the dot is.
    pub(crate) dot: End,
    /// Whether the dot is joined to the row above and to the row below.
    pub(crate) joins: (bool, bool),
}

impl RenderOnce for GraphCell {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        div()
            .flex_none()
            .w(self.spacing.width())
            .mr(metrics::GRAPH_TEXT_GAP)
            .h_full()
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, (), window, _| {
                        window.with_content_mask(Some(ContentMask { bounds }), |window| {
                            paint(&self, bounds, window);
                        });
                    },
                )
                .size_full(),
            )
    }
}

/// How a line is painted beyond its colour.
#[derive(Clone, Copy, Debug)]
enum Look {
    /// Fully drawn.
    Solid,
    /// Fading out between two horizontal positions: drawn at the first, gone at the second.
    Fades(Pixels, Pixels),
    /// Faint all along (crossing the shown lanes between clipped ones).
    Faint,
}

/// Paints the lines, then the dot over them.
fn paint(cell: &GraphCell, bounds: Bounds<Pixels>, window: &mut Window) {
    let spacing = cell.spacing;
    let x = |end: End| bounds.left() + spacing.x(end);
    let (top, middle, bottom) = (bounds.top(), bounds.center().y, bounds.bottom());
    for (line, from, to) in cell.drawn_lines() {
        let (start, end) = match line.kind {
            EdgeKind::Up => (point(x(from), top), point(x(to), middle)),
            EdgeKind::Down => (point(x(from), middle), point(x(to), bottom)),
            EdgeKind::Through => (point(x(from), top), point(x(from), bottom)),
        };
        let width = if line.head {
            metrics::GRAPH_HEAD_LINE_WIDTH
        } else {
            metrics::GRAPH_LINE_WIDTH
        };
        let look = match (from.side(), to.side()) {
            (None, None) => Look::Solid,
            (Some(side), None) | (None, Some(side)) => {
                let (solid, clear) = spacing.fade(side);
                Look::Fades(bounds.left() + solid, bounds.left() + clear)
            }
            (Some(_), Some(_)) => Look::Faint,
        };
        stroke(start, end, width, line.color, look, window);
    }
    for (join, from, to) in [
        (cell.joins.up, top, middle),
        (cell.joins.down, middle, bottom),
    ] {
        if let (Some(color), End::ClippedDot(side)) = (join, spacing.dot(cell.column)) {
            let dot_x = x(End::ClippedDot(side));
            stroke(
                point(dot_x, from),
                point(dot_x, to),
                metrics::GRAPH_LINE_WIDTH,
                color.opacity(CLIPPED_OPACITY),
                Look::Solid,
                window,
            );
        }
    }
    let radius = metrics::GRAPH_DOT / 2.;
    let dot = spacing.dot(cell.column);
    let (outline, fill) = if dot.shown() {
        (cell.dot, cell.dot_fill)
    } else {
        (cell.dot.opacity(CLIPPED_OPACITY), cell.background)
    };
    let center = point(x(dot), middle);
    window.paint_quad(quad(
        Bounds::new(
            point(center.x - radius, center.y - radius),
            size(metrics::GRAPH_DOT, metrics::GRAPH_DOT),
        ),
        Corners::all(radius),
        fill,
        Edges::all(metrics::GRAPH_LINE_WIDTH),
        outline,
        BorderStyle::Solid,
    ));
}

/// How much wider an S-curve is stroked than a straight line of the same width (see
/// [`stroke`]).
const CURVE_WIDTH: f32 = 1.25;

/// A line from `start` to `end`: straight within one column, otherwise an S-curve whose
/// ends leave and arrive vertically, painted as `look` says.
///
/// Most lines are straight lanes passing by, so a straight solid line is painted as a
/// plain quad, one rectangle `width` wide, rather than a path the GPU tessellates.
///
/// A path's anti-aliasing covers less of each pixel than a quad's exact coverage, so an
/// S-curve stroked at the lanes' width reads thinner and dimmer than the straight lines it
/// joins, with a darker pixel where it arrives on one. It is stroked `CURVE_WIDTH` times
/// wider, and runs on straight for one line width past each end, over the lane it leaves
/// and the one it joins (the colours are opaque, so the overlap never darkens).
fn stroke(
    start: Point<Pixels>,
    end: Point<Pixels>,
    width: Pixels,
    color: Hsla,
    look: Look,
    window: &mut Window,
) {
    let color = match look {
        Look::Faint => color.opacity(CLIPPED_OPACITY),
        Look::Solid | Look::Fades(..) => color,
    };
    if start.x == end.x && !matches!(look, Look::Fades(..)) {
        window.paint_quad(fill(straight_line(start, end, width), color));
        return;
    }
    let curved = start.x != end.x;
    let width = if curved { width * CURVE_WIDTH } else { width };
    let mut path = PathBuilder::stroke(width);
    if curved {
        let overlap = if end.y >= start.y {
            metrics::GRAPH_LINE_WIDTH
        } else {
            -metrics::GRAPH_LINE_WIDTH
        };
        let bend = (start.y + end.y) / 2.;
        path.move_to(point(start.x, start.y - overlap));
        path.line_to(start);
        path.cubic_bezier_to(end, point(start.x, bend), point(end.x, bend));
        path.line_to(point(end.x, end.y + overlap));
    } else {
        path.move_to(start);
        path.line_to(end);
    }
    let path = match path.build() {
        Ok(path) => path,
        Err(error) => {
            tracing::debug!(%error, "cannot build a graph line");
            return;
        }
    };
    match look {
        Look::Solid | Look::Faint => window.paint_path(path, color),
        Look::Fades(solid, clear) => {
            // The gradient runs across the path's bounds, left to right: the curve's hull
            // plus half the line on each side; its stops go in that order.
            let left = start.x.min(end.x) - width / 2.;
            let span = (start.x - end.x).abs() + width;
            let at = |x: Pixels| (x - left) / span;
            let (drawn, gone) = (
                linear_color_stop(color, at(solid)),
                linear_color_stop(color.opacity(0.), at(clear)),
            );
            let gradient = if solid <= clear {
                linear_gradient(90., drawn, gone)
            } else {
                linear_gradient(90., gone, drawn)
            };
            window.paint_path(path, gradient);
        }
    }
}

/// The rectangle a straight vertical line from `start` to `end`, `width` wide, covers: the
/// same pixels a stroked path with butt ends would.
fn straight_line(start: Point<Pixels>, end: Point<Pixels>, width: Pixels) -> Bounds<Pixels> {
    let top = start.y.min(end.y);
    Bounds::new(
        point(start.x - width / 2., top),
        size(width, (start.y - end.y).abs()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_straight_line_covers_its_width_centred_on_the_lane() {
        let line = straight_line(
            point(gpui::px(21.), gpui::px(32.)),
            point(gpui::px(21.), gpui::px(16.)),
            gpui::px(1.5),
        );
        assert_eq!(line.origin, point(gpui::px(20.25), gpui::px(16.)));
        assert_eq!(line.size, size(gpui::px(1.5), gpui::px(16.)));
    }

    /// A list wide enough for `slots` lanes at `pitch` in the gutter's share.
    fn list_for(slots: u16, pitch: Pixels) -> Pixels {
        pitch * f32::from(slots) / MAX_SHARE + gpui::px(0.01)
    }

    #[test]
    fn the_gutter_grows_with_the_lanes_then_tightens_then_scrolls() {
        let full = metrics::GRAPH_LANE_PITCH;
        let list = list_for(6, full);
        for needed in 1..=6 {
            let spacing = GraphSpacing::fit(needed, list, 0);
            assert_eq!(spacing.width(), full * f32::from(needed));
            assert_eq!(spacing.shown(), 0..needed);
            assert!(!spacing.scrolls());
        }
        assert_eq!(
            GraphSpacing::fit(0, list, 0),
            GraphSpacing::fit(1, list, 0),
            "always a lane"
        );
        // More lanes than fit at the full pitch: closer together, all of them shown.
        let tight = GraphSpacing::fit(8, list, 3);
        assert!(!tight.scrolls(), "{tight:?}");
        assert_eq!(
            tight.shown(),
            0..8,
            "nothing to scroll: the scroll is ignored"
        );
        assert!(tight.pitch() < full && tight.pitch() >= min_pitch());
        assert!(tight.width() <= GraphSpacing::room(list));
        // As far apart as the room allows, in whole pixels, however many lanes share it:
        // up to 32 at the widest list.
        let widest = gpui::px(720.);
        let room = GraphSpacing::room(widest);
        for needed in 2..=32 {
            let spacing = GraphSpacing::fit(needed, widest, 0);
            assert!(!spacing.scrolls(), "{needed}: {spacing:?}");
            let widest_pitch = (room / f32::from(needed)).floor().min(full);
            assert_eq!(spacing.pitch(), widest_pitch, "{needed}: {spacing:?}");
        }
        // More than fit at the narrowest pitch: scrolled, every slot at that pitch.
        let wide = GraphSpacing::fit(100, list, 0);
        assert!(wide.scrolls());
        assert_eq!(wide.pitch(), min_pitch());
        assert!(wide.width() <= GraphSpacing::room(list));
    }

    #[test]
    fn the_gutter_never_takes_more_than_its_share_of_the_list() {
        for list in [320., 432., 560., 720., 1_200.] {
            let list = gpui::px(list);
            for needed in [1, 2, 5, 9, 13, 17, 20, 25, 40, 100, 1_000, u16::MAX] {
                for first in [0, 1, 7, 50, u16::MAX] {
                    let spacing = GraphSpacing::fit(needed, list, first);
                    assert!(
                        spacing.width() <= GraphSpacing::room(list),
                        "{list:?} {needed} {first}: {spacing:?}"
                    );
                    assert!(spacing.pitch() >= min_pitch());
                    assert!(spacing.lanes >= needed.clamp(1, 2), "{spacing:?}");
                }
            }
        }
    }

    #[test]
    fn scrolling_reaches_every_column_and_keeps_its_slots() {
        let list = gpui::px(432.);
        for needed in [20, 25, 40, 100, 1_000] {
            let at_start = GraphSpacing::fit(needed, list, 0);
            let slots = at_start.slots();
            let mut seen = vec![false; usize::from(needed)];
            for first in 0..=needed {
                let spacing = GraphSpacing::fit(needed, list, first);
                assert_eq!(spacing.slots(), slots, "the gutter keeps its width");
                assert_eq!(spacing.width(), at_start.width());
                assert_eq!(spacing.left, spacing.first() > 0);
                assert_eq!(spacing.right, spacing.shown().end < needed);
                assert!(spacing.first() <= spacing.last_first());
                for column in spacing.shown() {
                    seen[usize::from(column)] = true;
                    assert_eq!(spacing.side(column), None);
                }
                if spacing.left {
                    assert_eq!(spacing.side(spacing.first() - 1), Some(Side::Left));
                }
                if spacing.right {
                    assert_eq!(spacing.side(spacing.shown().end), Some(Side::Right));
                }
            }
            assert!(
                seen.iter().all(|&seen| seen),
                "{needed}: a column is never shown"
            );
            let end = GraphSpacing::fit(needed, list, at_start.last_first());
            assert_eq!(
                end.shown().end,
                needed,
                "scrolled right, the last lanes are shown"
            );
        }
    }

    #[test]
    fn revealing_a_column_brings_it_into_view_with_the_least_scroll() {
        let list = gpui::px(432.);
        let needed = 60;
        for first in [0, 9, 30, 59] {
            let spacing = GraphSpacing::fit(needed, list, first);
            for column in 0..needed {
                let revealed = GraphSpacing::fit(needed, list, spacing.reveal(column));
                assert!(
                    revealed.shows(column),
                    "from {first}, column {column}: {revealed:?}"
                );
                if spacing.shows(column) {
                    assert_eq!(revealed, spacing, "a shown column does not scroll");
                }
            }
        }
        let unclipped = GraphSpacing::fit(3, list, 0);
        assert_eq!(unclipped.reveal(2), 0);
    }

    #[test]
    fn every_glyph_stays_inside_the_gutter_with_room_before_the_text() {
        // The outermost dots (a shown lane's or a clipped one's) end inside the gutter's
        // edges, and the text starts a further gap away.
        let radius = metrics::GRAPH_DOT / 2.;
        for list in [320., 432., 720.] {
            for needed in [1, 3, 9, 20, 40, 400] {
                for first in [0, 5, 400] {
                    let spacing = GraphSpacing::fit(needed, gpui::px(list), first);
                    let shown = spacing.shown();
                    let rightmost = if spacing.right {
                        spacing.x(End::ClippedDot(Side::Right))
                    } else {
                        spacing.center(shown.end - 1)
                    };
                    let leftmost = if spacing.left {
                        spacing.x(End::ClippedDot(Side::Left))
                    } else {
                        spacing.center(shown.start)
                    };
                    let clearance = spacing.width() - (rightmost + radius);
                    assert!(clearance >= Pixels::ZERO, "{needed}: {clearance:?}");
                    assert!(clearance + metrics::GRAPH_TEXT_GAP >= metrics::GRAPH_DOT);
                    assert!(leftmost - radius >= Pixels::ZERO, "{spacing:?}");
                    // Neighbouring lanes never touch a dot.
                    assert!(spacing.pitch() - radius > metrics::GRAPH_LINE_WIDTH);
                }
            }
        }
    }

    fn cell(column: u16, lines: &[(EdgeKind, u16, u16)], spacing: GraphSpacing) -> GraphCell {
        GraphCell {
            lines: lines
                .iter()
                .map(|&(kind, from, to)| Line {
                    kind,
                    from,
                    to,
                    color: Hsla::default(),
                    head: false,
                })
                .collect(),
            column,
            dot: Hsla::default(),
            dot_fill: Hsla::default(),
            background: Hsla::default(),
            joins: Joins::default(),
            spacing,
        }
    }

    fn drawn(cell: &GraphCell) -> Vec<(EdgeKind, End, End)> {
        cell.drawn_lines()
            .map(|(line, from, to)| (line.kind, from, to))
            .collect()
    }

    /// A gutter of four slots: lanes 0 to 2 shown, the fourth the fade of the rest.
    fn four_slots() -> GraphSpacing {
        let spacing = GraphSpacing::fit(20, list_for(4, min_pitch()), 0);
        assert_eq!(
            (spacing.shown(), spacing.left, spacing.right),
            (0..3, false, true)
        );
        spacing
    }

    #[test]
    fn consecutive_clipped_dots_join_only_through_their_own_line() {
        let spacing = four_slots();
        let row = |column, link: Option<u16>| GraphRow {
            column,
            lane: 0,
            edges: Box::default(),
            link: link.map(|column| Link { column, lane: 0 }),
        };
        // Joined: both dots clipped, the line between them in a clipped column.
        let upper = row(6, None);
        let lower = row(6, Some(6));
        assert_eq!(
            GraphCell::drawing(&upper, &[], Some(&lower), spacing).joins,
            (false, true)
        );
        assert_eq!(
            GraphCell::drawing(&lower, &[], None, spacing).joins,
            (true, false)
        );
        // The lower commit is no child's parent above it: nothing joins them.
        let unrelated = row(7, None);
        assert_eq!(
            GraphCell::drawing(&upper, &[], Some(&unrelated), spacing).joins,
            (false, false)
        );
        // A shown dot never joins.
        let shown = row(2, Some(6));
        assert_eq!(
            GraphCell::drawing(&upper, &[], Some(&shown), spacing).joins,
            (false, false)
        );
        assert_eq!(
            GraphCell::drawing(&shown, &[], None, spacing).joins,
            (false, false)
        );
        // Scrolled: dots clipped on the left join through a line clipped on the left, never
        // through one that is shown or clipped on the other side.
        let scrolled = GraphSpacing::fit(20, list_for(6, min_pitch()), 8);
        assert_eq!(scrolled.side(3), Some(Side::Left));
        let (upper, lower) = (row(3, None), row(3, Some(3)));
        assert_eq!(
            GraphCell::drawing(&upper, &[], Some(&lower), scrolled).joins,
            (false, true)
        );
        let through_shown = row(3, Some(9));
        assert_eq!(
            GraphCell::drawing(&through_shown, &[], None, scrolled).joins,
            (false, false)
        );
    }

    #[test]
    fn lines_to_clipped_lanes_run_to_their_edge_and_lines_between_them_are_left_out() {
        use EdgeKind::{Down, Through, Up};
        use End::{ClippedDot, Edge, Lane};
        let spacing = four_slots();
        // A shown dot merging a clipped lane, with clipped lanes passing by.
        let merge = cell(
            1,
            &[(Up, 1, 1), (Through, 9, 9), (Down, 1, 1), (Down, 1, 9)],
            spacing,
        );
        assert_eq!(
            drawn(&merge),
            [
                (Up, Lane(1), Lane(1)),
                (Down, Lane(1), Lane(1)),
                (Down, Lane(1), Edge(Side::Right))
            ]
        );
        // A clipped dot: its line into a shown lane starts at the faded dot; its lines
        // between clipped lanes are not drawn.
        let clipped = cell(6, &[(Up, 6, 6), (Through, 0, 0), (Down, 6, 0)], spacing);
        assert_eq!(
            drawn(&clipped),
            [
                (Through, Lane(0), Lane(0)),
                (Down, ClippedDot(Side::Right), Lane(0))
            ]
        );
        // A shown dot whose incoming line comes back from a clipped lane.
        let back = cell(2, &[(Up, 7, 2), (Down, 2, 2)], spacing);
        assert_eq!(
            drawn(&back),
            [(Up, Edge(Side::Right), Lane(2)), (Down, Lane(2), Lane(2))]
        );
    }

    #[test]
    fn scrolled_lines_fade_towards_the_side_they_leave_and_crossing_lines_are_kept() {
        use EdgeKind::{Down, Through, Up};
        use End::{ClippedDot, Edge, Lane};
        // Six slots scrolled to column 8: a fade slot, lanes 8 to 11, a fade slot.
        let spacing = GraphSpacing::fit(40, list_for(6, min_pitch()), 8);
        assert_eq!(
            (spacing.shown(), spacing.left, spacing.right),
            (8..12, true, true)
        );
        // A dot on main (column 0, clipped left) merging a branch far right, while lanes
        // pass by on both sides and in the shown ones.
        let main = cell(
            0,
            &[
                (Up, 0, 0),
                (Through, 3, 3),
                (Through, 9, 9),
                (Through, 30, 30),
                (Down, 0, 0),
                (Down, 0, 30),
                (Down, 0, 10),
            ],
            spacing,
        );
        assert_eq!(
            drawn(&main),
            [
                (Through, Lane(9), Lane(9)),
                (Down, ClippedDot(Side::Left), Edge(Side::Right)),
                (Down, ClippedDot(Side::Left), Lane(10)),
            ],
            "the merge from far right crosses the shown lanes; the left side's own lines stay"
        );
        let (solid, clear) = spacing.fade(Side::Left);
        assert!(
            clear < solid,
            "a line leaving on the left fades towards the left edge"
        );
        assert_eq!(spacing.x(Edge(Side::Left)), Pixels::ZERO);
        assert_eq!(spacing.x(Edge(Side::Right)), spacing.width());
        assert_eq!(
            spacing.center(8),
            spacing.pitch() * 1.5,
            "after the left fade slot"
        );
    }
}
