//! [`Timeline`]: a conversation's description and items as one virtualized, scrolling list.
//! Rows are drawn by [`cards`]; which items share a row is [`super::rows`].
//!
//! The timeline keeps the Markdown of every body it shows, parsed off the UI thread and
//! re-parsed only when a body changes, and keeps the scroll position when new content
//! arrives (a poll, an optimistic comment).
//!
//! # Speed
//!
//! - **No copies.** The items are [`TimelineItems`]: the scope's value itself, shared, never
//!   copied into the timeline; rows borrow from it while drawing.
//! - **Nothing jumps.** A row is shown once every body it draws is parsed; rows after the
//!   first one still parsing wait (and the footer waits for all of them), so the page only
//!   ever grows at its end while bodies arrive. Each body is applied as soon as its parse
//!   finishes, top first, so the first screen fills within a frame or two. A body whose text
//!   changed keeps its old rendering until the new one is ready.
//! - **One update per batch.** Bodies whose parses have all finished by the time the first
//!   of them is applied go in together, in one update and one frame, rather than one update
//!   (and, for every notify, one redraw) each: a 141-thread bot review settles in a few
//!   frames instead of hundreds.
//! - **Threads drawn by their owner.** With [`Timeline::set_threads`], a review's inline
//!   comments draw as their review threads (`ReviewThreadBlock`: replies, resolve, the
//!   outdated mark) once a thread is ready to draw complete; until then the comment draws as
//!   before, so nothing waits for the threads' read. A change to some threads measures again
//!   only the rows holding them. `N` and `Shift+N` ([`Timeline::walk_threads`]) scroll to the
//!   next and previous thread by its offset in its row, measured in the last frame, so the
//!   jump lands in the next frame.
//! - **Snippets coloured once.** A review comment's diff snippet gets the file's syntax
//!   colours ([`super::snippet`]) off the UI thread, with the bodies; its review row waits
//!   for it like for a body, so the colours never pop in.

mod cards;
mod estimate;
mod find;
mod glyphs;
mod lookahead;
mod reveal;
mod shaped;
mod stack;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher as _};
use std::rc::Rc;
use std::sync::Arc;

use futures::FutureExt as _;
use gpui::{
    AnyView, App, AppContext as _, Bounds, Context, Entity, EventEmitter, Focusable as _,
    IntoElement, ListAlignment, ListOffset, ListState, ParentElement as _, Pixels, Render,
    Styled as _, Subscription, Task, Window, canvas, div, list,
};
use lycoris_git::RemoteRepo;
use lycoris_github::{Comment, HideReason, ReactionContent, TimelineItem};
use lycoris_theme::metrics;
use lycoris_ui::{Menu, ScrollbarOverlay, TextArea};

pub(crate) use shaped::{keep_shaped, note_fonts};

pub(crate) use glyphs::note_glyphs;
use lookahead::Lookahead;

pub use find::{CloseFind, Find, FindNext, FindPrevious};
pub(crate) use stack::MetaPlacement;

use super::Composer;
use super::rows::{self, Row};
use super::snippet::{SnippetLine, snippet_lines};
use crate::AppState;
use crate::markdown::{self, LinkContext, Rendered};
use crate::review::{ReviewThreads, ReviewThreadsEvent, ThreadFilterBar};

/// How far beyond the viewport rows are laid out.
const OVERDRAW_ROWS: f32 = 10.;

/// A conversation's timeline items, oldest first, shared with the value that holds them (a
/// scope's pull request or issue): cloning is a reference count, never a copy of the bodies.
#[derive(Clone)]
pub struct TimelineItems {
    owner: Arc<dyn ItemsOf>,
}

/// Something holding a slice of timeline items.
trait ItemsOf {
    fn items(&self) -> &[TimelineItem];
}

/// A shared value and where its items are in it.
struct Projected<T> {
    owner: Arc<T>,
    project: fn(&T) -> &[TimelineItem],
}

impl<T> ItemsOf for Projected<T> {
    fn items(&self) -> &[TimelineItem] {
        (self.project)(&self.owner)
    }
}

impl ItemsOf for Vec<TimelineItem> {
    fn items(&self) -> &[TimelineItem] {
        self
    }
}

impl TimelineItems {
    /// The items `project` finds in `owner`, without copying them.
    pub fn of<T: 'static>(owner: Arc<T>, project: fn(&T) -> &[TimelineItem]) -> TimelineItems {
        TimelineItems {
            owner: Arc::new(Projected { owner, project }),
        }
    }

    /// Items the caller owns (tests, measurements).
    pub fn owned(items: Vec<TimelineItem>) -> TimelineItems {
        TimelineItems {
            owner: Arc::new(items),
        }
    }

    /// The items.
    pub fn as_slice(&self) -> &[TimelineItem] {
        self.owner.items()
    }
}

impl std::fmt::Debug for TimelineItems {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TimelineItems")
            .field("len", &self.as_slice().len())
            .finish()
    }
}

impl Default for TimelineItems {
    fn default() -> Self {
        TimelineItems::owned(Vec::new())
    }
}

impl std::ops::Deref for TimelineItems {
    type Target = [TimelineItem];

