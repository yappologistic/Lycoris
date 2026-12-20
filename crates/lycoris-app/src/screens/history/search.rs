//! History search: what the commit list's search field has found.
//!
//! The field takes the engine's query language (`lycoris_git::CommitQuery`: words, quoted
//! phrases, `author:`, `committer:`, `sha:`, `before:`, `after:`, `path:`, `content:`, `-` to
//! exclude, `or`). The matches come from two places:
//!
//! 1. **Memory, at once.** Every typed character judges the rows the list has already loaded
//!    (`CommitQuery::decide`, off the UI thread) and shows those the query surely matches: a
//!    word in the subject, an author, a commit id. Rows the loaded part cannot decide (a word
//!    that may be in the message's body, a date, a file) wait for the engine.
//! 2. **The engine, streamed.** [`DEBOUNCE`] after the last keystroke the search runs over
//!    the whole history of the list's scope (`RepositoryModel::search_history`) and its
//!    matches arrive in batches while it runs. A newer keystroke replaces the search, which
//!    interrupts the one before it.
//!
//! The list shows the engine's matches so far, then the rows memory matched that the engine
//! has not reached yet. Both come in History's order and the engine only adds matches memory
//! could not decide, so rows are added, never taken away, while a search runs.
//!
//! A match beyond the loaded pages is a row without a graph cell; whether it is on the
//! current branch is known only when the list shows the current branch (every commit of it
//! is), so the commands that rewrite the branch are offered for it there and not in the
//! wider scopes.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    App, InteractiveElement as _, IntoElement, ParentElement as _, SharedString, Styled as _, Task,
    actions, div,
};
use lycoris_git::{CommitQuery, CommitSummary, LogPage, Oid, Verdict};
use lycoris_state::{SearchEnded, SearchUpdate};
use lycoris_theme::{ActiveTheme as _, Typography};
use lycoris_ui::{PopoverPadding, PopoverSurface, StyledExt as _};

use super::lanes::GraphRow;
use super::log::{HistoryLog, Row};

actions!(
    history,
    [
        /// Moves the keyboard to History's search field.
        SearchCommits,
    ]
);

/// How long the field rests before the engine searches the whole history. Memory answers
/// every keystroke at once.
pub const DEBOUNCE: Duration = Duration::from_millis(150);

/// Where the engine's search stands.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) enum Engine {
    /// Not started: the field is resting, or the query cannot be searched.
    #[default]
    Waiting,
    /// Running.
    Searching,
    /// The whole history was searched.
    Done,
    /// Cancelled from the task centre.
    Cancelled,
    /// A `path:` or `content:` search met history this clone has not downloaded.
    MissingObjects,
    /// It failed.
    Failed(SharedString),
}

/// One page of loaded rows as memory judges it: its first row and its commits.
pub(super) type LoadedPage = (usize, Arc<LogPage>);

/// The search of one commit list.
#[derive(Debug, Default)]
pub(super) struct Search {
    /// The field's text, trimmed.
    text: String,
    /// The parsed query while there is something to search for.
    query: Option<Arc<CommitQuery>>,
    /// Why the text cannot be searched.
    error: Option<SharedString>,
    /// Bumped whenever the results start over, so answers to an older question are dropped.
    generation: u64,
    /// The loaded rows memory matched, ascending.
    remembered: Vec<usize>,
    /// Loaded rows below this have been judged.
    judged: usize,
    /// The engine's matches so far, in History's order.
    found: Vec<Row>,
    /// Where each of the engine's matches is in `found`.
    places: HashMap<Oid, usize>,
    /// How many commits the engine has judged.
    scanned: usize,
    /// How many commits the history has, once the engine knows.
    total: Option<usize>,
    engine: Engine,
    /// Judges the rows loaded since the last run.
    pub(super) memory_task: Option<Task<()>>,
    /// The debounce and the engine's search; replacing it interrupts the search.
    pub(super) engine_task: Option<Task<()>>,
    /// The selection before the search began (anchor, cursor), restored when it is cleared.
    pub(super) before: Option<(Oid, Oid)>,
}

impl Search {
    /// Whether the list shows a search's matches instead of the history.
    pub(super) fn active(&self) -> bool {
        self.query.is_some() || self.error.is_some()
    }

    /// The query to search for, when the text is one.
    pub(super) fn query(&self) -> Option<&Arc<CommitQuery>> {
        self.query.as_ref()
    }

