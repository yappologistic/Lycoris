//! The log's structure: sections (a job's steps), the `##[group]` folds inside them, and the
//! rows a view shows for a given set of expanded sections and open groups.
//!
//! # Steps in a job log
//!
//! A job's log does not mark where its steps start; the jobs API gives each step's start and
//! finish (to the second) and each line carries its time. [`split_by_clock`] walks the lines
//! once and moves on to the next step when a line can no longer belong to the current one:
//!
//! - it was written after the current step finished (a later second): the steps that finished
//!   before it wrote nothing more and are passed over, so one line may move several steps on;
//! - or it was written in the very second the current step finished and the next began, and
//!   it is the first line the runner writes for a step: `##[group]Run …` for a `run` or `uses`
//!   step, `Post job cleanup.` for an action's post step, `Cleaning up orphan processes` for
//!   "Complete job" ([`opens_step`]). Such a line opens **one** step: when many steps start and
//!   finish in the same second (a failed step and every post step after it, often), each
//!   opener hands the log to the next step in turn, so a failure's output stays under the step
//!   that failed.
//!
//! Skipped steps write nothing and are passed over. Lines without a time stay with the step
//! before them.
//!
//! # Groups
//!
//! The runner does not nest groups: a `##[group]` while one is open starts the next one. A
//! group ends at its `##[endgroup]` (which is never shown), at the next group, or at the end of
//! its section.

use std::collections::HashSet;
use std::ops::Range;

use super::document::{LineKind, LogDocument};

/// When a step ran, in Unix seconds, for [`split_by_clock`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct SectionClock {
    /// When it started; `None` if it never did.
    pub started: Option<i64>,
    /// When it finished; `None` while it runs.
    pub completed: Option<i64>,
    /// Skipped by a condition: it wrote nothing.
    pub skipped: bool,
}

/// Splits a job log's lines among its steps by time (see the module docs). Returns one range
/// per clock, contiguous and in order, together covering every line.
pub fn split_by_clock(document: &LogDocument, clocks: &[SectionClock]) -> Vec<Range<usize>> {
    let writes = |index: usize| {
        clocks
            .get(index)
            .is_some_and(|clock| !clock.skipped && clock.started.is_some())
    };
    // The line each step's lines start at; `None` for steps that got no line.
    let mut starts: Vec<Option<usize>> = vec![None; clocks.len()];
    match (0..clocks.len()).find(|&index| writes(index)) {
        Some(first) => {
            // Setup output before the first step's own lines belongs to it too.
            if let Some(slot) = starts.get_mut(first) {
                *slot = Some(0);
            }
            let mut current = first;
            for line in 0..document.len() {
                let Some(time) = document.time(line) else {
                    continue;
                };
                let opener = opens_step(document, line);
                // Once this line has moved to a step, only lateness moves it further: an
                // opener opens one step, not every step that shares its second.
                let mut moved = false;
                while let Some(next) = (current + 1..clocks.len()).find(|&index| writes(index)) {
                    let next_start = clocks
                        .get(next)
                        .and_then(|clock| clock.started)
                        .unwrap_or(i64::MAX);
                    let finished = clocks
                        .get(current)
                        .and_then(|clock| clock.completed)
                        .unwrap_or(next_start);
                    let past_current = time.seconds > finished;
                    let opens_next = !moved && opener && time.seconds >= finished;
                    if time.seconds < next_start || !(past_current || opens_next) {
                        break;
                    }
                    current = next;
                    moved = true;
                    if let Some(slot) = starts.get_mut(current) {
                        *slot = Some(line);
                    }
                }
            }
        }
        // Nothing ran: every line goes to the first step.
        None => {
            if let Some(first) = starts.first_mut() {
                *first = Some(0);
            }
        }
    }
    // Each range ends where the next step with lines starts; a step without lines is empty
    // at that point.
    let mut ranges = vec![0..0; clocks.len()];
    let mut end = document.len();
    for (range, start) in ranges.iter_mut().zip(&starts).rev() {
        *range = match *start {
            Some(start) => start.min(end)..end,
            None => end..end,
        };
        end = range.start;
    }
    ranges
}

