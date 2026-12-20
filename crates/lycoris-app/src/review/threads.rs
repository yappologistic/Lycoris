//! A pull request's review threads for the views that draw them: the
//! [`ReviewThreads`] entity holds the threads' scope and everything drawing them needs (parsed
//! bodies, highlighted hunks, which threads are open, open menus), and [`ReviewThreadBlock`]
//! draws one thread from it, in the conversation timeline and in the Files tab's annotation
//! rows alike.
//!
//! ```text
//! let threads = cx.new(|cx| ReviewThreads::new(repo.clone(), number, window, cx));
//! threads.update(cx, |threads, cx| threads.set_shown(true, cx)); // with the detail's scope
//! // In a render: one thread, wherever it goes.
//! ReviewThreadBlock::new(&threads, thread_id)
//! // Hosts that measure rows remeasure the ones whose threads changed:
//! cx.subscribe(&threads, |host, _, ReviewThreadsEvent::Changed(ids), cx| …);
//! ```
//!
//! # Behaviour
//!
//! - **Open and resolved.** Open threads show whole. Resolved ones fold to their header
//!   ("Resolved by …") until the user opens them, as on GitHub; resolving folds a thread and
//!   unresolving opens it.
//! - **Outdated.** An outdated thread shows against the line it was written on, with the hunk
//!   as it was then (the opening comment's `diffHunk`), marked "Outdated".
//! - **Writes are optimistic.** Resolve, unresolve, hide, unhide, delete and reactions show in
//!   the same frame ([`ScopeSync::write`]) and roll back with an inline message if GitHub
//!   refuses. Delete asks once, in place, before anything is sent.
//! - **Reply.** The reply field is the review composer's ([`ReviewThreads::set_reply_field`],
//!   built by [`reply_composers`], which keeps each thread's unsent reply): until one is set,
//!   threads show no Reply control.
//! - **Suggestions.** Once the page sets the head ([`ReviewThreads::set_head`]), a
//!   comment with one suggestion block shows "Apply suggestion" ([`PullHead`], `suggest.rs`).
//! - **Filters.** [`ThreadFilter`]: unresolved, the viewer's ("mine"), outdated, and
//!   started by one reviewer, set together ([`ReviewThreads::set_filter`], or the
//!   [`ThreadFilterBar`] a host places above its threads). A host draws only the threads
//!   [`ReviewThreads::shows`]; changing the filter sends `Changed` with no ids.
//! - **Keys.** `N` and `Shift+N` ([`NextThread`], [`PreviousThread`]) walk the threads of the
//!   view holding them (the conversation: `Timeline::walk_threads`).
//!
//! # Requests
//!
//! The threads never ask GitHub on their own: no probe, no poll. The page holding the
//! conversation calls [`ReviewThreads::follow_conversation`] each time it has a new
//! conversation that shows inline review comments; the threads are read (one GraphQL read)
//! when they are older than that conversation, so they ride on the conversation's probe and
//! cost nothing while the pull request does not change, or when it has no inline comments.
//! A conversation read while the threads are being read is followed by one more read once
//! that one lands (it began before the conversation was read).
//! The cached threads show first: [`ReviewThreads::loaded`] says the cache was read, and the
//! timeline holds a review's row until then (a few milliseconds), so the threads are there
//! in its first frame.
//!
//! # Speed
//!
//! - Bodies are parsed and hunks highlighted on the background executor when the threads
//!   arrive, only for comments that are new or changed; drawing only reads the results.
//!   [`ReviewThreads::is_ready`] says when a thread can draw without anything popping in, so a
//!   host can hold its row back like the timeline holds rows whose bodies are parsing.
//! - [`ReviewThreadsEvent::Changed`] names the threads whose drawing changed, so hosts
//!   remeasure those rows only; a revalidation that changed nothing sends none. Threads that
//!   arrive with bodies to parse are told once, when they can draw, not on arrival and again
//!   when parsed; a moved head names only the threads holding a suggestion.

mod block;
mod filter_bar;
mod reply;
mod suggest;

use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher as _};
use std::rc::Rc;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use gpui::{
    AnyView, App, AppContext as _, ClipboardItem, Context, Entity, EventEmitter, SharedString,
    Subscription, Task, Window, actions,
};
use lycoris_git::RemoteRepo;
use lycoris_github::{
    CommentNodeId, HideReason, ReactionContent, ReviewThread, ReviewThreads as Threads,
    ThreadNodeId,
};
use lycoris_state::{
    ReviewThreadsScope, ScopeEvent, ScopeSync, ThreadChange, WriteError, submit_thread_change,
};
use lycoris_ui::{Menu, MenuEntry};

pub use block::{EditorAccess, ReviewThreadBlock};
pub use filter_bar::ThreadFilterBar;
pub use reply::{ReplySend, reply_composers};
pub use suggest::{PullHead, SuggestionState};

use crate::AppState;
use crate::commands::{Availability, Category, Command, CommandRegistry};
use crate::conversation::{SnippetLine, snippet_lines};
use crate::markdown::{self, LinkContext, Rendered};

