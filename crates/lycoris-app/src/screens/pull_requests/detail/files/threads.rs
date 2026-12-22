//! Review threads in the Files tab: each thread of the shown file is drawn
//! under the line it is on as a [`ReviewThreadBlock::in_diff`], with a gutter marker over its
//! lines, and the tab's toolbar carries the [`ThreadFilterBar`].
//!
//! - **Placing.** A thread sits under its `line` on its side (`RIGHT` is the new side, `LEFT`
//!   the old) and marks its lines from `start_line`. Only threads on the head's current lines
//!   are placed: an outdated thread (no `line`) counts the lines of a commit that is no longer
//!   the head, and a thread on the whole file has no line; both stay in the conversation.
//!   Under another commit range a thread is placed where its lines are certain
//!   (`anchor.rs`), and an outdated one on the very commit it was written on sits where it was
//!   written.
//! - **Filter.** A thread the filter hides is not placed, so the toggles act on the diff at
//!   once (the threads send `Changed` and the tab places them again).
//! - **Rows.** Each thread is one small view, kept across files and updates under the same
//!   annotation id, so its measured height stays. It redraws when the threads name it as
//!   changed, which makes the diff measure its row again.
//! - **Markers.** The accent on an open thread's lines; muted once resolved.

use std::collections::{HashMap, HashSet};

use gpui::{
    App, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, Styled as _,
    Subscription, Window, div,
};
use lycoris_github::{DiffSide as GitHubSide, ReviewThread};
use lycoris_ui::{Annotation, AnnotationId, LineRef, MarkerTone};

use super::anchor::Placing;
use crate::review::{ReviewThreadBlock, ReviewThreads, ReviewThreadsEvent, ThreadFilterBar};

/// The id under which the bar's controls are found (`pull-files-threads-unresolved`, …).
const FILTER_BAR_ID: &str = "pull-files-threads";

/// The review threads of the tab's pull request: their rows and the filter bar.
pub(super) struct FileThreads {
    threads: Entity<ReviewThreads>,
    /// One row per thread placed so far, by node id.
    rows: HashMap<String, Entity<ThreadRow>>,
    /// Made at the first render, which has the window the bar's menu needs.
    bar: Option<Entity<ThreadFilterBar>>,
}

impl FileThreads {
    pub(super) fn new(threads: Entity<ReviewThreads>) -> Self {
        Self {
            threads,
            rows: HashMap::new(),
            bar: None,
        }
    }

    /// The threads drawn.
    pub(super) fn entity(&self) -> &Entity<ReviewThreads> {
        &self.threads
    }

    /// The annotations of the shown file: one block (with its marker) per thread `placing`
    /// puts there, except threads opened by a comment of the pending review (`pending`, by
    /// comment id), which `comment.rs` draws as pending.
    pub(super) fn annotations(
        &mut self,
        placing: Placing<'_>,
        pending: &HashSet<String>,
        cx: &mut App,
    ) -> Vec<Annotation> {
        let threads = self.threads.read(cx);
        let placed: Vec<(String, LineRef, Option<LineRef>, MarkerTone)> =
            threads.threads().map_or_default(|all| {
                all.threads
                    .iter()
                    .filter(|thread| threads.shows(&thread.id))
                    .filter(|thread| {
                        thread
                            .comments
                            .first()
                            .is_none_or(|first| !pending.contains(&first.id))
                    })
                    .filter_map(|thread| {
                        let (at, from) = place(thread, placing)?;
                        Some((thread.id.clone(), at, from, tone(thread)))
                    })
                    .collect()
            });
        // Rows of threads that are gone go with them.
        self.rows.retain(|id, _| threads.thread(id).is_some());
        let mut annotations = Vec::with_capacity(placed.len());
        for (id, at, from, tone) in placed {
            let row = if let Some(row) = self.rows.get(&id) {
                row.clone()
            } else {
                let threads = self.threads.clone();
                let row_id = id.clone();
                let row = cx.new(|cx| ThreadRow::new(threads, row_id, cx));
                self.rows.insert(id.clone(), row.clone());
                row
            };
            let annotation = Annotation::block(annotation_id(&id), at, row).with_marker(tone);
            annotations.push(match from {
                Some(from) => annotation.starting_at(from),
                None => annotation,
            });
        }
        annotations
    }