/// Whether `line` is the first line the runner writes for a step (module docs): a group
/// (`##[group]Run …`), an action's post step (`Post job cleanup.`) or the job's last step
/// (`Cleaning up orphan processes`). The last two are the runner's fixed English texts, as
/// written by every job log recorded so far.
fn opens_step(document: &LogDocument, line: usize) -> bool {
    const OPENERS: [&str; 2] = ["Post job cleanup.", "Cleaning up orphan processes"];
    document.kind(line) == LineKind::GroupStart || OPENERS.contains(&document.text(line).trim_end())
}

/// One row of the view.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Row {
    /// A section's header.
    Section(usize),
    /// The line under an expanded section that has no log yet.
    Empty(usize),
    /// A log line.
    Line(usize),
}

/// Sections and groups of one document.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Outline {
    /// Line ranges per section; one implicit section when the log has no headers.
    sections: Vec<Range<usize>>,
    /// Whether section headers are shown.
    headers: bool,
    /// `(group start line, end)`, sorted: the group's lines are `start + 1..end`, and `end`
    /// is its `##[endgroup]` line, the next group's start, or the section's end.
    groups: Vec<(usize, usize)>,
}

impl Outline {
    /// The outline of `document` split into `sections`; without sections the whole log is one
    /// section without a header.
    pub(crate) fn new(document: &LogDocument, sections: Option<Vec<Range<usize>>>) -> Outline {
        let headers = sections.is_some();
        let sections = sections.unwrap_or_else(|| std::iter::once(0..document.len()).collect());
        let mut groups = Vec::new();
        for range in &sections {
            let mut open: Option<usize> = None;
            for line in range.clone() {
                match document.kind(line) {
                    LineKind::GroupStart => {
                        if let Some(start) = open.replace(line) {
                            groups.push((start, line));
                        }
                    }
                    LineKind::GroupEnd => {
                        if let Some(start) = open.take() {
                            groups.push((start, line));
                        }
                    }
                    _ => {}
                }
            }
            if let Some(start) = open {
                groups.push((start, range.end));
            }
        }
        Outline {
            sections,
            headers,
            groups,
        }
    }

    /// Whether section headers are shown.
    pub(crate) fn has_headers(&self) -> bool {
        self.headers
    }

    /// The line range of section `index`.
    pub(crate) fn section(&self, index: usize) -> Range<usize> {
        self.sections.get(index).cloned().unwrap_or(0..0)
    }

    /// The number of sections (1 without headers).
    pub(crate) fn section_count(&self) -> usize {
        self.sections.len()
    }

    /// The section holding `line`.
    pub(crate) fn section_of(&self, line: usize) -> Option<usize> {
        self.sections.iter().position(|range| range.contains(&line))
    }

    /// The group start whose hidden lines include `line`, if any.
    pub(crate) fn group_around(&self, line: usize) -> Option<usize> {
        let index = self.groups.partition_point(|&(start, _)| start < line);
        let &(start, end) = self.groups.get(index.checked_sub(1)?)?;
        (line > start && line < end).then_some(start)
    }

    /// Whether `line` starts a group that has lines to fold.
    pub(crate) fn is_foldable(&self, line: usize) -> bool {
        self.group_end(line).is_some_and(|end| end > line + 1)
    }

    fn group_end(&self, start: usize) -> Option<usize> {
        let index = self
            .groups
            .binary_search_by_key(&start, |&(start, _)| start)
            .ok()?;
        self.groups.get(index).map(|&(_, end)| end)
    }

