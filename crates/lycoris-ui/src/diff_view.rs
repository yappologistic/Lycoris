//! The diff view: one file's diff, virtualized, in unified or split layout.
//!
//! The view takes a [`FileDiff`] and draws only the rows in and near the viewport, so a
//! 50,000-line diff costs the same per frame as a 50-line one. Syntax spans and changed
//! words are computed off the UI thread in batches that start at the viewport; until a
//! batch lands its lines draw in the plain text colour.
//!
//! What the caller provides and hears back:
//!
//! - Line selection ([`DiffView::set_line_selection`]): a checkbox gutter on changed lines,
//!   Space and Shift+↑/↓ from the keyboard, click, shift-click and drag in the gutter. The
//!   result is a [`LineSelection`] read with [`DiffView::selection`] after
//!   [`DiffViewEvent::SelectionChanged`]. It always includes the lines git needs alongside it
//!   at the end of a file without a final newline
//!   ([`LineSelection::with_eof_partners`]), so the checkboxes show exactly what the patch
//!   will hold. In split layout a row's checkbox covers both of its lines. The hunk headers
//!   show "1 of 7 lines staged" and the hunk action ([`DiffViewEvent::HunkAction`]).
//! - Context ([`DiffView::set_context_expansion`]): expand buttons on hunk headers ask for
//!   hidden lines with [`DiffViewEvent::ExpandContext`]; the caller answers with
//!   [`DiffView::provide_context`].
//! - Find ([`DiffView::find`], F3 and Shift+F3): matches are tinted and the current one is
//!   scrolled into view.
//! - Text selection: drag across the code, Shift+click, double- and triple-click; `Ctrl+C`
//!   copies the text without gutters, markers or hunk headers, and in split layout only the
//!   side the selection started on ([`DiffView::selected_text`]). It is separate from the
//!   line selection, which the checkbox gutter keeps.
//! - Options: [`DiffLayout`], wrapping, tab width, intraline highlights and ligatures (off
//!   by default: `calt` 0).
//! - Annotations ([`DiffView::set_annotations`], module `annotations`): blocks between lines
//!   (review threads, composers) measured like any row, gutter markers, and line ranges
//!   picked on the line numbers ([`DiffViewEvent::LinesSelected`]).
//! - The context menu (module `context_menu`): a right click on a line or a hunk header
//!   moves the cursor there and asks the caller for its menu
//!   ([`DiffViewEvent::ContextMenu`]).
//!
//! Content that is not drawn as lines (binary files, LFS pointers, submodules, diffs above
//! the size tiers of [`size_class`]) shows a placeholder; mode, rename and line-ending
//! changes show notice rows above the first hunk.
//!
//! The view knows nothing about repositories: staging is the caller's response to its
//! events.

mod annotations;
mod context_menu;
mod decorations;
mod find;
mod paint;
mod rows;
mod summary;
mod text;

use std::{collections::HashMap, ops::Range, sync::Arc};

use bstr::ByteSlice as _;
use gpui::{
    AnyView, App, Context, EventEmitter, FocusHandle, Focusable, InteractiveElement as _,
    IntoElement, ListAlignment, ListOffset, ListState, ParentElement as _, Pixels, Render,
    ScrollDelta, ScrollEvent, SharedString, Styled as _, Task, Window, div, list,
    prelude::FluentBuilder as _,
};
use lycoris_diff::{Content, FileDiff, LineId, LineSelection, PatchMode, SizeClass, size_class};
use lycoris_syntax::{Language, Span, highlight_lines};
use lycoris_theme::ActiveTheme as _;

use crate::{
    DiffHeader, ScrollbarOverlay,
    code_text::columns_width,
    diff_actions as actions,
    row_list::{Reveal, RowHints},
    text_selection::TextSelection,
};
pub use annotations::{Annotation, AnnotationId, DiffSide, LineRef, MarkerTone};
use annotations::{Annotations, RangeState};
use decorations::{DecorationOptions, LineDecoration, batches, decorate_hunks};
use find::Match;
use rows::{CONTEXT_STEP, Gap, Row};
pub use rows::{ContextRequest, DiffLayout};
use summary::Placeholder;
pub(crate) use summary::has_line_counts;

/// Lines per background decoration batch: small enough that the first batch (the
/// viewport's) lands within a frame or two.
const DECORATION_BATCH_LINES: usize = 1_500;

/// Rows drawn beyond the viewport, above and below, so fast scrolling does not show gaps.
const OVERDRAW_ROWS: f32 = 10.;

/// How the view offers line selection. Without it the diff is read-only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineSelectionMode {
    /// The hunk header's button and the Enter action: "Stage hunk", "Unstage hunk".
    pub hunk_action: SharedString,
    /// The word after the counts in a hunk header: "staged" gives "1 of 7 lines staged".
    pub selected_word: SharedString,
    /// What the selection becomes: it decides which extra lines git needs at the end of a
    /// file without a final newline, which the view then selects too.
    pub patch: PatchMode,
}

/// What the view tells its owner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiffViewEvent {
    /// The line selection changed; read it with [`DiffView::selection`].
    SelectionChanged,
    /// The user asked for the hunk action on hunk `0` (button or Enter).
    HunkAction(usize),
    /// The user asked for the file action (Shift+Enter).
    FileAction,
    /// The user asked for hidden context lines; answer with [`DiffView::provide_context`].
    ExpandContext(ContextRequest),
    /// Find finished or moved; read [`DiffView::find_status`].
    FindChanged,
    /// The user picked lines `start` through `end` (one hunk; the same line for a single
    /// line) with range selection on: GitHub's `startLine`/`startSide` and `line`/`side`.
    LinesSelected {
        /// The first line.
        start: LineRef,
        /// The last line.
        end: LineRef,
    },
    /// The user asked for the context menu with a right click: on hunk line `line`, on
    /// hunk `hunk`'s header (`line` is `None`), or on a revealed context line (both are
    /// `None`). The line cursor is on that line now, and [`DiffView::context_position`] is
    /// where the menu opens.
    ContextMenu {
        /// The hunk line under the pointer.
        line: Option<LineId>,
        /// The hunk under the pointer.
        hunk: Option<usize>,
    },
}

/// A drag across the selection gutter: every changed line between `start` and the pointer
/// takes the state `select`, on top of the selection from before the drag.
#[derive(Clone, Debug)]
struct Drag {
    start: usize,
    base: LineSelection,
    select: bool,
}

/// A Shift+arrow extension in progress: the row it started from and the selection then.
#[derive(Clone, Debug)]
struct Anchor {
    row: usize,
    base: LineSelection,
}

/// One file's diff with selection, find and context expansion. See the module docs.
#[expect(
    clippy::struct_excessive_bools,
    reason = "the flags are independent view options, not states of one machine"
)]
pub struct DiffView {
    focus_handle: FocusHandle,
    list: ListState,
    hints: RowHints,
    /// The row a key, find or jump revealed, checked once laid out (`row_list`).
    reveal: Reveal,
    file: Option<Arc<FileDiff>>,
    language: Option<Language>,
    layout: DiffLayout,
    wrap: bool,
    tab_width: usize,
    intraline: bool,
    /// Conflict marker lines go without syntax colours ([`DiffView::set_conflict_markers`]).
    conflict_markers: bool,
    ligatures: bool,
    mode: Option<LineSelectionMode>,
    expandable: bool,
    new_line_count: Option<u32>,
    /// The user chose to load a diff in a collapsed size tier.
    loaded: bool,

    // Derived from the file and options by `rebuild`.
    rows: Vec<Row>,
    /// Row of each line, per hunk (`usize::MAX` for none).
    line_rows: Vec<Vec<usize>>,
    /// Row of each hunk header.
    hunk_rows: Vec<usize>,
    /// Changed lines per hunk.
    changed: Vec<usize>,
    /// Selected changed lines per hunk, kept in sync with `selection` for O(1) header draws.
    selected_per_hunk: Vec<usize>,
    /// Largest line number shown by any hunk or revealed gap, cached for O(1) frame layout.
    max_line_number: u32,
    gaps: Vec<Gap>,
    notices: Vec<SharedString>,
    placeholder: Option<Placeholder>,
    /// A view the host draws instead of the lines or the placeholder ([`DiffView::set_media`]).
    media: Option<AnyView>,
    /// The header's path and counts, from [`DiffHeader::for_file`].
    header: (SharedString, Option<(usize, usize)>),
    raw: Vec<SharedString>,
    /// The widest line in character cells, for horizontal scrolling.
    widest: usize,
    /// Whether highlighting is off because the diff is in a large tier.
    large: bool,