    fn deref(&self) -> &[TimelineItem] {
        self.as_slice()
    }
}

/// What the user did in the timeline. The screen turns each into a write.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TimelineEvent {
    /// Add (`add`) or remove the viewer's reaction on the description, a comment or a
    /// review, named by node id.
    React {
        /// The node id.
        subject: String,
        /// Which reaction.
        content: ReactionContent,
        /// Add or remove.
        add: bool,
    },
    /// Replace the description with this body, saved from the inline editor.
    EditDescription(String),
    /// Replace a comment's body, saved from the inline editor.
    EditComment {
        /// The comment's REST id.
        id: u64,
        /// The new body.
        body: String,
    },
    /// A task-list checkbox was flipped in the description (`comment` is `None`) or a
    /// comment. The screen sends it with `toggle_pull_task` or `toggle_issue_task`, which
    /// make the change on the body GitHub has now rather than sending `toggled` as it is.
    ToggleTask {
        /// The comment's REST id, or `None` for the description.
        comment: Option<u64>,
        /// The body as the user saw it.
        seen: String,
        /// `seen` with the checkbox flipped (exactly one character differs).
        toggled: String,
    },
    /// Delete a comment, once the card asked "Delete this comment?" and got yes.
    DeleteComment {
        /// The comment's REST id.
        id: u64,
    },
    /// Hide a comment as `reason`.
    HideComment {
        /// The comment's node id.
        node: String,
        /// Why.
        reason: HideReason,
    },
    /// Dismiss a review, once its dialog got the message GitHub requires.
    DismissReview {
        /// The review's node id.
        review: String,
        /// Why, shown in the review's place.
        message: String,
    },
}

/// What the inline editor is editing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EditTarget {
    Description,
    /// A comment, by REST id.
    Comment(u64),
}

struct Editing {
    target: EditTarget,
    editor: Entity<TextArea>,
}

/// A body's parsed Markdown and the hash of the text it was parsed from.
struct Parsed {
    hash: u64,
    rendered: Rendered,
}

/// A review comment's highlighted snippet and the hash of the path and hunk it came from.
struct Snippet {
    hash: u64,
    lines: Arc<[SnippetLine]>,
}

/// A pull request's or an issue's conversation, scrolling on its own. Build it once per
/// screen, then call [`Timeline::set_content`] whenever the conversation changes.
pub struct Timeline {
    repo: RemoteRepo,
    link: LinkContext,
    /// The description, shared so drawing it copies nothing.
    description: Option<Arc<Comment>>,
    items: TimelineItems,
    /// Every row of the conversation.
    rows: Vec<Row>,
    /// The rows the list holds: the leading rows whose bodies are parsed (module docs).
    shown_rows: Vec<Row>,
    /// Whether the list holds the footer after `shown_rows` (only once every row shows).
    footer_shown: bool,
    expanded: HashSet<usize>,
    list: ListState,
    /// Parsed bodies by node id.
    parsed: HashMap<String, Parsed>,
    parse_task: Option<Task<()>>,
    /// Highlighted diff snippets by review comment node id.
    snippets: HashMap<String, Snippet>,
    snippet_task: Option<Task<()>>,
    footer: Option<AnyView>,
    /// Drawn under the footer in the same row: the metadata column on a narrow page.
    footer_below: Option<AnyView>,
    /// Where Quote reply writes when the footer is not the composer itself (a pull request's
    /// footer holds the merge box too).
    quote_composer: Option<Entity<Composer>>,
    /// Timeline rows drawn so far (not the footer), for the speed guards.
    rows_drawn: usize,
    /// Rows next to the viewport laid out before they scroll in.
    lookahead: Lookahead,
    /// The pull request's review threads, drawn in place of their inline comments.
    threads: Option<Entity<ReviewThreads>>,
    /// Whether the threads have read their cache: until then a review with inline comments
    /// waits, so cached threads draw in its first frame.
    threads_loaded: bool,
    /// Redraws when the threads change; replaced with the threads.
    threads_events: Option<Subscription>,
    /// The thread filters above the list, made at the first render that has threads.
    thread_filters: Option<Entity<ThreadFilterBar>>,
    /// The thread each review comment belongs to (comment node id → thread node id).
    thread_of: HashMap<String, String>,
    /// Where each thread drawn in the last frame was, by thread node id.
    thread_bounds: Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
    /// The thread `N` or `Shift+N` last went to.
    thread_cursor: Option<String>,
    /// The node id whose add-reaction popover is open.
    reaction_picker: Option<String>,
    editing: Option<Editing>,
    /// The node id whose more menu is open, and the menu.
    menu: Option<(String, Entity<Menu>, Subscription)>,
    /// The comment (node id, REST id) whose card asks "Delete this comment?".
    confirming_delete: Option<(String, u64)>,
    /// The comment (node id) whose edit history is open (`conversation::edits`).
    edit_history: Option<String>,
    /// [`Timeline::scroll_to_end`] was asked before there was content to scroll.
    end_pending: bool,
    /// The footer row's measurements for [`Timeline::reveal_composer`] (`reveal`).
    footer_extent: reveal::FooterExtent,
    /// Follows the footer's composer asking to be scrolled into view (`reveal`).
    composer_reveal: Option<Subscription>,
    /// The open find field and its search (`find`).
    find: Option<find::FindBar>,
    /// Whether the viewer may dismiss approvals and change requests (write access to the
    /// repository; [`Timeline::set_can_dismiss_reviews`]).
    dismissals: Dismissals,
}