    /// The current question's number.
    pub(super) fn generation(&self) -> u64 {
        self.generation
    }

    /// Takes the field's text. Returns whether the question changed; the results then start
    /// over.
    pub(super) fn set_text(&mut self, text: &str) -> bool {
        let text = text.trim();
        if self.text == text {
            return false;
        }
        text.clone_into(&mut self.text);
        match CommitQuery::parse(text) {
            Ok(query) if query.is_empty() => {
                self.query = None;
                self.error = None;
            }
            Ok(query) => {
                self.query = Some(Arc::new(query));
                self.error = None;
            }
            Err(error) => {
                self.query = None;
                self.error = Some(error.message().to_owned().into());
            }
        }
        self.start_over();
        true
    }

    /// Forgets the results (the rows changed under them); the question stays.
    pub(super) fn start_over(&mut self) {
        self.generation += 1;
        self.remembered.clear();
        self.judged = 0;
        self.found.clear();
        self.places.clear();
        self.scanned = 0;
        self.total = None;
        self.engine = Engine::Waiting;
        self.memory_task = None;
        self.engine_task = None;
    }

    /// The first loaded row memory has not judged yet.
    pub(super) fn judged(&self) -> usize {
        self.judged
    }

    /// Adds what memory matched among the loaded rows below `to`.
    pub(super) fn remember(&mut self, rows: Vec<usize>, to: usize) {
        self.remembered.extend(rows);
        self.judged = to;
    }

    /// Notes that the engine's search started.
    pub(super) fn searching(&mut self) {
        self.engine = Engine::Searching;
    }

    /// Notes that the engine's search could not start.
    pub(super) fn failed(&mut self, message: SharedString) {
        self.engine = Engine::Failed(message);
    }

    /// Adds what the engine found. A match the list has loaded keeps its row (its marks);
    /// any other is on the current branch when `on_head` says the whole scope is.
    pub(super) fn found(&mut self, update: SearchUpdate, log: &HistoryLog, on_head: bool) {
        self.found.reserve(update.matches.len());
        for commit in update.matches {
            if self.places.contains_key(&commit.oid) {
                continue;
            }
            self.places.insert(commit.oid, self.found.len());
            let row = match log.position(commit.oid).and_then(|row| log.row(row)) {
                Some(row) => row.clone(),
                None => unloaded_row(commit, on_head),
            };
            self.found.push(row);
        }
        self.scanned = self.scanned.max(update.scanned);
        self.total = update.total.or(self.total);
        if let Some(ended) = update.ended {
            self.engine = match ended {
                SearchEnded::Done => Engine::Done,
                SearchEnded::Cancelled => Engine::Cancelled,
                SearchEnded::MissingObjects => Engine::MissingObjects,
                SearchEnded::Failed(message) => Engine::Failed(message),
            };
            self.engine_task = None;
        }
    }

    /// Whether the search has an answer that will not grow: the engine ended, or the text
    /// cannot be searched.
    pub(super) fn settled(&self) -> bool {
        self.error.is_some() || !matches!(self.engine, Engine::Waiting | Engine::Searching)
    }

    /// Where the rows memory matched that the engine has not reached begin in `remembered`.
    /// The engine reads the history in the list's order, so its first `scanned` commits are
    /// the list's first rows. Once it ended, its answer is the whole answer.
    fn ahead(&self) -> usize {
        if matches!(self.engine, Engine::Done) {
            return self.remembered.len();
        }
        self.remembered.partition_point(|&row| row < self.scanned)
    }

    /// How many rows the search shows.
    pub(super) fn len(&self) -> usize {
        self.found.len() + self.remembered.len() - self.ahead()
    }

    /// The shown row at `index`.
    pub(super) fn row<'a>(&'a self, index: usize, log: &'a HistoryLog) -> Option<&'a Row> {
        if let Some(row) = self.found.get(index) {
            return Some(row);
        }
        let row = *self
            .remembered
            .get(self.ahead() + (index - self.found.len()))?;
        log.row(row)
    }

    /// The shown index of commit `oid`, if the search shows it.
    pub(super) fn position(&self, oid: Oid, log: &HistoryLog) -> Option<usize> {
        if let Some(place) = self.places.get(&oid) {
            return Some(*place);
        }
        let row = log.position(oid)?;
        let ahead = self.ahead();
        let place = self.remembered.get(ahead..)?.binary_search(&row).ok()?;
        Some(self.found.len() + place)
    }

