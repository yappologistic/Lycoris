//! The log viewer: a GitHub Actions job log with its steps as collapsible
//! sections, `##[group]` folds, SGR colours in the syntax palette, a timestamps toggle, find,
//! an error and warning jump, and copying a line or a link to it.
//!
//! # Data
//!
//! The owner hands the view a [`LogContent`]: one [`LogSection`] per step (its header as plain
//! data) and the log text, either the whole job log ([`LogBody::Whole`], split among the steps
//! by time, see [`split_by_clock`]) or each finished step's own log while the job still runs
//! ([`LogBody::PerSection`]). Parsing ([`LogDocument`]) runs on the background executor: for a
//! whole log the first screenful is parsed and shown first, then the rest, so a 100k-line log
//! paints without waiting for the full parse. Showing new content with the same
//! [`LogContent::key`] (the same job, more steps finished) keeps folds, the scroll position
//! and the find query.
//!
//! # Rows
//!
//! A group holding an `##[error]` line starts open; the rest start folded.
//!
//! Only rows in and near the viewport are drawn (a `gpui::list` with one-line height hints,
//! like the code view). A row is a step header ([`metrics::LOG_STEP_ROW_HEIGHT`]), the
//! "no log yet" line of an expanded step without text, or a log line: the error or warning
//! marker column and tint, the line number within its step, the time (when shown), the fold
//! chevron of a group's title, and the text drawn like code. Folding or expanding rebuilds the
//! row list in one linear pass over the step's lines and keeps the row at the top in place.
//!
//! # Keys
//!
//! In the `LogView` context: [`Find`] (the app binds Ctrl+F) opens the find field; Enter and
//! F3 step to the next match, Shift+Enter and Shift+F3 to the previous one; Esc closes find. [`NextError`] (Ctrl+E) jumps to the
//! first error and then the next one, unfolding what hides it. Ctrl+C copies the marked line
//! (click a line number to mark it).
//!
//! # Find
//!
//! Find runs on the background executor once typing pauses for [`FIND_DELAY`], and stops at
//! [`MAX_FIND_MATCHES`] ("10,000+"): a one-letter query in a 50 MB log costs no more than a
//! precise one. A newer query stops an older scan. Matches stay sorted by line, so drawing a
//! line finds its matches by binary search; nothing is indexed on the UI thread.

mod actions;
mod document;
mod outline;
mod sgr;

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use gpui::{
    AnyElement, App, AppContext as _, ClickEvent, ClipboardItem, Context, Entity, FocusHandle,
    Focusable, InteractiveElement as _, IntoElement, ListAlignment, ListOffset, ListState,
    MouseButton, ParentElement as _, Pixels, Render, ScrollDelta, ScrollEvent, SharedString,
    StatefulInteractiveElement as _, Styled as _, Task, Window, div, list,
    prelude::FluentBuilder as _,
};
use lycoris_assets::IconName;
use lycoris_syntax::{Highlight, Span};
use lycoris_theme::{ActiveTheme as _, Typography, metrics};

pub use actions::{Find, NextError};
pub use document::{LineKind, LineTime, LogDocument};
pub use outline::{SectionClock, split_by_clock};

use crate::code_text::{
    CodeStyle, LineRanges, code_advances, code_line, columns_width, line_matches,
    number_column_width,
};
use crate::diff_actions::{NextMatch, PreviousMatch};
use crate::row_list::{RowHints, reveal_row};
use crate::text_actions::Copy;
use crate::{
    Icon, IconButton, IconButtonSize, ScrollbarOverlay, Spinner, StateTone, StyledExt as _,
    Surface, TextInput, TextInputEvent,
};
use outline::{Outline, Row};

/// The most matches find collects; the count then reads "10,000+".
pub const MAX_FIND_MATCHES: usize = 10_000;

/// How long find waits for typing to pause before it scans.
pub const FIND_DELAY: Duration = Duration::from_millis(100);

/// What a find scan found.
#[derive(Debug, Default)]
struct Found {
    /// Matches as (line, byte range in its text), in document order.
    matches: Vec<(usize, Range<usize>)>,
    /// The scan stopped at [`MAX_FIND_MATCHES`].
    capped: bool,
}

/// The matches of `query` in `document`'s shown lines, at most [`MAX_FIND_MATCHES`]; `None`
/// once `superseded` says a newer scan started (asked every few thousand lines).
fn find_lines(
    document: &LogDocument,
    query: &[u8],
    superseded: impl Fn() -> bool,
) -> Option<Found> {
    const CHECK_EVERY: usize = 4_096;
    let mut matches = Vec::new();
    for line in 0..document.len() {
        if line.is_multiple_of(CHECK_EVERY) && superseded() {
            return None;
        }
        if document.kind(line) == LineKind::GroupEnd {
            continue;
        }
        for found in line_matches(document.text(line).as_bytes(), query) {
            if matches.len() == MAX_FIND_MATCHES {
                return Some(Found {
                    matches,
                    capped: true,
                });
            }
            matches.push((line, found));
        }
    }
    Some(Found {
        matches,
        capped: false,
    })
}

/// Lines parsed and shown before the rest of a whole log.
const FIRST_SCREEN_LINES: usize = 2_000;

/// Rows drawn beyond the viewport, above and below.
const OVERDRAW_ROWS: f32 = 10.;

