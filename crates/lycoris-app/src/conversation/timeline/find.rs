//! Find in a conversation: `Ctrl+F` in a pull request or an issue opens a field
//! above the timeline; every match is marked, Enter and Shift+Enter walk them, Esc closes.
//!
//! # Speed
//!
//! - **Matching is off the UI thread.** A query change hands the parsed bodies (shared, not
//!   copied) to the background executor (`markdown::find_matches`). A newer query drops the
//!   older search: the latest wins.
//! - **A query draws nothing it does not have to.** Marks are rectangles painted behind the
//!   glyphs of the rows in view (`markdown::find`): no row is measured again, no line is
//!   shaped again and the list keeps its scroll position.
//! - **A match off screen is reached by measuring, not by guessing.** The match's row is
//!   scrolled to; the frame that draws the row reports where the match is in it, and the
//!   next frame puts it a third down the viewport. Row heights that were only estimated
//!   cannot leave the match outside the viewport.
//!
//! # What is searched
//!
//! The bodies the timeline itself draws: the description, comments, review summaries and
//! review comments drawn in place. Review threads drawn as blocks (`review::threads`) and
//! event lines are not searched. `markdown::find` lists the limits inside a body.

use std::rc::Rc;

use gpui::{
    AnyElement, AppContext as _, Bounds, Context, Entity, FocusHandle, Focusable as _,
    InteractiveElement as _, IntoElement as _, ListOffset, ParentElement as _, Pixels,
    SharedString, Styled as _, Subscription, Task, Window, actions, div,
};
use lycoris_assets::IconName;
use lycoris_github::TimelineItem;
use lycoris_theme::{ActiveTheme as _, Typography, metrics};
use lycoris_ui::{IconButton, IconButtonSize, StyledExt as _, Surface, TextInput, TextInputEvent};

use super::Timeline;
use crate::conversation::rows::Row;
use crate::markdown::{self, FindMarks, Needle, Rendered, TextMatches};

actions!(
    conversation,
    [
        /// Opens the find field of the conversation shown (Ctrl+F in a pull request or an
        /// issue).
        Find,
        /// Goes to the next match (Enter or F3 in the find field).
        FindNext,
        /// Goes to the previous match (Shift+Enter or Shift+F3 in the find field).
        FindPrevious,
        /// Closes the find field (Esc in it).
        CloseFind,
    ]
);

/// How many frames a step may take to bring its match into view: the frame that draws the
/// match's row, the frame that scrolls by what it measured, and one to confirm.
const SEEK_FRAMES: u8 = 4;

/// The open find field and its search.
pub(super) struct FindBar {
    input: Entity<TextInput>,
    _events: Subscription,
    /// What had the focus when the field opened; it returns there.
    return_focus: Option<FocusHandle>,
    /// The search running for the newest query; replacing it drops the older one.
    task: Option<Task<()>>,
    /// The result of the last finished search; `None` while the field is empty.
    found: Option<Found>,
    /// The match being brought into view.
    seek: Option<Seek>,
    /// What the last frame painted, for [`Timeline::find_marks_painted`] and
    /// [`Timeline::find_current_bounds`].
    last_frame: (usize, Option<Bounds<Pixels>>),
}

struct Found {
    marks: Rc<FindMarks>,
    /// Every match, in reading order.
    matches: Vec<Match>,
    /// The match Enter last went to.
    current: Option<usize>,
}

/// One match: where it is, and how the views name it.
struct Match {
    /// The node id of the body it is in.
    body: String,
    /// Its number among the matches of that body.
    nth: usize,
    /// The key of its text in the marks, and its number in that text.
    mark: (usize, usize),
}

/// A match on its way into view.
struct Seek {
    row: usize,
    /// Whether a frame has drawn the row since the step.
    drawn: bool,
    frames_left: u8,
}

impl Timeline {
    /// Opens the find field (or selects its text when it is open) and focuses it.
    pub fn open_find(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.find.is_none() {
            let input = cx.new(|cx| {
                TextInput::new(window, cx)
                    .placeholder("Find in conversation")
                    .search()
            });
            let events = cx.subscribe_in(&input, window, Self::on_find_event);
            self.find = Some(FindBar {
                input,
                _events: events,
                return_focus: window.focused(cx),
                task: None,
                found: None,
                seek: None,
                last_frame: (0, None),
            });
        }
        if let Some(find) = &self.find {
            find.input.update(cx, TextInput::select_all);
            window.focus(&find.input.focus_handle(cx), cx);
        }
        cx.notify();
    }