    selection: LineSelection,
    cursor: Option<usize>,
    anchor: Option<Anchor>,
    drag: Option<Drag>,
    /// Selected text, independent of the line selection (see `text`).
    text_selection: Option<TextSelection>,
    /// A press on a line row is being dragged to select text.
    text_dragging: bool,
    /// The last right click that asked for the context menu (see `context_menu`).
    context_click: Option<context_menu::ContextClick>,
    /// Lines requested per gap and not yet provided.
    requests: HashMap<usize, u32>,
    /// Blocks, markers and what placing them derived (see `annotations`).
    annotations: Annotations,
    /// Line ranges can be picked on the line numbers.
    range_selectable: bool,
    /// The line range being picked or last picked.
    range: Option<RangeState>,

    decorations: Vec<Vec<LineDecoration>>,
    gap_spans: Vec<Vec<Vec<Span>>>,
    decorate_task: Option<Task<()>>,
    gap_tasks: HashMap<usize, Task<()>>,

    query: SharedString,
    matches: Vec<Match>,
    /// Matches on each line, as indices into `matches`.
    matches_by_line: HashMap<LineId, Vec<usize>>,
    current_match: Option<usize>,
    find_task: Option<Task<()>>,

    scroll_x: Pixels,
    /// Layout of the frame being drawn, set by `render` for the row closures.
    frame: Option<paint::Frame>,
    /// The rows the last frame drew.
    drawn: Range<usize>,
    /// How many frames rendered the view ([`DiffView::times_drawn`]).
    times_drawn: usize,
}

impl std::fmt::Debug for DiffView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DiffView")
            .field("path", &self.file.as_ref().and_then(|file| file.path()))
            .field("layout", &self.layout)
            .field("rows", &self.rows.len())
            .field("selected", &self.selection.len())
            .field("cursor", &self.cursor)
            .finish_non_exhaustive()
    }
}

impl EventEmitter<DiffViewEvent> for DiffView {}

impl Focusable for DiffView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl DiffView {
    /// An empty view: read-only, unified, tab width 4, intraline highlights on.
    pub fn new(cx: &mut Context<'_, Self>) -> Self {
        let line_height = cx.theme().typography.code_md().line_height;
        Self {
            focus_handle: cx.focus_handle(),
            list: ListState::new(0, ListAlignment::Top, line_height * OVERDRAW_ROWS),
            hints: RowHints::default(),
            reveal: Reveal::default(),
            file: None,
            language: None,
            layout: DiffLayout::Unified,
            wrap: false,
            tab_width: 4,
            intraline: true,
            conflict_markers: false,
            ligatures: false,
            mode: None,
            expandable: false,
            new_line_count: None,
            loaded: false,
            rows: Vec::new(),
            line_rows: Vec::new(),
            hunk_rows: Vec::new(),
            changed: Vec::new(),
            selected_per_hunk: Vec::new(),
            max_line_number: 0,
            gaps: Vec::new(),
            notices: Vec::new(),
            placeholder: None,
            media: None,
            header: (SharedString::default(), None),
            raw: Vec::new(),
            widest: 0,
            large: false,
            selection: LineSelection::new(),
            cursor: None,
            anchor: None,
            drag: None,
            text_selection: None,
            text_dragging: false,
            context_click: None,
            requests: HashMap::new(),
            annotations: Annotations::default(),
            range_selectable: false,
            range: None,
            decorations: Vec::new(),
            gap_spans: Vec::new(),
            decorate_task: None,
            gap_tasks: HashMap::new(),
            query: SharedString::default(),
            matches: Vec::new(),
            matches_by_line: HashMap::new(),
            current_match: None,
            find_task: None,
            scroll_x: Pixels::ZERO,
            frame: None,
            drawn: 0..0,
            times_drawn: 0,
        }
    }

    /// Shows `file`. The language comes from its path, or else from a `#!` line when the diff
    /// shows the file's first line. Selection, revealed context and the keyboard cursor
    /// reset; when the path is the one already shown (the same file after staging, say) the
    /// scroll position and the annotations are kept, else the annotations are dropped. A
    /// picked line range is cleared. A find query stays and runs again.
    pub fn set_file(&mut self, file: Arc<FileDiff>, cx: &mut Context<'_, Self>) {
        let same_path = self
            .file
            .as_ref()
            .is_some_and(|old| old.path() == file.path());
        let scroll = same_path.then(|| self.list.logical_scroll_top());
        self.language = file.path().and_then(|path| {
            let first_line = file
                .hunks()
                .first()
                .and_then(|hunk| hunk.lines.iter().find(|line| line.new_line == Some(1)))
                .map_or(&[][..], |line| line.text.as_slice());
            Language::detect(std::path::Path::new(&*path.to_str_lossy()), first_line)
        });
        self.file = Some(file);
        self.loaded = false;
        self.selection = LineSelection::new();
        self.cursor = None;
        self.anchor = None;
        self.drag = None;
        self.requests.clear();
        self.gap_tasks.clear();
        self.range = None;
        if !same_path {
            self.scroll_x = Pixels::ZERO;
            self.annotations = Annotations::default();
        }
        self.rebuild(true, cx);
        if let Some(scroll) = scroll {
            self.list.scroll_to(ListOffset {
                item_ix: scroll.item_ix.min(self.rows.len()),
                offset_in_item: scroll.offset_in_item,
            });
        }
        self.run_find(cx);
    }

    /// Shows nothing.
    pub fn clear(&mut self, cx: &mut Context<'_, Self>) {
        self.file = None;
        self.language = None;
        self.range = None;
        self.annotations = Annotations::default();
        self.selection = LineSelection::new();
        self.cursor = None;
        self.anchor = None;
        self.requests.clear();
        self.gap_tasks.clear();
        self.rebuild(true, cx);
        self.run_find(cx);
    }

    /// The file shown, if any.
    pub fn file(&self) -> Option<&Arc<FileDiff>> {
        self.file.as_ref()
    }

    /// The header for the file shown ([`DiffHeader::for_file`], counted once per file);
    /// add the screen's controls to it as children.
    pub fn header(&self) -> DiffHeader {
        let (path, counts) = self.header.clone();
        DiffHeader::with_counts(path, counts)
    }

    /// Switches between unified and split layout, keeping the cursor's line in view.
    pub fn set_layout(&mut self, layout: DiffLayout, cx: &mut Context<'_, Self>) {
        if self.layout == layout {
            return;
        }
        let line = self.cursor_line();
        let top = self.list.logical_scroll_top();
        let top_row = self.rows.get(top.item_ix).copied();
        self.layout = layout;
        self.rebuild(false, cx);
        self.order_matches();
        // Keep the same content at the top of the viewport, then the cursor in view.
        if let Some(row) = top_row.and_then(|row| self.equivalent_row(row)) {
            self.list.scroll_to(ListOffset {
                item_ix: row,
                offset_in_item: top.offset_in_item,
            });
        }
        self.cursor = line.and_then(|id| self.row_of(id));
        if let Some(row) = self.cursor {
            self.reveal.row(&self.list, row);
        }
    }

    /// The row that shows what `row` of the other layout showed.
    fn equivalent_row(&self, row: Row) -> Option<usize> {
        match row {
            Row::Hunk(hunk) => self.hunk_rows.get(hunk).copied(),
            Row::Line(id) => self.row_of(id),
            Row::Pair { hunk, old, new } => new
                .or(old)
                .and_then(|line| self.row_of(LineId { hunk, line })),
            Row::Notice(_)
            | Row::Context { .. }
            | Row::TrailingExpand
            | Row::Raw(_)
            | Row::Block(_) => self.rows.iter().position(|candidate| *candidate == row),
        }
    }

    /// The current layout.
    pub fn layout(&self) -> DiffLayout {
        self.layout
    }

