//! Annotations: what a caller adds to the diff's lines without changing them. Review
//! threads, comment composers and conflict notes are drawn as **blocks** between lines;
//! commented or conflicting lines carry a **gutter marker**; and with range selection on,
//! the user picks a **line range** to comment on (GitHub's multi-line comments).
//!
//! # Placing
//!
//! An [`Annotation`] names a line the way GitHub's review API does: a [`DiffSide`] (`LEFT`
//! is [`DiffSide::Old`], `RIGHT` is [`DiffSide::New`]) and a 1-based line number on that
//! side, in a [`LineRef`]. A block goes directly below that line, after earlier blocks on
//! the same line, in the order given to [`DiffView::set_annotations`]. In split layout a
//! block takes the half of its side; in unified layout the whole width. An annotation whose
//! line the diff does not show (outside every hunk and not revealed as context) is not drawn
//! and is listed by [`DiffView::unplaced_annotations`]; revealing context that holds the line
//! places it.
//!
//! # Heights and scrolling
//!
//! Block rows are measured by the list like any row; code rows keep their one-line height
//! hints (`row_list`). The list scrolls by row and offset within the row, so a block above
//! the viewport that grows or shrinks never moves what is on screen. Two things could, and
//! the view avoids both:
//!
//! - **Resetting the list** (which scrolls to the top): changing annotations only splices the
//!   block rows that came or went ([`rows::splice_ops`]), never the code rows around them,
//!   so a splice can contain the top row only when that row is a block being removed.
//! - **Stale heights**: the view observes every block's entity and remeasures that block's
//!   row when the entity notifies, so a block that grew off-screen is measured again before
//!   it is shown. Blocks are measured in the list's overdraw before they scroll into view.
//!
//! # Range selection
//!
//! With [`DiffView::set_range_selection`] on, a press on a line number starts a range on
//! that number's side, a drag over the numbers extends it within the hunk, and the release
//! sends [`DiffViewEvent::LinesSelected`]. Shift+click extends the last range, and in a
//! read-only diff Shift+↑/↓ extend from the line cursor; [`DiffView::select_cursor_lines`]
//! sends the event for the keyboard (the screen's comment key), and
//! [`DiffView::cursor_lines`] says beforehand which lines that would be (a menu's label).
//! A line number where a range may start shows a quiet "+" while the pointer is over it, as
//! github.com does. The range stays highlighted
//! until [`DiffView::clear_line_range`], a new file, or another range. GitHub accepts
//! comments only on lines of one hunk, so a range never leaves the hunk it started in, and
//! revealed context lines (not part of the diff) take none.
//!
//! # Threading
//!
//! Everything here runs on the UI thread and is linear in the number of rows only when the
//! annotations change; drawing a row looks its markers up in a map.

use std::{collections::HashMap, rc::Rc};

use gpui::{AnyView, Bounds, Context, Entity, Hsla, Pixels, Render, Subscription, Window};
use lycoris_theme::{ActiveTheme as _, Colors};

use super::{DiffView, DiffViewEvent, rows::Row};

/// A side of the diff, as GitHub's review API names lines: `LEFT` is the old side, `RIGHT`
/// the new.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum DiffSide {
    /// The old side (GitHub `LEFT`): removed and context lines, by old line number.
    Old,
    /// The new side (GitHub `RIGHT`): added and context lines, by new line number.
    New,
}

/// A line of the diff: a side and a 1-based line number on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct LineRef {
    /// The side the number counts on.
    pub side: DiffSide,
    /// The 1-based line number on `side`.
    pub line: u32,
}

impl LineRef {
    /// Line `line` of the old side.
    pub fn old(line: u32) -> Self {
        Self {
            side: DiffSide::Old,
            line,
        }
    }

    /// Line `line` of the new side.
    pub fn new(line: u32) -> Self {
        Self {
            side: DiffSide::New,
            line,
        }
    }
}

/// The caller's key for an annotation, unique among the annotations of one view. Keeping
/// the same id for the same thread across updates keeps its row (and its measured height).
pub type AnnotationId = u64;

