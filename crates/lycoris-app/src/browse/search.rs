//! [`CodeSearch`]: the Code screen's search of a commit's text.
//!
//! A field, two switches ("Regex", "Match case") and the matching lines grouped under their
//! files, in git's order. The search is `git grep` at the shown commit
//! (`Repository::grep`), so it searches what is committed there, not the working tree, and
//! needs no index of its own.
//!
//! # Speed
//!
//! - Results **stream**: git's lines reach the list as git prints them, one batch per
//!   frame (`file_history::stream`), so the first matches are on screen while git is still
//!   reading the rest of the repository.
//! - A **new query stops the old search at once**: the running search is dropped the
//!   moment the text or a switch changes (dropping it interrupts git), and the new one
//!   starts after [`DEBOUNCE`] without further typing.
//! - At most [`RESULT_LIMIT`] lines are taken: git is stopped there and the list says so.
//!   "Show more" runs the search again with room for as many more.
//! - The list is virtual: rows are built for what is drawn.
//!
//! Enter (or a click) on a line opens its file at that line ([`SearchEvent::Open`]); Up and
//! Down move through the lines while the field keeps the keyboard.

use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

use bstr::{BString, ByteSlice as _};
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable,
    HighlightStyle, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    ScrollStrategy, SharedString, StatefulInteractiveElement as _, Styled as _, StyledText,
    Subscription, Task, UniformListScrollHandle, Window, div, prelude::FluentBuilder as _,
    uniform_list,
};
use lycoris_git::{GitError, GrepMatch, GrepOutcome, GrepQuery, Oid, Repository};
use lycoris_theme::{ActiveTheme as _, Typography, metrics};
use lycoris_ui::{
    Button, ButtonSize, CheckState, Checkbox, ScrollbarOverlay, StyledExt as _, TextInput,
    TextInputEvent, count,
};

use super::actions::{NextResult, PreviousResult, ToggleCase, ToggleRegex};
use crate::file_history::stream::{self, StreamTask};

/// The search panel's key context.
const CONTEXT: &str = "CodeSearch";

/// How long the text rests before a search starts.
pub const DEBOUNCE: Duration = Duration::from_millis(150);

/// How many matching lines one search takes before git is stopped.
pub const RESULT_LIMIT: usize = 10_000;

/// Where a search stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SearchState {
    /// Nothing was searched for.
    Idle,
    /// git is searching; results may already be listed.
    Searching,
    /// git searched everything.
    Done,
    /// The limit was reached: there may be more matches.
    Capped,
    /// git rejected the pattern, in git's words.
    InvalidPattern(SharedString),
    /// The search failed.
    Failed(SharedString),
}

/// What the panel tells the screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SearchEvent {
    /// Open this file at this 1-based line.
    Open {
        /// The file, relative to the repository's root.
        path: BString,
        /// The line of the match.
        line: u32,
    },
    /// Esc: the panel closes.
    Closed,
}

/// One row of the list.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Row {
    /// A file's heading: the index of its first match and how many lines matched so far.
    File { first: usize, matches: usize },
    /// A matching line: its index in the results.
    Match(usize),
}

/// The search panel (module docs).
pub struct CodeSearch {
    field: Entity<TextInput>,
    regex: bool,
    case_sensitive: bool,
    /// What is searched: the repository and the commit.
    target: Option<(Arc<Repository>, Oid)>,
    /// The query the results belong to.
    searched: Option<GrepQuery>,
    results: Vec<GrepMatch>,
    rows: Vec<Row>,
    /// The row of the file heading the last result sits under.
    last_file: Option<usize>,
    files: usize,
    state: SearchState,
    /// How many lines the running (or last) search may take.
    limit: usize,
    /// The selected match row.
    selected: Option<usize>,
    debounce: Option<Task<()>>,
    search: Option<StreamTask>,
    /// How many searches were started since the panel was built (the debounce guard).
    started: usize,
    /// How many batches of results were applied (the streaming guard).
    batches: usize,
    scroll: UniformListScrollHandle,
    _events: Subscription,
}

impl std::fmt::Debug for CodeSearch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CodeSearch")
            .field("searched", &self.searched)
            .field("results", &self.results.len())
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}

impl EventEmitter<SearchEvent> for CodeSearch {}