    /// Wraps long lines instead of scrolling them sideways.
    pub fn set_wrap(&mut self, wrap: bool, cx: &mut Context<'_, Self>) {
        if self.wrap != wrap {
            self.wrap = wrap;
            self.scroll_x = Pixels::ZERO;
            self.list.remeasure();
            cx.notify();
        }
    }

    /// Columns per tab stop (at least 1).
    pub fn set_tab_width(&mut self, tab_width: usize, cx: &mut Context<'_, Self>) {
        let tab_width = tab_width.max(1);
        if self.tab_width != tab_width {
            self.tab_width = tab_width;
            self.widest = self.measure_widest();
            self.list.remeasure();
            cx.notify();
        }
    }

    /// Turns changed-word highlights on or off.
    pub fn set_intraline(&mut self, intraline: bool, cx: &mut Context<'_, Self>) {
        if self.intraline != intraline {
            self.intraline = intraline;
            self.start_decorating(cx);
            cx.notify();
        }
    }

    /// Shows added conflict marker lines (`<<<<<<<`, `|||||||`, `=======`, `>>>>>>>`)
    /// without syntax colours, for a conflicted file's diff (off by default). Decorates
    /// again when it changes. Gap lines are unchanged lines of the old file and never hold
    /// the markers, so they keep their colours.
    pub fn set_conflict_markers(&mut self, on: bool, cx: &mut Context<'_, Self>) {
        if self.conflict_markers != on {
            self.conflict_markers = on;
            self.start_decorating(cx);
            cx.notify();
        }
    }

    /// Draws `media` under the notice rows instead of the lines or the placeholder, or the
    /// diff itself again with `None`: how the host shows a binary file's images, video card or
    /// sizes (the app's media view). Keys, focus and the header stay the view's.
    pub fn set_media(&mut self, media: Option<AnyView>, cx: &mut Context<'_, Self>) {
        if self.media.as_ref().map(AnyView::entity_id) != media.as_ref().map(AnyView::entity_id) {
            self.media = media;
            cx.notify();
        }
    }

    /// Whether a host's media view is drawn instead of the lines ([`DiffView::set_media`]).
    pub fn has_media(&self) -> bool {
        self.media.is_some()
    }

    /// Turns the code font's ligatures on or off (off by default).
    pub fn set_ligatures(&mut self, ligatures: bool, cx: &mut Context<'_, Self>) {
        if self.ligatures != ligatures {
            self.ligatures = ligatures;
            self.list.remeasure();
            cx.notify();
        }
    }

    /// Offers line selection, or makes the diff read-only with `None` (which also clears
    /// the selection).
    pub fn set_line_selection(
        &mut self,
        mode: Option<LineSelectionMode>,
        cx: &mut Context<'_, Self>,
    ) {
        if mode.is_none() && !self.selection.is_empty() {
            self.selection = LineSelection::new();
            self.sync_selected_counts();
            cx.emit(DiffViewEvent::SelectionChanged);
        }
        self.mode = mode;
        if self.complete_selection() {
            cx.emit(DiffViewEvent::SelectionChanged);
        }
        self.list.remeasure();
        cx.notify();
    }

    /// The selected lines.
    pub fn selection(&self) -> &LineSelection {
        &self.selection
    }

    /// Replaces the selection (for example after the caller staged some lines). Lines that
    /// are not changed lines of the file are dropped, and the end-of-file partners git needs
    /// are added.
    pub fn set_selection(&mut self, selection: &LineSelection, cx: &mut Context<'_, Self>) {
        let Some(file) = &self.file else {
            return;
        };
        let hunks = file.hunks();
        let mut kept = LineSelection::new();
        for id in selection.iter() {
            let changed = hunks
                .get(id.hunk)
                .and_then(|hunk| hunk.lines.get(id.line))
                .is_some_and(|line| line.kind.is_change());
            if changed {
                kept.insert(id);
            }
        }
        self.selection = kept;
        self.complete_selection();
        self.sync_selected_counts();
        cx.notify();
    }

    /// Shows expand buttons that ask for hidden context lines.
    pub fn set_context_expansion(&mut self, expandable: bool, cx: &mut Context<'_, Self>) {
        if self.expandable != expandable {
            self.expandable = expandable;
            self.rebuild(false, cx);
        }
    }

    /// The new side's line count, when the caller knows it: it bounds expansion below the
    /// last hunk. Without it the last gap expands until fewer lines than asked arrive.
    pub fn set_new_line_count(&mut self, count: Option<u32>, cx: &mut Context<'_, Self>) {
        if self.new_line_count == count {
            return;
        }
        self.new_line_count = count;
        if let Some(trailing) = self.gaps.last_mut()
            && trailing.lines.is_empty()
            && let Some(file) = &self.file
            && let Some(last) = file.hunks().last()
        {
            trailing.hidden = rows::trailing_hidden(last, count);
            self.rebuild_rows(cx);
        }
    }

    /// Supplies context lines asked for by [`DiffViewEvent::ExpandContext`]: `lines` start
    /// at new-side line `first_new_line` of gap `gap`. Lines that do not fit what was asked
    /// are ignored.
    pub fn provide_context(
        &mut self,
        gap: usize,
        first_new_line: u32,
        lines: Vec<SharedString>,
        cx: &mut Context<'_, Self>,
    ) {
        let requested = self.requests.remove(&gap).unwrap_or(CONTEXT_STEP);
        let before = self.gaps.get(gap).map_or(0, |gap| gap.lines.len());
        if !rows::reveal(&mut self.gaps, gap, first_new_line, lines, requested) {
            return;
        }
        // Lines revealed above a hunk go in front of the ones already shown; move their
        // spans along until the gap is highlighted again.
        let added = self.gaps.get(gap).map_or(0, |gap| gap.lines.len()) - before;
        if gap + 1 < self.gaps.len()
            && let Some(spans) = self.gap_spans.get_mut(gap)
            && !spans.is_empty()
        {
            spans.splice(0..0, std::iter::repeat_with(Vec::new).take(added));
        }
        self.rebuild_rows(cx);
        self.highlight_gap(gap, cx);
    }

    /// Finds `query` (case-insensitive for ASCII) in the diff's lines, in the background.
    /// [`DiffViewEvent::FindChanged`] follows; the first match at or after the cursor
    /// becomes current and scrolls into view. An empty query clears the matches.
    pub fn find(&mut self, query: impl Into<SharedString>, cx: &mut Context<'_, Self>) {
        self.query = query.into();
        self.run_find(cx);
    }

    /// The current match and the number of matches (`(0, 0)` with a query that matched
    /// nothing), or `None` without a query.
    pub fn find_status(&self) -> Option<(usize, usize)> {
        if self.query.is_empty() {
            return None;
        }
        Some((
            self.current_match.map_or(0, |current| current + 1),
            self.matches.len(),
        ))
    }

    /// Moves to the next match, wrapping around.
    pub fn find_next(&mut self, cx: &mut Context<'_, Self>) {
        self.step_match(true, cx);
    }

    /// Moves to the previous match, wrapping around.
    pub fn find_previous(&mut self, cx: &mut Context<'_, Self>) {
        self.step_match(false, cx);
    }

    /// The hunk the keyboard cursor is in, if any.
    pub fn cursor_hunk(&self) -> Option<usize> {
        self.cursor
            .and_then(|row| self.rows.get(row))
            .and_then(|row| row.hunk())
    }

    /// Scrolls hunk `hunk`'s header to the top and puts the cursor on its first line.
    pub fn scroll_to_hunk(&mut self, hunk: usize, cx: &mut Context<'_, Self>) {
        let Some(&header) = self.hunk_rows.get(hunk) else {
            return;
        };
        self.list.scroll_to(ListOffset {
            item_ix: header,
            offset_in_item: Pixels::ZERO,
        });
        self.cursor = self.next_line_row(header, true);
        self.anchor = None;
        cx.notify();
    }