/// What a gutter marker means; the view picks the colour from the theme.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MarkerTone {
    /// The accent: a line with a review thread.
    Accent,
    /// Attention (the warning colour): a pending, unsent comment.
    Attention,
    /// Danger: a conflict.
    Danger,
    /// Muted: a resolved or outdated thread.
    Muted,
}

impl MarkerTone {
    fn color(self, colors: &Colors) -> Hsla {
        match self {
            MarkerTone::Accent => colors.accent_solid,
            MarkerTone::Attention => colors.warning,
            MarkerTone::Danger => colors.danger,
            MarkerTone::Muted => colors.text_tertiary,
        }
    }
}

/// Subscribes the view to a block's entity (see the module docs: a notify remeasures it).
type Observe = Rc<dyn Fn(AnnotationId, &mut Context<'_, DiffView>) -> Subscription>;

/// A block drawn between lines: the caller's view and how to watch it.
#[derive(Clone)]
struct Block {
    view: AnyView,
    observe: Observe,
}

/// Something drawn on the diff's lines: a block below a line, a gutter marker on a line or
/// range, or both. See the module docs.
#[derive(Clone)]
pub struct Annotation {
    id: AnnotationId,
    at: LineRef,
    from: Option<LineRef>,
    block: Option<Block>,
    marker: Option<MarkerTone>,
}

impl std::fmt::Debug for Annotation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Annotation")
            .field("id", &self.id)
            .field("at", &self.at)
            .field("from", &self.from)
            .field(
                "block",
                &self.block.as_ref().map(|block| block.view.entity_id()),
            )
            .field("marker", &self.marker)
            .finish()
    }
}

impl Annotation {
    /// A block showing `view` directly below line `at`. The diff measures the view's height
    /// and remeasures it whenever the view notifies.
    pub fn block<V: Render>(id: AnnotationId, at: LineRef, view: Entity<V>) -> Self {
        let watched = view.clone();
        let observe: Observe = Rc::new(move |id, cx: &mut Context<'_, DiffView>| {
            cx.observe(&watched, move |this, _, cx| this.block_changed(id, cx))
        });
        Self {
            id,
            at,
            from: None,
            block: Some(Block {
                view: view.into(),
                observe,
            }),
            marker: None,
        }
    }

    /// A gutter marker on line `at`, without a block.
    pub fn marker(id: AnnotationId, at: LineRef, tone: MarkerTone) -> Self {
        Self {
            id,
            at,
            from: None,
            block: None,
            marker: Some(tone),
        }
    }

    /// Adds a gutter marker of `tone` (to a block's line, or its range).
    #[must_use]
    pub fn with_marker(mut self, tone: MarkerTone) -> Self {
        self.marker = Some(tone);
        self
    }

    /// Makes the annotation cover lines `from` through its line (a multi-line comment): the
    /// marker shows on each of them; the block stays below the last.
    #[must_use]
    pub fn starting_at(mut self, from: LineRef) -> Self {
        self.from = Some(from);
        self
    }

    /// The caller's id.
    pub fn id(&self) -> AnnotationId {
        self.id
    }

    /// The line the block goes below (the last line of a range).
    pub fn at(&self) -> LineRef {
        self.at
    }
}

/// The annotations of a view and what placing them derived.
#[derive(Default)]
pub(super) struct Annotations {
    /// In the caller's order, ids unique.
    list: Vec<Annotation>,
    /// Index into `list` by id.
    by_id: HashMap<AnnotationId, usize>,
    /// One subscription per block entity, by annotation id.
    watching: HashMap<AnnotationId, (gpui::EntityId, Subscription)>,
    /// The row of each placed block.
    block_rows: HashMap<AnnotationId, usize>,
    /// Marker colours per row: `[old side, new side]`.
    markers: HashMap<usize, [Option<MarkerTone>; 2]>,
    /// Ids whose line the diff does not show.
    unplaced: Vec<AnnotationId>,
}

/// A line range being picked or picked: rows of one hunk, and the side the press was on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct RangeState {
    /// The row the range started on.
    pub(super) anchor: usize,
    /// The row it extends to.
    pub(super) head: usize,
    /// The side of the number pressed, which decides the side of context lines.
    pub(super) side: DiffSide,
    /// A drag over the numbers is in progress.
    pub(super) dragging: bool,
}