actions!(
    review,
    [
        /// Goes to the next review thread (`N` in a pull request).
        NextThread,
        /// Goes to the previous review thread (`Shift+N` in a pull request).
        PreviousThread,
    ]
);

/// Registers the thread commands with the palette, offered where a view handles them.
pub fn init(cx: &mut App) {
    for command in [
        Command::new(NextThread, "Next review thread", Category::PullRequests)
            .synonyms(&["next conversation", "next comment thread"])
            .available(Availability::InFocus),
        Command::new(
            PreviousThread,
            "Previous review thread",
            Category::PullRequests,
        )
        .synonyms(&["previous conversation", "previous comment thread"])
        .available(Availability::InFocus),
    ] {
        CommandRegistry::register(command, cx);
    }
}

/// The most lines of a thread's hunk shown above it: the commented line and six before it.
pub const THREAD_SNIPPET_LINES: usize = 7;

/// Builds the reply field of one thread (the review composer), given the thread's node id.
pub type ReplyField = Rc<dyn Fn(&str, &mut Window, &mut App) -> AnyView>;

/// What changed in a [`ReviewThreads`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewThreadsEvent {
    /// The drawing of these threads changed (by node id): a host remeasures their rows. An
    /// empty list means the set of threads itself changed (added, removed, reordered).
    Changed(Vec<String>),
}

/// A thread comment's parsed body and the hash of the text it was parsed from.
struct Parsed {
    hash: u64,
    rendered: Rendered,
}

/// A thread's highlighted hunk and the hash of the path and hunk it came from.
struct Snippet {
    hash: u64,
    lines: Arc<[SnippetLine]>,
}

/// Which review threads show. Every part that is set must match; the default shows
/// every thread.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ThreadFilter {
    /// Only threads not resolved.
    pub unresolved: bool,
    /// Only threads the viewer wrote in.
    pub mine: bool,
    /// Only outdated threads (their line changed since).
    pub outdated: bool,
    /// Only threads this login started.
    pub reviewer: Option<String>,
}

impl ThreadFilter {
    /// Whether `thread` shows under the filter.
    pub fn matches(&self, thread: &ReviewThread) -> bool {
        (!self.unresolved || !thread.resolved)
            && (!self.mine || thread.viewer_commented())
            && (!self.outdated || thread.outdated)
            && self.reviewer.as_ref().is_none_or(|login| {
                started_by(thread).is_some_and(|starter| starter.eq_ignore_ascii_case(login))
            })
    }

    /// Whether the filter shows every thread.
    pub fn is_empty(&self) -> bool {
        *self == ThreadFilter::default()
    }
}

/// The login of whoever started `thread` (its first comment's author).
fn started_by(thread: &ReviewThread) -> Option<&str> {
    thread
        .comments
        .first()?
        .author
        .as_ref()
        .map(|author| author.login.as_str())
}

/// The review threads of one pull request, ready to draw. See the module docs.
pub struct ReviewThreads {
    repo: RemoteRepo,
    number: u64,
    link: LinkContext,
    sync: Entity<ScopeSync<ReviewThreadsScope>>,
    /// The scope generation last taken in.
    fed: Option<u64>,
    /// The threads shown, shared with the scope's value (an `Arc`, never copied).
    value: Option<Arc<lycoris_state::ReviewThreadsValue>>,
    /// Parsed bodies by comment node id.
    parsed: HashMap<String, Parsed>,
    /// Parsing and highlighting what the last values brought, one after the other.
    prepare_task: Option<Task<()>>,
    /// The change of a value whose threads are being prepared, told with them.
    held: Option<Vec<String>>,
    /// Highlighted hunks by thread node id.
    snippets: HashMap<String, Snippet>,
    /// Resolved threads the user opened.
    opened: HashSet<String>,
    /// Open threads the user folded.
    folded: HashSet<String>,
    /// The comment whose add-reaction popover is open.
    reaction_picker: Option<String>,
    /// The comment whose menu is open, the menu, and its dismissal.
    menu: Option<(String, Entity<Menu>, Subscription)>,
    /// The comment whose deletion waits for the user's confirmation.
    confirming_delete: Option<String>,
    /// The composer's reply field factory, and the threads whose reply field is open.
    reply_field: Option<ReplyField>,
    replies: HashMap<String, AnyView>,
    /// Why the last write on a thread failed, by thread node id, until the next one.
    errors: HashMap<String, SharedString>,
    sending: Vec<Task<()>>,
    /// Which threads show.
    filter: ThreadFilter,
    /// Where suggestions commit, and the repository that may have the head checked out.
    head: Option<PullHead>,
    local: Option<Entity<lycoris_state::RepositoryModel>>,
    /// Comments whose suggestion is being committed, and those committed.
    applying: HashSet<String>,
    applied: HashSet<String>,
    /// Whether the scope has read its cache.
    loaded: bool,
    /// A conversation that asked for the threads before the cache was read.
    follow: Option<FollowAsked>,
    /// When the conversation the threads were last read for was read.
    followed: Option<DateTime<Utc>>,
    /// A conversation read while the threads were being read: the threads are read once
    /// more when that read lands ([`ReviewThreads::follow_conversation`]).
    follow_next: Option<DateTime<Utc>>,
    _subscriptions: Vec<Subscription>,
}