    /// Moves the keyboard cursor to the row showing new-side line `line` (1-based) and
    /// scrolls it into view. A line the diff does not show (hidden context, or past the end)
    /// takes the shown line nearest to it, the earlier one on a tie. Returns whether `line`
    /// itself is shown; `false` with nothing to go to (no lines at all) leaves the view as
    /// it was.
    pub fn go_to_line(&mut self, line: u32, cx: &mut Context<'_, Self>) -> bool {
        let nearest = (0..self.rows.len())
            .filter_map(|row| Some((row, self.new_line_at(row)?)))
            .min_by_key(|&(row, shown)| (shown.abs_diff(line), shown, row));
        let Some((row, shown)) = nearest else {
            return false;
        };
        self.cursor = Some(row);
        self.anchor = None;
        self.reveal.row(&self.list, row);
        cx.notify();
        shown == line
    }

    /// The rows the last frame drew: the viewport and a little overdraw. Their number stays
    /// constant while scrolling, whatever the size of the diff; the performance tests check
    /// it.
    pub fn drawn_rows(&self) -> Range<usize> {
        self.drawn.clone()
    }

    /// How many times the view was rendered: a frame that reuses its last drawing does not
    /// count. The performance tests check that a frame about something else leaves it alone.
    pub fn times_drawn(&self) -> usize {
        self.times_drawn
    }

    /// The number of rows in the list (lines, headers, notices and context).
    pub fn row_count(&self) -> usize {
        self.rows.len()
    }

    /// The height of every row together as the scrollbar spans it: rows drawn so far at
    /// their measured height, the others at their hint.
    pub fn content_height(&self) -> Pixels {
        self.list.max_offset_for_scrollbar().y + self.list.viewport_bounds().size.height
    }

    // ----- Building -----

    /// Recomputes everything derived from the file. `new_content` (a new file, or a
    /// collapsed diff loaded) also forgets revealed context and computed decorations and
    /// starts decorating again; otherwise (a layout or option change) they are kept.
    fn rebuild(&mut self, new_content: bool, cx: &mut Context<'_, Self>) {
        // Rows are recomputed from scratch, so selected rows no longer mean the same text.
        self.text_selection = None;
        self.context_click = None;
        self.placeholder = None;
        self.notices.clear();
        self.raw.clear();
        self.large = false;
        if let Some(file) = self.file.clone() {
            self.large =
                self.loaded && matches!(size_class(&file), SizeClass::Large | SizeClass::Huge);
            if new_content {
                self.header = DiffHeader::for_file(&file).parts();
            }
            self.notices = summary::notices(&file, self.large)
                .into_iter()
                .map(SharedString::from)
                .collect();
            self.placeholder = summary::placeholder(&file, self.loaded, !self.notices.is_empty());
            if let Content::Unparsed(text) = &file.content {
                self.raw = text
                    .lines()
                    .map(|line| SharedString::from(line.to_str_lossy().into_owned()))
                    .collect();
            }
            if new_content || self.gaps.len() != file.hunks().len() + 1 {
                self.gaps = rows::gaps(&file, self.new_line_count);
                self.gap_spans = vec![Vec::new(); self.gaps.len()];
            }
            self.changed = rows::changed_counts(&file);
            if new_content || self.decorations.len() != file.hunks().len() {
                self.decorations = vec![Vec::new(); file.hunks().len()];
            }
        } else {
            self.header = (SharedString::default(), None);
            self.gaps.clear();
            self.gap_spans.clear();
            self.changed.clear();
            self.decorations.clear();
        }
        self.range = None;
        let base = self.compute_rows();
        self.rows = self.place_blocks(base);
        self.index_rows();
        self.sync_selected_counts();
        self.max_line_number = self.compute_max_line_number();
        self.widest = self.measure_widest();
        // The hint sizes rows not drawn yet, so the scrollbar spans the whole diff at once.
        let line_height = cx.theme().typography.code_md().line_height;
        self.list
            .reset_with_uniform_height(self.rows.len(), line_height);
        if new_content {
            self.start_decorating(cx);
        }
        cx.notify();
    }

    /// Recomputes the rows after revealed context or the annotations changed, splicing only
    /// the rows that differ ([`rows::splice_ops`]) so the rows kept keep their measured
    /// heights and the scroll position stays on the same content.
    fn rebuild_rows(&mut self, cx: &mut Context<'_, Self>) {
        let old = std::mem::take(&mut self.rows);
        let base = self.compute_rows();
        let new = self.place_blocks(base);
        let ops = rows::splice_ops(&old, &new);
        // From the end, so the indices of earlier splices stay valid.
        for op in ops.iter().rev() {
            self.list.splice(op.old.clone(), op.inserted);
        }
        if !ops.is_empty() {
            // Spliced rows come without a height hint and would count as zero height until
            // drawn; hint them one line like the rest (measured rows keep their heights).
            let line_height = cx.theme().typography.code_md().line_height;
            let _hinted = self.list.clone().with_uniform_item_height(line_height);
        }
        let shift = |row: usize| rows::shift_row(&ops, row);
        self.cursor = self.cursor.map(shift);
        if let Some(anchor) = &mut self.anchor {
            anchor.row = shift(anchor.row);
        }
        if let Some(range) = &mut self.range {
            range.anchor = shift(range.anchor);
            range.head = shift(range.head);
        }
        if let Some(selection) = &mut self.text_selection {
            selection.shift_rows(shift);
        }
        self.rows = new;
        self.index_rows();
        self.max_line_number = self.compute_max_line_number();
        self.widest = self.widest.max(self.measure_gaps());
        cx.notify();
    }

    fn compute_rows(&self) -> Vec<Row> {
        let Some(file) = &self.file else {
            return Vec::new();
        };
        if self.placeholder.is_some() {
            return Vec::new();
        }
        let mut rows: Vec<Row> = (0..self.notices.len()).map(Row::Notice).collect();
        if !self.raw.is_empty() {
            rows.extend((0..self.raw.len()).map(Row::Raw));
            return rows;
        }
        let gaps: &[Gap] = if self.expandable { &self.gaps } else { &[] };
        let mut lines = rows::build(file, self.layout, gaps, 0);
        if !self.expandable {
            lines.retain(|row| *row != Row::TrailingExpand);
        }
        rows.append(&mut lines);
        rows
    }

    fn index_rows(&mut self) {
        self.index_annotations();
        let Some(file) = &self.file else {
            self.line_rows.clear();
            self.hunk_rows.clear();
            return;
        };
        self.line_rows = rows::line_rows(&self.rows, file);
        self.hunk_rows = vec![usize::MAX; file.hunks().len()];
        for (index, row) in self.rows.iter().enumerate() {
            if let Row::Hunk(hunk) = row
                && let Some(slot) = self.hunk_rows.get_mut(*hunk)
            {
                *slot = index;
            }
        }
    }

    fn measure_widest(&self) -> usize {
        let Some(file) = &self.file else {
            return 0;
        };
        let lines = file
            .hunks()
            .iter()
            .flat_map(|hunk| &hunk.lines)
            .map(|line| crate::code_text::drawn_width(&line.text, self.tab_width));
        let raw = self
            .raw
            .iter()
            .map(|line| crate::code_text::drawn_width(line.as_bytes(), self.tab_width));
        lines.chain(raw).max().unwrap_or(0).max(self.measure_gaps())
    }

    fn measure_gaps(&self) -> usize {
        self.gaps
            .iter()
            .flat_map(|gap| &gap.lines)
            .map(|line| crate::code_text::drawn_width(line.as_bytes(), self.tab_width))
            .max()
            .unwrap_or(0)
    }

    // ----- Background work -----

    /// Starts computing syntax spans and changed words, viewport first.
    fn start_decorating(&mut self, cx: &mut Context<'_, Self>) {
        self.decorate_task = None;
        let Some(file) = self.file.clone() else {
            return;
        };
        let options = DecorationOptions {
            language: self.language.filter(|_| !self.large),
            intraline: self.intraline && !self.large,
            conflict_markers: self.conflict_markers,
        };
        if file.hunks().is_empty() || self.placeholder.is_some() {
            return;
        }
        if options.language.is_none() && !options.intraline {
            for decoration in &mut self.decorations {
                decoration.clear();
            }
            return;
        }
        let top = self.list.logical_scroll_top().item_ix;
        let first = self
            .rows
            .iter()
            .skip(top)
            .find_map(|row| row.hunk())
            .unwrap_or(0);
        let batches = batches(&file, first, DECORATION_BATCH_LINES);
        self.decorate_task = Some(cx.spawn(async move |this, cx| {
            for batch in batches {
                let file = file.clone();
                let decorated = cx
                    .background_executor()
                    .spawn(async move { decorate_hunks(&file, &batch, options) })
                    .await;
                let applied = this.update(cx, |this, cx| {
                    let on_screen = decorated.iter().any(|(hunk, _)| this.draws_hunk(*hunk));
                    for (hunk, lines) in decorated {
                        if let Some(slot) = this.decorations.get_mut(hunk) {
                            *slot = lines;
                        }
                    }
                    // A long diff has dozens of batches; rows that scroll in later take their
                    // colours from what is stored by then.
                    if on_screen {
                        cx.notify();
                    }
                });
                if applied.is_err() {
                    return;
                }
            }
        }));
    }