impl DiffView {
    /// Replaces the annotations (see the module docs). Blocks whose id stayed keep their row
    /// and measured height; rows of blocks that came or went are spliced in and out without
    /// moving what is on screen. Ids must be unique: a repeated id keeps the first.
    pub fn set_annotations(&mut self, annotations: Vec<Annotation>, cx: &mut Context<'_, Self>) {
        let mut list = Vec::with_capacity(annotations.len());
        let mut by_id = HashMap::with_capacity(annotations.len());
        for annotation in annotations {
            debug_assert!(
                !by_id.contains_key(&annotation.id),
                "annotation ids must be unique"
            );
            if let std::collections::hash_map::Entry::Vacant(entry) = by_id.entry(annotation.id) {
                entry.insert(list.len());
                list.push(annotation);
            }
        }
        // Blocks that show a different entity under the same id are measured again.
        let mut changed = Vec::new();
        let mut watching = std::mem::take(&mut self.annotations.watching);
        let mut kept = HashMap::new();
        for annotation in &list {
            let Some(block) = &annotation.block else {
                continue;
            };
            let entity = block.view.entity_id();
            match watching.remove(&annotation.id) {
                Some((old, subscription)) if old == entity => {
                    kept.insert(annotation.id, (old, subscription));
                }
                previous => {
                    if previous.is_some() {
                        changed.push(annotation.id);
                    }
                    let subscription = (block.observe)(annotation.id, cx);
                    kept.insert(annotation.id, (entity, subscription));
                }
            }
        }
        drop(watching);
        self.annotations.list = list;
        self.annotations.by_id = by_id;
        self.annotations.watching = kept;
        self.rebuild_rows(cx);
        for id in changed {
            self.block_changed(id, cx);
        }
    }

    /// The annotations given last.
    pub fn annotations(&self) -> &[Annotation] {
        &self.annotations.list
    }

    /// Whether what the view draws depends only on the view itself: no annotation block and
    /// no media, which are the caller's views and may read anything. Only then may a caller
    /// keep the last frame's drawing until the view notifies (`Entity::cached`).
    pub fn draws_only_itself(&self) -> bool {
        self.media.is_none() && self.annotations.list.iter().all(|one| one.block.is_none())
    }

    /// The ids of annotations whose line the diff does not show, in the order given.
    pub fn unplaced_annotations(&self) -> &[AnnotationId] {
        &self.annotations.unplaced
    }

    /// Scrolls annotation `id` into view (its block, or its line for a marker) and puts the
    /// line cursor on its line, as walking threads does. Returns whether it is placed.
    pub fn reveal_annotation(&mut self, id: AnnotationId, cx: &mut Context<'_, Self>) -> bool {
        let Some(annotation) = self
            .annotations
            .by_id
            .get(&id)
            .and_then(|&index| self.annotations.list.get(index))
        else {
            return false;
        };
        let at = annotation.at;
        let line_row = self.locate(&self.rows, [at]).get(&at).copied();
        let Some(row) = self.annotations.block_rows.get(&id).copied().or(line_row) else {
            return false;
        };
        self.cursor = line_row;
        self.anchor = None;
        self.reveal.row(&self.list, row);
        cx.notify();
        true
    }

    /// Where the row showing `line` was last drawn, in window coordinates; `None` when the
    /// diff does not show the line or the row is not laid out (scrolled far away). For
    /// placing a popover beside a line.
    pub fn line_bounds(&self, line: LineRef) -> Option<Bounds<Pixels>> {
        // Only rows the last frame drew are laid out, so only they need searching.
        let drawn = self.drawn.start.min(self.rows.len())..self.drawn.end.min(self.rows.len());
        let rows = self.rows.get(drawn.clone())?;
        let row = self.locate(rows, [line]).get(&line).copied()?;
        self.list.bounds_for_item(drawn.start + row)
    }