pub(crate) use actions::bindings;

/// One section's header: a job step as the owner describes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogSection {
    /// The step number, used in line links (`#step:<number>:<line>`) and to remember the
    /// section's expanded state across updates.
    pub number: u32,
    /// The step's name.
    pub title: SharedString,
    /// The status icon.
    pub icon: IconName,
    /// The status icon's colour.
    pub tone: StateTone,
    /// Draw a spinner instead of the icon (the step is running).
    pub spinning: bool,
    /// Right-aligned text, the step's duration.
    pub trailing: SharedString,
    /// What an expanded section without log text says ("This step was skipped.").
    pub empty_text: SharedString,
    /// Whether the section starts expanded (failed steps do).
    pub expanded: bool,
    /// When the step ran, to find its lines in a whole job log.
    pub clock: SectionClock,
}

/// The log text of a [`LogContent`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LogBody {
    /// No text yet; every section shows its empty text.
    None,
    /// A whole job log, split among the sections by their clocks.
    Whole(Arc<[u8]>),
    /// Each section's own log (one entry per section, `None` for sections without one yet).
    PerSection(Vec<Option<Arc<[u8]>>>),
}

/// What a [`LogView`] shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogContent {
    /// Identifies the log (a job and attempt). New content with the same key is an update of
    /// the same log and keeps the view's folds, scroll position and find.
    pub key: u64,
    /// One header per step; empty for a log without steps (no headers are drawn).
    pub sections: Vec<LogSection>,
    /// The text.
    pub body: LogBody,
    /// The job's page on GitHub; line links are `<url>#step:<number>:<line>`.
    pub link_base: Option<SharedString>,
}

/// A parsed log ready to show, built off the UI thread.
#[derive(Clone, Debug, Default)]
struct Parsed {
    document: Arc<LogDocument>,
    outline: Outline,
    errors: Vec<usize>,
    warnings: Vec<usize>,
    widest: usize,
}

impl Parsed {
    fn build(body: &LogBody, clocks: &[SectionClock], max_lines: usize) -> Parsed {
        let headers = !clocks.is_empty();
        let (document, sections) = match body {
            LogBody::None => (LogDocument::default(), vec![0..0; clocks.len()]),
            LogBody::Whole(bytes) => {
                let document = LogDocument::parse_prefix(bytes, max_lines);
                let sections = split_by_clock(&document, clocks);
                (document, sections)
            }
            LogBody::PerSection(logs) => {
                let mut document = LogDocument::default();
                let mut sections = Vec::with_capacity(clocks.len().max(logs.len()));
                for index in 0..clocks.len().max(logs.len()) {
                    let start = document.len();
                    if let Some(Some(bytes)) = logs.get(index) {
                        document.append(LogDocument::parse(bytes));
                    }
                    sections.push(start..document.len());
                }
                (document, sections)
            }
        };
        let outline = Outline::new(&document, headers.then_some(sections));
        let all = 0..document.len();
        Parsed {
            errors: document.lines_of(LineKind::Error, all.clone()),
            warnings: document.lines_of(LineKind::Warning, all),
            widest: document.widest(),
            outline,
            document: Arc::new(document),
        }
    }
}

/// The layout of one frame, computed in `render` for the row closures.
struct Frame {
    style: CodeStyle,
    number_width: Pixels,
    time_width: Pixels,
    code_width: Pixels,
}

/// A job log. See the module docs.
pub struct LogView {
    focus_handle: FocusHandle,
    list: ListState,
    hints: RowHints,
    key: Option<u64>,
    sections: Vec<LogSection>,
    link_base: Option<SharedString>,
    parsed: Parsed,
    loading: bool,
    load_task: Option<Task<()>>,
    rows: Vec<Row>,
    /// Sections the user expanded (`true`) or collapsed (`false`), by step number.
    toggled: HashMap<u32, bool>,
    /// Group title lines the user opened.
    open_groups: HashSet<usize>,
    /// Groups holding an error, opened once when they arrived (folding one keeps it folded).
    error_groups: HashSet<usize>,
    show_timestamps: bool,
    find: Entity<TextInput>,
    find_open: bool,
    query: SharedString,
    /// The last find's matches.
    found: Found,
    current_match: Option<usize>,
    find_task: Option<Task<()>>,
    /// Counts find scans; a scan stops once a newer one started.
    find_generation: Arc<AtomicU64>,
    /// Index into the error (or warning) list of the last jump.
    current_problem: Option<(LineKind, usize)>,
    /// The line marked by a click on its number, or by the last jump.
    marked: Option<usize>,
    scroll_x: Pixels,
    frame: Option<Frame>,
    /// The rows the last frame drew.
    drawn: Range<usize>,
    _find_events: gpui::Subscription,
}

impl std::fmt::Debug for LogView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LogView")
            .field("key", &self.key)
            .field("lines", &self.parsed.document.len())
            .field("rows", &self.rows.len())
            .field("matches", &self.found.matches.len())
            .finish_non_exhaustive()
    }
}