    /// Whether the last frame drew a line of `hunk`.
    fn draws_hunk(&self, hunk: usize) -> bool {
        self.rows
            .get(self.drawn.start..self.drawn.end.min(self.rows.len()))
            .is_some_and(|rows| rows.iter().any(|row| row.hunk() == Some(hunk)))
    }

    /// Highlights the revealed lines of gap `gap` in the background.
    fn highlight_gap(&mut self, gap: usize, cx: &mut Context<'_, Self>) {
        let Some(language) = self.language.filter(|_| !self.large) else {
            return;
        };
        let Some(lines) = self.gaps.get(gap).map(|gap| gap.lines.clone()) else {
            return;
        };
        let task = cx.spawn(async move |this, cx| {
            let spans = cx
                .background_executor()
                .spawn(async move {
                    let texts: Vec<&[u8]> = lines.iter().map(|line| line.as_bytes()).collect();
                    highlight_lines(language, &texts)
                })
                .await;
            this.update(cx, |this, cx| {
                if let Some(slot) = this.gap_spans.get_mut(gap) {
                    *slot = spans;
                }
                this.gap_tasks.remove(&gap);
                cx.notify();
            })
            .ok();
        });
        self.gap_tasks.insert(gap, task);
    }

    fn run_find(&mut self, cx: &mut Context<'_, Self>) {
        self.find_task = None;
        self.matches.clear();
        self.matches_by_line.clear();
        self.current_match = None;
        let query = self.query.clone();
        let Some(file) = self.file.clone().filter(|_| !query.is_empty()) else {
            cx.emit(DiffViewEvent::FindChanged);
            cx.notify();
            return;
        };
        self.find_task = Some(cx.spawn(async move |this, cx| {
            let matches = cx
                .background_executor()
                .spawn(async move { find::find(&file, &query) })
                .await;
            this.update(cx, |this, cx| {
                this.matches = matches;
                this.order_matches();
                let cursor = this.cursor.unwrap_or(0);
                this.current_match = this
                    .matches
                    .iter()
                    .position(|found| this.row_of(found.line).is_some_and(|row| row >= cursor))
                    .or_else(|| (!this.matches.is_empty()).then_some(0));
                this.find_task = None;
                this.reveal_current_match();
                cx.emit(DiffViewEvent::FindChanged);
                cx.notify();
            })
            .ok();
        }));
    }

    // ----- Find -----

    /// Puts the matches in reading order for the current layout (row by row, and in split
    /// layout the old side before the new) and indexes them by line. The current match
    /// stays the same match.
    fn order_matches(&mut self) {
        let current = self
            .current_match
            .and_then(|index| self.matches.get(index))
            .cloned();
        let mut matches = std::mem::take(&mut self.matches);
        matches.sort_by_key(|found| {
            (
                self.row_of(found.line).unwrap_or(usize::MAX),
                found.line,
                found.range.start,
            )
        });
        self.matches_by_line.clear();
        for (index, found) in matches.iter().enumerate() {
            self.matches_by_line
                .entry(found.line)
                .or_default()
                .push(index);
        }
        self.current_match = current.and_then(|current| matches.iter().position(|m| *m == current));
        self.matches = matches;
    }

    fn step_match(&mut self, forward: bool, cx: &mut Context<'_, Self>) {
        let count = self.matches.len();
        if count == 0 {
            return;
        }
        self.current_match = Some(match self.current_match {
            Some(current) if forward => (current + 1) % count,
            Some(current) => (current + count - 1) % count,
            None if forward => 0,
            None => count - 1,
        });
        self.reveal_current_match();
        cx.emit(DiffViewEvent::FindChanged);
        cx.notify();
    }

    /// Puts the cursor on the current match's line, scrolls it into view vertically and,
    /// when lines do not wrap, sideways.
    fn reveal_current_match(&mut self) {
        let Some(found) = self.current_match.and_then(|index| self.matches.get(index)) else {
            return;
        };
        let range = found.range.clone();
        let line = found.line;
        let Some(row) = self.row_of(line) else {
            return;
        };
        self.cursor = Some(row);
        self.anchor = None;
        self.reveal.row(&self.list, row);
        if !self.wrap
            && let Some(frame) = &self.frame
            && let Some(text) = self.line_text(line)
        {
            let start = crate::code_text::drawn_width(
                text.get(..range.start).unwrap_or_default(),
                self.tab_width,
            );
            let end = crate::code_text::drawn_width(
                text.get(..range.end).unwrap_or_default(),
                self.tab_width,
            );
            let left = columns_width(frame.style.advance, start);
            let right = columns_width(frame.style.advance, end);
            let width = frame.code_width;
            if left < self.scroll_x || right > self.scroll_x + width {
                self.scroll_x = (left - width / 3.).max(Pixels::ZERO);
                self.clamp_scroll_x();
            }
        }
    }

    // ----- Rows and lines -----

    fn line_text(&self, id: LineId) -> Option<&[u8]> {
        self.file
            .as_ref()?
            .hunks()
            .get(id.hunk)?
            .lines
            .get(id.line)
            .map(|line| line.text.as_slice())
    }

    /// The row that shows line `id`.
    fn row_of(&self, id: LineId) -> Option<usize> {
        self.line_rows
            .get(id.hunk)?
            .get(id.line)
            .copied()
            .filter(|&row| row != usize::MAX)
    }

    /// The hunk line under the keyboard cursor (the new side of a split row first), for
    /// commands that act on "the line focused", such as opening the file at that line.
    pub fn cursor_line(&self) -> Option<LineId> {
        match *self.rows.get(self.cursor?)? {
            Row::Line(id) => Some(id),
            Row::Pair { hunk, old, new } => new.or(old).map(|line| LineId { hunk, line }),
            _ => None,
        }
    }

    /// The new-side line number row `row` shows, for rows that show one.
    fn new_line_at(&self, row: usize) -> Option<u32> {
        let line = |hunk: usize, line: usize| {
            self.file
                .as_ref()?
                .hunks()
                .get(hunk)?
                .lines
                .get(line)?
                .new_line
        };
        match *self.rows.get(row)? {
            Row::Line(id) => line(id.hunk, id.line),
            Row::Pair { hunk, new, .. } => line(hunk, new?),
            Row::Context { gap, index } => Some(self.gaps.get(gap)?.new_line(index)),
            Row::Notice(_) | Row::Hunk(_) | Row::TrailingExpand | Row::Raw(_) | Row::Block(_) => {
                None
            }
        }
    }

    /// The first row at or after (or before, going back) `from` the cursor can rest on.
    fn next_line_row(&self, from: usize, forward: bool) -> Option<usize> {
        if forward {
            (from..self.rows.len()).find(|&row| self.rows.get(row).is_some_and(|row| row.is_line()))
        } else {
            (0..=from.min(self.rows.len().saturating_sub(1)))
                .rev()
                .find(|&row| self.rows.get(row).is_some_and(|row| row.is_line()))
        }
    }

    /// The changed lines shown in rows `range` (inclusive at both ends, either order).
    fn changed_in(&self, a: usize, b: usize) -> Vec<LineId> {
        let Some(file) = &self.file else {
            return Vec::new();
        };
        let (start, end) = (a.min(b), a.max(b));
        self.rows
            .get(start..=end.min(self.rows.len().saturating_sub(1)))
            .unwrap_or_default()
            .iter()
            .flat_map(|row| row.changed_lines(file))
            .collect()
    }