/// A comment whose body is being parsed: its thread, its id, the body's hash and the parse.
type Unparsed = (String, String, u64, Task<Rendered>);

/// A conversation's ask to follow it, kept until the cache was read.
#[derive(Clone, Copy, Debug)]
struct FollowAsked {
    /// When the conversation was read; `None` when it is not known.
    read_at: Option<DateTime<Utc>>,
}

impl EventEmitter<ReviewThreadsEvent> for ReviewThreads {}

impl std::fmt::Debug for ReviewThreads {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReviewThreads")
            .field("repo", &self.repo)
            .field("number", &self.number)
            .field(
                "threads",
                &self.threads().map_or(0, |threads| threads.threads.len()),
            )
            .finish_non_exhaustive()
    }
}

impl ReviewThreads {
    /// The threads of pull request `number` of `repo`, cached data first. Hidden until its
    /// view shows it ([`ReviewThreads::set_shown`]), which revalidates them.
    pub fn new(
        repo: RemoteRepo,
        number: u64,
        _window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let context = AppState::global(cx).github.clone();
        let scope = ReviewThreadsScope::new(repo.clone(), number);
        let sync = cx.new(|cx| ScopeSync::new(scope, context, cx));
        Self::with_sync(repo, number, sync, cx)
    }

    /// The threads of `sync` (tests and measurements build the scope themselves).
    pub fn with_sync(
        repo: RemoteRepo,
        number: u64,
        sync: Entity<ScopeSync<ReviewThreadsScope>>,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let subscriptions = vec![
            cx.subscribe(&sync, Self::on_scope_event),
            cx.observe(&sync, |this, sync, cx| this.follow_once_read(&sync, cx)),
        ];
        // A value kept warm from the last time is there at once; else the cache read ends
        // with the scope's first `Changed`.
        let loaded = sync.read(cx).latest().is_some();
        let mut threads = Self {
            loaded,
            follow: None,
            followed: None,
            follow_next: None,
            link: LinkContext::from(&repo),
            repo,
            number,
            sync,
            fed: None,
            value: None,
            parsed: HashMap::new(),
            prepare_task: None,
            held: None,
            snippets: HashMap::new(),
            opened: HashSet::new(),
            folded: HashSet::new(),
            reaction_picker: None,
            menu: None,
            confirming_delete: None,
            reply_field: None,
            replies: HashMap::new(),
            errors: HashMap::new(),
            sending: Vec::new(),
            filter: ThreadFilter::default(),
            head: None,
            local: None,
            applying: HashSet::new(),
            applied: HashSet::new(),
            _subscriptions: subscriptions,
        };
        threads.feed(cx);
        threads
    }

    /// The scope the threads come from.
    pub fn sync(&self) -> &Entity<ScopeSync<ReviewThreadsScope>> {
        &self.sync
    }

    /// The pull request's number.
    pub fn number(&self) -> u64 {
        self.number
    }

    /// The threads, once cached or fetched.
    pub fn threads(&self) -> Option<&Threads> {
        self.value.as_deref().map(|value| &value.threads)
    }

    /// The thread with node id `id`.
    pub fn thread(&self, id: &str) -> Option<&ReviewThread> {
        self.threads()?.get(id)
    }

    /// Which threads show.
    pub fn filter(&self) -> &ThreadFilter {
        &self.filter
    }

    /// Shows only the threads `filter` matches; hosts measure every thread row again.
    pub fn set_filter(&mut self, filter: ThreadFilter, cx: &mut Context<'_, Self>) {
        if self.filter == filter {
            return;
        }
        self.filter = filter;
        Self::changed(Vec::new(), cx);
    }

    /// Whether thread `id` is known and shows under the filter.
    pub fn shows(&self, id: &str) -> bool {
        self.thread(id)
            .is_some_and(|thread| self.filter.matches(thread))
    }

    /// The logins that started a thread, in the order their first thread appears, once each:
    /// the choices of the "by reviewer" filter.
    pub fn reviewers(&self) -> Vec<String> {
        let mut seen = HashSet::new();
        self.threads().map_or_else(Vec::new, |threads| {
            threads
                .threads
                .iter()
                .filter_map(started_by)
                .filter(|login| seen.insert(login.to_lowercase()))
                .map(str::to_owned)
                .collect()
        })
    }

    /// Whether the cached threads were read (or there were none): until then a host holds
    /// what would draw them, so they are there in its first frame.
    pub fn loaded(&self) -> bool {
        self.loaded
    }