impl CodeSearch {
    /// A panel that searches nothing yet.
    pub fn new(window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let field = cx.new(|cx| {
            TextInput::new(window, cx)
                .placeholder("Search the files of this commit")
                .search()
        });
        let events =
            cx.subscribe_in(
                &field,
                window,
                |this: &mut Self, _, event, window, cx| match event {
                    TextInputEvent::Changed => this.query_changed(window, cx),
                    TextInputEvent::Confirmed => this.confirm(window, cx),
                    TextInputEvent::Cancelled => cx.emit(SearchEvent::Closed),
                    TextInputEvent::Focused | TextInputEvent::Blurred => {}
                },
            );
        CodeSearch {
            field,
            regex: false,
            case_sensitive: false,
            target: None,
            searched: None,
            results: Vec::new(),
            rows: Vec::new(),
            last_file: None,
            files: 0,
            state: SearchState::Idle,
            limit: RESULT_LIMIT,
            selected: None,
            debounce: None,
            search: None,
            started: 0,
            batches: 0,
            scroll: UniformListScrollHandle::new(),
            _events: events,
        }
    }

    /// The field the query is typed in.
    pub fn field(&self) -> &Entity<TextInput> {
        &self.field
    }

    /// Where the search stands.
    pub fn state(&self) -> &SearchState {
        &self.state
    }

    /// The matching lines so far, in git's order.
    pub fn results(&self) -> &[GrepMatch] {
        &self.results
    }

    /// How many files the results are in.
    pub fn file_count(&self) -> usize {
        self.files
    }

    /// Whether the pattern is a regular expression.
    pub fn is_regex(&self) -> bool {
        self.regex
    }

    /// Whether letter case matters.
    pub fn is_case_sensitive(&self) -> bool {
        self.case_sensitive
    }

    /// The selected result, as an index into [`CodeSearch::results`].
    pub fn selected_result(&self) -> Option<usize> {
        match self.rows.get(self.selected?)? {
            Row::Match(index) => Some(*index),
            Row::File { .. } => None,
        }
    }

    /// How many searches were started since the panel was built: one per rested query,
    /// not one per keystroke.
    pub fn searches_started(&self) -> usize {
        self.started
    }

    /// How many batches of results were applied: more than one means results reached the
    /// list before the search ended.
    pub fn batches_applied(&self) -> usize {
        self.batches
    }

    /// Whether a search is running.
    pub fn is_searching(&self) -> bool {
        self.search.is_some()
    }

    /// How many lines the running (or last) search may take.
    pub fn limit(&self) -> usize {
        self.limit
    }

    /// Searches `commit` of `repository` from now on. Another commit runs the current
    /// query again there.
    pub(crate) fn set_target(
        &mut self,
        target: Option<(Arc<Repository>, Oid)>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let same = match (&self.target, &target) {
            (Some((shown, at)), Some((repository, commit))) => {
                at == commit && shown.work_dir() == repository.work_dir()
            }
            (None, None) => true,
            _ => false,
        };
        if same {
            return;
        }
        self.target = target;
        self.limit = RESULT_LIMIT;
        self.start(window, cx);
    }

    /// Puts `text` in the field and searches for it at once: text that arrives whole has
    /// already rested, so it skips the wait typing gets.
    pub(crate) fn search_for(
        &mut self,
        text: &str,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.field.update(cx, |field, cx| field.set_text(text, cx));
        self.limit = RESULT_LIMIT;
        self.start(window, cx);
    }

    /// The query as the field and the switches have it.
    fn query(&self, cx: &App) -> GrepQuery {
        GrepQuery {
            pattern: self.field.read(cx).text().to_owned(),
            regex: self.regex,
            case_sensitive: self.case_sensitive,
        }
    }

    /// The text or a switch changed: the running search stops now, the next one starts
    /// once the query has rested.
    fn query_changed(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.search = None;
        self.limit = RESULT_LIMIT;
        let rest = cx.background_executor().timer(DEBOUNCE);
        self.debounce = Some(cx.spawn_in(window, async move |this, cx| {
            rest.await;
            this.update_in(cx, |this, window, cx| {
                this.debounce = None;
                this.start(window, cx);
            })
            .ok();
        }));
        cx.notify();
    }