    /// Closes the find field, clears the marks and returns the focus to where it was.
    pub fn close_find(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(find) = self.find.take() else {
            return;
        };
        if let Some(focus) = find.return_focus {
            window.focus(&focus, cx);
        }
        cx.notify();
    }

    /// Whether the find field is open.
    pub fn find_is_open(&self) -> bool {
        self.find.is_some()
    }

    /// The find field, while it is open.
    pub fn find_input(&self) -> Option<&Entity<TextInput>> {
        self.find.as_ref().map(|find| &find.input)
    }

    /// The number of the current match (from 1; 0 before the first step found one) and how
    /// many there are; `None` while there is no finished search.
    pub fn find_status(&self) -> Option<(usize, usize)> {
        let found = self.find.as_ref()?.found.as_ref()?;
        Some((
            found.current.map_or(0, |current| current + 1),
            found.matches.len(),
        ))
    }

    /// How many marks the last frame painted.
    pub fn find_marks_painted(&self) -> usize {
        self.find.as_ref().map_or(0, |find| find.last_frame.0)
    }

    /// Where the last frame painted the current match, in window coordinates.
    pub fn find_current_bounds(&self) -> Option<Bounds<Pixels>> {
        self.find.as_ref().and_then(|find| find.last_frame.1)
    }

    /// The part of the window the rows scroll in.
    pub fn viewport_bounds(&self) -> Bounds<Pixels> {
        self.list.viewport_bounds()
    }

    /// Goes to the next match (`forward`) or the previous one, around the ends, and brings
    /// it into view.
    pub fn find_step(&mut self, forward: bool, cx: &mut Context<'_, Self>) {
        let Some(found) = self.find.as_mut().and_then(|find| find.found.as_mut()) else {
            return;
        };
        let count = found.matches.len();
        if count == 0 {
            return;
        }
        found.current = Some(match found.current {
            Some(current) if forward => (current + 1) % count,
            Some(current) => (current + count - 1) % count,
            None if forward => 0,
            None => count - 1,
        });
        self.seek_current(cx);
    }

    /// The marks the timeline's Markdown views paint, while a search has matches.
    pub(super) fn find_marks(&self) -> Option<Rc<FindMarks>> {
        let found = self.find.as_ref()?.found.as_ref()?;
        Some(found.marks.clone())
    }

    /// The bodies changed (a poll, an edit, rows that became ready): searches them again,
    /// keeping the current match when it is still there, without scrolling.
    pub(super) fn find_again(&mut self, cx: &mut Context<'_, Self>) {
        if self.find.is_some() {
            self.search(false, cx);
        }
    }

    fn on_find_event(
        &mut self,
        _: &Entity<TextInput>,
        event: &TextInputEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        // Enter and Esc arrive as `FindNext` and `CloseFind` (bound in `ConversationFind`),
        // which end the key there: the field's own events also reach the bindings of the
        // screen around it, where Esc leaves the pull request.
        let _ = window;
        match event {
            TextInputEvent::Changed => self.search(true, cx),
            TextInputEvent::Confirmed
            | TextInputEvent::Cancelled
            | TextInputEvent::Focused
            | TextInputEvent::Blurred => {}
        }
    }

    /// Searches the bodies for the field's text on the background executor. `fresh` is a new
    /// query, whose first match in or after the viewport becomes the current one; otherwise
    /// the current match is kept.
    fn search(&mut self, fresh: bool, cx: &mut Context<'_, Self>) {
        let Some(find) = self.find.as_ref() else {
            return;
        };
        let needle = Needle::new(find.input.read(cx).text());
        let Some(needle) = needle else {
            if let Some(find) = self.find.as_mut() {
                find.task = None;
                find.found = None;
                find.seek = None;
            }
            cx.notify();
            return;
        };
        let bodies = self.searched_bodies();
        let matching = cx.background_spawn(async move {
            bodies
                .into_iter()
                .filter_map(|(id, rendered)| {
                    let matches = markdown::find_matches(&rendered, &needle);
                    (!matches.is_empty()).then_some((id, matches))
                })
                .collect::<Vec<_>>()
        });
        let task = cx.spawn(async move |this, cx| {
            let found = matching.await;
            this.update(cx, |this, cx| this.apply_found(found, fresh, cx))
                .ok();
        });
        if let Some(find) = self.find.as_mut() {
            find.task = Some(task);
        }
    }