    /// Where annotation `id`'s block was last drawn, in window coordinates.
    pub fn annotation_bounds(&self, id: AnnotationId) -> Option<Bounds<Pixels>> {
        let row = self.annotations.block_rows.get(&id).copied()?;
        self.list.bounds_for_item(row)
    }

    /// The block entity of annotation `id` notified: its height may have changed, so its
    /// row is measured again on the next layout, keeping the scroll position.
    fn block_changed(&mut self, id: AnnotationId, cx: &mut Context<'_, Self>) {
        if let Some(&row) = self.annotations.block_rows.get(&id) {
            self.list.remeasure_items(row..row + 1);
            cx.notify();
        }
    }

    /// Inserts the block rows into `base` (code rows only) after the rows of their lines,
    /// and records which annotations found no line.
    pub(super) fn place_blocks(&mut self, base: Vec<Row>) -> Vec<Row> {
        self.annotations.unplaced.clear();
        if self.annotations.list.is_empty() {
            return base;
        }
        let located = self.locate(&base, self.annotations.list.iter().map(|a| a.at));
        let mut after: HashMap<usize, Vec<AnnotationId>> = HashMap::new();
        for annotation in &self.annotations.list {
            match located.get(&annotation.at) {
                Some(&row) => {
                    if annotation.block.is_some() {
                        after.entry(row).or_default().push(annotation.id);
                    }
                }
                None => self.annotations.unplaced.push(annotation.id),
            }
        }
        if after.is_empty() {
            return base;
        }
        let blocks: usize = after.values().map(Vec::len).sum();
        let mut rows = Vec::with_capacity(base.len() + blocks);
        for (index, row) in base.into_iter().enumerate() {
            rows.push(row);
            if let Some(ids) = after.remove(&index) {
                rows.extend(ids.into_iter().map(Row::Block));
            }
        }
        rows
    }

    /// Indexes block rows and marker rows over the current rows.
    pub(super) fn index_annotations(&mut self) {
        self.annotations.block_rows.clear();
        self.annotations.markers.clear();
        if self.annotations.list.is_empty() {
            return;
        }
        for (index, row) in self.rows.iter().enumerate() {
            if let Row::Block(id) = row {
                self.annotations.block_rows.insert(*id, index);
            }
        }
        let marked: Vec<(LineRef, LineRef, MarkerTone)> = self
            .annotations
            .list
            .iter()
            .filter_map(|a| Some((a.from.unwrap_or(a.at), a.at, a.marker?)))
            .collect();
        if marked.is_empty() {
            return;
        }
        let located = self.locate(
            &self.rows,
            marked.iter().flat_map(|&(from, at, _)| [from, at]),
        );
        for (from, at, tone) in marked {
            let (Some(&first), Some(&last)) = (located.get(&from), located.get(&at)) else {
                continue;
            };
            for row in first.min(last)..=first.max(last) {
                let Some(numbers) = self.row_numbers(row) else {
                    continue;
                };
                // The marker's side when the row has a number there, else the side it has.
                let side = match (at.side, numbers) {
                    (DiffSide::Old, [Some(_), _]) | (DiffSide::New, [_, None]) => 0,
                    _ => 1,
                };
                let slots = self.annotations.markers.entry(row).or_default();
                if let Some(slot) = slots.get_mut(side) {
                    *slot = Some(tone);
                }
            }
        }
    }

    /// The marker colours of row `row`: `[old side, new side]`.
    pub(super) fn markers_at(&self, row: usize, colors: &Colors) -> [Option<Hsla>; 2] {
        self.annotations
            .markers
            .get(&row)
            .map_or([None, None], |tones| {
                tones.map(|tone| tone.map(|tone| tone.color(colors)))
            })
    }

    /// The block view row `row` shows, if it is a block row.
    pub(super) fn block_view(&self, id: AnnotationId) -> Option<(AnyView, DiffSide)> {
        let annotation = self
            .annotations
            .by_id
            .get(&id)
            .and_then(|&index| self.annotations.list.get(index))?;
        Some((annotation.block.as_ref()?.view.clone(), annotation.at.side))
    }