impl Focusable for LogView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl LogView {
    /// An empty view.
    pub fn new(window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let line_height = cx.theme().typography.code_md().line_height;
        let find = cx.new(|cx| {
            TextInput::new(window, cx)
                .placeholder("Find in log")
                .search()
        });
        let find_events = cx.subscribe_in(&find, window, Self::on_find_event);
        Self {
            focus_handle: cx.focus_handle(),
            list: ListState::new(0, ListAlignment::Top, line_height * OVERDRAW_ROWS),
            hints: RowHints::default(),
            key: None,
            sections: Vec::new(),
            link_base: None,
            parsed: Parsed::default(),
            loading: false,
            load_task: None,
            rows: Vec::new(),
            toggled: HashMap::new(),
            open_groups: HashSet::new(),
            error_groups: HashSet::new(),
            show_timestamps: false,
            find,
            find_open: false,
            query: SharedString::default(),
            found: Found::default(),
            current_match: None,
            find_task: None,
            find_generation: Arc::new(AtomicU64::new(0)),
            current_problem: None,
            marked: None,
            scroll_x: Pixels::ZERO,
            frame: None,
            drawn: 0..0,
            _find_events: find_events,
        }
    }

    /// Shows `content`, parsing it in the background. Content with another key starts afresh
    /// (scrolled to the top, folds closed, sections as their headers say).
    pub fn show(&mut self, content: LogContent, cx: &mut Context<'_, Self>) {
        let same_log = self.key == Some(content.key);
        if !same_log {
            self.toggled.clear();
            self.open_groups.clear();
            self.error_groups.clear();
            self.marked = None;
            self.current_problem = None;
            self.scroll_x = Pixels::ZERO;
            self.parsed = Parsed::default();
            self.rows.clear();
            self.list.reset(0);
        }
        self.key = Some(content.key);
        self.sections = content.sections;
        self.link_base = content.link_base;
        self.loading = true;
        let clocks: Vec<SectionClock> = self.sections.iter().map(|section| section.clock).collect();
        let body = content.body;
        // A first load of a whole log shows its first screen before the full parse.
        let quick_first = !same_log && matches!(body, LogBody::Whole(_));
        self.load_task = Some(cx.spawn(async move |this, cx| {
            let executor = cx.background_executor().clone();
            let body = Arc::new(body);
            let clocks = Arc::new(clocks);
            if quick_first {
                let (head_body, head_clocks) = (body.clone(), clocks.clone());
                let head = executor
                    .spawn(
                        async move { Parsed::build(&head_body, &head_clocks, FIRST_SCREEN_LINES) },
                    )
                    .await;
                if this.update(cx, |this, cx| this.apply(head, cx)).is_err() {
                    return;
                }
            }
            let full = executor
                .spawn(async move { Parsed::build(&body, &clocks, usize::MAX) })
                .await;
            this.update(cx, |this, cx| {
                this.apply(full, cx);
                this.loading = false;
                this.load_task = None;
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn apply(&mut self, parsed: Parsed, cx: &mut Context<'_, Self>) {
        self.parsed = parsed;
        // A group holding an error starts open, so a failed step shows why at once.
        for &line in &self.parsed.errors {
            if let Some(group) = self.parsed.outline.group_around(line)
                && self.error_groups.insert(group)
            {
                self.open_groups.insert(group);
            }
        }
        self.rebuild_rows(cx);
        self.run_find(false, cx);
        cx.notify();
    }

    /// Whether the log is still being parsed (some of it may already show).
    pub fn is_loading(&self) -> bool {
        self.loading
    }

    /// The parsed log shown now.
    pub fn document(&self) -> &LogDocument {
        &self.parsed.document
    }

    /// Keeps the view scrolled to the end as lines arrive, until the user scrolls up (and
    /// again once they scroll back to the end). For a running job.
    pub fn set_follow(&mut self, follow: bool) {
        self.list.set_follow_mode(if follow {
            gpui::FollowMode::Tail
        } else {
            gpui::FollowMode::Normal
        });
    }

    /// Whether timestamps show beside the lines (off by default).
    pub fn timestamps(&self) -> bool {
        self.show_timestamps
    }

    /// Shows or hides the timestamp column.
    pub fn toggle_timestamps(&mut self, cx: &mut Context<'_, Self>) {
        self.show_timestamps = !self.show_timestamps;
        cx.notify();
    }

    /// Whether section `index` is expanded.
    pub fn is_expanded(&self, index: usize) -> bool {
        self.sections.get(index).is_some_and(|section| {
            self.toggled
                .get(&section.number)
                .copied()
                .unwrap_or(section.expanded)
        })
    }

    /// Expands or collapses section `index`.
    pub fn toggle_section(&mut self, index: usize, cx: &mut Context<'_, Self>) {
        let Some(number) = self.sections.get(index).map(|section| section.number) else {
            return;
        };
        let expanded = !self.is_expanded(index);
        self.toggled.insert(number, expanded);
        self.rebuild_rows(cx);
        cx.notify();
    }

    /// Opens or folds the group whose title is `line`.
    pub fn toggle_group(&mut self, line: usize, cx: &mut Context<'_, Self>) {
        if !self.parsed.outline.is_foldable(line) {
            return;
        }
        if !self.open_groups.remove(&line) {
            self.open_groups.insert(line);
        }
        self.rebuild_rows(cx);
        cx.notify();
    }

    /// The log lines currently shown as rows, in order (folded and collapsed lines are not).
    pub fn visible_lines(&self) -> Vec<usize> {
        self.rows
            .iter()
            .filter_map(|row| match row {
                Row::Line(line) => Some(*line),
                Row::Section(_) | Row::Empty(_) => None,
            })
            .collect()
    }

    /// The number of rows (headers, empty lines and log lines).
    pub fn row_count(&self) -> usize {
        self.rows.len()
    }

    /// The rows the last frame drew; their number stays constant while scrolling.
    pub fn drawn_rows(&self) -> Range<usize> {
        self.drawn.clone()
    }

    /// The marked line.
    pub fn marked(&self) -> Option<usize> {
        self.marked
    }

    /// Marks `line` (as a click on its number does).
    pub fn mark(&mut self, line: usize, cx: &mut Context<'_, Self>) {
        self.marked = Some(line);
        cx.notify();
    }

    /// The `##[error]` lines.
    pub fn errors(&self) -> &[usize] {
        &self.parsed.errors
    }

    /// The `##[warning]` lines.
    pub fn warnings(&self) -> &[usize] {
        &self.parsed.warnings
    }

    /// Opens the find field and moves focus into it with its text selected.
    pub fn open_find(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.find_open = true;
        self.find.update(cx, TextInput::select_all);
        window.focus(&self.find.focus_handle(cx), cx);
        cx.notify();
    }

    /// Finds `query` (case-insensitive for ASCII) in every line, folded ones included, in the
    /// background; the first match at or below the top of the view is revealed.
    ///
    /// The find field shows `query` too.
    pub fn set_query(&mut self, query: impl Into<SharedString>, cx: &mut Context<'_, Self>) {
        self.query = query.into();
        if self.find.read(cx).text() != self.query.as_ref() {
            let text = self.query.clone();
            self.find.update(cx, |find, cx| find.set_text(&text, cx));
        }
        self.run_find(false, cx);
    }

    /// The current match and the number of matches (at most [`MAX_FIND_MATCHES`]), or `None`
    /// without a query.
    pub fn find_status(&self) -> Option<(usize, usize)> {
        if self.query.is_empty() {
            return None;
        }
        Some((
            self.current_match.map_or(0, |current| current + 1),
            self.found.matches.len(),
        ))
    }

    /// Whether find stopped at [`MAX_FIND_MATCHES`]: the log has more matches.
    pub fn find_capped(&self) -> bool {
        self.found.capped
    }

    /// Moves to the next match, wrapping around.
    pub fn find_next(&mut self, cx: &mut Context<'_, Self>) {
        self.step_match(true, cx);
    }

    /// Moves to the previous match, wrapping around.
    pub fn find_previous(&mut self, cx: &mut Context<'_, Self>) {
        self.step_match(false, cx);
    }

    /// Jumps to the next error, or warning when there are no errors; the first jump goes to
    /// the first one. Unfolds and expands what hides it and marks it.
    pub fn next_error(&mut self, cx: &mut Context<'_, Self>) {
        let kind = if self.parsed.errors.is_empty() {
            LineKind::Warning
        } else {
            LineKind::Error
        };
        self.next_problem(kind, cx);
    }

    /// Jumps to the next line of `kind` (`Error` or `Warning`).
    fn next_problem(&mut self, kind: LineKind, cx: &mut Context<'_, Self>) {
        let lines = match kind {
            LineKind::Error => &self.parsed.errors,
            _ => &self.parsed.warnings,
        };
        if lines.is_empty() {
            return;
        }
        let next = match self.current_problem {
            Some((current_kind, index)) if current_kind == kind => (index + 1) % lines.len(),
            _ => 0,
        };
        let Some(&line) = lines.get(next) else {
            return;
        };
        self.current_problem = Some((kind, next));
        self.marked = Some(line);
        self.reveal_line(line, cx);
        cx.notify();
    }

    /// The link to `line` on GitHub, when the log has steps and a page.
    pub fn line_link(&self, line: usize) -> Option<String> {
        let base = self.link_base.as_ref()?;
        let outline = &self.parsed.outline;
        if !outline.has_headers() {
            return None;
        }
        let section = outline.section_of(line)?;
        let number = self.sections.get(section)?.number;
        let within = line - outline.section(section).start + 1;
        Some(format!("{base}#step:{number}:{within}"))
    }

    /// Copies the marked line's text.
    pub fn copy_marked(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(line) = self.marked {
            let text = self.parsed.document.text(line).to_owned();
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    /// Copies the link to the marked line.
    pub fn copy_marked_link(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(link) = self.marked.and_then(|line| self.line_link(line)) {
            cx.write_to_clipboard(ClipboardItem::new_string(link));
        }
    }

    /// Makes `line` visible: expands its section, opens its group, scrolls to it.
    fn reveal_line(&mut self, line: usize, cx: &mut Context<'_, Self>) {
        let outline = &self.parsed.outline;
        let mut changed = false;
        if outline.has_headers()
            && let Some(section) = outline.section_of(line)
            && !self.is_expanded(section)
            && let Some(number) = self.sections.get(section).map(|section| section.number)
        {
            self.toggled.insert(number, true);
            changed = true;
        }
        if let Some(group) = outline.group_around(line) {
            changed |= self.open_groups.insert(group);
        }
        if changed {
            self.rebuild_rows(cx);
        }
        let target = self.parsed.outline.order(Row::Line(line));
        let row = self
            .rows
            .partition_point(|&row| self.parsed.outline.order(row) < target);
        reveal_row(&self.list, row);
    }

    /// Rebuilds the rows after the log, a fold or a section changed, keeping the row at the
    /// top of the view (or the first row after it) in place.
    fn rebuild_rows(&mut self, cx: &mut Context<'_, Self>) {
        let top = self.list.logical_scroll_top();
        let anchor = self
            .rows
            .get(top.item_ix)
            .map(|&row| self.parsed.outline.order(row));
        let rows = self.parsed.outline.rows(
            &self.parsed.document,
            |section| self.is_expanded(section),
            &self.open_groups,
        );
        self.rows = rows;
        let line_height = cx.theme().typography.code_md().line_height;
        let following = self.list.is_following_tail();
        self.list
            .reset_with_uniform_height(self.rows.len(), line_height);
        if following {
            self.list.scroll_to_end();
        } else if let Some(anchor) = anchor {
            let index = self
                .rows
                .partition_point(|&row| self.parsed.outline.order(row) < anchor);
            let same = self
                .rows
                .get(index)
                .is_some_and(|&row| self.parsed.outline.order(row) == anchor);
            self.list.scroll_to(ListOffset {
                item_ix: index,
                offset_in_item: if same {
                    top.offset_in_item
                } else {
                    Pixels::ZERO
                },
            });
        }
    }

    /// Finds the query (module docs, "Find"); after [`FIND_DELAY`] when `typed`.
    fn run_find(&mut self, typed: bool, cx: &mut Context<'_, Self>) {
        self.find_task = None;
        let generation = self.find_generation.fetch_add(1, Ordering::Relaxed) + 1;
        // Typing keeps the last matches (same lines) until the new ones arrive, so the
        // highlights don't blink; a new log or query from the owner starts clean.
        if !typed || self.query.is_empty() {
            self.found = Found::default();
            self.current_match = None;
        }
        if self.query.is_empty() {
            cx.notify();
            return;
        }
        let query = self.query.clone();
        let document = self.parsed.document.clone();
        let latest = self.find_generation.clone();
        self.find_task = Some(cx.spawn(async move |this, cx| {
            if typed {
                cx.background_executor().timer(FIND_DELAY).await;
            }
            let found = cx
                .background_executor()
                .spawn(async move {
                    find_lines(&document, query.as_bytes(), || {
                        latest.load(Ordering::Relaxed) != generation
                    })
                })
                .await;
            let Some(found) = found else {
                return;
            };
            this.update(cx, |this, cx| {
                // The first match at or after the line at the top of the view.
                let top_line = this
                    .rows
                    .get(this.list.logical_scroll_top().item_ix)
                    .map_or(0, |row| match row {
                        Row::Line(line) => *line,
                        Row::Section(section) | Row::Empty(section) => {
                            this.parsed.outline.section(*section).start
                        }
                    });
                let matches = &found.matches;
                let first = matches.partition_point(|(line, _)| *line < top_line);
                this.current_match = if first < matches.len() {
                    Some(first)
                } else {
                    (!matches.is_empty()).then_some(0)
                };
                this.found = found;
                this.find_task = None;
                this.reveal_current_match(cx);
                cx.notify();
            })
            .ok();
        }));
    }

    fn step_match(&mut self, forward: bool, cx: &mut Context<'_, Self>) {
        let count = self.found.matches.len();
        if count == 0 {
            return;
        }
        self.current_match = Some(match self.current_match {
            Some(current) if forward => (current + 1) % count,
            Some(current) => (current + count - 1) % count,
            None if forward => 0,
            None => count - 1,
        });
        self.reveal_current_match(cx);
        cx.notify();
    }

    fn reveal_current_match(&mut self, cx: &mut Context<'_, Self>) {
        let Some((line, range)) = self
            .current_match
            .and_then(|index| self.found.matches.get(index))
            .cloned()
        else {
            return;
        };
        self.reveal_line(line, cx);
        if let Some(frame) = &self.frame {
            let text = self.parsed.document.text(line);
            let start = text
                .get(..range.start)
                .map_or(0, |part| part.chars().count());
            let end = text.get(..range.end).map_or(0, |part| part.chars().count());
            let left = columns_width(frame.style.advance, start);
            let right = columns_width(frame.style.advance, end);
            if left < self.scroll_x || right > self.scroll_x + frame.code_width {
                self.scroll_x = (left - frame.code_width / 3.).max(Pixels::ZERO);
                self.clamp_scroll_x();
            }
        }
    }

    fn on_find_event(
        &mut self,
        find: &Entity<TextInput>,
        event: &TextInputEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        match event {
            TextInputEvent::Changed => {
                self.query = SharedString::from(find.read(cx).text().to_owned());
                self.run_find(true, cx);
            }
            TextInputEvent::Cancelled => self.close_find(window, cx),
            // Enter steps through matches through its `LogView` binding: the field passes
            // the key on after confirming, and a key nothing takes would be typed.
            TextInputEvent::Confirmed | TextInputEvent::Focused | TextInputEvent::Blurred => {}
        }
    }

    /// Closes the find field, clears the matches and returns focus to the log.
    fn close_find(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.find_open = false;
        self.find.update(cx, |find, cx| find.set_text("", cx));
        self.set_query("", cx);
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn clamp_scroll_x(&mut self) {
        let Some(frame) = &self.frame else {
            return;
        };
        let content =
            columns_width(frame.style.advance, self.parsed.widest) + metrics::DIFF_CODE_PADDING;
        let max = (content - frame.code_width).max(Pixels::ZERO);
        self.scroll_x = self.scroll_x.clamp(Pixels::ZERO, max);
    }

    fn scroll(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<'_, Self>) {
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

    fn render_row(
        &mut self,
        index: usize,
        _: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        self.drawn = if self.drawn.is_empty() {
            index..index + 1
        } else {
            self.drawn.start.min(index)..self.drawn.end.max(index + 1)
        };
        match self.rows.get(index).copied() {
            Some(Row::Section(section)) => self.render_section(section, cx),
            Some(Row::Empty(section)) => self.render_empty(section, cx),
            Some(Row::Line(line)) => self.render_line(line, cx),
            None => div().into_any_element(),
        }
    }

    fn render_section(&self, index: usize, cx: &mut Context<'_, Self>) -> AnyElement {
        let Some(section) = self.sections.get(index) else {
            return div().into_any_element();
        };
        let theme = cx.theme();
        let colors = theme.colors;
        let expanded = self.is_expanded(index);
        let status: AnyElement = if section.spinning {
            Spinner::new(("log-step-spinner", index))
                .size(metrics::ICON_MD)
                .color(section.tone.color(&colors))
                .immediate()
                .into_any_element()
        } else {
            Icon::new(section.icon)
                .color(section.tone.color(&colors))
                .into_any_element()
        };
        div()
            .id(("log-step", index))
            .debug_selector(move || format!("log-step-{index}"))
            .flex()
            .items_center()
            .gap_2()
            .w_full()
            .h(metrics::LOG_STEP_ROW_HEIGHT)
            .px(metrics::DIFF_HUNK_INSET)
            .border_t(metrics::HAIRLINE)
            .border_color(colors.border_subtle)
            .cursor_pointer()
            .hover(|row| row.bg(colors.hover_panel))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.toggle_section(index, cx);
            }))
            .child(
                Icon::new(if expanded {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                })
                .size(metrics::ICON_SM)
                .color(colors.text_tertiary),
            )
            .child(status)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .type_style(theme.typography.md())
                    .text_color(colors.text_primary)
                    .child(section.title.clone()),
            )
            .child(
                div()
                    .flex_none()
                    .type_style(theme.typography.sm())
                    .font_features(Typography::tabular_features())
                    .text_color(colors.text_secondary)
                    .child(section.trailing.clone()),
            )
            .into_any_element()
    }

    fn render_empty(&self, index: usize, cx: &mut Context<'_, Self>) -> AnyElement {
        let theme = cx.theme();
        let text = self
            .sections
            .get(index)
            .map_or_default(|section| section.empty_text.clone());
        div()
            .flex()
            .items_center()
            .w_full()
            .h(theme.typography.code_md().line_height)
            .pl(metrics::DIFF_HUNK_INSET + metrics::ICON_SM + metrics::LOG_FOLD_COLUMN)
            .type_style(theme.typography.sm())
            .text_color(theme.colors.text_tertiary)
            .child(text)
            .into_any_element()
    }

    fn render_line(&self, line: usize, cx: &mut Context<'_, Self>) -> AnyElement {
        let Some(frame) = &self.frame else {
            return div().into_any_element();
        };
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = &theme.typography;
        let document = &self.parsed.document;
        let kind = document.kind(line);
        let text = document.text(line);
        let whole_line;
        let syntax: &[Span] = match (document.spans(line), line_class(kind)) {
            (spans, _) if !spans.is_empty() => spans,
            (_, Some(class)) if !text.is_empty() => {
                whole_line = [Span {
                    range: 0..text.len(),
                    class,
                }];
                &whole_line
            }
            _ => &[],
        };
        let first = self
            .found
            .matches
            .partition_point(|(found, _)| *found < line);
        let finds: Vec<(Range<usize>, bool)> = self
            .found
            .matches
            .get(first..)
            .unwrap_or_default()
            .iter()
            .take_while(|(found, _)| *found == line)
            .enumerate()
            .map(|(offset, (_, range))| (range.clone(), self.current_match == Some(first + offset)))
            .collect();
        let ranges = LineRanges {
            syntax,
            words: &[],
            finds: &finds,
            selection: None,
        };
        let outline = &self.parsed.outline;
        let number = outline.section_of(line).map_or(line + 1, |section| {
            line - outline.section(section).start + 1
        });
        let tint = match kind {
            LineKind::Error => Some((colors.danger_subtle, colors.danger)),
            LineKind::Warning => Some((colors.warning_subtle, colors.warning)),
            _ => None,
        };
        let foldable = kind == LineKind::GroupStart && outline.is_foldable(line);
        let open = self.open_groups.contains(&line);
        let marked = self.marked == Some(line);
        let time = self
            .show_timestamps
            .then(|| document.time(line).map_or_default(LineTime::clock));
        div()
            .id(("log-line", line))
            .relative()
            .flex()
            .w_full()
            .h(frame.style.line_height)
            .when_some(tint, |row, (background, _)| row.bg(background))
            .child(
                div()
                    .id(("log-line-number", line))
                    .debug_selector(move || format!("log-line-number-{line}"))
                    .flex()
                    .flex_none()
                    .justify_end()
                    .w(frame.number_width)
                    .h_full()
                    .pr(metrics::DIFF_LINE_NUMBER_PADDING)
                    .font_family(typography.code_family.clone())
                    .type_style(typography.code_line_number())
                    .text_color(if marked {
                        colors.text_primary
                    } else {
                        colors.text_tertiary
                    })
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.mark(line, cx)))
                    .child(SharedString::from(number.to_string())),
            )
            .when_some(time, |row, time| {
                row.child(
                    div()
                        .flex_none()
                        .w(frame.time_width)
                        .h_full()
                        .font_family(typography.code_family.clone())
                        .type_style(typography.code_line_number())
                        .text_color(colors.text_tertiary)
                        .child(time),
                )
            })
            .child(
                div()
                    .id(("log-fold", line))
                    .debug_selector(move || format!("log-fold-{line}"))
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .w(metrics::LOG_FOLD_COLUMN)
                    .h_full()
                    .when(foldable, |column| {
                        column
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.toggle_group(line, cx);
                            }))
                            .child(
                                Icon::new(if open {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                })
                                .size(metrics::ICON_XS)
                                .color(colors.text_tertiary),
                            )
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_hidden()
                    .pl(metrics::DIFF_EXPAND_INSET)
                    .pr(metrics::DIFF_CODE_PADDING)
                    .font_family(typography.code_family.clone())
                    .type_style(typography.code_md())
                    .text_color(colors.syn_text)
                    .child(div().relative().left(-self.scroll_x).child(code_line(
                        text.as_bytes(),
                        ranges,
                        None,
                        &frame.style,
                    ))),
            )
            .when_some(tint, |row, (_, marker)| {
                row.child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left_0()
                        .w(metrics::DIFF_CURSOR_BAR)
                        .bg(marker),
                )
            })
            .when(marked, |row| {
                row.child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left_0()
                        .w(metrics::DIFF_CURSOR_BAR)
                        .bg(colors.accent_solid),
                )
                .child(self.render_line_actions(line, cx))
            })
            .into_any_element()
    }

    /// The marked line's copy buttons at its right end.
    fn render_line_actions(&self, line: usize, cx: &mut Context<'_, Self>) -> AnyElement {
        let has_link = self.line_link(line).is_some();
        div()
            .absolute()
            .top_0()
            .bottom_0()
            .right(metrics::DIFF_CODE_PADDING)
            .flex()
            .items_center()
            .gap_1()
            .child(
                IconButton::new("log-copy-line", IconName::Copy)
                    .size(IconButtonSize::Sm)
                    .surface(Surface::Panel)
                    .tooltip("Copy line", Some("Ctrl+C".into()))
                    .on_click(cx.listener(|this, _, _, cx| this.copy_marked(cx))),
            )
            .when(has_link, |actions| {
                actions.child(
                    IconButton::new("log-copy-link", IconName::Link)
                        .size(IconButtonSize::Sm)
                        .surface(Surface::Panel)
                        .tooltip("Copy link to line", None)
                        .on_click(cx.listener(|this, _, _, cx| this.copy_marked_link(cx))),
                )
            })
            .into_any_element()
    }

    fn render_toolbar(&self, cx: &mut Context<'_, Self>) -> AnyElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let errors = self.parsed.errors.len();
        let warnings = self.parsed.warnings.len();
        let status = match self.find_status() {
            // Still looking: say nothing rather than "No matches".
            Some(_) if self.find_task.is_some() => SharedString::default(),
            Some((_, 0)) => SharedString::from("No matches"),
            Some((current, total)) if self.found.capped => {
                format!("{current} of {}+", crate::numbers::grouped(total as u64)).into()
            }
            Some((current, total)) => {
                format!("{current} of {}", crate::numbers::grouped(total as u64)).into()
            }
            None => SharedString::default(),
        };
        let problem =
            |id: &'static str, icon: IconName, count: usize, word: &str, tone: StateTone| {
                let label = format!("{count} {word}{}", if count == 1 { "" } else { "s" });
                div()
                    .id(id)
                    .flex()
                    .items_center()
                    .gap_1()
                    .h(metrics::CONTROL_HEIGHT_SM)
                    .px_2()
                    .rounded(metrics::RADIUS_MD)
                    .cursor_pointer()
                    .hover(|chip| chip.bg(colors.hover_panel))
                    .type_style(theme.typography.sm())
                    .text_color(colors.text_secondary)
                    .child(
                        Icon::new(icon)
                            .size(metrics::ICON_SM)
                            .color(tone.color(&colors)),
                    )
                    .child(label)
            };
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .h(cx.theme().panel_header_height())
            .px(metrics::DIFF_HUNK_INSET)
            .border_b(metrics::HAIRLINE)
            .border_color(colors.border_subtle)
            .when(self.find_open, |bar| {
                bar.child(div().w_64().child(self.find.clone())).child(
                    div()
                        .type_style(theme.typography.sm())
                        .font_features(Typography::tabular_features())
                        .text_color(colors.text_secondary)
                        .child(status),
                )
            })
            .when(!self.find_open, |bar| {
                bar.child(
                    IconButton::new("log-find", IconName::Search)
                        .size(IconButtonSize::Sm)
                        .surface(Surface::Panel)
                        .tooltip("Find in log", Some("Ctrl+F".into()))
                        .on_click(cx.listener(|this, _, window, cx| this.open_find(window, cx))),
                )
            })
            .child(div().flex_1())
            .when(errors > 0, |bar| {
                bar.child(
                    problem(
                        "log-errors",
                        IconName::CircleX,
                        errors,
                        "error",
                        StateTone::Danger,
                    )
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.next_problem(LineKind::Error, cx);
                    })),
                )
            })
            .when(warnings > 0, |bar| {
                bar.child(
                    problem(
                        "log-warnings",
                        IconName::TriangleAlert,
                        warnings,
                        "warning",
                        StateTone::Warning,
                    )
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.next_problem(LineKind::Warning, cx);
                    })),
                )
            })
            .when(self.find_open, |bar| {
                bar.child(
                    IconButton::new("log-find-previous", IconName::ArrowUp)
                        .size(IconButtonSize::Sm)
                        .surface(Surface::Panel)
                        .tooltip("Previous match", Some("Shift+F3".into()))
                        .on_click(cx.listener(|this, _, _, cx| this.find_previous(cx))),
                )
                .child(
                    IconButton::new("log-find-next", IconName::ArrowDown)
                        .size(IconButtonSize::Sm)
                        .surface(Surface::Panel)
                        .tooltip("Next match", Some("F3".into()))
                        .on_click(cx.listener(|this, _, _, cx| this.find_next(cx))),
                )
                .child(
                    IconButton::new("log-find-close", IconName::X)
                        .size(IconButtonSize::Sm)
                        .surface(Surface::Panel)
                        .tooltip("Close", Some("Esc".into()))
                        .on_click(cx.listener(|this, _, window, cx| this.close_find(window, cx))),
                )
            })
            .child(
                IconButton::new("log-timestamps", IconName::Clock)
                    .size(IconButtonSize::Sm)
                    .surface(Surface::Panel)
                    .toggled(self.show_timestamps)
                    .tooltip(
                        if self.show_timestamps {
                            "Hide timestamps"
                        } else {
                            "Show timestamps (UTC)"
                        },
                        None,
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_timestamps(cx))),
            )
            .into_any_element()
    }
}