    /// The page has a conversation, read at `read_at`, that shows inline review comments:
    /// the threads are read again unless they were read since (module docs, "Requests").
    /// Waits for the cache read first, so cached threads as new as the conversation cost no
    /// request.
    ///
    /// A read of the threads under way began before a conversation read after it, so it may
    /// miss a comment that conversation shows: the threads are then read once more when it
    /// lands. The same conversation asking twice costs one read.
    pub fn follow_conversation(
        &mut self,
        read_at: Option<DateTime<Utc>>,
        cx: &mut Context<'_, Self>,
    ) {
        if !self.loaded {
            self.follow = Some(FollowAsked { read_at });
            return;
        }
        let sync = self.sync.read(cx);
        if sync.is_fetching() {
            if read_at.is_some_and(|read_at| self.followed.is_none_or(|known| known < read_at)) {
                self.follow_next = read_at;
            }
            return;
        }
        let stale = self.value.is_none()
            || match (sync.synced_at(), read_at) {
                (Some(threads), Some(conversation)) => threads < conversation,
                (None, _) => true,
                (Some(_), None) => false,
            };
        if stale {
            self.followed = read_at.or(self.followed);
            self.refresh(cx);
        }
    }

    /// The scope changed or ended a read: reads the threads for the conversation that was
    /// read meanwhile, if one was.
    fn follow_once_read(
        &mut self,
        sync: &Entity<ScopeSync<ReviewThreadsScope>>,
        cx: &mut Context<'_, Self>,
    ) {
        if self.follow_next.is_none() || sync.read(cx).is_fetching() {
            return;
        }
        self.followed = self.follow_next.take();
        self.refresh(cx);
    }

    /// The view started (`true`) or stopped showing the threads on their own (not following
    /// a conversation): showing them asks GitHub at once. They never poll.
    pub fn set_shown(&mut self, shown: bool, cx: &mut Context<'_, Self>) {
        self.sync.update(cx, |sync, cx| {
            sync.set_shown(shown, cx);
            if shown {
                sync.refresh(cx);
            }
        });
    }

    /// Asks GitHub for the threads again now (F5).
    pub fn refresh(&mut self, cx: &mut Context<'_, Self>) {
        self.sync.update(cx, ScopeSync::refresh);
    }

    /// Sets the review composer's reply field: threads the viewer may reply to show Reply,
    /// which opens the field built by `field` under the thread.
    pub fn set_reply_field(&mut self, field: Option<ReplyField>, cx: &mut Context<'_, Self>) {
        self.reply_field = field;
        self.replies.clear();
        Self::changed(Vec::new(), cx);
    }

    /// Whether thread `id` can draw complete: every shown body parsed and its hunk
    /// highlighted. A thread not known is not ready.
    pub fn is_ready(&self, id: &str) -> bool {
        self.thread(id).is_some_and(|thread| {
            self.snippets.contains_key(&thread.id)
                && thread.comments.iter().all(|comment| {
                    comment.minimized.is_some() || self.parsed.contains_key(&comment.id)
                })
        })
    }

    /// Whether thread `id` shows only its header: resolved and not opened, or folded.
    pub fn is_folded(&self, id: &str) -> bool {
        let Some(thread) = self.thread(id) else {
            return false;
        };
        if thread.resolved {
            !self.opened.contains(id)
        } else {
            self.folded.contains(id)
        }
    }

    /// Opens a folded thread or folds an open one.
    pub fn toggle_folded(&mut self, id: &str, cx: &mut Context<'_, Self>) {
        let resolved = self.thread(id).is_some_and(|thread| thread.resolved);
        let set = if resolved {
            &mut self.opened
        } else {
            &mut self.folded
        };
        if !set.remove(id) {
            set.insert(id.to_owned());
        }
        Self::changed(vec![id.to_owned()], cx);
    }

    /// The parsed body of comment `id`, once ready.
    fn rendered(&self, id: &str) -> Option<Rendered> {
        self.parsed.get(id).map(|parsed| parsed.rendered.clone())
    }

    /// The highlighted hunk of thread `id`, once ready.
    fn snippet(&self, id: &str) -> Option<Arc<[SnippetLine]>> {
        self.snippets.get(id).map(|snippet| snippet.lines.clone())
    }

    fn on_scope_event(
        &mut self,
        _: Entity<ScopeSync<ReviewThreadsScope>>,
        event: &ScopeEvent,
        cx: &mut Context<'_, Self>,
    ) {
        match event {
            ScopeEvent::Changed => {
                let first = !self.loaded;
                self.loaded = true;
                self.feed(cx);
                if first {
                    // Hosts holding rows until the cache was read draw them now.
                    Self::changed(Vec::new(), cx);
                    if let Some(FollowAsked { read_at }) = self.follow.take() {
                        self.follow_conversation(read_at, cx);
                    }
                }
            }
            // The thread that failed shows the message; the scope already rolled it back.
            ScopeEvent::WriteFailed { .. } => {}
        }
    }