    /// The old and new line numbers row `row` shows (`None` for rows that show no line).
    pub(super) fn row_numbers(&self, row: usize) -> Option<[Option<u32>; 2]> {
        let hunks = self.file.as_ref()?.hunks();
        let line = |hunk: usize, line: usize| hunks.get(hunk)?.lines.get(line);
        Some(match *self.rows.get(row)? {
            Row::Line(id) => {
                let line = line(id.hunk, id.line)?;
                [line.old_line, line.new_line]
            }
            Row::Pair { hunk, old, new } => [
                old.and_then(|index| line(hunk, index)?.old_line),
                new.and_then(|index| line(hunk, index)?.new_line),
            ],
            Row::Context { gap, index } => {
                let gap = self.gaps.get(gap)?;
                [Some(gap.old_line(index)), Some(gap.new_line(index))]
            }
            _ => return None,
        })
    }

    /// Finds the rows of `rows` (built for this view's file) showing each of `wanted`, in one
    /// pass over the rows. Down the rows, each side's line numbers only grow (gaps, hunks
    /// and their lines are in file order), so the pass walks the wanted numbers in order
    /// beside them instead of looking each row up.
    pub(super) fn locate(
        &self,
        rows: &[Row],
        wanted: impl IntoIterator<Item = LineRef>,
    ) -> HashMap<LineRef, usize> {
        let mut old = Vec::new();
        let mut new = Vec::new();
        for line in wanted {
            match line.side {
                DiffSide::Old => old.push(line.line),
                DiffSide::New => new.push(line.line),
            }
        }
        for numbers in [&mut old, &mut new] {
            numbers.sort_unstable();
            numbers.dedup();
        }
        let mut found = HashMap::with_capacity(old.len() + new.len());
        if old.is_empty() && new.is_empty() {
            return found;
        }
        let Some(file) = &self.file else {
            return found;
        };
        let hunks = file.hunks();
        let line = |hunk: usize, line: usize| hunks.get(hunk)?.lines.get(line);
        // The next wanted number on each side.
        let mut next = [0_usize; 2];
        for (index, row) in rows.iter().enumerate() {
            let numbers = match *row {
                Row::Line(id) => line(id.hunk, id.line).map(|line| [line.old_line, line.new_line]),
                Row::Pair { hunk, old, new } => Some([
                    old.and_then(|i| line(hunk, i)?.old_line),
                    new.and_then(|i| line(hunk, i)?.new_line),
                ]),
                Row::Context { gap, index } => self
                    .gaps
                    .get(gap)
                    .map(|gap| [Some(gap.old_line(index)), Some(gap.new_line(index))]),
                _ => None,
            };
            let Some(numbers) = numbers else {
                continue;
            };
            for (side, (number, wanted)) in numbers.into_iter().zip([&old, &new]).enumerate() {
                let (Some(number), Some(cursor)) = (number, next.get_mut(side)) else {
                    continue;
                };
                while wanted.get(*cursor).is_some_and(|&want| want < number) {
                    *cursor += 1;
                }
                if wanted.get(*cursor) == Some(&number) {
                    let side = if side == 0 {
                        DiffSide::Old
                    } else {
                        DiffSide::New
                    };
                    found.insert(LineRef { side, line: number }, index);
                    *cursor += 1;
                }
            }
            if next.first() >= Some(&old.len()) && next.get(1) >= Some(&new.len()) {
                break;
            }
        }
        found
    }

    // ----- Range selection -----

    /// Lets the user pick line ranges on the line numbers (see the module docs). Turning it
    /// off clears the range.
    pub fn set_range_selection(&mut self, enabled: bool, cx: &mut Context<'_, Self>) {
        if self.range_selectable != enabled {
            self.range_selectable = enabled;
            if !enabled {
                self.range = None;
            }
            cx.notify();
        }
    }

    /// The range last picked, first and last line, while it is shown.
    pub fn line_range(&self) -> Option<(LineRef, LineRef)> {
        let range = self.range.filter(|range| !range.dragging)?;
        self.range_refs(range)
    }

    /// Stops highlighting the picked range (the composer for it closed).
    pub fn clear_line_range(&mut self, cx: &mut Context<'_, Self>) {
        if self.range.take().is_some() {
            cx.notify();
        }
    }