/// Whether review cards offer "Dismiss review…" ([`Timeline::set_can_dismiss_reviews`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dismissals {
    Hidden,
    Offered,
}

impl EventEmitter<TimelineEvent> for Timeline {}

impl std::fmt::Debug for Timeline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Timeline")
            .field("repo", &self.repo)
            .field("items", &self.items.len())
            .field("rows", &self.rows.len())
            .field("shown_rows", &self.shown_rows.len())
            .finish_non_exhaustive()
    }
}

impl Timeline {
    /// An empty timeline of a conversation in `repo` (mentions and `#123` link into it).
    pub fn new(repo: RemoteRepo, _window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        // A new density, font or size changes every row's height: measure them all again.
        crate::settings::on_row_metrics_change(cx, |timeline, cx| {
            timeline.lookahead.forget();
            crate::settings::forget_row_heights(&timeline.list);
            // Rows not drawn yet are hinted at the new density's estimate again.
            let hint = timeline.height_hint(&timeline.shown_rows);
            let _hinted = timeline.list.clone().with_uniform_item_height(hint);
            cx.notify();
        });
        let overdraw = metrics::ROW_HEIGHT * OVERDRAW_ROWS;
        Self {
            link: LinkContext::from(&repo),
            repo,
            description: None,
            items: TimelineItems::default(),
            rows: Vec::new(),
            shown_rows: Vec::new(),
            footer_shown: false,
            expanded: HashSet::new(),
            list: ListState::new(0, ListAlignment::Top, overdraw),
            parsed: HashMap::new(),
            parse_task: None,
            snippets: HashMap::new(),
            snippet_task: None,
            footer: None,
            footer_below: None,
            quote_composer: None,
            rows_drawn: 0,
            lookahead: Lookahead::default(),
            threads: None,
            threads_loaded: true,
            threads_events: None,
            thread_filters: None,
            thread_of: HashMap::new(),
            thread_bounds: Rc::default(),
            thread_cursor: None,
            reaction_picker: None,
            editing: None,
            confirming_delete: None,
            edit_history: None,
            menu: None,
            end_pending: false,
            footer_extent: reveal::FooterExtent::default(),
            composer_reveal: None,
            find: None,
            dismissals: Dismissals::Hidden,
        }
    }

    /// Shows `description` (the opening post: the pull request's or issue's body as a
    /// comment whose `id` is the subject's node id) and `items`, oldest first. Keeps the
    /// scroll position, the expanded event runs and an open editor.
    pub fn set_content(
        &mut self,
        description: Comment,
        items: TimelineItems,
        cx: &mut Context<'_, Self>,
    ) {
        self.description = Some(Arc::new(description));
        self.items = items;
        self.parse_bodies(cx);
        self.highlight_snippets(cx);
        self.rows = rows::rows(&self.items, &self.expanded);
        self.sync_list();
        cx.notify();
    }

    /// Puts `footer` (usually the composer) after the last item, scrolling with the
    /// timeline. It shows once every row does, and stays while rows added later are parsed.
    ///
    /// Changing it measures only the footer's row again: the timeline's rows keep their
    /// measured heights and the scroll position stays.
    pub fn set_footer(&mut self, footer: Option<AnyView>, cx: &mut Context<'_, Self>) {
        self.footer = footer;
        self.remeasure_footer();
        self.sync_list();
        self.watch_composer(cx);
        cx.notify();
    }

    /// Puts `below` under the footer, in the same row, so it scrolls with the timeline: the
    /// metadata column on a page too narrow for it beside the timeline. Shows only
    /// with a footer. Like [`Timeline::set_footer`], it measures only that row again.
    pub fn set_footer_below(&mut self, below: Option<AnyView>, cx: &mut Context<'_, Self>) {
        if self.footer_below.as_ref().map(AnyView::entity_id)
            == below.as_ref().map(AnyView::entity_id)
        {
            return;
        }
        self.footer_below = below;
        self.remeasure_footer();
        cx.notify();
    }

    /// Draws the review comments of `threads` as their threads (module docs); `None` draws
    /// them as plain comments again.
    pub fn set_threads(
        &mut self,
        threads: Option<Entity<ReviewThreads>>,
        cx: &mut Context<'_, Self>,
    ) {
        let events = threads.as_ref().map(|threads| {
            cx.subscribe(threads, |this, threads, event: &ReviewThreadsEvent, cx| {
                let ReviewThreadsEvent::Changed(ids) = event;
                this.index_threads(cx);
                this.remeasure_threads(ids);
                if !this.threads_loaded && threads.read(cx).loaded() {
                    this.threads_loaded = true;
                    this.sync_list();
                }
                cx.notify();
            })
        });
        // The old threads' subscription ends here.
        drop(std::mem::replace(&mut self.threads_events, events));
        self.threads_loaded = threads
            .as_ref()
            .is_none_or(|threads| threads.read(cx).loaded());
        self.threads = threads;
        self.thread_filters = None;
        self.sync_list();
        self.index_threads(cx);
        self.remeasure_threads(&[]);
        self.find_again(cx);
        cx.notify();
    }