    /// Takes in the scope's value when it changed: works out which threads draw
    /// differently, parses new bodies and highlights new hunks.
    fn feed(&mut self, cx: &mut Context<'_, Self>) {
        let sync = self.sync.read(cx);
        let generation = sync.generation();
        if self.fed == Some(generation) {
            return;
        }
        self.fed = Some(generation);
        let value = sync.latest_arc();
        let changed = changed_threads(
            self.value.as_deref().map(|value| &value.threads),
            value.as_deref().map(|value| &value.threads),
        );
        self.value = value;
        let preparing = self.prepare(cx);
        match changed {
            // Threads that are still being prepared cannot draw yet: hosts hear of the
            // change once, with what the threads draw with.
            Some(changed) if preparing => self.hold_change(changed),
            Some(changed) => Self::changed(changed, cx),
            None => {}
        }
    }

    /// Keeps a change for the `Changed` that follows the preparation under way. An empty
    /// list (the set of threads changed) stays one whatever is added to it.
    fn hold_change(&mut self, changed: Vec<String>) {
        self.held = Some(match self.held.take() {
            Some(held) if held.is_empty() => held,
            Some(_) if changed.is_empty() => changed,
            Some(mut held) => {
                for id in changed {
                    if !held.contains(&id) {
                        held.push(id);
                    }
                }
                held
            }
            None => changed,
        });
    }

    /// Parses the bodies of comments that are new or changed and highlights the hunk of every
    /// thread whose path or opening hunk changed, off the UI thread, and applies both
    /// together: a thread draws once it has its hunk and its bodies
    /// ([`ReviewThreads::is_ready`]), so hosts hear of them in one `Changed`, with the change
    /// that brought them ([`ReviewThreads::hold_change`]). Returns whether there was
    /// anything to prepare.
    fn prepare(&mut self, cx: &mut Context<'_, Self>) -> bool {
        let bodies = self.unparsed_bodies(cx);
        let hunks = self.changed_hunks();
        if bodies.is_empty() && hunks.is_empty() {
            return false;
        }
        // Hunks are a few lines each: one task highlights them all.
        let highlighted = cx.background_spawn(async move {
            hunks
                .into_iter()
                .map(|(id, hash, path, hunk)| {
                    let lines: Arc<[SnippetLine]> =
                        snippet_lines(&path, &hunk, THREAD_SNIPPET_LINES).into();
                    (id, Snippet { hash, lines })
                })
                .collect::<Vec<_>>()
        });
        let previous = self.prepare_task.take();
        self.prepare_task = Some(cx.spawn(async move |this, cx| {
            if let Some(previous) = previous {
                previous.await;
            }
            let highlighted = highlighted.await;
            let mut parsed = Vec::with_capacity(bodies.len());
            for (thread, comment, hash, task) in bodies {
                parsed.push((thread, comment, hash, task.await));
            }
            this.update(cx, |this, cx| {
                let mut seen = HashSet::new();
                let mut threads = Vec::new();
                for (id, snippet) in highlighted {
                    if seen.insert(id.clone()) {
                        threads.push(id.clone());
                    }
                    this.snippets.insert(id, snippet);
                }
                for (thread, comment, hash, rendered) in parsed {
                    this.parsed.insert(comment, Parsed { hash, rendered });
                    if seen.insert(thread.clone()) {
                        threads.push(thread);
                    }
                }
                let changed = match this.held.take() {
                    // The set of threads changed: hosts rebuild.
                    Some(held) if held.is_empty() => held,
                    Some(held) => {
                        threads.extend(held.into_iter().filter(|id| seen.insert(id.clone())));
                        threads
                    }
                    None => threads,
                };
                Self::changed(changed, cx);
            })
            .ok();
        }));
        true
    }

    /// The comments whose body is new or changed, each with its thread, its hash and the
    /// task parsing it.
    fn unparsed_bodies(&self, cx: &mut Context<'_, Self>) -> Vec<Unparsed> {
        let Some(threads) = self.threads() else {
            return Vec::new();
        };
        let mut pending = Vec::new();
        for thread in &threads.threads {
            for comment in &thread.comments {
                let hash = hash_of(&(&comment.body, &comment.body_html));
                if self
                    .parsed
                    .get(&comment.id)
                    .is_some_and(|parsed| parsed.hash == hash)
                {
                    continue;
                }
                let task = markdown::render_review_comment(
                    comment.body.clone(),
                    comment.body_html.clone(),
                    self.link.clone(),
                    &thread.path,
                    cx,
                );
                pending.push((thread.id.clone(), comment.id.clone(), hash, task));
            }
        }
        pending
    }

    /// The threads whose path or opening hunk changed: id, hash, path and hunk.
    fn changed_hunks(&self) -> Vec<(String, u64, String, String)> {
        let Some(threads) = self.threads() else {
            return Vec::new();
        };
        threads
            .threads
            .iter()
            .filter_map(|thread| {
                let hunk = thread
                    .comments
                    .first()
                    .map_or("", |comment| comment.diff_hunk.as_str());
                let hash = hash_of(&(&thread.path, hunk));
                let known = self
                    .snippets
                    .get(&thread.id)
                    .is_some_and(|snippet| snippet.hash == hash);
                (!known).then(|| {
                    (
                        thread.id.clone(),
                        hash,
                        thread.path.clone(),
                        hunk.to_owned(),
                    )
                })
            })
            .collect()
    }