    /// Picks the lines under the keyboard: the range Shift+↑/↓ extended, else the cursor's
    /// line, and sends [`DiffViewEvent::LinesSelected`]. Returns whether there was a line to
    /// pick (the cursor is on a hunk line).
    pub fn select_cursor_lines(&mut self, cx: &mut Context<'_, Self>) -> bool {
        let Some(range) = self.cursor_range() else {
            return false;
        };
        self.finish_range(range, cx)
    }

    /// The lines [`DiffView::select_cursor_lines`] would pick now, first and last: the range
    /// ending at the line cursor, else the cursor's line. `None` when the cursor is on no line
    /// of a hunk (a header, a revealed context line, a block) or range selection is off. A menu
    /// names its entry from this ("Comment on lines 3–5").
    pub fn cursor_lines(&self) -> Option<(LineRef, LineRef)> {
        if !self.range_selectable {
            return None;
        }
        self.range_refs(self.cursor_range()?)
    }

    /// The range ending at the cursor, or the cursor's line alone on the new side.
    fn cursor_range(&self) -> Option<RangeState> {
        match self.range {
            Some(range) if self.cursor == Some(range.head) => Some(range),
            _ => {
                let row = self.cursor.filter(|&row| self.range_line(row))?;
                Some(RangeState {
                    anchor: row,
                    head: row,
                    side: DiffSide::New,
                    dragging: false,
                })
            }
        }
    }

    /// Whether row `row` is a line of a hunk, where a range (a comment) may start.
    pub(super) fn is_range_line(&self, row: usize) -> bool {
        self.range_line(row)
    }

    /// Whether row `row` can be part of a range: a hunk line.
    fn range_line(&self, row: usize) -> bool {
        matches!(self.rows.get(row), Some(Row::Line(_) | Row::Pair { .. }))
    }

    /// The row nearest `row` towards it from `anchor` that is a line of `anchor`'s hunk.
    fn clamp_to_hunk(&self, anchor: usize, row: usize) -> usize {
        let hunk = self.rows.get(anchor).and_then(|row| row.hunk());
        let in_hunk = |index: usize| {
            self.range_line(index) && self.rows.get(index).and_then(|row| row.hunk()) == hunk
        };
        if in_hunk(row) {
            return row;
        }
        let mut last = anchor;
        if row > anchor {
            for index in anchor..=row.min(self.rows.len().saturating_sub(1)) {
                match self.rows.get(index) {
                    Some(Row::Block(_)) => {}
                    _ if in_hunk(index) => last = index,
                    _ => break,
                }
            }
        } else {
            for index in (row..=anchor).rev() {
                match self.rows.get(index) {
                    Some(Row::Block(_)) => {}
                    _ if in_hunk(index) => last = index,
                    _ => break,
                }
            }
        }
        last
    }

    /// The line row `row` shows on `side`, or on its other side when it has no line there
    /// (a removed line belongs to the old side whichever number was pressed).
    fn line_ref(&self, row: usize, side: DiffSide) -> Option<LineRef> {
        if !self.range_line(row) {
            return None;
        }
        match (side, self.row_numbers(row)?) {
            (DiffSide::Old, [Some(line), _]) | (DiffSide::New, [Some(line), None]) => {
                Some(LineRef::old(line))
            }
            (DiffSide::New, [_, Some(line)]) | (DiffSide::Old, [None, Some(line)]) => {
                Some(LineRef::new(line))
            }
            (_, [None, None]) => None,
        }
    }

    /// The first and last line of `range`.
    fn range_refs(&self, range: RangeState) -> Option<(LineRef, LineRef)> {
        let (first, last) = (range.anchor.min(range.head), range.anchor.max(range.head));
        Some((
            self.line_ref(first, range.side)?,
            self.line_ref(last, range.side)?,
        ))
    }

    /// Whether row `row` lies in the range shown (for the number cells' highlight).
    pub(super) fn in_line_range(&self, row: usize) -> bool {
        self.range.is_some_and(|range| {
            (range.anchor.min(range.head)..=range.anchor.max(range.head)).contains(&row)
                && self.range_line(row)
        })
    }