    /// The review threads drawn in the timeline, if any.
    pub fn threads(&self) -> Option<&Entity<ReviewThreads>> {
        self.threads.as_ref()
    }

    /// Scrolls to the next review thread (`forward`) or the previous one, in timeline order,
    /// and returns its node id; `None` when there is none that way. The thread lands at the
    /// top of the viewport in the next frame when its row was drawn in the last one, else the
    /// row's top does (revealing a row never measured would trust its estimated height and
    /// could leave the thread under the viewport).
    pub fn walk_threads(&mut self, forward: bool, cx: &mut Context<'_, Self>) -> Option<String> {
        let order = self.thread_order(cx);
        let next = match self
            .thread_cursor
            .as_ref()
            .and_then(|cursor| order.iter().position(|(id, _)| id == cursor))
        {
            Some(at) if forward => order.get(at + 1),
            Some(at) => at.checked_sub(1).and_then(|at| order.get(at)),
            None if forward => order.first(),
            None => order.last(),
        }?
        .clone();
        let (id, row) = next;
        let offset = self
            .thread_bounds
            .borrow()
            .get(&id)
            .copied()
            .and_then(|thread| {
                let row_bounds = self.list.bounds_for_item(row)?;
                Some((thread.top() - row_bounds.top()).max(Pixels::ZERO))
            });
        self.list.scroll_to(ListOffset {
            item_ix: row,
            offset_in_item: offset.unwrap_or(Pixels::ZERO),
        });
        self.thread_cursor = Some(id.clone());
        cx.notify();
        Some(id)
    }

    /// Every thread the shown rows draw (that the threads' filter shows), in timeline order,
    /// with its row.
    fn thread_order(&self, cx: &App) -> Vec<(String, usize)> {
        let Some(threads) = self.threads.as_ref().map(|threads| threads.read(cx)) else {
            return Vec::new();
        };
        let mut seen = HashSet::new();
        let mut order = Vec::new();
        for (index, row) in self.shown_rows.iter().enumerate() {
            let Row::Review(item) = row else { continue };
            let Some(TimelineItem::Review(review)) = self.items.get(*item) else {
                continue;
            };
            for comment in &review.comments {
                if let Some(thread) = self.thread_of.get(&comment.id)
                    && threads.shows(thread)
                    && seen.insert(thread.as_str())
                {
                    order.push((thread.clone(), index));
                }
            }
        }
        order
    }

    /// Rebuilds the comment → thread index from the threads.
    fn index_threads(&mut self, cx: &Context<'_, Self>) {
        self.thread_of.clear();
        let Some(threads) = self
            .threads
            .as_ref()
            .and_then(|threads| threads.read(cx).threads())
        else {
            return;
        };
        for thread in &threads.threads {
            for comment in &thread.comments {
                self.thread_of.insert(comment.id.clone(), thread.id.clone());
            }
        }
    }

    /// Marks for measuring again the shown review rows holding any of `ids` (every review
    /// row when `ids` is empty).
    fn remeasure_threads(&mut self, ids: &[String]) {
        let mut holding = Vec::new();
        for (index, row) in self.shown_rows.iter().enumerate() {
            let Row::Review(item) = row else { continue };
            let Some(TimelineItem::Review(review)) = self.items.get(*item) else {
                continue;
            };
            let holds = ids.is_empty()
                || review.comments.iter().any(|comment| {
                    self.thread_of
                        .get(&comment.id)
                        .is_some_and(|thread| ids.contains(thread))
                });
            if holds {
                holding.push(index);
            }
        }
        for index in holding {
            self.remeasure_rows(index..index + 1);
        }
    }