    /// Tells hosts which threads draw differently, and redraws.
    fn changed(threads: Vec<String>, cx: &mut Context<'_, Self>) {
        cx.emit(ReviewThreadsEvent::Changed(threads));
        cx.notify();
    }

    /// Sends `change` for `thread` with the account for the host; a refusal shows under the
    /// thread (the scope has rolled the change back).
    fn send(&mut self, thread: &str, change: ThreadChange, cx: &mut Context<'_, Self>) {
        let session = AppState::global(cx).session.read(cx);
        let Some(account) = session
            .account_for_repo(&self.repo)
            .map(|account| account.key.clone())
        else {
            self.errors.insert(
                thread.to_owned(),
                format!("Sign in to {} to change this.", self.repo.host).into(),
            );
            Self::changed(vec![thread.to_owned()], cx);
            return;
        };
        self.errors.remove(thread);
        let task = self.sync.update(cx, |sync, cx| {
            submit_thread_change(sync, account, change, cx)
        });
        let Some(task) = task else {
            return;
        };
        let thread = thread.to_owned();
        self.sending.retain(|task| !task.is_ready());
        self.sending.push(cx.spawn(async move |this, cx| {
            if let Err(error) = task.await {
                this.update(cx, |this, cx| this.write_failed(&thread, &error, cx))
                    .ok();
            }
        }));
    }

    fn write_failed(&mut self, thread: &str, error: &WriteError, cx: &mut Context<'_, Self>) {
        self.errors
            .insert(thread.to_owned(), refusal_message(error).into());
        Self::changed(vec![thread.to_owned()], cx);
    }

    /// Why the last write on thread `id` failed, until the next one.
    pub fn error(&self, id: &str) -> Option<&SharedString> {
        self.errors.get(id)
    }

    /// Resolves thread `id` (or unresolves it when `resolve` is false), folding or opening
    /// it to match, in the same frame.
    pub fn set_resolved(&mut self, id: &str, resolve: bool, cx: &mut Context<'_, Self>) {
        self.opened.remove(id);
        self.folded.remove(id);
        let change = if resolve {
            ThreadChange::Resolve(ThreadNodeId::new(id))
        } else {
            ThreadChange::Unresolve(ThreadNodeId::new(id))
        };
        self.send(id, change, cx);
    }

    /// Adds or removes the viewer's reaction on comment `comment` of thread `thread`.
    fn react(
        &mut self,
        thread: &str,
        comment: &str,
        content: ReactionContent,
        add: bool,
        cx: &mut Context<'_, Self>,
    ) {
        let change = ThreadChange::React {
            comment: comment.to_owned(),
            content,
            add,
        };
        self.send(thread, change, cx);
    }

    fn set_reaction_picker(&mut self, comment: Option<String>, cx: &mut Context<'_, Self>) {
        let thread = self
            .reaction_picker
            .as_deref()
            .or(comment.as_deref())
            .and_then(|comment| self.thread_of(comment));
        self.reaction_picker = comment;
        Self::changed(thread.into_iter().collect(), cx);
    }

    /// The node id of the thread holding comment `comment`.
    fn thread_of(&self, comment: &str) -> Option<String> {
        self.threads()?
            .find_comment(comment)
            .map(|(thread, _)| thread.id.clone())
    }

    /// Asks to delete comment `comment`: the thread shows "Delete this comment?" in place.
    pub fn ask_delete(&mut self, comment: &str, cx: &mut Context<'_, Self>) {
        self.confirming_delete = Some(comment.to_owned());
        Self::changed(self.thread_of(comment).into_iter().collect(), cx);
    }

    /// Answers the delete question: `confirm` deletes the comment (shown gone at once, back
    /// with a message if GitHub refuses), otherwise nothing happens.
    pub fn answer_delete(&mut self, confirm: bool, cx: &mut Context<'_, Self>) {
        let Some(comment) = self.confirming_delete.take() else {
            return;
        };
        let Some(thread) = self.thread_of(&comment) else {
            return;
        };
        if confirm {
            self.send(
                &thread,
                ThreadChange::Delete(CommentNodeId::new(comment)),
                cx,
            );
        }
        Self::changed(vec![thread], cx);
    }

    /// The comment more menu that is open, if any (tests drive it from the keyboard).
    pub fn open_menu_view(&self) -> Option<&Entity<Menu>> {
        self.menu.as_ref().map(|(_, menu, _)| menu)
    }

    /// The comment waiting for the delete confirmation.
    pub fn confirming_delete(&self) -> Option<&str> {
        self.confirming_delete.as_deref()
    }

    /// Hides comment `comment` as `reason`, or shows it again (`reason` `None`).
    pub fn set_hidden(
        &mut self,
        comment: &str,
        reason: Option<HideReason>,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(thread) = self.thread_of(comment) else {
            return;
        };
        let change = match reason {
            Some(reason) => ThreadChange::Hide {
                comment: CommentNodeId::new(comment),
                reason,
            },
            None => ThreadChange::Unhide(CommentNodeId::new(comment)),
        };
        self.send(&thread, change, cx);
    }