    /// The line under the rows: how far the search is, then how many commits it found.
    /// `count` writes a number in the user's format.
    pub(super) fn footer(&self, count: impl Fn(usize) -> String) -> Option<String> {
        if !self.active() || self.error.is_some() {
            return None;
        }
        let found = self.len();
        let commits = |found: usize| match found {
            1 => "1 commit".to_owned(),
            found => format!("{} commits", count(found)),
        };
        Some(match &self.engine {
            Engine::Waiting | Engine::Searching => match self.total {
                Some(total) => format!("Searching… {} of {}", count(self.scanned), count(total)),
                None if self.scanned > 0 => format!("Searching… {}", count(self.scanned)),
                None => "Searching…".to_owned(),
            },
            Engine::Done => commits(found),
            Engine::Cancelled => format!("Search cancelled · {}", commits(found)),
            Engine::MissingObjects => {
                format!("{} · Not all history is downloaded", commits(found))
            }
            Engine::Failed(_) => format!("Search failed · {}", commits(found)),
        })
    }

    /// What to say instead of rows when the search shows none and will show none: a title
    /// and a line under it.
    pub(super) fn empty_state(&self) -> Option<(SharedString, SharedString)> {
        if !self.active() || self.len() > 0 {
            return None;
        }
        if let Some(error) = &self.error {
            return Some(("That search can't be run".into(), error.clone()));
        }
        match &self.engine {
            Engine::Waiting | Engine::Searching => None,
            Engine::Done => Some((
                "No matching commits".into(),
                "Try fewer words, or author:, sha: or path: to say where to look.".into(),
            )),
            Engine::Cancelled => Some((
                "Search cancelled".into(),
                "Change the search to run it again.".into(),
            )),
            Engine::MissingObjects => Some((
                "Not all history is downloaded".into(),
                "This clone leaves out file contents, so files can't be searched here.".into(),
            )),
            Engine::Failed(message) => Some(("The search failed".into(), message.clone())),
        }
    }
}

/// The row of a match the list has not loaded.
fn unloaded_row(commit: CommitSummary, on_head: bool) -> Row {
    Row {
        commit,
        graph: GraphRow {
            column: 0,
            lane: 0,
            edges: Box::default(),
            link: None,
        },
        on_head,
        unpushed: false,
    }
}

/// The rows of `pages` from row `from` on that `query` surely matches, judged from what a
/// row holds. Runs off the UI thread.
pub(super) fn remembered_rows(
    pages: &[LoadedPage],
    query: &CommitQuery,
    from: usize,
) -> Vec<usize> {
    pages
        .iter()
        .flat_map(|(first_row, page)| {
            page.commits
                .iter()
                .enumerate()
                .map(move |(offset, commit)| (first_row + offset, commit))
        })
        .filter(|(row, commit)| *row >= from && query.decide(commit) == Verdict::Yes)
        .map(|(row, _)| row)
        .collect()
}

/// What the search field understands, for the popover behind its `?` button: what to type
/// and what it finds.
pub(super) const SYNTAX: [(&str, &str); 9] = [
    ("fix crash", "Messages with both words"),
    ("\"fix crash\"", "Messages with that phrase"),
    ("author:ada", "Commits by an author (name or email)"),
    ("committer:bot", "Commits made by a committer"),
    ("sha:1a2b3c4", "A commit by the start of its id"),
    (
        "after:2024-05-01 before:2w",
        "By date, or by age (d, w, m, y)",
    ),
    ("path:src/main.rs", "Commits that changed a file or folder"),
    ("content:TODO", "Commits that added or removed that text"),
    (
        "-typo  ·  fix or feat",
        "Exclude a term · either side matches",
    ),
];

/// The popover that explains the search syntax.
pub(super) fn syntax_help(cx: &App) -> impl IntoElement + use<> {
    let theme = cx.theme();
    let colors = theme.colors;
    let rows = SYNTAX.iter().map(|(example, meaning)| {
        div()
            .flex()
            .items_baseline()
            .gap_4()
            .child(
                div()
                    .flex_none()
                    .w(theme.typography.sm().size * 14.)
                    .font_family(theme.typography.code_family.clone())
                    .font_features(Typography::code_features(false))
                    .text_color(colors.text_primary)
                    .child(*example),
            )
            .child(div().text_color(colors.text_secondary).child(*meaning))
    });
    PopoverSurface::new().padding(PopoverPadding::Form).child(
        div()
            .debug_selector(|| "history-search-help".into())
            .flex()
            .flex_col()
            .gap_1p5()
            .type_style(theme.typography.sm())
            .child(
                div()
                    .type_style(theme.typography.sm_medium())
                    .text_color(colors.text_primary)
                    .child("Search commits"),
            )
            .children(rows),
    )
}