    /// The filter bar, once the pull request has threads (made on first use).
    pub(super) fn bar(
        &mut self,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Entity<ThreadFilterBar>> {
        let any = self
            .threads
            .read(cx)
            .threads()
            .is_some_and(|all| !all.threads.is_empty());
        if !any {
            return None;
        }
        let threads = self.threads.clone();
        Some(
            self.bar
                .get_or_insert_with(|| {
                    cx.new(|cx| ThreadFilterBar::new(FILTER_BAR_ID, threads, window, cx))
                })
                .clone(),
        )
    }
}

/// Where thread `thread` goes in the shown file: the line it sits under and, for several
/// lines, the first. `None` for a thread on another file, on the whole file, or whose line is
/// not certain there (see the module docs).
fn place(thread: &ReviewThread, placing: Placing<'_>) -> Option<(LineRef, Option<LineRef>)> {
    if thread.on_file {
        return None;
    }
    let start_side = thread.start_side.unwrap_or(thread.side);
    let lines = |line: Option<u64>, start: Option<u64>| {
        let at = line_ref(thread.side, line?)?;
        let from = start
            .and_then(|start| line_ref(start_side, start))
            .filter(|from| *from != at);
        Some((at, from))
    };
    if thread.outdated {
        // The old side of the diff it was written on is not known, so only new lines are.
        let written_on = thread.comments.first()?.original_commit.as_deref();
        let on_new = thread.side == GitHubSide::Right && start_side == GitHubSide::Right;
        return (on_new && placing.written_at(&thread.path, written_on))
            .then(|| lines(thread.original_line, thread.original_start_line))
            .flatten();
    }
    let (at, from) = lines(thread.line, thread.start_line)?;
    placing.place(&thread.path, at, from)
}

fn line_ref(side: GitHubSide, line: u64) -> Option<LineRef> {
    let line = u32::try_from(line).ok().filter(|line| *line > 0)?;
    Some(match side {
        GitHubSide::Left => LineRef::old(line),
        GitHubSide::Right => LineRef::new(line),
    })
}

fn tone(thread: &ReviewThread) -> MarkerTone {
    if thread.resolved {
        MarkerTone::Muted
    } else {
        MarkerTone::Accent
    }
}

/// A stable annotation id for thread `id`: FNV-1a of its node id, the same in every file and
/// update, so the diff keeps the row.
pub(super) fn annotation_id(id: &str) -> AnnotationId {
    id.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// One thread as a diff row.
struct ThreadRow {
    threads: Entity<ReviewThreads>,
    id: String,
    _changed: Subscription,
}

impl ThreadRow {
    fn new(threads: Entity<ReviewThreads>, id: String, cx: &mut Context<'_, Self>) -> Self {
        let changed = cx.subscribe(&threads, |this, _, event: &ReviewThreadsEvent, cx| {
            let ReviewThreadsEvent::Changed(ids) = event;
            if ids.is_empty() || ids.contains(&this.id) {
                cx.notify();
            }
        });
        Self {
            threads,
            id,
            _changed: changed,
        }
    }
}

impl Render for ThreadRow {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        div()
            .px_3()
            .py_2()
            .child(ReviewThreadBlock::new(&self.threads, self.id.clone()).in_diff())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(thread: &ReviewThread) -> Option<(LineRef, Option<LineRef>)> {
        super::place(thread, Placing::Whole("src/fetch.rs"))
    }

    fn thread(line: Option<u64>, start: Option<u64>) -> ReviewThread {
        ReviewThread {
            id: "T".into(),
            path: "src/fetch.rs".into(),
            line,
            original_line: line,
            start_line: start,
            original_start_line: start,
            side: GitHubSide::Right,
            start_side: start.map(|_| GitHubSide::Right),
            resolved: false,
            resolved_by: None,
            outdated: false,
            on_file: false,
            viewer_can_resolve: true,
            viewer_can_unresolve: false,
            viewer_can_reply: true,
            comments: Vec::new(),
            comment_count: 0,
        }
    }

    #[test]
    fn a_thread_sits_under_its_last_line_and_marks_from_its_first() {
        assert_eq!(
            place(&thread(Some(40), None)),
            Some((LineRef::new(40), None))
        );
        assert_eq!(
            place(&thread(Some(40), Some(38))),
            Some((LineRef::new(40), Some(LineRef::new(38))))
        );
        let left = ReviewThread {
            side: GitHubSide::Left,
            start_side: Some(GitHubSide::Left),
            ..thread(Some(12), Some(10))
        };
        assert_eq!(
            place(&left),
            Some((LineRef::old(12), Some(LineRef::old(10))))
        );
        let across = ReviewThread {
            start_side: Some(GitHubSide::Left),
            ..thread(Some(25), Some(10))
        };
        assert_eq!(
            place(&across),
            Some((LineRef::new(25), Some(LineRef::old(10)))),
            "a range from the old side to the new starts on the old side"
        );
    }

    #[test]
    fn outdated_and_whole_file_threads_are_not_placed() {
        let outdated = ReviewThread {
            outdated: true,
            ..thread(Some(40), None)
        };
        assert_eq!(place(&outdated), None);
        assert_eq!(place(&thread(None, None)), None, "no line on the head");
        let on_file = ReviewThread {
            on_file: true,
            ..thread(Some(1), None)
        };
        assert_eq!(place(&on_file), None);
    }

    #[test]
    fn a_resolved_thread_is_marked_muted_and_ids_are_stable() {
        let resolved = ReviewThread {
            resolved: true,
            ..thread(Some(40), None)
        };
        assert_eq!(tone(&resolved), MarkerTone::Muted);
        assert_eq!(tone(&thread(Some(40), None)), MarkerTone::Accent);
        assert_eq!(annotation_id("PRRT_1"), annotation_id("PRRT_1"));
        assert_ne!(annotation_id("PRRT_1"), annotation_id("PRRT_2"));
    }
}