    /// Ends a range: keeps it shown and tells the owner.
    fn finish_range(&mut self, mut range: RangeState, cx: &mut Context<'_, Self>) -> bool {
        range.dragging = false;
        let Some((start, end)) = self.range_refs(range) else {
            self.range = None;
            cx.notify();
            return false;
        };
        self.range = Some(range);
        cx.emit(DiffViewEvent::LinesSelected { start, end });
        cx.notify();
        true
    }

    /// A press on the line number of `side` in row `row`.
    pub(super) fn range_down(
        &mut self,
        row: usize,
        side: DiffSide,
        shift: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        window.focus(&self.focus_handle, cx);
        if !self.range_line(row) {
            return;
        }
        self.text_selection = None;
        let range = match self.range {
            Some(range) if shift => RangeState {
                head: self.clamp_to_hunk(range.anchor, row),
                dragging: true,
                ..range
            },
            _ => RangeState {
                anchor: row,
                head: row,
                side,
                dragging: true,
            },
        };
        self.range = Some(range);
        self.cursor = Some(range.head);
        self.anchor = None;
        cx.notify();
    }

    /// The pointer moved over row `row` with the button down.
    pub(super) fn range_drag(&mut self, row: usize, cx: &mut Context<'_, Self>) -> bool {
        let Some(range) = self.range.filter(|range| range.dragging) else {
            return false;
        };
        let head = self.clamp_to_hunk(range.anchor, row);
        if head != range.head {
            self.range = Some(RangeState { head, ..range });
            self.cursor = Some(head);
            cx.notify();
        }
        true
    }

    /// The button came up: a range being dragged is picked.
    pub(super) fn range_up(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(range) = self.range.filter(|range| range.dragging) {
            self.finish_range(range, cx);
        }
    }

    /// Shift+↑/↓ in a read-only diff with range selection: extends the range from the
    /// cursor to `row` (within the hunk).
    pub(super) fn range_extend_to(&mut self, from: usize, row: usize) -> usize {
        let range = match self.range {
            Some(range) if range.head == from && !range.dragging => range,
            _ => RangeState {
                anchor: from,
                head: from,
                side: DiffSide::New,
                dragging: false,
            },
        };
        if !self.range_line(range.anchor) {
            return from;
        }
        let head = self.clamp_to_hunk(range.anchor, row);
        self.range = Some(RangeState { head, ..range });
        head
    }

    /// The side of the line-number column under window `x` in row `row`, when range
    /// selection is on and `x` is over one.
    pub(super) fn number_side_at(&self, row: usize, x: Pixels) -> Option<DiffSide> {
        if !self.range_selectable {
            return None;
        }
        let frame = self.frame.as_ref()?;
        let bounds = self.list.bounds_for_item(row)?;
        frame.number_side_at(bounds, x)
    }
}

/// Draws a block row: the block's view, in its side's half in split layout.
pub(super) fn block_row(
    view: &DiffView,
    id: AnnotationId,
    cx: &mut Context<'_, DiffView>,
) -> gpui::AnyElement {
    use gpui::{IntoElement as _, ParentElement as _, Styled as _, div};
    let Some((block, side)) = view.block_view(id) else {
        return div().into_any_element();
    };
    let colors = cx.theme().colors;
    let content = div()
        .min_w_0()
        .py_2()
        .px(lycoris_theme::metrics::DIFF_HUNK_INSET)
        .child(block);
    let split = view
        .frame
        .as_ref()
        .is_some_and(|frame| frame.layout() == super::DiffLayout::Split);
    if !split {
        return div().w_full().child(content).into_any_element();
    }
    let half = || div().flex_1().min_w_0();
    let hairline = div()
        .flex_none()
        .w(lycoris_theme::metrics::HAIRLINE)
        .bg(colors.border_subtle);
    let (left, right) = match side {
        DiffSide::Old => (half().child(content), half()),
        DiffSide::New => (half(), half().child(content)),
    };
    div()
        .flex()
        .w_full()
        .child(left)
        .child(hairline)
        .child(right)
        .into_any_element()
}