    /// How many lines of hunk `hunk` are selected.
    fn selected_in_hunk(&self, hunk: usize) -> usize {
        self.selected_per_hunk.get(hunk).copied().unwrap_or(0)
    }

    /// Recomputes per-hunk selected counts from `self.selection`.
    fn sync_selected_counts(&mut self) {
        let count = self.file.as_ref().map_or(0, |file| file.hunks().len());
        self.selected_per_hunk.clear();
        self.selected_per_hunk.resize(count, 0);
        for id in self.selection.iter() {
            if let Some(slot) = self.selected_per_hunk.get_mut(id.hunk) {
                *slot += 1;
            }
        }
    }

    /// Computes the largest line number any row shows, which sizes the number columns.
    fn compute_max_line_number(&self) -> u32 {
        let Some(file) = &self.file else {
            return 0;
        };
        let hunks = file.hunks().iter().map(|hunk| {
            hunk.old
                .start
                .saturating_add(hunk.old.count)
                .max(hunk.new.start.saturating_add(hunk.new.count))
        });
        let trailing = self
            .gaps
            .last()
            .map_or(0, |gap| gap.new_line(gap.lines.len()));
        hunks.max().unwrap_or(0).max(trailing)
    }

    fn clamp_scroll_x(&mut self) {
        let Some(frame) = &self.frame else {
            self.scroll_x = Pixels::ZERO;
            return;
        };
        let content = columns_width(frame.style.advance, self.widest)
            + lycoris_theme::metrics::DIFF_CODE_PADDING;
        let max = (content - frame.code_width).max(Pixels::ZERO);
        self.scroll_x = self.scroll_x.clamp(Pixels::ZERO, max);
    }

    // ----- Selection -----

    fn set_lines(&mut self, ids: &[LineId], select: bool) {
        for &id in ids {
            if select {
                self.selection.insert(id);
            } else {
                self.selection.remove(id);
            }
        }
    }

    /// Toggles the changed lines of row `row`: all selected becomes none, anything else
    /// becomes all.
    fn toggle_row(&mut self, row: usize, cx: &mut Context<'_, Self>) {
        if self.mode.is_none() {
            return;
        }
        let ids = self.changed_in(row, row);
        if ids.is_empty() {
            return;
        }
        let select = !ids.iter().all(|&id| self.selection.contains(id));
        self.set_lines(&ids, select);
        self.complete_selection();
        cx.emit(DiffViewEvent::SelectionChanged);
        cx.notify();
    }

    /// Selects from the anchor to `row` on top of the anchor's base selection.
    fn extend_to(&mut self, row: usize, cx: &mut Context<'_, Self>) {
        if self.mode.is_none() {
            return;
        }
        let anchor = self.anchor.get_or_insert_with(|| Anchor {
            row: self.cursor.unwrap_or(row),
            base: self.selection.clone(),
        });
        let (from, base) = (anchor.row, anchor.base.clone());
        self.selection = base;
        let ids = self.changed_in(from, row);
        self.set_lines(&ids, true);
        self.complete_selection();
        cx.emit(DiffViewEvent::SelectionChanged);
    }

    /// Adds the lines git needs alongside the selection at the end of a file without a final
    /// newline (see [`LineSelection::with_eof_partners`]). Deselecting such a partner alone
    /// therefore changes nothing: the line that needs it has to go first. Returns whether
    /// lines were added.
    fn complete_selection(&mut self) -> bool {
        let (Some(file), Some(mode)) = (&self.file, &self.mode) else {
            return false;
        };
        let completed = self.selection.with_eof_partners(file, mode.patch);
        let grew = completed.len() != self.selection.len();
        self.selection = completed;
        self.sync_selected_counts();
        grew
    }

    // ----- Mouse -----

    pub(crate) fn gutter_down(
        &mut self,
        row: usize,
        shift: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        window.focus(&self.focus_handle, cx);
        if shift && self.cursor.is_some() {
            self.extend_to(row, cx);
            self.cursor = Some(row);
            cx.notify();
            return;
        }
        let ids = self.changed_in(row, row);
        let select = !ids.iter().all(|&id| self.selection.contains(id));
        self.drag = Some(Drag {
            start: row,
            base: self.selection.clone(),
            select,
        });
        self.cursor = Some(row);
        self.anchor = None;
        self.toggle_row(row, cx);
    }

    pub(crate) fn gutter_drag(&mut self, row: usize, cx: &mut Context<'_, Self>) {
        if self.cursor == Some(row) {
            return;
        }
        let Some(drag) = self.drag.clone() else {
            return;
        };
        self.selection = drag.base;
        let ids = self.changed_in(drag.start, row);
        self.set_lines(&ids, drag.select);
        self.complete_selection();
        self.cursor = Some(row);
        cx.emit(DiffViewEvent::SelectionChanged);
        cx.notify();
    }

    pub(crate) fn line_down(
        &mut self,
        row: usize,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        window.focus(&self.focus_handle, cx);
        self.cursor = Some(row);
        self.anchor = None;
        cx.notify();
    }

    pub(crate) fn expand(&mut self, gap: usize, cx: &mut Context<'_, Self>) {
        if self.requests.contains_key(&gap) {
            return;
        }
        let Some(request) = rows::next_request(&self.gaps, gap) else {
            return;
        };
        self.requests
            .insert(gap, request.new_lines.end - request.new_lines.start);
        cx.emit(DiffViewEvent::ExpandContext(request));
    }

    /// Draws a diff that its size tier collapsed behind a placeholder, as the
    /// placeholder's "Load diff" button does. Highlighting stays off for it.
    pub fn load_collapsed(&mut self, cx: &mut Context<'_, Self>) {
        self.loaded = true;
        self.rebuild(true, cx);
        self.run_find(cx);
    }

    pub(crate) fn hunk_action(&mut self, hunk: usize, cx: &mut Context<'_, Self>) {
        if self.mode.is_some() {
            cx.emit(DiffViewEvent::HunkAction(hunk));
        }
    }

    fn scroll_wheel(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<'_, Self>) {
        if self.wrap {
            return;
        }
        let line_height = self
            .frame
            .as_ref()
            .map_or(Pixels::ZERO, |frame| frame.style.line_height);
        let delta = match event.delta {
            ScrollDelta::Pixels(delta) => delta.x,
            ScrollDelta::Lines(delta) => line_height * delta.x,
        };
        if delta == Pixels::ZERO {
            return;
        }
        let before = self.scroll_x;
        self.scroll_x -= delta;
        self.clamp_scroll_x();
        if self.scroll_x != before {
            cx.notify();
        }
    }

    // ----- Keyboard -----

    fn move_cursor(&mut self, steps: isize, extend: bool, cx: &mut Context<'_, Self>) {
        let target = match self.cursor {
            None => self.next_line_row(0, true),
            Some(row) => {
                let mut current = row;
                for _ in 0..steps.unsigned_abs() {
                    let next = if steps > 0 {
                        self.next_line_row(current + 1, true)
                    } else if current == 0 {
                        None
                    } else {
                        self.next_line_row(current - 1, false)
                    };
                    match next {
                        Some(next) => current = next,
                        None => break,
                    }
                }
                Some(current)
            }
        };
        let Some(target) = target else {
            return;
        };
        let mut target = target;
        if extend && self.mode.is_none() && self.range_selectable {
            // A read-only diff extends the line range to comment on, within its hunk.
            target = self.range_extend_to(self.cursor.unwrap_or(target), target);
        } else if extend {
            if self.cursor.is_none() {
                self.cursor = Some(target);
            }
            self.extend_to(target, cx);
        } else {
            self.anchor = None;
        }
        self.cursor = Some(target);
        self.reveal.row(&self.list, target);
        cx.notify();
    }