    /// The parsed bodies the shown rows draw themselves, top first, by node id.
    fn searched_bodies(&self) -> Vec<(String, Rendered)> {
        let mut bodies = Vec::new();
        let mut add = |id: &str| {
            if let Some(rendered) = self.rendered(id) {
                bodies.push((id.to_owned(), rendered));
            }
        };
        for row in &self.shown_rows {
            match row {
                Row::Description => {
                    if let Some(description) = &self.description {
                        add(&description.id);
                    }
                }
                Row::Comment(item) => {
                    if let Some(TimelineItem::Comment(comment)) = self.items.get(*item) {
                        add(&comment.id);
                    }
                }
                Row::Review(item) => {
                    if let Some(TimelineItem::Review(review)) = self.items.get(*item) {
                        add(&review.id);
                        for comment in &review.comments {
                            // A comment of a loaded thread is drawn by the thread's block.
                            let in_thread =
                                self.threads.is_some() && self.thread_of.contains_key(&comment.id);
                            if !in_thread {
                                add(&comment.id);
                            }
                        }
                    }
                }
                Row::Commits(_) | Row::Event(_) | Row::Condensed(_) | Row::Collapsed { .. } => {}
            }
        }
        bodies
    }

    fn apply_found(
        &mut self,
        found: Vec<(String, Vec<TextMatches>)>,
        fresh: bool,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(find) = self.find.as_ref() else {
            return;
        };
        let kept = find
            .found
            .as_ref()
            .filter(|_| !fresh)
            .and_then(|found| found.matches.get(found.current?))
            .map(|current| (current.body.clone(), current.nth));
        let mut matches = Vec::new();
        for (body, texts) in &found {
            let marks = texts
                .iter()
                .flat_map(|text| (0..text.len()).map(|index| (text.key(), index)));
            matches.extend(marks.enumerate().map(|(nth, mark)| Match {
                body: body.clone(),
                nth,
                mark,
            }));
        }
        let current = match kept {
            Some((body, nth)) => matches
                .iter()
                .position(|found| found.body == body && found.nth == nth),
            None => None,
        };
        let marks = Rc::new(FindMarks::new(
            found.into_iter().flat_map(|(_, texts)| texts),
        ));
        let first = fresh
            .then(|| self.first_match_from_view(&matches))
            .flatten();
        if let Some(current) = current.and_then(|current| matches.get(current)) {
            marks.set_current(Some(current.mark));
        }
        if let Some(find) = self.find.as_mut() {
            find.found = Some(Found {
                marks,
                matches,
                current: current.or(first),
            });
            find.seek = None;
        }
        if first.is_some() {
            self.seek_current(cx);
        }
        cx.notify();
    }

    /// The first match in the row at the top of the viewport or after it, else the first.
    fn first_match_from_view(&self, matches: &[Match]) -> Option<usize> {
        let top = self.list.logical_scroll_top().item_ix;
        let mut row_of_body: Option<(&str, Option<usize>)> = None;
        let from_view = matches.iter().position(|found| {
            // Matches come grouped by body, so each body's row is looked up once.
            let row = match row_of_body {
                Some((body, row)) if body == found.body => row,
                _ => {
                    let row = self.row_of_body(&found.body);
                    row_of_body = Some((&found.body, row));
                    row
                }
            };
            row.is_some_and(|row| row >= top)
        });
        from_view.or((!matches.is_empty()).then_some(0))
    }

    /// The shown row that draws body `id`.
    fn row_of_body(&self, id: &str) -> Option<usize> {
        self.shown_rows
            .iter()
            .position(|row| self.row_draws(row, id))
    }

    /// Marks the current match as current and starts bringing it into view.
    fn seek_current(&mut self, cx: &mut Context<'_, Self>) {
        let Some(found) = self.find.as_ref().and_then(|find| find.found.as_ref()) else {
            return;
        };
        let Some(current) = found.current.and_then(|current| found.matches.get(current)) else {
            return;
        };
        found.marks.set_current(Some(current.mark));
        let row = self.row_of_body(&current.body);
        if let Some(row) = row
            && self.list.bounds_for_item(row).is_none()
        {
            // Not drawn in the last frame: its top goes to the top of the viewport, so the
            // next frame draws it and reports where the match is.
            self.list.scroll_to(ListOffset {
                item_ix: row,
                offset_in_item: Pixels::ZERO,
            });
        }
        if let Some(find) = self.find.as_mut() {
            find.seek = row.map(|row| Seek {
                row,
                drawn: false,
                frames_left: SEEK_FRAMES,
            });
        }
        cx.notify();
    }