/// The class a whole line of `kind` is drawn in when its text has no colours of its own.
fn line_class(kind: LineKind) -> Option<Highlight> {
    match kind {
        LineKind::GroupStart => Some(Highlight::Heading),
        LineKind::Command => Some(Highlight::Function),
        LineKind::Debug => Some(Highlight::Comment),
        LineKind::Output
        | LineKind::GroupEnd
        | LineKind::Error
        | LineKind::Warning
        | LineKind::Notice => None,
    }
}

impl Render for LogView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let (advance, digit) = code_advances(window, &typography, false);
        let outline = &self.parsed.outline;
        let longest_section = (0..outline.section_count())
            .map(|section| outline.section(section).len())
            .max()
            .unwrap_or(0);
        let number_width =
            number_column_width(digit, u32::try_from(longest_section).unwrap_or(u32::MAX));
        // `HH:MM:SS.mmm` and a gap.
        let time_width = if self.show_timestamps {
            columns_width(digit, 13)
        } else {
            Pixels::ZERO
        };
        let mut viewport = self.list.viewport_bounds().size.width;
        if viewport <= Pixels::ZERO {
            viewport = window.viewport_size().width;
        }
        self.frame = Some(Frame {
            style: CodeStyle::new(&typography, &colors, advance, 8, false, false),
            number_width,
            time_width,
            code_width: (viewport - number_width - time_width - metrics::LOG_FOLD_COLUMN)
                .max(Pixels::ZERO),
        });
        self.clamp_scroll_x();
        self.hints
            .sync(&self.list, typography.code_md().line_height);
        self.drawn = 0..0;
        let waiting = self.loading && self.rows.is_empty();
        div()
            .id("log-view")
            .key_context("LogView")
            .track_focus(&self.focus_handle)
            .flex()
            .flex_col()
            .size_full()
            .overflow_hidden()
            .bg(colors.bg_inset)
            .on_action(cx.listener(|this, _: &Find, window, cx| this.open_find(window, cx)))
            .on_action(cx.listener(|this, _: &NextError, _, cx| this.next_error(cx)))
            .on_action(cx.listener(|this, _: &NextMatch, _, cx| this.find_next(cx)))
            .on_action(cx.listener(|this, _: &PreviousMatch, _, cx| this.find_previous(cx)))
            .on_action(cx.listener(|this, _: &Copy, _, cx| this.copy_marked(cx)))
            .child(self.render_toolbar(cx))
            .child(
                div()
                    .id("log-body")
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .on_scroll(cx.listener(Self::scroll))
                    .on_mouse_down(MouseButton::Left, |_, _, _| {})
                    .when(waiting, |body| {
                        body.flex()
                            .items_center()
                            .justify_center()
                            .child(Spinner::new("log-loading"))
                    })
                    .when(!waiting, |body| {
                        body.child(
                            list(
                                self.list.clone(),
                                cx.processor(|this, index: usize, window, cx| {
                                    this.render_row(index, window, cx)
                                }),
                            )
                            .size_full(),
                        )
                        .child(self.hints.watcher(&self.list, cx.entity_id()))
                        .child(ScrollbarOverlay::for_list(
                            "log-scrollbar",
                            self.list.clone(),
                        ))
                    }),
            )
    }
}