    /// Starts the search for the current query, replacing the results.
    fn start(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.search = None;
        self.debounce = None;
        self.results.clear();
        self.rows.clear();
        self.last_file = None;
        self.files = 0;
        self.selected = None;
        let query = self.query(cx);
        let Some((repository, commit)) = self.target.clone().filter(|_| !query.pattern.is_empty())
        else {
            self.searched = None;
            self.state = SearchState::Idle;
            cx.notify();
            return;
        };
        self.searched = Some(query.clone());
        self.state = SearchState::Searching;
        self.started += 1;
        let limit = self.limit;
        self.search = Some(stream::spawn(
            window,
            cx,
            move |sink, interrupt| {
                repository.grep(commit, &query, limit, |found| sink.push(found), interrupt)
            },
            Self::append,
            Self::finished,
        ));
        cx.notify();
    }

    /// Takes one batch of matches: each goes under its file's heading.
    fn append(&mut self, batch: Vec<GrepMatch>, cx: &mut Context<'_, Self>) {
        self.batches += 1;
        for found in batch {
            let index = self.results.len();
            let same_file = self
                .results
                .last()
                .is_some_and(|last| last.path == found.path);
            if !same_file {
                self.last_file = Some(self.rows.len());
                self.rows.push(Row::File {
                    first: index,
                    matches: 0,
                });
                self.files += 1;
            }
            if let Some(Row::File { matches, .. }) =
                self.last_file.and_then(|row| self.rows.get_mut(row))
            {
                *matches += 1;
            }
            self.rows.push(Row::Match(index));
            self.results.push(found);
        }
        cx.notify();
    }

    fn finished(&mut self, outcome: Result<GrepOutcome, GitError>, cx: &mut Context<'_, Self>) {
        self.search = None;
        self.state = match outcome {
            Ok(GrepOutcome::Done) => SearchState::Done,
            Ok(GrepOutcome::Capped) => SearchState::Capped,
            Ok(GrepOutcome::InvalidPattern(reason)) => SearchState::InvalidPattern(reason.into()),
            // The search was replaced or closed: whoever did that set the state.
            Err(GitError::Cancelled { .. }) => return,
            Err(error) => SearchState::Failed(error.to_string().into()),
        };
        cx.notify();
    }

    /// "Show more": the same query again, with room for [`RESULT_LIMIT`] more lines.
    fn show_more(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.limit = self.limit.saturating_add(RESULT_LIMIT);
        self.start(window, cx);
    }

    fn toggle_regex(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.regex = !self.regex;
        self.query_changed(window, cx);
    }

    fn toggle_case(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.case_sensitive = !self.case_sensitive;
        self.query_changed(window, cx);
    }

    /// Moves the selection to the next (or previous) matching line, skipping headings.
    fn step(&mut self, forward: bool, cx: &mut Context<'_, Self>) {
        let is_match = |row: usize| matches!(self.rows.get(row), Some(Row::Match(_)));
        let next = match (self.selected, forward) {
            (None, _) => (0..self.rows.len()).find(|&row| is_match(row)),
            (Some(at), true) => (at + 1..self.rows.len()).find(|&row| is_match(row)),
            (Some(at), false) => (0..at).rev().find(|&row| is_match(row)),
        };
        if let Some(row) = next {
            self.selected = Some(row);
            self.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
            cx.notify();
        }
    }

    /// Enter: opens the selected result. The results still belong to the text before when the
    /// query has not rested yet; Enter then searches at once instead of opening one of them.
    fn confirm(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.debounce.is_some() {
            self.start(window, cx);
        } else {
            self.open_selected(cx);
        }
    }

    /// Opens the selected line's file there; with nothing selected, the first result.
    fn open_selected(&mut self, cx: &mut Context<'_, Self>) {
        let index = self.selected_result().unwrap_or(0);
        self.open(index, cx);
    }

    fn open(&mut self, index: usize, cx: &mut Context<'_, Self>) {
        if let Some(found) = self.results.get(index) {
            cx.emit(SearchEvent::Open {
                path: found.path.clone(),
                line: found.line,
            });
        }
    }