    /// Before a frame: reads where the last frame painted the current match and, while a
    /// step is bringing it into view, scrolls by what that says.
    pub(super) fn settle_find(&mut self, window: &mut Window) {
        let Some(find) = self.find.as_mut() else {
            return;
        };
        let Some(found) = find.found.as_ref() else {
            find.last_frame = (0, None);
            return;
        };
        let painted = found.marks.current_bounds();
        find.last_frame = (found.marks.painted(), painted);
        found.marks.begin_frame();
        let Some(seek) = find.seek.as_mut() else {
            return;
        };
        if !seek.drawn {
            // This frame is the first to draw the row with the match marked as current.
            seek.drawn = true;
            window.request_animation_frame();
            return;
        }
        let viewport = self.list.viewport_bounds();
        let row = seek.row;
        seek.frames_left = seek.frames_left.saturating_sub(1);
        let in_view = painted.is_some_and(|bounds| {
            bounds.top() >= viewport.top() && bounds.bottom() <= viewport.bottom()
        });
        if in_view || seek.frames_left == 0 {
            find.seek = None;
            return;
        }
        let offset_in_item =
            painted
                .zip(self.list.bounds_for_item(row))
                .map_or(Pixels::ZERO, |(bounds, row)| {
                    // A third down the viewport: the lines before the match stay readable.
                    (bounds.top() - row.top() - viewport.size.height / 3.).max(Pixels::ZERO)
                });
        self.list.scroll_to(ListOffset {
            item_ix: row,
            offset_in_item,
        });
        window.request_animation_frame();
    }

    /// The find field's row, while it is open.
    pub(super) fn find_bar(&self, cx: &mut Context<'_, Self>) -> Option<AnyElement> {
        let find = self.find.as_ref()?;
        let theme = cx.theme();
        let status = match self.find_status() {
            Some((_, 0)) => SharedString::from("No matches"),
            Some((current, total)) => format!("{current} of {total}").into(),
            None => SharedString::default(),
        };
        let bar = div()
            .debug_selector(|| "conversation-find".into())
            .key_context("ConversationFind")
            .on_action(cx.listener(|this, _: &FindNext, _, cx| this.find_step(true, cx)))
            .on_action(cx.listener(|this, _: &FindPrevious, _, cx| this.find_step(false, cx)))
            .on_action(cx.listener(|this, _: &CloseFind, window, cx| this.close_find(window, cx)))
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .py_1p5()
            .border_b(metrics::HAIRLINE)
            .border_color(theme.colors.border_subtle)
            .child(div().w_64().child(find.input.clone()))
            .child(
                div()
                    .debug_selector(|| "conversation-find-status".into())
                    .type_style(theme.typography.sm())
                    .font_features(Typography::tabular_features())
                    .text_color(theme.colors.text_secondary)
                    .child(status),
            )
            .child(div().flex_1())
            .child(
                IconButton::new("conversation-find-previous", IconName::ArrowUp)
                    .size(IconButtonSize::Sm)
                    .surface(Surface::Panel)
                    .tooltip("Previous match", Some("Shift+Enter".into()))
                    .on_click(cx.listener(|this, _, _, cx| this.find_step(false, cx))),
            )
            .child(
                IconButton::new("conversation-find-next", IconName::ArrowDown)
                    .size(IconButtonSize::Sm)
                    .surface(Surface::Panel)
                    .tooltip("Next match", Some("Enter".into()))
                    .on_click(cx.listener(|this, _, _, cx| this.find_step(true, cx))),
            )
            .child(
                IconButton::new("conversation-find-close", IconName::X)
                    .size(IconButtonSize::Sm)
                    .surface(Surface::Panel)
                    .tooltip("Close", Some("Esc".into()))
                    .on_click(cx.listener(|this, _, window, cx| this.close_find(window, cx))),
            );
        Some(bar.into_any_element())
    }
}