    fn page_rows(&self) -> isize {
        let line_height = self
            .frame
            .as_ref()
            .map_or(Pixels::ZERO, |frame| frame.style.line_height);
        let viewport = self.list.viewport_bounds().size.height;
        if line_height <= Pixels::ZERO {
            return 1;
        }
        #[expect(
            clippy::cast_possible_truncation,
            reason = "a viewport holds far fewer rows than isize::MAX"
        )]
        let rows = (viewport / line_height).floor() as isize;
        (rows - 1).max(1)
    }

    fn cursor_down(&mut self, _: &actions::CursorDown, _: &mut Window, cx: &mut Context<'_, Self>) {
        self.move_cursor(1, false, cx);
    }

    fn cursor_up(&mut self, _: &actions::CursorUp, _: &mut Window, cx: &mut Context<'_, Self>) {
        self.move_cursor(-1, false, cx);
    }

    fn page_down(&mut self, _: &actions::PageDown, _: &mut Window, cx: &mut Context<'_, Self>) {
        self.move_cursor(self.page_rows(), false, cx);
    }

    fn page_up(&mut self, _: &actions::PageUp, _: &mut Window, cx: &mut Context<'_, Self>) {
        self.move_cursor(-self.page_rows(), false, cx);
    }

    fn cursor_first(
        &mut self,
        _: &actions::CursorFirst,
        _: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.anchor = None;
        self.cursor = self.next_line_row(0, true);
        self.list.scroll_to(ListOffset::default());
        cx.notify();
    }

    fn cursor_last(&mut self, _: &actions::CursorLast, _: &mut Window, cx: &mut Context<'_, Self>) {
        self.anchor = None;
        self.cursor = self.next_line_row(self.rows.len().saturating_sub(1), false);
        if self.cursor.is_some() {
            self.list.scroll_to_end();
        }
        cx.notify();
    }

    fn extend_down(&mut self, _: &actions::ExtendDown, _: &mut Window, cx: &mut Context<'_, Self>) {
        self.move_cursor(1, true, cx);
    }

    fn extend_up(&mut self, _: &actions::ExtendUp, _: &mut Window, cx: &mut Context<'_, Self>) {
        self.move_cursor(-1, true, cx);
    }

    fn toggle_line(&mut self, _: &actions::ToggleLine, _: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(row) = self.cursor else {
            self.move_cursor(1, false, cx);
            return;
        };
        self.anchor = None;
        self.toggle_row(row, cx);
    }

    fn hunk_action_key(
        &mut self,
        _: &actions::HunkAction,
        _: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let hunk = self
            .cursor_hunk()
            .or_else(|| (!self.hunk_rows.is_empty()).then_some(0));
        if let Some(hunk) = hunk {
            self.hunk_action(hunk, cx);
        }
    }

    fn file_action(&mut self, _: &actions::FileAction, _: &mut Window, cx: &mut Context<'_, Self>) {
        if self.mode.is_some() && self.file.is_some() {
            cx.emit(DiffViewEvent::FileAction);
        }
    }

    fn next_hunk(&mut self, _: &actions::NextHunk, _: &mut Window, cx: &mut Context<'_, Self>) {
        let next = match self.cursor_hunk() {
            Some(hunk) => hunk + 1,
            None => self.cursor.map_or(0, |row| {
                self.hunk_rows
                    .iter()
                    .position(|&header| header > row)
                    .unwrap_or(usize::MAX)
            }),
        };
        if next < self.hunk_rows.len() {
            self.scroll_to_hunk(next, cx);
        }
    }

    fn previous_hunk(
        &mut self,
        _: &actions::PreviousHunk,
        _: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let current = self.cursor_hunk().or_else(|| {
            let row = self.cursor?;
            self.hunk_rows
                .iter()
                .rposition(|&header| header < row)
                .map(|hunk| hunk + 1)
        });
        match current {
            Some(hunk) if hunk > 0 => self.scroll_to_hunk(hunk - 1, cx),
            Some(_) => self.scroll_to_hunk(0, cx),
            None => {}
        }
    }

    fn next_match(&mut self, _: &actions::NextMatch, _: &mut Window, cx: &mut Context<'_, Self>) {
        self.find_next(cx);
    }

    fn previous_match(
        &mut self,
        _: &actions::PreviousMatch,
        _: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.find_previous(cx);
    }
}

impl Render for DiffView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let frame = paint::Frame::new(self, window, cx);
        let colors = frame.colors;
        // Review-thread blocks are drawn in the interface font: their heights follow it too.
        let interface = {
            let typography = &cx.theme().typography;
            let mut hasher = std::hash::DefaultHasher::new();
            std::hash::Hash::hash(&typography.ui_family, &mut hasher);
            std::hash::Hash::hash(&typography.ui_size.to_bits(), &mut hasher);
            std::hash::Hasher::finish(&hasher)
        };
        self.hints
            .sync_with(&self.list, frame.style.line_height, interface);
        self.frame = Some(frame);
        self.clamp_scroll_x();
        self.drawn = 0..0;
        self.times_drawn += 1;

        let body = match (&self.media, &self.placeholder) {
            (Some(media), _) => {
                let notices: Vec<_> = (0..self.notices.len())
                    .map(|index| self.notice_row(index, cx))
                    .collect();
                div()
                    .flex()
                    .flex_col()
                    .size_full()
                    .children(notices)
                    .child(div().flex_1().min_h_0().child(media.clone()))
                    .into_any_element()
            }
            (None, Some(placeholder)) => {
                let notices: Vec<_> = (0..self.notices.len())
                    .map(|index| self.notice_row(index, cx))
                    .collect();
                div()
                    .flex()
                    .flex_col()
                    .size_full()
                    .children(notices)
                    .child(Self::placeholder_panel(placeholder.text(), cx))
                    .into_any_element()
            }
            (None, None) => div()
                .relative()
                .size_full()
                .child(
                    list(
                        self.list.clone(),
                        cx.processor(|this, index: usize, window, cx| {
                            this.render_row(index, window, cx)
                        }),
                    )
                    .size_full(),
                )
                .child(self.hints.watcher(&self.list, cx.entity_id()))
                .child(self.reveal.watcher(&self.list, cx.entity_id()))
                .child(ScrollbarOverlay::for_list(
                    "diff-scrollbar",
                    self.list.clone(),
                ))
                .into_any_element(),
        };

        div()
            .id("diff-view")
            .key_context("Diff")
            .track_focus(&self.focus_handle)
            .size_full()
            .overflow_hidden()
            .bg(colors.bg_panel)
            .on_action(cx.listener(Self::cursor_down))
            .on_action(cx.listener(Self::cursor_up))
            .on_action(cx.listener(Self::page_down))
            .on_action(cx.listener(Self::page_up))
            .on_action(cx.listener(Self::cursor_first))
            .on_action(cx.listener(Self::cursor_last))
            .on_action(cx.listener(Self::extend_down))
            .on_action(cx.listener(Self::extend_up))
            .on_action(cx.listener(Self::toggle_line))
            .on_action(cx.listener(Self::hunk_action_key))
            .on_action(cx.listener(Self::file_action))
            .on_action(cx.listener(Self::next_hunk))
            .on_action(cx.listener(Self::previous_hunk))
            .on_action(cx.listener(Self::next_match))
            .on_action(cx.listener(Self::previous_match))
            .on_action(cx.listener(Self::copy))
            .on_scroll(cx.listener(Self::scroll_wheel))
            .on_mouse_down(gpui::MouseButton::Right, cx.listener(Self::context_down))
            .on_mouse_up(
                gpui::MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.drag = None;
                    this.text_up();
                    this.range_up(cx);
                }),
            )
            .on_mouse_up_out(
                gpui::MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.drag = None;
                    this.text_up();
                    this.range_up(cx);
                }),
            )
            .when(self.file.is_some(), |view| view.child(body))
    }
}