#[cfg(test)]
mod tests {
    use lycoris_git::Signature;

    use super::*;
    use crate::screens::history::log::LogContext;

    fn oid(n: usize) -> Oid {
        format!("{n:040x}").parse().unwrap()
    }

    fn commit(n: usize, summary: &str, author: &str) -> CommitSummary {
        CommitSummary {
            oid: oid(n),
            parents: if n == 0 { Vec::new() } else { vec![oid(n - 1)] },
            summary: summary.into(),
            author: Signature {
                name: author.into(),
                email: format!("{}@example.invalid", author.to_lowercase()).into(),
                time: 0,
                offset_seconds: 0,
            },
            refs: Vec::new(),
        }
    }

    /// A history of `subjects`, newest first (commit `n` is the `n`th from the root), the
    /// first `loaded` of them loaded into the list.
    fn history(
        subjects: &[&str],
        loaded: usize,
    ) -> (Vec<CommitSummary>, HistoryLog, Vec<LoadedPage>) {
        let count = subjects.len();
        let commits: Vec<CommitSummary> = subjects
            .iter()
            .enumerate()
            .map(|(row, subject)| {
                commit(
                    count - 1 - row,
                    subject,
                    if row % 2 == 0 { "Ada" } else { "Bob" },
                )
            })
            .collect();
        let page = Arc::new(LogPage {
            commits: commits.iter().take(loaded).cloned().collect(),
            has_more: loaded < count,
        });
        let mut log = HistoryLog::new(LogContext {
            head: commits.first().map(|commit| commit.oid),
            upstream: None,
            head_in_walk: true,
        });
        log.append(&page);
        (commits, log, vec![(0, page)])
    }

    fn shown(search: &Search, log: &HistoryLog) -> Vec<String> {
        (0..search.len())
            .map(|index| search.row(index, log).unwrap().commit.summary.to_string())
            .collect()
    }

    fn plain(n: usize) -> String {
        n.to_string()
    }

    const SUBJECTS: [&str; 6] = [
        "Fix the parser",
        "Add notes",
        "Fix a typo",
        "Refactor the lexer",
        "Fix the lexer",
        "Start",
    ];

    #[test]
    fn memory_answers_first_and_the_engine_only_adds_rows() {
        let (commits, log, pages) = history(&SUBJECTS, 4);
        let mut search = Search::default();
        assert!(search.set_text(" fix "));
        assert!(!search.set_text("fix"), "the same question");
        assert!(search.active());

        // Memory: the loaded rows whose subject has the word.
        let query = Arc::clone(search.query().unwrap());
        search.remember(remembered_rows(&pages, &query, 0), 4);
        assert_eq!(shown(&search, &log), ["Fix the parser", "Fix a typo"]);
        assert_eq!(search.footer(plain).as_deref(), Some("Searching…"));
        assert!(!search.settled());

        // The engine has judged two commits: its match, then what memory has beyond them.
        search.searching();
        search.found(
            SearchUpdate {
                matches: vec![commits[0].clone()],
                scanned: 2,
                total: None,
                ended: None,
            },
            &log,
            true,
        );
        assert_eq!(shown(&search, &log), ["Fix the parser", "Fix a typo"]);
        assert_eq!(search.position(commits[2].oid, &log), Some(1));
        assert_eq!(search.footer(plain).as_deref(), Some("Searching… 2"));

        // It passes the loaded rows and finds one the list never loaded.
        search.found(
            SearchUpdate {
                matches: vec![commits[2].clone(), commits[4].clone()],
                scanned: 6,
                total: Some(6),
                ended: None,
            },
            &log,
            true,
        );
        assert_eq!(
            shown(&search, &log),
            ["Fix the parser", "Fix a typo", "Fix the lexer"]
        );
        assert_eq!(search.footer(plain).as_deref(), Some("Searching… 6 of 6"));
        assert_eq!(search.position(commits[4].oid, &log), Some(2));
        assert_eq!(search.position(commits[1].oid, &log), None);
        // The unloaded match is a row of the current branch without a graph cell.
        let unloaded = search.row(2, &log).unwrap();
        assert!(unloaded.on_head && !unloaded.unpushed && unloaded.graph.edges.is_empty());

        search.found(
            SearchUpdate {
                ended: Some(SearchEnded::Done),
                scanned: 6,
                total: Some(6),
                ..SearchUpdate::default()
            },
            &log,
            true,
        );
        assert!(search.settled());
        assert_eq!(search.footer(plain).as_deref(), Some("3 commits"));
        assert_eq!(search.empty_state(), None);
    }