    /// The rows to show: headers (when shown), and for each expanded section its lines, with
    /// every group not in `open` folded to its title line. `##[endgroup]` lines never show.
    pub(crate) fn rows(
        &self,
        document: &LogDocument,
        expanded: impl Fn(usize) -> bool,
        open: &HashSet<usize>,
    ) -> Vec<Row> {
        let mut rows = Vec::new();
        for (section, range) in self.sections.iter().enumerate() {
            if self.headers {
                rows.push(Row::Section(section));
                if !expanded(section) {
                    continue;
                }
                if range.is_empty() {
                    rows.push(Row::Empty(section));
                    continue;
                }
            }
            let mut line = range.start;
            while line < range.end {
                let kind = document.kind(line);
                if kind == LineKind::GroupEnd {
                    line += 1;
                    continue;
                }
                rows.push(Row::Line(line));
                line = match self.group_end(line) {
                    Some(end) if kind == LineKind::GroupStart && !open.contains(&line) => {
                        end.max(line + 1)
                    }
                    _ => line + 1,
                };
            }
        }
        rows
    }

    /// Where `row` sits in document order, so a row list rebuilt after a fold can find the
    /// row the view was scrolled to (or the next one after it).
    pub(crate) fn order(&self, row: Row) -> (usize, u8, usize) {
        match row {
            Row::Section(section) => (section, 0, 0),
            Row::Empty(section) => (section, 1, 0),
            Row::Line(line) => (self.section_of(line).unwrap_or(0), 1, line),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A log written by a test: `(seconds, text)` lines.
    fn log(lines: &[(i64, &str)]) -> LogDocument {
        let text = lines
            .iter()
            .map(|(second, text)| format!("2026-12-04T06:20:{second:02}.0000000Z {text}\n"))
            .collect::<Vec<_>>()
            .concat();
        LogDocument::parse(text.as_bytes())
    }

    fn clock(started: i64, completed: Option<i64>) -> SectionClock {
        let base = 1_796_365_200; // 2026-12-04T06:20:00Z
        SectionClock {
            started: Some(base + started),
            completed: completed.map(|completed| base + completed),
            skipped: false,
        }
    }

    #[test]
    fn steps_split_by_time_and_by_group_within_a_shared_second() {
        let document = log(&[
            (1, "Current runner version: '2.330.0'"),
            (1, "##[group]Operating System"),
            (1, "Ubuntu"),
            (1, "##[endgroup]"),
            (2, "##[group]Run actions/checkout@v5"),
            (2, "with:"),
            (2, "##[endgroup]"),
            (3, "Fetched"),
            (3, "##[group]Run cargo test"),
            (9, "test result: FAILED"),
            (9, "##[error]Process completed with exit code 101."),
            (10, "Post job cleanup."),
        ]);
        let skipped = SectionClock {
            skipped: true,
            ..clock(3, Some(3))
        };
        let clocks = [
            clock(1, Some(2)),
            clock(2, Some(3)),
            skipped,
            clock(3, Some(9)),
            clock(10, Some(10)),
        ];
        let ranges = split_by_clock(&document, &clocks);
        assert_eq!(ranges, [0..4, 4..8, 8..8, 8..11, 11..12]);
    }

    /// The tail of a failed job: the failing step and every post step start and finish in the
    /// same second (as recorded in a real job log), and each opener hands on to the next step.
    #[test]
    fn many_steps_in_one_second_each_take_their_own_lines() {
        let document = log(&[
            (5, "##[group]Run node boot.ts"),
            (5, "booted"),
            (6, "##[group]Run bun typecheck"),
            (6, "##[endgroup]"),
            (6, "src/a.ts(3,1): error TS2304"),
            (6, "##[error]Process completed with exit code 2."),
            (6, "Post job cleanup."),
            (6, "Post job cleanup."),
            (6, "##[group]Run '/job_completed.sh'"),
            (6, "##[endgroup]"),
            (6, "Cleaning up orphan processes"),
        ]);
        let skipped = SectionClock {
            skipped: true,
            ..clock(6, Some(6))
        };
        let clocks = [
            clock(5, Some(6)), // boot
            clock(6, Some(6)), // typecheck (failed)
            skipped,           // post cache
            clock(6, Some(6)), // post setup
            clock(6, Some(6)), // post checkout
            clock(6, Some(6)), // complete runner
            clock(6, Some(6)), // complete job
        ];
        let ranges = split_by_clock(&document, &clocks);
        assert_eq!(ranges, [0..2, 2..6, 6..6, 6..7, 7..8, 8..10, 10..11]);
    }

    /// A line written after several steps finished moves past all of them, then still opens
    /// only the step it belongs to.
    #[test]
    fn a_late_line_skips_finished_steps_but_opens_only_one() {
        let document = log(&[
            (1, "##[group]Run one"),
            (3, "##[group]Run three"),
            (3, "three"),
            (3, "##[group]Run four"),
        ]);
        let clocks = [
            clock(1, Some(2)),
            clock(2, Some(2)), // wrote nothing
            clock(3, Some(3)),
            clock(3, Some(3)),
        ];
        let ranges = split_by_clock(&document, &clocks);
        assert_eq!(ranges, [0..1, 1..1, 1..3, 3..4]);
    }

    #[test]
    fn a_running_step_keeps_the_rest_and_untimed_lines_stay_put() {
        let document = LogDocument::parse(
            b"2026-12-04T06:20:01Z ##[group]Run one\nno time\n2026-12-04T06:20:05Z ##[group]Run two\n2026-12-04T06:20:30Z still two\n",
        );
        let ranges = split_by_clock(&document, &[clock(1, Some(4)), clock(5, None)]);
        assert_eq!(ranges, [0..2, 2..4]);
    }

    #[test]
    fn without_any_started_step_the_first_takes_everything() {
        let document = log(&[(1, "a"), (2, "b")]);
        let never = SectionClock::default();
        assert_eq!(split_by_clock(&document, &[never, never]), [0..2, 2..2]);
        assert_eq!(split_by_clock(&document, &[]), Vec::<Range<usize>>::new());
    }

    #[test]
    fn rows_fold_groups_and_hide_endgroups() {
        let document = log(&[
            (1, "##[group]Run cargo test"),
            (1, "cargo test --workspace"),
            (1, "##[endgroup]"),
            (2, "running 3 tests"),
            (3, "##[group]Unclosed"),
            (3, "inside"),
        ]);
        let outline = Outline::new(&document, None);
        let closed = outline.rows(&document, |_| true, &HashSet::new());
        assert_eq!(closed, [Row::Line(0), Row::Line(3), Row::Line(4)]);
        let open: HashSet<usize> = [0, 4].into();
        let opened = outline.rows(&document, |_| true, &open);
        assert_eq!(
            opened,
            [
                Row::Line(0),
                Row::Line(1),
                Row::Line(3),
                Row::Line(4),
                Row::Line(5)
            ]
        );
        assert_eq!(outline.group_around(1), Some(0));
        assert_eq!(outline.group_around(3), None);
        assert_eq!(outline.group_around(5), Some(4));
        assert!(outline.is_foldable(0) && !outline.is_foldable(3));
    }

    #[test]
    fn a_new_group_ends_the_open_one() {
        let document = log(&[(1, "##[group]A"), (1, "a"), (2, "##[group]B"), (2, "b")]);
        let outline = Outline::new(&document, None);
        let rows = outline.rows(&document, |_| true, &HashSet::new());
        assert_eq!(rows, [Row::Line(0), Row::Line(2)]);
    }

    #[test]
    fn sections_show_headers_and_empty_rows() {
        let document = log(&[(1, "one"), (2, "two"), (3, "three")]);
        let outline = Outline::new(&document, Some(vec![0..1, 1..1, 1..3]));
        let rows = outline.rows(&document, |section| section != 2, &HashSet::new());
        assert_eq!(
            rows,
            [
                Row::Section(0),
                Row::Line(0),
                Row::Section(1),
                Row::Empty(1),
                Row::Section(2)
            ]
        );
        assert_eq!(outline.section_of(2), Some(2));
        assert!(outline.order(Row::Line(0)) < outline.order(Row::Section(1)));
        assert!(outline.order(Row::Section(2)) < outline.order(Row::Line(2)));
    }
}