    /// The line under the field: what was found, or why nothing is listed.
    fn summary(&self, cx: &App) -> SharedString {
        let lines = count(u64::try_from(self.results.len()).unwrap_or(u64::MAX), cx);
        let files = count(u64::try_from(self.files).unwrap_or(u64::MAX), cx);
        let found = format!(
            "{lines} {} in {files} {}",
            if self.results.len() == 1 {
                "line"
            } else {
                "lines"
            },
            if self.files == 1 { "file" } else { "files" },
        );
        match &self.state {
            SearchState::Idle => "Searches the committed text of the shown revision".into(),
            SearchState::Searching if self.results.is_empty() => "Searching…".into(),
            SearchState::Searching => format!("{found}, searching…").into(),
            SearchState::Done if self.results.is_empty() => "No results".into(),
            SearchState::Done => found.into(),
            SearchState::Capped => format!("The first {found}").into(),
            SearchState::InvalidPattern(reason) => format!("Not a pattern: {reason}").into(),
            SearchState::Failed(reason) => format!("Couldn't search: {reason}").into(),
        }
    }

    /// The rows of `range`, drawn.
    fn rows(&self, range: Range<usize>, cx: &mut Context<'_, Self>) -> Vec<AnyElement> {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let code_features = Typography::code_features(super::code_ligatures(cx));
        let row_height = theme.list_row_height();
        let padding = theme.row_padding();
        // A fixed string's match is as long as the pattern; a regex's length is not known.
        let needle = self
            .searched
            .as_ref()
            .filter(|query| !query.regex)
            .map_or(0, |query| query.pattern.len());
        self.rows
            .get(range.clone())
            .unwrap_or_default()
            .iter()
            .zip(range)
            .map(|(row, position)| match row {
                Row::File { first, matches } => {
                    let path = self
                        .results
                        .get(*first)
                        .map_or_default(|found| found.path.to_str_lossy().into_owned());
                    div()
                        .debug_selector(move || format!("code-search-file-{position}"))
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap_2()
                        .h(row_height)
                        .px(padding)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .type_style(typography.md_medium())
                                .text_color(colors.text_primary)
                                .child(path),
                        )
                        .child(
                            div()
                                .flex_none()
                                .type_style(typography.sm())
                                .text_color(colors.text_tertiary)
                                .child(count(u64::try_from(*matches).unwrap_or(u64::MAX), cx)),
                        )
                        .into_any_element()
                }
                Row::Match(index) => {
                    let index = *index;
                    let selected = self.selected == Some(position);
                    let (line, text, highlight) = self.results.get(index).map_or_default(|found| {
                        let (text, highlight) = preview(found, needle);
                        (found.line, text, highlight)
                    });
                    let highlights = highlight.map(|range| {
                        (
                            range,
                            HighlightStyle {
                                background_color: Some(colors.find_match),
                                ..HighlightStyle::default()
                            },
                        )
                    });
                    div()
                        .id(("code-search-row", position))
                        .debug_selector(move || format!("code-search-row-{position}"))
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap_3()
                        .h(row_height)
                        .px(padding)
                        .rounded(metrics::RADIUS_MD)
                        .font_family(typography.code_family.clone())
                        .font_features(code_features.clone())
                        .type_style(typography.code_sm())
                        .when(selected, |row| row.bg(colors.accent_subtle))
                        .when(!selected, |row| {
                            row.hover(move |style| style.bg(colors.hover_panel))
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.selected = Some(position);
                            this.open(index, cx);
                        }))
                        .child(
                            div()
                                .flex_none()
                                .w(metrics::CODE_SEARCH_LINE_WIDTH)
                                .text_right()
                                .text_color(colors.text_tertiary)
                                .child(line.to_string()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color(colors.text_secondary)
                                .child(StyledText::new(text).with_highlights(highlights)),
                        )
                        .into_any_element()
                }
            })
            .collect()
    }
}