/// The byte range of a line's find matches, with the current one marked.
fn line_finds(view: &DiffView, id: LineId) -> Vec<(Range<usize>, bool)> {
    view.matches_by_line.get(&id).map_or_default(|indices| {
        indices
            .iter()
            .filter_map(|&index| {
                view.matches
                    .get(index)
                    .map(|found| (found.range.clone(), view.current_match == Some(index)))
            })
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, fmt::Write as _, rc::Rc};

    use gpui::{Entity, TestAppContext, VisualTestContext};
    use lycoris_diff::parse;

    use super::*;

    fn stage_mode() -> LineSelectionMode {
        LineSelectionMode {
            hunk_action: "Stage hunk".into(),
            selected_word: "staged".into(),
            patch: PatchMode::Stage,
        }
    }

    fn file(raw: &str) -> Arc<FileDiff> {
        Arc::new(parse(raw.as_bytes()).files.remove(0))
    }

    /// Two hunks: four changed lines in the first, two in the second.
    fn two_hunks() -> Arc<FileDiff> {
        file(concat!(
            "diff --git a/f.rs b/f.rs\n--- a/f.rs\n+++ b/f.rs\n",
            "@@ -1,4 +1,4 @@\n a\n-b\n-c\n+B\n+C\n d\n",
            "@@ -20,2 +20,4 @@\n e\n+f\n+g\n h\n",
        ))
    }

    /// The count the hunk headers draw, per hunk, beside the same count taken from the
    /// selection itself.
    fn counts(view: &Entity<DiffView>, cx: &mut VisualTestContext) -> (Vec<usize>, Vec<usize>) {
        view.read_with(cx, |view, _| {
            let hunks = view.file.as_ref().map_or(0, |file| file.hunks().len());
            let drawn = (0..hunks).map(|hunk| view.selected_in_hunk(hunk)).collect();
            let selected = (0..hunks)
                .map(|hunk| view.selection.iter().filter(|id| id.hunk == hunk).count())
                .collect();
            (drawn, selected)
        })
    }

    /// Asserts that the selection has `want` lines in each hunk and that the hunk headers
    /// draw the same counts, after `step`.
    #[track_caller]
    fn expect(view: &Entity<DiffView>, want: &[usize], step: &str, cx: &mut VisualTestContext) {
        let (drawn, selected) = counts(view, cx);
        assert_eq!(selected, want, "the selection after {step}");
        assert_eq!(drawn, want, "the hunk headers after {step}");
    }

    /// The hunk headers say how many lines of their hunk are selected. That count is kept
    /// beside the selection, so every way the selection changes has to update it: a click
    /// in the gutter, a drag, Shift, a selection the caller sets, read-only mode, another
    /// file and no file.
    #[gpui::test]
    fn the_count_a_hunk_header_draws_follows_every_change_of_the_selection(
        cx: &mut TestAppContext,
    ) {
        cx.update(crate::init);
        let (view, cx) = cx.add_window_view(|_, cx| DiffView::new(cx));
        let diff = two_hunks();
        view.update(cx, |view, cx| {
            view.set_layout(DiffLayout::Unified, cx);
            view.set_line_selection(Some(stage_mode()), cx);
            view.set_file(diff.clone(), cx);
        });
        let changed: Vec<usize> = view.read_with(cx, |view, _| {
            (0..view.rows.len())
                .filter(|&row| !view.changed_in(row, row).is_empty())
                .collect()
        });
        let &[b, c, upper_b, _, f, g] = changed.as_slice() else {
            panic!("six changed rows, got {changed:?}");
        };
        expect(&view, &[0, 0], "showing the file", cx);

        view.update(cx, |view, cx| view.toggle_row(b, cx));
        expect(&view, &[1, 0], "toggling a line", cx);

        view.update(cx, |view, cx| view.extend_to(f, cx));
        expect(&view, &[1, 1], "extending with Shift", cx);

        view.update_in(cx, |view, window, cx| {
            view.gutter_down(c, false, window, cx);
        });
        expect(&view, &[2, 1], "a press in the gutter", cx);
        view.update(cx, |view, cx| view.gutter_drag(g, cx));
        expect(&view, &[4, 2], "dragging down the gutter", cx);

        view.update_in(cx, |view, window, cx| {
            view.gutter_down(upper_b, false, window, cx);
        });
        expect(&view, &[3, 2], "a press on a selected line", cx);

        view.update(cx, |view, cx| {
            view.set_selection(&LineSelection::new(), cx);
        });
        expect(&view, &[0, 0], "the caller clearing the selection", cx);
        let all = LineSelection::all(&diff);
        view.update(cx, |view, cx| view.set_selection(&all, cx));
        expect(&view, &[4, 2], "the caller selecting everything", cx);

        view.update(cx, |view, cx| view.set_line_selection(None, cx));
        expect(&view, &[0, 0], "making the diff read-only", cx);

        view.update(cx, |view, cx| {
            view.set_line_selection(Some(stage_mode()), cx);
            view.set_selection(&all, cx);
        });
        expect(&view, &[4, 2], "selecting everything again", cx);
        let other = file("diff --git a/g.rs b/g.rs\n--- a/g.rs\n+++ b/g.rs\n@@ -1 +1 @@\n-x\n+y\n");
        view.update(cx, |view, cx| view.set_file(other, cx));
        expect(&view, &[0], "showing another file", cx);

        view.update(cx, DiffView::clear);
        expect(&view, &[], "showing nothing", cx);
        assert_eq!(view.read_with(cx, |view, _| view.selected_in_hunk(0)), 0);
    }

    /// The number columns are as wide as the largest line number shown, and that number is
    /// kept, not found again in every frame: context revealed below the last hunk has to
    /// raise it (here from three digits to four), and another file has to replace it.
    #[gpui::test]
    fn the_largest_line_number_follows_revealed_context_and_the_file(cx: &mut TestAppContext) {
        cx.update(crate::init);
        let (view, cx) = cx.add_window_view(|_, cx| DiffView::new(cx));
        let near_a_thousand = file(concat!(
            "diff --git a/f.rs b/f.rs\n--- a/f.rs\n+++ b/f.rs\n",
            "@@ -990,3 +990,3 @@\n a\n-b\n+c\n d\n",
        ));
        view.update(cx, |view, cx| {
            view.set_context_expansion(true, cx);
            view.set_new_line_count(Some(2_000), cx);
            view.set_file(near_a_thousand, cx);
        });
        assert_eq!(view.read_with(cx, |view, _| view.max_line_number()), 993);

        // The gap after the only hunk: lines 993 and on.
        let request = view
            .read_with(cx, |view, _| rows::next_request(&view.gaps, 1))
            .expect("lines left below the hunk");
        assert_eq!(request.new_lines, 993..993 + CONTEXT_STEP);
        let lines: Vec<SharedString> = request
            .new_lines
            .clone()
            .map(|line| format!("line {line}").into())
            .collect();
        view.update(cx, |view, cx| {
            view.provide_context(1, request.new_lines.start, lines, cx);
        });
        let largest = view.read_with(cx, |view, _| view.max_line_number());
        assert_eq!(largest, 993 + CONTEXT_STEP);
        assert!(largest > 999, "the reveal crosses into four digits");

        view.update(cx, |view, cx| view.set_file(two_hunks(), cx));
        assert_eq!(view.read_with(cx, |view, _| view.max_line_number()), 24);
    }

    /// A long diff is coloured batch by batch, viewport first: only the batches holding a line
    /// on screen redraw, and the lines further down have their colours before they scroll in.
    #[gpui::test]
    fn a_long_diff_redraws_only_for_the_colours_on_screen(cx: &mut TestAppContext) {
        const HUNKS: usize = 6_000;
        let mut raw = String::from("diff --git a/f.rs b/f.rs\n--- a/f.rs\n+++ b/f.rs\n");
        for hunk in 0..HUNKS {
            let start = hunk * 10 + 1;
            writeln!(
                raw,
                "@@ -{start} +{start},2 @@\n let kept = {hunk};\n+let added = {hunk};"
            )
            .unwrap();
        }
        let diff = file(&raw);
        cx.update(crate::init);
        let (view, cx) = cx.add_window_view(|_, cx| DiffView::new(cx));
        cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(800.)));
        let notified = Rc::new(Cell::new(0));
        let count = notified.clone();
        cx.update(|_, cx| {
            cx.observe(&view, move |_, _| count.set(count.get() + 1))
                .detach();
        });
        view.update(cx, |view, cx| view.set_file(diff, cx));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let before = notified.get();
        cx.run_until_parked();
        let redraws = notified.get() - before;
        assert!(
            (1..=2).contains(&redraws),
            "12,000 lines are coloured in 8 batches, one of them on screen: {redraws} redraws"
        );
        let coloured = view.read_with(cx, |view, _| {
            view.decorations
                .iter()
                .filter(|lines| lines.iter().any(|line| !line.syntax.is_empty()))
                .count()
        });
        assert_eq!(coloured, HUNKS, "every hunk has its colours");
    }
}