    /// Opens the reply field under thread `id` (when the composer gave one), focused.
    pub fn open_reply(&mut self, id: &str, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(field) = self.reply_field.clone() else {
            return;
        };
        let view = field(id, window, cx);
        self.replies.insert(id.to_owned(), view);
        Self::changed(vec![id.to_owned()], cx);
    }

    /// Closes the reply field under thread `id` (sent or discarded by the composer).
    pub fn close_reply(&mut self, id: &str, cx: &mut Context<'_, Self>) {
        if self.replies.remove(id).is_some() {
            Self::changed(vec![id.to_owned()], cx);
        }
    }

    /// The open reply field under thread `id`.
    fn reply(&self, id: &str) -> Option<AnyView> {
        self.replies.get(id).cloned()
    }

    /// Opens comment `comment`'s more menu: Copy link, Open on GitHub, Hide or Unhide, and
    /// Delete for the viewer's own.
    fn open_menu(&mut self, comment: &str, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some((thread, index)) = self.threads().and_then(|threads| {
            threads
                .find_comment(comment)
                .map(|(thread, index)| (thread.id.clone(), index))
        }) else {
            return;
        };
        let Some(found) = self
            .thread(&thread)
            .and_then(|thread| thread.comments.get(index))
            .cloned()
        else {
            return;
        };
        let this = cx.weak_entity();
        let menu = Menu::build(window, cx, |menu| {
            let (link, open) = (found.url.clone(), found.url.clone());
            let mut menu = menu
                .entry(
                    MenuEntry::new("Copy link", move |_, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(link.clone()));
                    })
                    .disabled(found.url.is_empty()),
                )
                .entry(
                    MenuEntry::new("Open on GitHub", move |_, cx| {
                        crate::github_status::open_web(&open, cx);
                    })
                    .disabled(found.url.is_empty()),
                );
            if found.minimized.is_some() && found.viewer_can_unminimize {
                let (this, id) = (this.clone(), found.id.clone());
                menu = menu.entry(MenuEntry::new("Unhide", move |_, cx| {
                    this.update(cx, |this, cx| this.set_hidden(&id, None, cx))
                        .ok();
                }));
            } else if found.minimized.is_none() && found.viewer_can_minimize {
                let (this, id) = (this.clone(), found.id.clone());
                menu = menu.entry(MenuEntry::new("Hide…", move |window, cx| {
                    this.update(cx, |this, cx| this.open_hide_menu(&id, window, cx))
                        .ok();
                }));
            }
            if found.viewer_can_delete {
                let (this, id) = (this.clone(), found.id.clone());
                menu = menu.separator().entry(
                    MenuEntry::new("Delete", move |_, cx| {
                        this.update(cx, |this, cx| this.ask_delete(&id, cx)).ok();
                    })
                    .destructive(),
                );
            }
            menu
        });
        self.show_menu(comment, &thread, menu, cx);
    }

    /// Opens the reasons to hide comment `comment` with, at the same place as its menu.
    fn open_hide_menu(&mut self, comment: &str, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(thread) = self.thread_of(comment) else {
            return;
        };
        let this = cx.weak_entity();
        let menu = Menu::build(window, cx, |menu| {
            HideReason::ALL.into_iter().fold(menu, |menu, reason| {
                let (this, id) = (this.clone(), comment.to_owned());
                menu.entry(MenuEntry::new(reason.label(), move |_, cx| {
                    this.update(cx, |this, cx| this.set_hidden(&id, Some(reason), cx))
                        .ok();
                }))
            })
        });
        self.show_menu(comment, &thread, menu, cx);
    }

    fn show_menu(
        &mut self,
        comment: &str,
        thread: &str,
        menu: Entity<Menu>,
        cx: &mut Context<'_, Self>,
    ) {
        let subscription = cx.subscribe(&menu, |this, menu, _: &gpui::DismissEvent, cx| {
            // A later menu (Hide…) replaces this one before its dismissal arrives.
            if this.menu.as_ref().is_some_and(|(_, open, _)| *open == menu) {
                let thread = this.menu.take().and_then(|(id, _, _)| this.thread_of(&id));
                Self::changed(thread.into_iter().collect(), cx);
            }
        });
        self.menu = Some((comment.to_owned(), menu, subscription));
        Self::changed(vec![thread.to_owned()], cx);
    }

    /// The open menu of comment `comment`.
    fn menu_of(&self, comment: &str) -> Option<Entity<Menu>> {
        self.menu
            .as_ref()
            .filter(|(id, _, _)| id == comment)
            .map(|(_, menu, _)| menu.clone())
    }

    /// Whether code draws ligatures (the appearance setting).
    fn ligatures(cx: &App) -> bool {
        cx.try_global::<AppState>()
            .is_some_and(|state| state.settings.read(cx).settings().appearance.ligatures)
    }
}

/// The message under a thread after GitHub refused a write.
fn refusal_message(error: &WriteError) -> String {
    format!("GitHub refused the change: {error}")
}