    /// Quotes `body` (a comment's Markdown) into the composer at the timeline's end (the
    /// footer, when it is the shared [`Composer`]) after what is already written, focuses it
    /// and scrolls it into view ([`Timeline::reveal_composer`]). Returns whether there was a composer to quote into.
    pub fn quote_reply(
        &mut self,
        body: &str,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> bool {
        let Some(composer) = self.quote_target() else {
            return false;
        };
        let quote = quoted(body);
        composer.update(cx, |composer, cx| {
            let written = composer.take_text(cx);
            let text = if written.trim().is_empty() {
                quote
            } else {
                format!("{}\n\n{quote}", written.trim_end())
            };
            composer.restore(&text, cx);
        });
        window.focus(&composer.focus_handle(cx), cx);
        self.reveal_composer(cx);
        true
    }

    /// Offers "Dismiss review…" on approvals and change requests when `allowed` (the viewer
    /// has write access to the repository); a timeline starts without it.
    pub fn set_can_dismiss_reviews(&mut self, allowed: bool, cx: &mut Context<'_, Self>) {
        let dismissals = if allowed {
            Dismissals::Offered
        } else {
            Dismissals::Hidden
        };
        if self.dismissals != dismissals {
            self.dismissals = dismissals;
            self.lookahead.forget();
            self.list.remeasure();
            cx.notify();
        }
    }

    /// Sets the composer Quote reply writes into, for a footer that is more than the composer.
    pub fn set_quote_composer(
        &mut self,
        composer: Option<Entity<Composer>>,
        cx: &mut Context<'_, Self>,
    ) {
        self.quote_composer = composer;
        self.watch_composer(cx);
    }

    /// The composer a quote reply goes into: the one set, else the footer when it is one.
    fn quote_target(&self) -> Option<Entity<Composer>> {
        self.quote_composer
            .clone()
            .or_else(|| self.footer.clone()?.downcast::<Composer>().ok())
    }

    /// The view drawn under the footer, if any.
    pub fn footer_below(&self) -> Option<&AnyView> {
        self.footer_below.as_ref()
    }

    /// How many timeline rows (not the footer) have been drawn since the timeline was made:
    /// what the speed guards count to show a change drew no row it did not have to.
    pub fn rows_drawn(&self) -> usize {
        self.rows_drawn
    }

    /// How many rows have been laid out ahead of the viewport since the timeline was made
    /// (`lookahead`), for the speed guards.
    pub fn rows_laid_out_ahead(&self) -> usize {
        self.lookahead.laid_out()
    }

    /// How far the timeline scrolls in all, as its scrollbar sees it: measured rows at their
    /// heights and the rest at their hint (`estimate`).
    pub fn scroll_extent(&self) -> Pixels {
        self.list.max_offset_for_scrollbar().y
    }

    /// How far the timeline is scrolled down, as its scrollbar sees it.
    pub fn scroll_offset(&self) -> Pixels {
        -self.list.scroll_px_offset_for_scrollbar().y
    }

    /// Marks `rows` for measuring again, and for laying out ahead again.
    fn remeasure_rows(&mut self, rows: std::ops::Range<usize>) {
        self.lookahead.forget_rows(rows.clone());
        self.list.remeasure_items(rows);
    }

    /// Marks the footer's row for measuring again, if the list holds it.
    fn remeasure_footer(&mut self) {
        if self.footer_shown {
            let count = self.shown_rows.len();
            self.remeasure_rows(count..count + 1);
        }
    }

    /// Opens or closes the edit history of comment `id` (a GraphQL node id: the description's
    /// or a comment's), as a click on its "edited" marker does: opening reads the
    /// history unless this run already has. Nothing happens for a comment not shown. Returns
    /// whether the history is open now.
    pub fn toggle_edit_history(&mut self, id: &str, cx: &mut Context<'_, Self>) -> bool {
        if self.edit_history.as_deref() == Some(id) {
            self.edit_history = None;
            cx.notify();
            return false;
        }
        let body = self
            .description
            .iter()
            .map(AsRef::as_ref)
            .chain(self.items.iter().filter_map(|item| match item {
                TimelineItem::Comment(comment) => Some(comment),
                TimelineItem::Review(_) | TimelineItem::Commit(_) | TimelineItem::Event(_) => None,
            }))
            .find(|comment| comment.id == id)
            .map(|comment| comment.body.clone());
        let Some(body) = body else {
            return false;
        };
        super::edits::load(&self.repo, id, &body, cx);
        self.edit_history = Some(id.to_owned());
        cx.notify();
        true
    }

    /// Scrolls to the end, where the composer is; before the content arrives, once it does.
    pub fn scroll_to_end(&mut self, cx: &mut Context<'_, Self>) {
        self.end_pending = !self.complete();
        self.list.scroll_to_end();
        cx.notify();
    }

    /// Whether every row shows: no body is still being parsed for the first time.
    fn complete(&self) -> bool {
        !self.rows.is_empty() && self.shown_rows.len() == self.rows.len()
    }

    /// Updates the list in place to hold the leading rows whose bodies are parsed (and the
    /// footer once that is all of them). Rows before the first difference keep their
    /// measured heights, so the scroll position stays.
    fn sync_list(&mut self) {
        let ready = self
            .rows
            .iter()
            .take_while(|row| self.row_parsed(row))
            .count();
        let shown: Vec<Row> = self.rows.iter().take(ready).cloned().collect();
        // The footer shows once every row does, then stays while rows added later are parsed:
        // taking it out would take the composer out from under the keyboard (a posted comment
        // or a poll's new one), and the shell would move the focus elsewhere.
        let footer = self.footer.is_some()
            && !self.rows.is_empty()
            && (ready == self.rows.len() || self.footer_shown);
        let common = self
            .shown_rows
            .iter()
            .zip(&shown)
            .take_while(|(old, new)| old == new)
            .count();
        let old_count = self.shown_rows.len() + usize::from(self.footer_shown);
        let new_count = shown.len() + usize::from(footer);
        if old_count == 0 {
            // A splice inserts before the scroll anchor at row 0 and so moves the anchor past
            // the new rows; a timeline that showed nothing starts at its top.
            self.list.reset(new_count);
        } else {
            self.list.splice(common..old_count, new_count - common);
        }
        self.lookahead.forget_rows(common..usize::MAX);
        // Rows not yet drawn get a height hint, so the scrollbar spans the whole timeline.
        // GPUI's hint forgets every measured height (each row is laid out again when next in
        // view), so it is given only when rows were added: a changed footer, a poll that
        // changed nothing or an edited body keep every other row's measurement.
        if new_count > old_count {
            let hint = self.height_hint(shown.get(common..).unwrap_or_default());
            let _hinted = self.list.clone().with_uniform_item_height(hint);
        }
        self.shown_rows = shown;
        self.footer_shown = footer;
        if self.end_pending && self.complete() {
            self.end_pending = false;
            self.list.scroll_to_end();
        }
    }

    /// Whether every body `row` draws has been parsed (an older parse of a body that changed
    /// counts: it shows until the new one is ready).
    fn row_parsed(&self, row: &Row) -> bool {
        let parsed = |id: &str| self.parsed.contains_key(id);
        match row {
            Row::Description => self
                .description
                .as_ref()
                .is_none_or(|description| parsed(&description.id)),
            Row::Comment(item) => match self.items.get(*item) {
                Some(TimelineItem::Comment(comment)) => parsed(&comment.id),
                _ => true,
            },
            Row::Review(item) => match self.items.get(*item) {
                Some(TimelineItem::Review(review)) => {
                    (self.threads_loaded || review.comments.is_empty())
                        && parsed(&review.id)
                        && review.comments.iter().all(|comment| {
                            parsed(&comment.id) && self.snippets.contains_key(&comment.id)
                        })
                }
                _ => true,
            },
            Row::Commits(_) | Row::Event(_) | Row::Condensed(_) | Row::Collapsed { .. } => true,
        }
    }

    /// Expands a collapsed run of events.
    fn expand(&mut self, run: usize, cx: &mut Context<'_, Self>) {
        self.expanded.insert(run);
        self.rows = rows::rows(&self.items, &self.expanded);
        self.sync_list();
        cx.notify();
    }

    /// Calls `visit` with every body the timeline draws, top first: its node id, its text,
    /// GitHub's rendering of it to HTML (empty for a comment that is still being sent) and,
    /// for a review comment, the file it is on.
    fn each_body(&self, mut visit: impl FnMut(&str, &str, &str, Option<&str>)) {
        if let Some(description) = &self.description {
            visit(
                &description.id,
                &description.body,
                &description.body_html,
                None,
            );
        }
        for item in self.items.iter() {
            match item {
                TimelineItem::Comment(comment) => {
                    visit(&comment.id, &comment.body, &comment.body_html, None);
                }
                TimelineItem::Review(review) => {
                    visit(&review.id, &review.body, &review.body_html, None);
                    for comment in &review.comments {
                        let path = Some(comment.path.as_str());
                        visit(&comment.id, &comment.body, &comment.body_html, path);
                    }
                }
                TimelineItem::Commit(_) | TimelineItem::Event(_) => {}
            }
        }
    }

    /// Parses the bodies that are new or changed, on the background executor, and applies
    /// each as soon as it is ready, top first (module docs, "Nothing jumps"). Only those
    /// bodies are copied; the rest are compared by a hash of the shared text. Bodies come
    /// from GitHub with their rendered HTML, so their images load through GitHub's image
    /// proxy (`markdown::render_with_html`); a body whose HTML arrives later is parsed again.
    fn parse_bodies(&mut self, cx: &mut Context<'_, Self>) {
        let mut changed: Vec<(String, u64, String, String, Option<String>)> = Vec::new();
        self.each_body(|id, body, html, path| {
            let hash = hash_of(&(body, html));
            let known = self
                .parsed
                .get(id)
                .is_some_and(|parsed| parsed.hash == hash);
            if !known {
                let path = path.map(str::to_owned);
                changed.push((id.to_owned(), hash, body.to_owned(), html.to_owned(), path));
            }
        });
        if changed.is_empty() {
            return;
        }
        let pending: Vec<(String, u64, Task<Rendered>)> = changed
            .into_iter()
            .map(|(id, hash, body, html, path)| {
                let link = self.link.clone();
                let task = match path {
                    Some(path) => markdown::render_review_comment(body, html, link, &path, cx),
                    None => markdown::render_with_html(body, html, link, cx),
                };
                (id, hash, task)
            })
            .collect();
        let previous = self.parse_task.take();
        self.parse_task = Some(cx.spawn(async move |this, cx| {
            if let Some(previous) = previous {
                previous.await;
            }
            // The tasks run in parallel; results are applied in order, the next one waited
            // for and every one after it that is already done taken with it (module docs).
            let mut pending = pending.into_iter().peekable();
            while let Some((id, hash, task)) = pending.next() {
                let mut batch = vec![(id, hash, task.await)];
                while let Some(rendered) = pending
                    .peek_mut()
                    .and_then(|(_, _, task)| task.now_or_never())
                {
                    if let Some((id, hash, _)) = pending.next() {
                        batch.push((id, hash, rendered));
                    }
                }
                let applied = this.update(cx, |this, cx| this.apply_parsed(batch, cx));
                if applied.is_err() {
                    return;
                }
            }
        }));
    }

    /// Highlights the diff snippet of every review comment whose path or hunk changed, off
    /// the UI thread, all in one task (snippets are a few lines each).
    fn highlight_snippets(&mut self, cx: &mut Context<'_, Self>) {
        let mut changed: Vec<(String, u64, String, String)> = Vec::new();
        for item in self.items.iter() {
            let TimelineItem::Review(review) = item else {
                continue;
            };
            for comment in &review.comments {
                let hash = hash_of(&(&comment.path, &comment.diff_hunk));
                let known = self
                    .snippets
                    .get(&comment.id)
                    .is_some_and(|snippet| snippet.hash == hash);
                if !known {
                    changed.push((
                        comment.id.clone(),
                        hash,
                        comment.path.clone(),
                        comment.diff_hunk.clone(),
                    ));
                }
            }
        }
        if changed.is_empty() {
            return;
        }
        let highlighted = cx.background_spawn(async move {
            changed
                .into_iter()
                .map(|(id, hash, path, hunk)| {
                    let lines: Arc<[SnippetLine]> =
                        snippet_lines(&path, &hunk, cards::SNIPPET_LINES).into();
                    (id, Snippet { hash, lines })
                })
                .collect::<Vec<_>>()
        });
        let previous = self.snippet_task.take();
        self.snippet_task = Some(cx.spawn(async move |this, cx| {
            if let Some(previous) = previous {
                previous.await;
            }
            let highlighted = highlighted.await;
            this.update(cx, |this, cx| {
                for (id, snippet) in highlighted {
                    let replaced = this.snippets.insert(id.clone(), snippet).is_some();
                    // A changed hunk may have another number of lines: measure its row again.
                    if replaced
                        && let Some(index) = this
                            .shown_rows
                            .iter()
                            .position(|row| this.row_draws(row, &id))
                    {
                        this.remeasure_rows(index..index + 1);
                    }
                }
                this.sync_list();
                cx.notify();
            })
            .ok();
        }));
    }

    /// The highlighted snippet of review comment `id`, once ready.
    pub fn snippet(&self, id: &str) -> Option<&[SnippetLine]> {
        self.snippets.get(id).map(|snippet| &*snippet.lines)
    }

    /// Keeps parsed bodies (`(id, hash, rendered)`, top first): new bodies may let more rows
    /// show; a changed one is measured again where it shows. One notify for the batch.
    fn apply_parsed(&mut self, batch: Vec<(String, u64, Rendered)>, cx: &mut Context<'_, Self>) {
        let mut added = false;
        for (id, hash, rendered) in batch {
            let replaced = self
                .parsed
                .insert(id.clone(), Parsed { hash, rendered })
                .is_some();
            if !replaced {
                added = true;
            } else if let Some(index) = self
                .shown_rows
                .iter()
                .position(|row| self.row_draws(row, &id))
            {
                self.remeasure_rows(index..index + 1);
            }
        }
        if added {
            self.sync_list();
        }
        self.find_again(cx);
        cx.notify();
    }

    /// Whether `row` draws the body of node `id`.
    fn row_draws(&self, row: &Row, id: &str) -> bool {
        match row {
            Row::Description => self
                .description
                .as_ref()
                .is_some_and(|description| description.id == id),
            Row::Comment(item) => matches!(
                self.items.get(*item),
                Some(TimelineItem::Comment(comment)) if comment.id == id
            ),
            Row::Review(item) => matches!(
                self.items.get(*item),
                Some(TimelineItem::Review(review))
                    if review.id == id || review.comments.iter().any(|comment| comment.id == id)
            ),
            Row::Commits(_) | Row::Event(_) | Row::Condensed(_) | Row::Collapsed { .. } => false,
        }
    }

    /// The parsed body of node `id`, once it is ready.
    fn rendered(&self, id: &str) -> Option<Rendered> {
        self.parsed.get(id).map(|parsed| parsed.rendered.clone())
    }

    /// How many rows show now (the rest wait for their bodies; module docs).
    pub fn shown_row_count(&self) -> usize {
        self.shown_rows.len()
    }

    /// How many rows the conversation has.
    pub fn row_count(&self) -> usize {
        self.rows.len()
    }

    fn set_reaction_picker(&mut self, subject: Option<String>, cx: &mut Context<'_, Self>) {
        self.reaction_picker = subject;
        self.lookahead.forget();
        self.list.remeasure();
        cx.notify();
    }

    /// The text of what `target` edits.
    fn body_of(&self, target: EditTarget) -> Option<String> {
        match target {
            EditTarget::Description => self.description.as_ref().map(|d| d.body.clone()),
            EditTarget::Comment(id) => self.items.iter().find_map(|item| match item {
                TimelineItem::Comment(comment) if comment.database_id == Some(id) => {
                    Some(comment.body.clone())
                }
                _ => None,
            }),
        }
    }

    /// Opens the inline editor on `target`, with its body.
    fn start_editing(
        &mut self,
        target: EditTarget,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(body) = self.body_of(target) else {
            return;
        };
        let editor = cx.new(|cx| TextArea::new(cx).with_text(&body).rows(4, 20));
        editor.focus_handle(cx).focus(window, cx);
        self.editing = Some(Editing { target, editor });
        self.lookahead.forget();
        self.list.remeasure();
        cx.notify();
    }

    fn cancel_editing(&mut self, cx: &mut Context<'_, Self>) {
        self.editing = None;
        self.lookahead.forget();
        self.list.remeasure();
        cx.notify();
    }

    /// Sends the edited body (when it changed) and closes the editor.
    fn save_editing(&mut self, cx: &mut Context<'_, Self>) {
        let Some(editing) = self.editing.take() else {
            return;
        };
        let body = editing.editor.read(cx).text().to_owned();
        if self.body_of(editing.target).as_deref() != Some(body.as_str()) {
            cx.emit(edit_event(editing.target, body));
        }
        self.lookahead.forget();
        self.list.remeasure();
        cx.notify();
    }

    /// Flips the task checkbox at `offset` of `target`'s body and asks the screen to send it.
    fn toggle_task(&mut self, target: EditTarget, offset: usize, cx: &mut Context<'_, Self>) {
        let Some(seen) = self.body_of(target) else {
            return;
        };
        if let Some(toggled) = lycoris_markdown::toggle_task(&seen, offset) {
            let comment = match target {
                EditTarget::Description => None,
                EditTarget::Comment(id) => Some(id),
            };
            cx.emit(TimelineEvent::ToggleTask {
                comment,
                seen,
                toggled,
            });
        }
    }

    /// Whether code draws ligatures (the appearance setting).
    fn ligatures(cx: &Context<'_, Self>) -> bool {
        cx.try_global::<AppState>()
            .is_some_and(|state| state.settings.read(cx).settings().appearance.ligatures)
    }
}

fn edit_event(target: EditTarget, body: String) -> TimelineEvent {
    match target {
        EditTarget::Description => TimelineEvent::EditDescription(body),
        EditTarget::Comment(id) => TimelineEvent::EditComment { id, body },
    }
}

/// A fingerprint of what a body was parsed from, to tell when it changed.
fn hash_of(value: &impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

impl Render for Timeline {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        self.lookahead.begin_frame();
        self.settle_find(window);
        self.settle_reveal(window);
        let find_bar = self.find_bar(cx);
        let thread_filters = self.thread_filters(window, cx);
        let rows = list(
            self.list.clone(),
            cx.processor(|this, index: usize, window, cx| this.render_row(index, window, cx)),
        )
        .size_full();
        // Prepainted after the list, so it knows which rows the list drew (`lookahead`).
        let this = cx.entity();
        let painter = this.clone();
        let ahead = canvas(
            move |bounds, window, cx| {
                this.update(cx, |this, cx| this.look_ahead(bounds, window, cx));
            },
            move |_, (), window, cx| {
                painter.update(cx, |this, _| this.prepare_glyphs(window));
            },
        )
        .absolute()
        .size_full();
        let timeline = div()
            .relative()
            .size_full()
            .child(rows)
            .child(ahead)
            // Always shown while the timeline overflows: a long conversation is dragged
            // through, not only wheeled (`estimate` sizes it before rows are measured).
            .child(
                ScrollbarOverlay::for_list("timeline-scrollbar", self.list.clone()).persistent(),
            );
        if find_bar.is_none() && thread_filters.is_none() {
            return timeline;
        }
        div()
            .size_full()
            .flex()
            .flex_col()
            .children(find_bar)
            // The bar starts on the page column, as the tabs above it do.
            .children(thread_filters.map(|bar| div().flex_none().py_1().child(bar)))
            .child(div().flex_1().min_h_0().child(timeline))
    }
}

impl Timeline {
    /// The thread filter bar, once the pull request has review threads (made on first use).
    fn thread_filters(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Option<Entity<ThreadFilterBar>> {
        let threads = self.threads.clone()?;
        if threads
            .read(cx)
            .threads()
            .is_none_or(|all| all.threads.is_empty())
        {
            return None;
        }
        Some(
            self.thread_filters
                .get_or_insert_with(|| {
                    cx.new(|cx| {
                        ThreadFilterBar::new("timeline-threads", threads, window, cx).flush()
                    })
                })
                .clone(),
        )
    }
}

/// `body` as a Markdown quote ("> " before every line, ">" alone on blank ones), followed by
/// a blank line for the reply, as GitHub's "Quote reply" writes it.
pub(crate) fn quoted(body: &str) -> String {
    let mut quote: String = body
        .trim_end()
        .lines()
        .map(|line| {
            if line.trim().is_empty() {
                ">".to_owned()
            } else {
                format!("> {line}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    quote.push_str("\n\n");
    quote
}

#[cfg(test)]
mod tests {
    use super::quoted;

    #[test]
    fn a_quote_marks_every_line_and_leaves_a_line_for_the_reply() {
        assert_eq!(
            quoted("Should this cap?\n\nIt grows fast.\n"),
            "> Should this cap?\n>\n> It grows fast.\n\n"
        );
        assert_eq!(quoted("> nested"), "> > nested\n\n");
    }
}