    #[test]
    fn a_word_that_may_be_in_a_body_waits_for_the_engine() {
        let (commits, log, pages) = history(&SUBJECTS, 6);
        let mut search = Search::default();
        search.set_text("zebra");
        let query = Arc::clone(search.query().unwrap());
        search.remember(remembered_rows(&pages, &query, 0), 6);
        assert_eq!(shown(&search, &log), Vec::<String>::new());
        assert_eq!(search.empty_state(), None, "nothing is known yet");

        search.searching();
        search.found(
            SearchUpdate {
                matches: vec![commits[1].clone()],
                scanned: 6,
                total: Some(6),
                ended: Some(SearchEnded::Done),
            },
            &log,
            true,
        );
        assert_eq!(shown(&search, &log), ["Add notes"]);
        assert_eq!(search.footer(plain).as_deref(), Some("1 commit"));
    }

    #[test]
    fn an_author_is_matched_from_memory_and_rows_before_from_are_skipped() {
        let (_, log, pages) = history(&SUBJECTS, 6);
        let query = CommitQuery::parse("author:bob -author:ada").unwrap();
        assert_eq!(remembered_rows(&pages, &query, 0), [1, 3, 5]);
        assert_eq!(remembered_rows(&pages, &query, 2), [3, 5]);
        let mut search = Search::default();
        search.set_text("author:bob -author:ada");
        search.remember(vec![1, 3, 5], 6);
        assert_eq!(
            shown(&search, &log),
            ["Add notes", "Refactor the lexer", "Start"]
        );
    }

    #[test]
    fn a_search_that_cannot_run_or_found_nothing_says_so() {
        let (_, log, _) = history(&SUBJECTS, 6);
        let mut search = Search::default();
        search.set_text("sha:xyz");
        assert!(search.active() && search.settled());
        assert_eq!(search.footer(plain), None);
        let (title, why) = search.empty_state().unwrap();
        assert_eq!(title, "That search can't be run");
        assert_eq!(
            why,
            "sha: takes the first characters of a commit id (0–9, a–f)"
        );

        search.set_text("nothing");
        search.searching();
        search.found(
            SearchUpdate {
                scanned: 6,
                total: Some(6),
                ended: Some(SearchEnded::Done),
                ..SearchUpdate::default()
            },
            &log,
            true,
        );
        assert_eq!(search.empty_state().unwrap().0, "No matching commits");
        assert_eq!(search.footer(plain).as_deref(), Some("0 commits"));

        // A half-typed qualifier asks for nothing: the history shows again.
        search.set_text("author:");
        assert!(!search.active());
        assert_eq!(search.footer(plain), None);
        search.set_text("");
        assert!(!search.active());
    }

    #[test]
    fn a_new_question_forgets_the_answers_to_the_old_one() {
        let (commits, log, _) = history(&SUBJECTS, 6);
        let mut search = Search::default();
        search.set_text("fix");
        let first = search.generation();
        search.remember(vec![0, 2, 4], 6);
        search.found(
            SearchUpdate {
                matches: vec![commits[0].clone()],
                scanned: 1,
                ..SearchUpdate::default()
            },
            &log,
            true,
        );
        search.set_text("fix the");
        assert!(search.generation() > first);
        assert_eq!((search.len(), search.judged()), (0, 0));
        assert_eq!(search.footer(plain).as_deref(), Some("Searching…"));
    }

    #[test]
    fn every_line_of_the_syntax_help_is_a_query_the_engine_takes() {
        for (example, _) in SYNTAX {
            for query in example.split("  ·  ") {
                assert!(
                    CommitQuery::parse(query).is_ok_and(|query| !query.is_empty()),
                    "{query}"
                );
            }
        }
    }
}