/// The threads whose drawing differs between `old` and `new`: `None` when nothing differs,
/// an empty list when the set of threads changed (hosts rebuild), else the changed ids.
fn changed_threads(old: Option<&Threads>, new: Option<&Threads>) -> Option<Vec<String>> {
    match (old, new) {
        (None, None) => None,
        (Some(old), Some(new)) => {
            let same_set = old.threads.len() == new.threads.len()
                && old
                    .threads
                    .iter()
                    .zip(&new.threads)
                    .all(|(old, new)| old.id == new.id);
            if !same_set {
                return Some(Vec::new());
            }
            let changed: Vec<String> = old
                .threads
                .iter()
                .zip(&new.threads)
                .filter(|(old, new)| old != new)
                .map(|(_, new)| new.id.clone())
                .collect();
            (!changed.is_empty()).then_some(changed)
        }
        _ => Some(Vec::new()),
    }
}

/// A fingerprint of what a body or hunk came from, to tell when it changed.
fn hash_of(value: &impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use lycoris_github::{Actor, DiffSide, ThreadComment};

    use super::*;

    fn comment(login: &str, viewer: bool) -> ThreadComment {
        ThreadComment {
            id: format!("C-{login}"),
            database_id: None,
            author: Some(Actor {
                login: login.to_owned(),
                avatar_url: String::new(),
                is_bot: false,
            }),
            body: String::new(),
            body_html: String::new(),
            created_at: DateTime::UNIX_EPOCH,
            edited: false,
            diff_hunk: String::new(),
            url: String::new(),
            review_id: None,
            is_reply: false,
            original_commit: None,
            minimized: None,
            viewer_can_update: viewer,
            viewer_can_delete: viewer,
            viewer_can_minimize: false,
            viewer_can_unminimize: false,
            viewer_can_react: true,
            viewer_did_author: viewer,
            reactions: Vec::new(),
        }
    }

    fn thread(id: &str, comments: Vec<ThreadComment>) -> ReviewThread {
        ReviewThread {
            id: id.to_owned(),
            path: "src/fetch.rs".to_owned(),
            line: Some(40),
            original_line: Some(40),
            start_line: None,
            original_start_line: None,
            side: DiffSide::Right,
            start_side: None,
            resolved: false,
            resolved_by: None,
            outdated: false,
            on_file: false,
            viewer_can_resolve: true,
            viewer_can_unresolve: false,
            viewer_can_reply: true,
            comment_count: u64::try_from(comments.len()).unwrap(),
            comments,
        }
    }

    /// The ids of `threads` that `filter` shows.
    fn shown<'a>(filter: &ThreadFilter, threads: &'a [ReviewThread]) -> Vec<&'a str> {
        threads
            .iter()
            .filter(|thread| filter.matches(thread))
            .map(|thread| thread.id.as_str())
            .collect()
    }

    #[test]
    fn each_filter_shows_exactly_the_threads_it_names_and_together_all_must_match() {
        let threads = [
            // hubot started it; the viewer replied.
            thread(
                "open-mine",
                vec![comment("hubot", false), comment("mona", true)],
            ),
            ReviewThread {
                resolved: true,
                ..thread("resolved", vec![comment("hubot", false)])
            },
            ReviewThread {
                outdated: true,
                line: None,
                ..thread("outdated", vec![comment("Octocat", false)])
            },
        ];
        let all = ["open-mine", "resolved", "outdated"];
        assert_eq!(shown(&ThreadFilter::default(), &threads), all);
        assert!(ThreadFilter::default().is_empty());
        let only = |filter: ThreadFilter| shown(&filter, &threads);
        assert_eq!(
            only(ThreadFilter {
                unresolved: true,
                ..ThreadFilter::default()
            }),
            ["open-mine", "outdated"]
        );
        assert_eq!(
            only(ThreadFilter {
                mine: true,
                ..ThreadFilter::default()
            }),
            ["open-mine"]
        );
        assert_eq!(
            only(ThreadFilter {
                outdated: true,
                ..ThreadFilter::default()
            }),
            ["outdated"]
        );
        assert_eq!(
            only(ThreadFilter {
                reviewer: Some("hubot".to_owned()),
                ..ThreadFilter::default()
            }),
            ["open-mine", "resolved"],
            "who started the thread, not who replied"
        );
        assert_eq!(
            only(ThreadFilter {
                reviewer: Some("octocat".to_owned()),
                ..ThreadFilter::default()
            }),
            ["outdated"],
            "logins compare without case"
        );
        assert_eq!(
            only(ThreadFilter {
                reviewer: Some("mona".to_owned()),
                ..ThreadFilter::default()
            }),
            Vec::<&str>::new(),
            "a reply does not start a thread"
        );
        assert_eq!(
            only(ThreadFilter {
                unresolved: true,
                reviewer: Some("hubot".to_owned()),
                ..ThreadFilter::default()
            }),
            ["open-mine"],
            "every part set must match"
        );
    }
}