/// The text a result's row shows and where the match lies in it: the line without its
/// leading blanks, and (for a fixed-string search of `needle` bytes) the match's range.
fn preview(found: &GrepMatch, needle: usize) -> (SharedString, Option<Range<usize>>) {
    let full = found.text.as_bytes();
    let trimmed = full.trim_start();
    let indent = full.len() - trimmed.len();
    let text = trimmed.to_str_lossy().into_owned();
    // The column is 1-based, in bytes of the full line.
    let start = usize::try_from(found.column)
        .unwrap_or(usize::MAX)
        .checked_sub(1)
        .and_then(|start| start.checked_sub(indent));
    let highlight = start
        .filter(|_| needle > 0)
        .map(|start| start..start.saturating_add(needle))
        // Lossy text and a cut line can move offsets: only a range that still lies on
        // character boundaries is marked.
        .filter(|range| {
            trimmed.to_str().is_ok()
                && text.is_char_boundary(range.start)
                && range.end <= text.len()
                && text.is_char_boundary(range.end)
        });
    (text.into(), highlight)
}

impl Focusable for CodeSearch {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.field.focus_handle(cx)
    }
}

impl Render for CodeSearch {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let regex = cx.listener(|this, _: &CheckState, window, cx| this.toggle_regex(window, cx));
        let case = cx.listener(|this, _: &CheckState, window, cx| this.toggle_case(window, cx));
        let capped = self.state == SearchState::Capped;
        let problem = matches!(
            self.state,
            SearchState::InvalidPattern(_) | SearchState::Failed(_)
        );
        div()
            .id("code-search")
            .key_context(CONTEXT)
            .size_full()
            .flex()
            .flex_col()
            .on_action(cx.listener(|this, _: &NextResult, _, cx| this.step(true, cx)))
            .on_action(cx.listener(|this, _: &PreviousResult, _, cx| this.step(false, cx)))
            .on_action(cx.listener(|this, _: &ToggleRegex, window, cx| {
                this.toggle_regex(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleCase, window, cx| {
                this.toggle_case(window, cx);
            }))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_3()
                    .p_3()
                    .child(div().flex_1().min_w_0().child(self.field.clone()))
                    .child(
                        Checkbox::new("code-search-regex", CheckState::from(self.regex))
                            .label("Regex")
                            .small()
                            .on_change(move |state, window, cx| regex(&state, window, cx)),
                    )
                    .child(
                        Checkbox::new("code-search-case", CheckState::from(self.case_sensitive))
                            .label("Match case")
                            .small()
                            .on_change(move |state, window, cx| case(&state, window, cx)),
                    ),
            )
            .child(
                div()
                    .debug_selector(|| "code-search-summary".into())
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_3()
                    .px_3()
                    .pb_2()
                    .border_b(metrics::HAIRLINE)
                    .border_color(colors.border_subtle)
                    .type_style(typography.sm())
                    .text_color(if problem {
                        colors.danger
                    } else {
                        colors.text_tertiary
                    })
                    .child(div().flex_1().min_w_0().truncate().child(self.summary(cx)))
                    .when(capped, |line| {
                        line.child(
                            Button::new("code-search-more", "Show more")
                                .ghost()
                                .size(ButtonSize::Sm)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.show_more(window, cx);
                                })),
                        )
                    }),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        uniform_list(
                            "code-search-rows",
                            self.rows.len(),
                            cx.processor(|this, range: Range<usize>, _, cx| this.rows(range, cx)),
                        )
                        .track_scroll(&self.scroll)
                        .size_full()
                        .p_2(),
                    )
                    .child(ScrollbarOverlay::new(
                        "code-search-scrollbar",
                        self.scroll.0.borrow().base_handle.clone(),
                    )),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(text: &str, column: u32) -> GrepMatch {
        GrepMatch {
            path: "a.rs".into(),
            line: 1,
            column,
            text: text.into(),
            truncated: false,
        }
    }

    #[test]
    fn the_preview_drops_the_indent_and_marks_the_fixed_string() {
        // "needle" starts at byte 9 of the full line (1-based).
        let (text, highlight) = preview(&found("    let needle = 1;", 9), 6);
        assert_eq!(text.as_ref(), "let needle = 1;");
        assert_eq!(highlight, Some(4..10));
        assert_eq!(&text[4..10], "needle");
    }

    #[test]
    fn a_regex_or_a_range_off_the_text_is_not_marked() {
        assert_eq!(
            preview(&found("  abc", 3), 0).1,
            None,
            "a regex has no length"
        );
        assert_eq!(preview(&found("  abc", 5), 6).1, None, "the line was cut");
        // A range that would split a character is left out.
        assert_eq!(preview(&found("é", 2), 1).1, None);
    }
}
