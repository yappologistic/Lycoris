//! [`PullRequestDetail`]: one pull request, shown in
//! the Pull requests screen in place of the list.
//!
//! - **Header** (`header.rs`): back link, the title (click or F2 edits it) with `#n`, the
//!   state pill and "author wants to merge N commits into base from head" with branch
//!   chips (clicking the base, or "Change base branch…" in the palette, picks another one
//!   for an open pull request the viewer may edit), the checks summary, "Ready for review" for a draft, "Check out" for a pull
//!   request of the active repository, and Open on GitHub.
//! - **Tabs** (Alt+1…3): Conversation (the shared [`Timeline`] with the [`Composer`] at
//!   its end and the [`MetaSidebar`] beside it), Commits (`commits.rs`) and Checks (the
//!   Actions screen's [`ChecksView`] of the head commit).
//!
//! The pull request is a [`PullDetailScope`]: cached first, fetched when opened, polled
//! while shown. Opening it draws at once: the header from the list's row until the
//! conversation is read (`PullRequestDetail::new`'s `seed`), a skeleton only after
//! [`lycoris_theme::motion::LOADING_DELAY`], and while a long conversation is still being
//! fetched, what GitHub has answered so far (the scope's partial value). The screen keeps the
//! details it opened lately alive, so reopening one draws it complete in its first frame. Every edit (comment, close, reopen, title, description and task toggles,
//! reactions, the sidebar's edits, draft and ready) is one [`PullChange`] sent through the
//! scope's `GitHubWrites` with an optimistic edit, which a failure rolls back; a comment
//! that fails goes back into the composer. What each event becomes is `changes.rs`.
//!
//! States: loading (skeleton), no access or deleted (404), signed out, offline and rate
//! limited (a banner over cached data), a deleted fork ("unknown repository" as the head),
//! a draft (the "Ready for review" button), closed (Reopen in the composer), merged (no
//! state button), and a locked conversation (the composer disabled with GitHub's reason).

mod changes;
mod commits;
// The Files tab.
pub mod files;
mod header;
mod merge;
mod stack;

use std::sync::Arc;

use chrono::{DateTime, Utc};
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div,
    prelude::FluentBuilder as _,
};
use lycoris_git::RemoteRepo;
use lycoris_github::{Actor, BodyOf, Conversation, PullRow, PullStateChange};
use lycoris_state::{
    Draft, DraftItem, DraftKey, DraftSlot, GitHubDraftKey, GitHubScope, MergeStatus, PendingReview,
    PendingReviewEvent, PullChange, PullConversation, PullDetailScope, RECHECK_DELAYS, ScopeEvent,
    ScopeProblem, ScopeSync, SyncEvent, TaskToggle, base_refusal, submit_pull_change,
    toggle_pull_task,
};
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::{StyledExt as _, Tabs, TextInput};

use crate::AppState;
use crate::checks::ChecksView;
use crate::conversation::{
    self, BasePicker, BasePickerEvent, Composer, ComposerEvent, MetaSidebar, MetaSidebarEvent,
    Timeline, TimelineEvent, TimelineItems,
};
use crate::github_status;
use crate::panes::Pane;
use crate::pull_requests::{
    Back, ChangeBase, Close, Comment as CommentAction, CopyLink, EditTitle, OpenOnGitHub, Reopen,
    ResolveConflicts, ShowChecks, ShowCommits, ShowConversation,
};
use crate::review::{OpenReview, SubmitReviewEvent, SubmitReviewPanel};
// Review threads in the conversation (they follow the conversation's reads).
use crate::review::{NextThread, PreviousThread, PullHead, ReviewThreads, reply_composers};

use commits::CommitsTab;
use merge::{MergeBox, PullFooter, RevealMergeBox};
use stack::{StackEvent, StackMap};

/// What the detail asks its screen to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DetailEvent {
    /// Return to the list.
    Back,
}

/// The detail's tabs, in order. Each tab is one variant here, one entry in `Tab::ALL`, one
/// arm in each `match` below, and one arm in `PullRequestDetail::render_tab`; the tab row
/// and the merge-status strip follow from these.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tab {
    /// The timeline, composer and metadata column.
    Conversation,
    /// The commits.
    Commits,
    /// The head commit's checks.
    Checks,
    /// The files changed.
    Files,
}

impl Tab {
    const ALL: [Tab; 4] = [Tab::Conversation, Tab::Commits, Tab::Checks, Tab::Files];

    fn index(self) -> usize {
        match self {
            Tab::Conversation => 0,
            Tab::Commits => 1,
            Tab::Checks => 2,
            Tab::Files => 3,
        }
    }

    /// The tab's name in the tab row.
    fn label(self) -> &'static str {
        match self {
            Tab::Conversation => "Conversation",
            Tab::Commits => "Commits",
            Tab::Checks => "Checks",
            Tab::Files => "Files changed",
        }
    }

    /// Whether the merge-status strip sits above the tab: every tab but the
    /// conversation, which ends in the full merge box instead.
    fn shows_merge_strip(self) -> bool {
        match self {
            Tab::Conversation => false,
            Tab::Commits | Tab::Checks | Tab::Files => true,
        }
    }
}

/// One pull request's view.
pub struct PullRequestDetail {
    focus: FocusHandle,
    repo: RemoteRepo,
    number: u64,
    /// The list's row of this pull request, drawn in the header until the conversation is
    /// read.
    seed: Option<PullRow>,
    sync: Entity<ScopeSync<PullDetailScope>>,
    /// The scope generation last handed to the timeline, composer and sidebar.
    fed: Option<u64>,
    /// What the scope last said changed, kept so drawing never reads the scope: a read there
    /// would redraw the window at every poll's start and answer, even when nothing changed.
    /// The value (or the part of a long conversation fetched so far).
    value: Option<Arc<PullConversation>>,
    /// Why the last read failed.
    problem: Option<ScopeProblem>,
    /// When GitHub last answered.
    synced_at: Option<DateTime<Utc>>,
    /// When the loading skeleton may show.
    skeleton: github_status::SkeletonDelay,
    tab: Tab,
    timeline: Entity<Timeline>,
    composer: Entity<Composer>,
    sidebar: Entity<MetaSidebar>,
    commits: Entity<CommitsTab>,
    /// The Files tab.
    files: Entity<files::PullFilesView>,
    /// The head commit the Checks tab shows, and the tab.
    checks: Option<(String, Entity<ChecksView>)>,
    /// What the composer's state buttons do, by index.
    state_actions: Vec<PullStateChange>,
    /// The merge box's view of the fed generation, made in `feed`, never while drawing.
    merge_status: Option<MergeStatus>,
    /// The merge box at the end of the conversation, in the timeline's footer above the
    /// composer.
    merge_box: Entity<MergeBox>,
    /// The stack it belongs to, over the merge box.
    stack_map: Entity<StackMap>,
    /// While GitHub is still computing whether the pull request can merge: the next read
    /// ([`RECHECK_DELAYS`]), and how many were made.
    recheck: Recheck,
    /// The title field while the title is being edited.
    title_editor: Option<(Entity<TextInput>, Subscription)>,
    /// The base branch picker while it is open.
    base_picker: Option<(Entity<BasePicker>, Subscription)>,
    /// Where the sidebar goes: beside the timeline or, on a narrow page, under it.
    placement: conversation::MetaPlacement,
    /// The viewer's pending review, revalidated while its panel is open.
    pending: Entity<PendingReview>,
    /// Its comment count, kept so drawing never reads the review.
    pending_comments: usize,
    /// The panel that finishes the review while it is open under the Review button.
    review_panel: Option<(Entity<SubmitReviewPanel>, Subscription)>,
    /// Why the last write failed, until the next one.
    error: Option<SharedString>,
    shown: bool,
    /// Shown since its last explicit open: only the first show after an open (the list, a
    /// link, the Inbox, the command line) asks GitHub at once; a passive re-show does not.
    opened: bool,
    sending: Vec<Task<()>>,
    /// The review threads, drawn in the timeline in place of their inline comments.
    /// They ask GitHub only after a conversation read that shows inline comments.
    threads: Entity<ReviewThreads>,
    /// Comments sent from the composer that got no clear answer, waiting for the
    /// conversation to be read again (`conversation::Unsure`): what to look for.
    unsure_comments: conversation::Unsure<conversation::Sent>,
    /// Replies that got no clear answer, waiting for the threads to be read again: the
    /// the thread, what to look for and the error.
    unsure_replies: conversation::Unsure<(String, conversation::Sent, lycoris_state::WriteError)>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<DetailEvent> for PullRequestDetail {}

impl std::fmt::Debug for PullRequestDetail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PullRequestDetail")
            .field("repo", &self.repo)
            .field("number", &self.number)
            .field("tab", &self.tab)
            .finish_non_exhaustive()
    }
}

impl PullRequestDetail {
    /// The view of pull request `number` of `repo`, cached data first, with `seed` (the
    /// list's row, when the list has it) drawn in the header until then. It starts hidden;
    /// its screen shows it ([`PullRequestDetail::set_shown`]).
    pub(crate) fn new(
        repo: RemoteRepo,
        number: u64,
        seed: Option<PullRow>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let context = AppState::global(cx).github.clone();
        let scope = PullDetailScope::new(repo.clone(), number);
        let sync = cx.new(|cx| ScopeSync::new(scope, context.clone(), cx));
        let timeline = cx.new(|cx| Timeline::new(repo.clone(), window, cx));
        let composer = cx.new(|cx| Composer::new(repo.clone(), window, cx));
        composer.update(cx, |composer, cx| {
            composer.keep_drafts(DraftItem::Pull(number), DraftSlot::Comment, window, cx);
        });
        let pending = cx.new(|cx| PendingReview::new(repo.clone(), number, context.clone(), cx));
        let sidebar = cx.new(|cx| MetaSidebar::new(repo.clone(), window, cx));
        let commits = cx.new(|cx| CommitsTab::new(repo.clone(), number, cx));
        let files = files::PullFilesView::in_detail(&repo, number, &commits, window, cx);
        files.update(cx, |files, cx| {
            files.set_pending_review(pending.clone(), window, cx);
        });
        let merge_box = cx.new(|cx| MergeBox::new(repo.clone(), number, sync.clone(), window, cx));
        let stack_map = cx.new(|_| StackMap::new(repo.clone(), number));
        let footer =
            cx.new(|_| PullFooter::new(stack_map.clone(), merge_box.clone(), composer.clone()));
        timeline.update(cx, |timeline, cx| {
            timeline.set_footer(Some(footer.into()), cx);
            // The footer holds the merge box too: Quote reply writes into the composer.
            timeline.set_quote_composer(Some(composer.clone()), cx);
        });
        let threads = Self::review_threads(&repo, number, &timeline, &pending, window, cx);
        let subscriptions = vec![
            cx.subscribe_in(&sync, window, Self::on_scope_event),
            cx.subscribe_in(
                &stack_map,
                window,
                |this, _, event, window, cx| match *event {
                    StackEvent::Answered => this.feed_stack_map(cx),
                    StackEvent::Linking => this.merge_box.update(cx, MergeBox::joining_stack),
                    StackEvent::Linked { changed } => {
                        // The answer is on GitHub, not in the value shown.
                        if changed {
                            this.sync.update(cx, ScopeSync::refresh_after_write);
                        }
                        this.merge_box
                            .update(cx, |merge_box, cx| merge_box.joined_stack(changed, cx));
                    }
                    StackEvent::Dissolve => this.confirm_unstack(window, cx),
                },
            ),
            // Which pull request it could be stacked on comes from the list of open ones.
            cx.subscribe(&AppState::global(cx).sync.clone(), |this, _, event, cx| {
                if matches!(event, SyncEvent::OpenPullsChanged) {
                    this.feed_stack_map(cx);
                }
            }),
            // A confirmation opened in the merge box: bring the box into view.
            cx.subscribe_in(
                &merge_box,
                window,
                |this, _, event: &RevealMergeBox, window, cx| {
                    let RevealMergeBox(bounds) = *event;
                    this.timeline.update(cx, |timeline, cx| {
                        timeline.reveal_footer_part(bounds, window, cx);
                    });
                },
            ),
            cx.subscribe(
                &timeline,
                |this, _, event: &TimelineEvent, cx| match event {
                    TimelineEvent::ToggleTask {
                        comment,
                        seen,
                        toggled,
                    } => this.toggle_task(*comment, seen.clone(), toggled.clone(), cx),
                    other => {
                        if let Some(change) = changes::timeline_change(other) {
                            this.send(change, cx);
                        }
                    }
                },
            ),
            cx.subscribe(&sidebar, |this, _, event: &MetaSidebarEvent, cx| {
                this.send(changes::sidebar_change(event), cx);
            }),
            cx.subscribe_in(&commits, window, Self::on_commits_event),
            cx.subscribe(&files, Self::on_files_event),
            cx.subscribe(&composer, |this, _, event: &ComposerEvent, cx| {
                let ComposerEvent::Submit { body, action } = event;
                this.submit_composer(body.clone(), *action, cx);
            }),
            cx.subscribe_in(&pending, window, |this, _, event, window, cx| match event {
                PendingReviewEvent::ReplyFailed {
                    thread_id,
                    body,
                    error,
                } => {
                    restore_reply(
                        &this.repo,
                        &this.threads,
                        thread_id,
                        body,
                        reply_not_sent(error),
                        window,
                        cx,
                    );
                }
                PendingReviewEvent::ReplyUnsure {
                    thread_id,
                    body,
                    sent,
                    error,
                } => this.reply_unsure(
                    thread_id.clone(),
                    conversation::Sent::reply(body.clone(), *sent),
                    error.clone(),
                    window,
                    cx,
                ),
                PendingReviewEvent::Submitted(_) => this.review_submitted(cx),
                _ => {}
            }),
            cx.observe(&pending, |this, pending, cx| {
                let count = pending.read(cx).comment_count(cx);
                if count != this.pending_comments {
                    this.pending_comments = count;
                    cx.notify();
                }
            }),
        ];
        let pending_comments = pending.read(cx).comment_count(cx);
        let mut detail = Self {
            focus: cx.focus_handle(),
            repo,
            number,
            seed,
            sync,
            value: None,
            problem: None,
            synced_at: None,
            fed: None,
            skeleton: github_status::SkeletonDelay::default(),
            tab: Tab::Conversation,
            timeline,
            composer,
            sidebar,
            commits,
            files,
            checks: None,
            state_actions: Vec::new(),
            merge_status: None,
            merge_box,
            stack_map,
            recheck: Recheck::default(),
            title_editor: None,
            base_picker: None,
            placement: conversation::MetaPlacement::default(),
            pending,
            pending_comments,
            review_panel: None,
            error: None,
            shown: false,
            opened: false,
            sending: Vec::new(),
            threads,
            unsure_comments: conversation::Unsure::default(),
            unsure_replies: conversation::Unsure::default(),
            _subscriptions: subscriptions,
        };
        detail.feed(window, cx);
        detail
    }

    /// The review threads of the pull request, made with the timeline so their cache is read
    /// beside the conversation's, drawn in the timeline, with replies going into the
    /// pending review.
    fn review_threads(
        repo: &RemoteRepo,
        number: u64,
        timeline: &Entity<Timeline>,
        pending: &Entity<PendingReview>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Entity<ReviewThreads> {
        let threads = cx.new(|cx| ReviewThreads::new(repo.clone(), number, window, cx));
        let weak_threads = threads.downgrade();
        let pending = pending.downgrade();
        let repo_of_threads = repo.clone();
        let send = std::rc::Rc::new(
            move |thread: &str, body: String, window: &mut Window, cx: &mut App| {
                let Some(threads) = weak_threads.upgrade() else {
                    return;
                };
                let path = threads
                    .read(cx)
                    .thread(thread)
                    .map(|found| found.path.clone());
                let (Some(path), Some(pending)) = (path, pending.upgrade()) else {
                    return;
                };
                let sent =
                    pending.update(cx, |pending, cx| pending.reply(thread, &path, &body, cx));
                match sent {
                    Ok(()) => threads.update(cx, |threads, cx| threads.close_reply(thread, cx)),
                    // The composer already cleared: the text goes back under the thread.
                    Err(error) => {
                        restore_reply(
                            &repo_of_threads,
                            &threads,
                            thread,
                            &body,
                            reply_not_sent(&error),
                            window,
                            cx,
                        );
                    }
                }
            },
        );
        threads.update(cx, |threads, cx| {
            threads.set_reply_field(Some(reply_composers(repo.clone(), number, send)), cx);
        });
        timeline.update(cx, |timeline, cx| {
            timeline.set_threads(Some(threads.clone()), cx);
        });
        threads
    }

    /// The review threads drawn in the conversation.
    pub fn threads(&self) -> &Entity<ReviewThreads> {
        &self.threads
    }

    /// After each new conversation value: tells the threads where the head is and, after a
    /// complete read (not a partial one) that shows inline review comments, when it was read,
    /// so they are read again if older (`ReviewThreads::follow_conversation`).
    fn follow_threads(&mut self, partial: bool, cx: &mut Context<'_, Self>) {
        let Some(value) = self.value.clone() else {
            return;
        };
        let conversation = &value.conversation;
        let pull = &conversation.pull;
        let head = pull.head.repo.as_ref().and_then(|repo| {
            Some(PullHead {
                repo: RemoteRepo {
                    host: self.repo.host.clone(),
                    owner: repo.owner.clone(),
                    name: repo.name.clone(),
                },
                branch: pull.head.branch.clone(),
                oid: pull.head.sha.parse().ok()?,
            })
        });
        let inline = has_inline_comments(conversation);
        let read_at = self.synced_at;
        let local = head.as_ref().and_then(|head| head_clone(&head.repo, cx));
        self.threads.update(cx, |threads, cx| {
            threads.set_head(head, local, cx);
            if inline && !partial {
                threads.follow_conversation(read_at, cx);
            }
        });
    }

    /// The pull request's repository.
    pub fn repo(&self) -> &RemoteRepo {
        &self.repo
    }

    /// The pull request's number.
    pub fn number(&self) -> u64 {
        self.number
    }

    /// The tab shown.
    pub fn tab(&self) -> Tab {
        self.tab
    }

    /// The comment composer at the end of the conversation.
    pub fn composer(&self) -> &Entity<Composer> {
        &self.composer
    }

    /// The conversation's timeline.
    pub fn timeline(&self) -> &Entity<Timeline> {
        &self.timeline
    }

    /// The pull request and its timeline, once cached or fetched; while a long conversation
    /// is still being fetched, what GitHub has answered so far.
    pub fn conversation<'a>(&'a self, _: &App) -> Option<&'a Conversation> {
        self.value.as_deref().map(|value| &value.conversation)
    }

    /// The list's row the header draws until the conversation is read.
    pub fn seed(&self) -> Option<&PullRow> {
        self.seed.as_ref()
    }

    /// The message after a failed change, as the header shows it.
    pub fn error(&self) -> Option<&SharedString> {
        self.error.as_ref()
    }

    /// The detail started (`true`) or stopped being shown (another page, another screen, or
    /// kept aside by the screen after Back): only a shown pull request polls. The first show
    /// after an open asks GitHub at once ([`Self::open_again`]); a passive re-show (Back,
    /// Forward, another screen and back) asks only once its answer is older than
    /// `DETAIL_POLL`, as focus does, or while GitHub is still computing the
    /// merge state (the recheck that hiding dropped).
    pub(crate) fn set_shown(&mut self, shown: bool, cx: &mut Context<'_, Self>) {
        if self.shown == shown {
            return;
        }
        self.shown = shown;
        let computing = self
            .merge_status
            .as_ref()
            .is_some_and(|status| status.computing);
        let ask_now = shown && (!self.opened || computing);
        self.opened |= shown;
        self.sync.update(cx, |sync, cx| {
            sync.set_shown(shown, cx);
            if ask_now {
                // Opening a pull request is the user asking: ask GitHub now (not
                // again on every return to it, which re-read the whole conversation).
                sync.refresh(cx);
            }
        });
        self.update_tab_visibility(cx);
        self.schedule_recheck(cx);
    }

    /// The user opened this pull request again (the list's row, a link, an Inbox notification,
    /// the command line) while it was kept: ask GitHub once, now if it shows, else when it
    /// next shows. The ask is conditional, so an unchanged pull request costs one 304. A
    /// passive re-show never comes here.
    pub(crate) fn open_again(&mut self, cx: &mut Context<'_, Self>) {
        if self.shown {
            self.sync.update(cx, ScopeSync::refresh);
        } else {
            self.opened = false;
        }
    }

    /// The viewer's pending review of this pull request (the Files tab adds its comments).
    pub fn pending_review(&self) -> &Entity<PendingReview> {
        &self.pending
    }

    /// Whether the panel that finishes the review is open.
    pub fn review_panel_open(&self) -> bool {
        self.review_panel.is_some()
    }

    /// The open review panel, if any.
    pub fn review_panel(&self) -> Option<&Entity<SubmitReviewPanel>> {
        self.review_panel.as_ref().map(|(panel, _)| panel)
    }

    /// Opens the panel that finishes the review under the Review button, or closes it.
    /// Submitting or discarding the review closes it too. (Public for renders of the panel.)
    pub fn toggle_review_panel(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.review_panel.take().is_some() {
            self.update_tab_visibility(cx);
            self.focus.focus(window, cx);
            cx.notify();
            return;
        }
        let pending = self.pending.clone();
        let repo = self.repo.clone();
        let number = self.number;
        let panel = cx.new(|cx| SubmitReviewPanel::new(&repo, number, pending, cx));
        let subscription = cx.subscribe_in(
            &panel,
            window,
            |this, _, _: &SubmitReviewEvent, window, cx| {
                this.review_panel = None;
                this.update_tab_visibility(cx);
                this.focus.focus(window, cx);
                cx.notify();
            },
        );
        panel.focus_handle(cx).focus(window, cx);
        self.review_panel = Some((panel, subscription));
        self.update_tab_visibility(cx);
        cx.notify();
    }

    /// Shows `tab` (Alt+1…3 and the tab row; public for renders of each tab).
    pub fn show_tab(&mut self, tab: Tab, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.tab == tab {
            return;
        }
        self.tab = tab;
        self.ensure_checks(window, cx);
        self.update_tab_visibility(cx);
        // Back and Forward return to the tab shown.
        crate::navigation::selection_changed(
            crate::Screen::PullRequests,
            crate::navigation::Selection::PullTab(tab),
            cx,
        );
        cx.notify();
    }

    fn update_tab_visibility(&mut self, cx: &mut Context<'_, Self>) {
        let conversation = self.shown && self.tab == Tab::Conversation;
        self.merge_box
            .update(cx, |merge_box, cx| merge_box.set_shown(conversation, cx));
        self.stack_map
            .update(cx, |map, _| map.set_shown(conversation));
        let commits = self.shown && self.tab == Tab::Commits;
        self.commits
            .update(cx, |tab, cx| tab.set_shown(commits, cx));
        let files = self.shown && self.tab == Tab::Files;
        self.files.update(cx, |tab, cx| tab.set_shown(files, cx));
        let checks = self.shown && self.tab == Tab::Checks;
        if let Some((_, view)) = &self.checks {
            view.update(cx, |view, cx| view.set_shown(checks, cx));
        }
        // The pending review is asked for while its panel is open: opening a pull request
        // costs no request for it, and the Review button's count draws from the cache.
        let review = self.shown && self.review_panel.is_some();
        self.pending
            .update(cx, |pending, cx| pending.set_shown(review, cx));
    }

    /// Builds the Checks tab for the current head commit when it is shown, or rebuilds it
    /// after the head moved.
    fn ensure_checks(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.tab != Tab::Checks {
            return;
        }
        let Some(sha) = self
            .conversation(cx)
            .map(|conversation| conversation.pull.head.sha.clone())
            .filter(|sha| !sha.is_empty())
        else {
            return;
        };
        if self.checks.as_ref().is_some_and(|(shown, _)| *shown == sha) {
            return;
        }
        let repo = self.repo.clone();
        let view = cx.new(|cx| ChecksView::for_commit(repo, sha.clone(), window, cx));
        self.checks = Some((sha, view));
    }

    fn on_scope_event(
        &mut self,
        _: &Entity<ScopeSync<PullDetailScope>>,
        event: &ScopeEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        match event {
            ScopeEvent::Changed => self.feed(window, cx),
            ScopeEvent::WriteFailed { error, .. } => {
                self.error = Some(error.to_string().into());
                // The rollback changed the value too.
                self.feed(window, cx);
            }
        }
    }

    /// Hands the scope's value to the timeline, composer, sidebar and tabs, unless they
    /// already have this generation of it. Nothing is copied: the timeline shares the value.
    fn feed(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let sync = self.sync.read(cx);
        let generation = sync.generation();
        self.problem = sync.problem().cloned();
        self.synced_at = sync.synced_at();
        self.value = sync.latest_arc();
        let Some(value) = self.value.clone() else {
            cx.notify();
            return;
        };
        if self.fed == Some(generation) {
            cx.notify();
            return;
        }
        self.fed = Some(generation);
        let conversation = &value.conversation;
        let pull = &conversation.pull;
        let description = changes::description(pull);
        let actions = changes::state_actions(pull);
        let lock = changes::lock_text(pull);
        let participants = changes::participants(conversation);
        let metadata = changes::metadata(
            pull,
            viewer_account(&self.repo, cx).map(|(_, viewer)| viewer),
        );
        let head_moved = self
            .checks
            .as_ref()
            .is_some_and(|(sha, _)| *sha != pull.head.sha);
        self.state_actions = actions.iter().map(|(_, change)| *change).collect();
        let merge_status = MergeStatus::of(pull);
        self.merge_box.update(cx, |merge_box, cx| {
            merge_box.set_pull(pull, merge_status.clone(), cx);
        });
        self.merge_status = Some(merge_status);
        self.feed_stack_map(cx);
        let items = TimelineItems::of(value.clone(), |value| &value.conversation.timeline);
        self.timeline.update(cx, |timeline, cx| {
            timeline.set_content(description, items, cx);
            timeline.set_can_dismiss_reviews(pull.merge.viewer.merge, cx);
        });
        let partial = self.sync.read(cx).is_partial();
        self.follow_threads(partial, cx);
        self.composer.update(cx, |composer, cx| {
            composer.set_actions(actions.into_iter().map(|(action, _)| action).collect(), cx);
            composer.set_locked(lock, window, cx);
            composer.set_participants(participants, cx);
        });
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.set_metadata(metadata, cx));
        let last_review = viewer_account(&self.repo, cx)
            .and_then(|(_, viewer)| changes::last_review(conversation, &viewer.login));
        self.files.update(cx, |files, cx| {
            files.set_pull(pull, cx);
            files.set_last_review(last_review, cx);
        });
        if head_moved {
            self.commits.update(cx, CommitsTab::refresh);
            self.checks = None;
        }
        self.ensure_checks(window, cx);
        self.update_tab_visibility(cx);
        self.schedule_recheck(cx);
        cx.notify();
    }

    /// Hands the value shown to the stack map.
    fn feed_stack_map(&mut self, cx: &mut Context<'_, Self>) {
        let Some(value) = self.value.clone() else {
            return;
        };
        self.stack_map.update(cx, |map, cx| {
            map.set_pull(&value.conversation.pull, cx);
        });
    }

    /// While GitHub is still computing whether the pull request can merge (`UNKNOWN`) and
    /// the detail is shown, reads it again after the next of [`RECHECK_DELAYS`]; then leaves
    /// it to the usual cadence. A known state resets the count; hiding the detail drops the
    /// waiting read (showing it again continues the count).
    fn schedule_recheck(&mut self, cx: &mut Context<'_, Self>) {
        let computing = self
            .merge_status
            .as_ref()
            .is_some_and(|status| status.computing);
        if !computing {
            self.recheck = Recheck::default();
            return;
        }
        if !self.shown {
            self.recheck.timer = None;
            return;
        }
        if self.recheck.timer.is_some() {
            return;
        }
        let Some(delay) = RECHECK_DELAYS.get(self.recheck.made).copied() else {
            return;
        };
        self.recheck.made += 1;
        let timer = cx.background_executor().timer(delay);
        self.recheck.timer = Some(cx.spawn(async move |this, cx| {
            timer.await;
            // Hiding the detail drops this task, so it only ever runs while shown.
            this.update(cx, |this, cx| {
                this.recheck.timer = None;
                this.sync.update(cx, ScopeSync::refresh);
                // A 304 changes nothing and feeds nothing: wait for the next one now.
                this.schedule_recheck(cx);
            })
            .ok();
        }));
    }

    /// The signed-in account for the pull request's host and the viewer as a comment's
    /// author, or `None` (with the reason shown) when nobody is signed in there.
    fn account(
        &mut self,
        cx: &mut Context<'_, Self>,
    ) -> Option<(lycoris_store::AccountKey, Actor)> {
        let found = viewer_account(&self.repo, cx);
        if found.is_none() {
            self.error =
                Some(format!("Sign in to {} to change this pull request.", self.repo.host).into());
            cx.notify();
        }
        found
    }

    /// Sends `change`, shown at once; the task ends with GitHub's answer. A failure shows
    /// through [`ScopeEvent::WriteFailed`] (which already rolled the change back).
    fn submit(
        &mut self,
        change: PullChange,
        cx: &mut Context<'_, Self>,
    ) -> Option<Task<Result<(), lycoris_state::WriteError>>> {
        let (account, _) = self.account(cx)?;
        self.error = None;
        let task = self
            .sync
            .update(cx, |sync, cx| submit_pull_change(sync, account, change, cx))?;
        Some(cx.background_spawn(async move { task.await.map(|_| ()) }))
    }

    /// Sends a flipped task checkbox of the description (`comment` `None`) or a comment, made
    /// on the body GitHub has now (`toggle_pull_task`). When the checkbox's line changed on
    /// GitHub nothing is sent, the error says so ("This changed on GitHub; refresh and try
    /// again") and the conversation is read again.
    fn toggle_task(
        &mut self,
        comment: Option<u64>,
        seen: String,
        toggled: String,
        cx: &mut Context<'_, Self>,
    ) {
        let Some((account, _)) = self.account(cx) else {
            return;
        };
        let Some(client) = AppState::global(cx)
            .session
            .read(cx)
            .client_for_repo(&self.repo)
        else {
            self.error =
                Some(format!("Sign in to {} to change this pull request.", self.repo.host).into());
            cx.notify();
            return;
        };
        self.error = None;
        let toggle = TaskToggle {
            of: comment.map_or(BodyOf::Issue(self.number), BodyOf::Comment),
            seen,
            toggled,
        };
        let task = toggle_pull_task(&self.sync, client, account, toggle, cx);
        self.sending.retain(|task| !task.is_ready());
        self.sending.push(cx.spawn(async move |this, cx| {
            if let Err(error) = task.await {
                let _ = this.update(cx, |this, cx| {
                    this.error = Some(error.to_string().into());
                    cx.notify();
                });
            }
        }));
    }

    /// Sends `change` and forgets the task: the scope reports the outcome.
    fn send(&mut self, change: PullChange, cx: &mut Context<'_, Self>) {
        if let Some(task) = self.submit(change, cx) {
            self.sending.retain(|task| !task.is_ready());
            self.sending.push(cx.background_spawn(async move {
                // The outcome shows through the scope (`WriteFailed` rolls the edit back).
                let _ = task.await;
            }));
        }
    }

    /// The composer's Comment, or one of its state buttons (`action`) with or without a
    /// comment: the comment first, then the state change once the comment went through. A
    /// comment that fails goes back into the composer and nothing closes.
    fn submit_composer(&mut self, body: String, action: Option<usize>, cx: &mut Context<'_, Self>) {
        let state = action.and_then(|index| self.state_actions.get(index).copied());
        let Some((_, author)) = self.account(cx) else {
            self.composer
                .update(cx, |composer, cx| composer.restore(&body, cx));
            return;
        };
        // The viewer's copies shown before it went are not it, whatever GitHub answers.
        let sent = conversation::Sent::comment(
            body.clone(),
            DateTime::from_timestamp(crate::clock::now(), 0).unwrap_or_default(),
            self.conversation(cx)
                .map_or(&[][..], |conversation| conversation.timeline.as_slice()),
        );
        let comment = (!body.trim().is_empty()).then_some(PullChange::Comment {
            body,
            author,
            at: sent.at,
        });
        let comment_task = comment.and_then(|change| self.submit(change, cx));
        if comment_task.is_none() && state.is_none() {
            return;
        }
        self.timeline.update(cx, Timeline::scroll_to_end);
        let task = cx.spawn(async move |this, cx| {
            if let Some(task) = comment_task
                && let Err(error) = task.await
            {
                this.update(cx, |this, cx| this.comment_failed(sent, &error, cx))
                    .ok();
                return;
            }
            if let Some(state) = state {
                this.update(cx, |this, cx| this.send(PullChange::State(state), cx))
                    .ok();
            }
        });
        self.sending.push(task);
    }

    /// The composer's comment was not posted, or may not have been: a refusal hands the text
    /// back at once; no clear answer reads the conversation again first, with a read that
    /// starts after the write (`ScopeSync::refresh_after_write`: never one already running,
    /// never a "304 unchanged"), and hands it back only when the comment is not there
    /// (`conversation::Unsure`).
    fn comment_failed(
        &mut self,
        sent: conversation::Sent,
        error: &lycoris_state::WriteError,
        cx: &mut Context<'_, Self>,
    ) {
        if !conversation::may_have_been_made(error) {
            self.composer
                .update(cx, |composer, cx| composer.restore(&sent.body, cx));
            return;
        }
        self.sync.update(cx, ScopeSync::refresh_after_write);
        let sync = self.sync.clone();
        self.unsure_comments.hold(sent, || {
            cx.observe(&sync, |this, _, cx| this.settle_comments(cx))
        });
        self.settle_comments(cx);
    }

    /// Once the conversation was read again, hands back each held comment it does not show,
    /// all of them (one after the other in the box), with a warning when the read failed too.
    /// A read GitHub failed that is about to be tried again quietly has not answered yet: the
    /// timeline is not the one read after the comment went, so the comments stay held.
    fn settle_comments(&mut self, cx: &mut Context<'_, Self>) {
        let sync = self.sync.read(cx);
        if self.unsure_comments.is_empty() || sync.is_fetching() || sync.is_retrying_quietly() {
            return;
        }
        let read_failed = sync.problem().is_some();
        let timeline = sync
            .latest()
            .map_or(&[][..], |value| value.conversation.timeline.as_slice());
        let mut claimed = std::collections::HashSet::new();
        let back: Vec<conversation::Sent> = self
            .unsure_comments
            .take()
            .into_iter()
            .filter(|sent| !conversation::comment_landed(timeline, sent, &mut claimed))
            .collect();
        if back.is_empty() {
            return;
        }
        for sent in back {
            self.composer
                .update(cx, |composer, cx| composer.restore(&sent.body, cx));
        }
        if read_failed {
            crate::notices::post(
                lycoris_state::NewNotice::warning(conversation::COMMENT_MAY_BE_POSTED),
                cx,
            );
        }
    }

    /// A reply got no clear answer: the threads (and the pending review, which a reply may
    /// have joined) are read again before its text comes back.
    fn reply_unsure(
        &mut self,
        thread_id: String,
        sent: conversation::Sent,
        error: lycoris_state::WriteError,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        // Reads that start after the write: never one already running, never a "304".
        let pending = self.pending.read(cx).sync().clone();
        pending.update(cx, ScopeSync::refresh_after_write);
        let sync = self.threads.read(cx).sync().clone();
        sync.update(cx, ScopeSync::refresh_after_write);
        self.unsure_replies.hold((thread_id, sent, error), || {
            cx.observe_in(&sync, window, |this, _, window, cx| {
                this.settle_replies(window, cx);
            })
        });
        self.settle_replies(window, cx);
    }

    /// Once the threads were read again, hands back each held reply they do not show.
    fn settle_replies(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let threads = self.threads.read(cx);
        let sync = threads.sync().read(cx);
        if self.unsure_replies.is_empty() || sync.is_fetching() {
            return;
        }
        let read_failed = sync.problem().is_some();
        let mut claimed = std::collections::HashSet::new();
        let back: Vec<_> = self
            .unsure_replies
            .take()
            .into_iter()
            .filter(|(thread, sent, _)| {
                !threads.threads().is_some_and(|listed| {
                    conversation::reply_landed(listed, thread, sent, &mut claimed)
                })
            })
            .collect();
        for (thread, sent, error) in back {
            let body = sent.body;
            // Read again and not there: it was not sent. Not read: it may have been.
            let notice = if read_failed {
                lycoris_state::NewNotice::warning(conversation::COMMENT_MAY_BE_POSTED)
            } else {
                reply_not_sent(&error)
            };
            restore_reply(
                &self.repo,
                &self.threads,
                &thread,
                &body,
                notice,
                window,
                cx,
            );
        }
    }

    // Title editing.

    /// Turns the title into a field (F2, or a click on the title) when the viewer may edit.
    pub(crate) fn edit_title(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(pull) = self
            .conversation(cx)
            .map(|conversation| conversation.pull.clone())
        else {
            return;
        };
        if !pull.viewer.update || self.title_editor.is_some() {
            return;
        }
        let editor = cx.new(|cx| TextInput::new(window, cx).with_text(&pull.title));
        editor.update(cx, TextInput::select_all);
        let subscription =
            cx.subscribe_in(
                &editor,
                window,
                |this, editor, event, window, cx| match event {
                    lycoris_ui::TextInputEvent::Confirmed => {
                        let title = editor.read(cx).text().trim().to_owned();
                        this.save_title(title, window, cx);
                    }
                    lycoris_ui::TextInputEvent::Cancelled | lycoris_ui::TextInputEvent::Blurred => {
                        this.cancel_title(window, cx);
                    }
                    _ => {}
                },
            );
        editor.focus_handle(cx).focus(window, cx);
        self.title_editor = Some((editor, subscription));
        cx.notify();
    }

    /// Whether the base can be changed: an open pull request the viewer may edit.
    fn base_editable(&self, cx: &App) -> bool {
        self.conversation(cx).is_some_and(|conversation| {
            let pull = &conversation.pull;
            pull.state == lycoris_github::PullState::Open && pull.viewer.update
        })
    }

    /// Opens the base branch picker under the base, or closes it when open. It lists
    /// the branches the active repository's clone knows on this pull request's remote, when
    /// it is this pull request's repository; any other branch can be typed.
    pub(crate) fn toggle_base_picker(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.base_picker.take().is_some() {
            self.focus.focus(window, cx);
            cx.notify();
            return;
        }
        if !self.base_editable(cx) {
            return;
        }
        let Some(pull) = self
            .conversation(cx)
            .map(|conversation| conversation.pull.clone())
        else {
            return;
        };
        let head = (!pull.cross_repository).then(|| pull.head.branch.clone());
        let branches: Vec<String> = self
            .local_clone(cx)
            .and_then(|(model, github)| {
                let snapshot = model.read(cx).snapshot()?;
                Some(crate::pull_requests::remote_branches(
                    snapshot,
                    &github.remote,
                ))
            })
            .unwrap_or_default()
            .into_iter()
            .filter(|branch| Some(branch) != head.as_ref())
            .collect();
        let picker = cx.new(|cx| BasePicker::new(pull.base.clone(), branches, window, cx));
        let subscription =
            cx.subscribe_in(
                &picker,
                window,
                |this, picker, event, window, cx| match event {
                    BasePickerEvent::Chose(base) => this.change_base(base.clone(), cx),
                    BasePickerEvent::Dismissed => {
                        let had_focus = picker.focus_handle(cx).contains_focused(window, cx);
                        this.base_picker = None;
                        if had_focus {
                            this.focus.focus(window, cx);
                        }
                        cx.notify();
                    }
                },
            );
        picker.focus_handle(cx).focus(window, cx);
        self.base_picker = Some((picker, subscription));
        cx.notify();
    }

    /// Sends the new base, shown at once. When GitHub refuses it the base goes back and the
    /// header says why, in words for the usual cause (no such branch on GitHub).
    fn change_base(&mut self, base: String, cx: &mut Context<'_, Self>) {
        let Some((account, _)) = self.account(cx) else {
            return;
        };
        self.error = None;
        let change = PullChange::Base(base.clone());
        let Some(task) = self
            .sync
            .update(cx, |sync, cx| submit_pull_change(sync, account, change, cx))
        else {
            return;
        };
        self.sending.retain(|task| !task.is_ready());
        self.sending.push(cx.spawn(async move |this, cx| {
            if let Err(error) = task.await {
                let message = base_refusal(&error, &base).unwrap_or_else(|| error.to_string());
                let _ = this.update(cx, |this, cx| {
                    this.error = Some(message.into());
                    cx.notify();
                });
            }
        }));
        cx.notify();
    }

    fn save_title(&mut self, title: String, window: &mut Window, cx: &mut Context<'_, Self>) {
        let current = self
            .conversation(cx)
            .map(|conversation| conversation.pull.title.clone());
        self.title_editor = None;
        if !title.is_empty() && current.as_deref() != Some(title.as_str()) {
            self.send(PullChange::Title(title), cx);
        }
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn cancel_title(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.title_editor.take().is_some() {
            self.focus.focus(window, cx);
            cx.notify();
        }
    }

    // Drawing.

    /// The count beside `tab`'s name, when known.
    fn tab_count(&self, tab: Tab, cx: &App) -> Option<usize> {
        let pull = self.conversation(cx).map(|conversation| &conversation.pull);
        match tab {
            Tab::Conversation => pull.and_then(|pull| usize::try_from(pull.comment_count).ok()),
            Tab::Commits => pull.and_then(|pull| usize::try_from(pull.commit_count).ok()),
            // The checks are read when the tab is first shown (no request on open); from
            // then on the tab counts what it lists (`ChecksView::check_count`).
            Tab::Checks => self
                .checks
                .as_ref()
                .and_then(|(_, view)| view.read(cx).check_count(cx)),
            Tab::Files => pull.and_then(|pull| usize::try_from(pull.changed_files).ok()),
        }
    }

    fn render_tabs(&self, cx: &mut Context<'_, Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let tabs = Tab::ALL
            .into_iter()
            .fold(Tabs::new("pull-detail-tabs"), |tabs, tab| {
                tabs.tab(tab.label(), self.tab_count(tab, cx))
            });
        let entity = cx.entity();
        // The hairline spans the window; the tabs line up with the page column.
        div()
            .flex_none()
            .border_b(metrics::HAIRLINE)
            .border_color(colors.border_subtle)
            .child(conversation::page_column().child(
                tabs.selected(self.tab.index()).on_host_divider().on_select(
                    move |index, window, cx| {
                        if let Some(tab) = Tab::ALL.get(index).copied() {
                            entity.update(cx, |this, cx| this.show_tab(tab, window, cx));
                        }
                    },
                ),
            ))
            .into_any_element()
    }

    fn render_conversation(&self, cx: &mut Context<'_, Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let typography = cx.theme().typography.clone();
        let truncated = self
            .conversation(cx)
            .filter(|conversation| !conversation.timeline_complete)
            .map(|conversation| {
                let url = conversation.pull.url.clone();
                div()
                    .id("pull-timeline-truncated")
                    .debug_selector(|| "pull-timeline-truncated".into())
                    .flex_none()
                    .pt_3()
                    .type_style(typography.sm())
                    .text_color(colors.text_tertiary)
                    .cursor_pointer()
                    .hover(|line| line.text_color(colors.text_secondary))
                    .on_click(move |_, _, cx| github_status::open_web(&url, cx))
                    .child(format!(
                        "Showing the first {} of {} timeline items. Open on GitHub for the rest.",
                        conversation.timeline.len(),
                        conversation.timeline_total
                    ))
            });
        // One page column: the timeline takes what the column leaves, the metadata column
        // keeps its width a fixed gap beside it (GitHub's layout), however wide the window.
        conversation::page_column()
            .relative()
            .flex()
            .flex_1()
            .min_h_0()
            .gap(metrics::CONVERSATION_SIDEBAR_GAP)
            .child(
                conversation::timeline_column()
                    .flex()
                    .flex_col()
                    .children(truncated)
                    .child(
                        div()
                            .debug_selector(|| "pull-timeline".into())
                            .flex_1()
                            .min_h_0()
                            .pt_4()
                            .child(self.timeline.clone()),
                    ),
            )
            // On a narrow page the sidebar is the timeline's last row instead.
            .when(!self.placement.stacked(), |page| {
                page.child(
                    conversation::sidebar_column()
                        .id("pull-sidebar")
                        .debug_selector(|| "pull-sidebar".into())
                        .overflow_y_scroll()
                        .pt_4()
                        .pb_6()
                        .child(self.sidebar.clone()),
                )
            })
            .child(self.placement.watcher(cx.entity_id()))
            .into_any_element()
    }

    /// The shown tab's content: it fills the space under the tab row and scrolls itself.
    fn render_tab(&self, tab: Tab, cx: &mut Context<'_, Self>) -> AnyElement {
        match tab {
            Tab::Conversation => self.render_conversation(cx),
            Tab::Commits => div()
                .flex_1()
                .min_h_0()
                .child(self.commits.clone())
                .into_any_element(),
            Tab::Checks => div()
                .id("pull-checks")
                .debug_selector(|| "pull-checks".into())
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                // No side padding here: the rows bring their own (`ChecksView`), and a
                // message's own inset then puts it on the page column.
                .py_4()
                .children(self.checks.as_ref().map(|(_, view)| view.clone()))
                .into_any_element(),
            Tab::Files => div()
                .flex_1()
                .min_h_0()
                .child(self.files.clone())
                .into_any_element(),
        }
    }

    /// The merge status, once the pull request is cached or read.
    pub fn merge_status(&self) -> Option<&MergeStatus> {
        self.merge_status.as_ref()
    }

    /// The merge box's message after its last write failed, as it shows it.
    pub fn merge_error(&self, cx: &App) -> Option<SharedString> {
        self.merge_box.read(cx).error().cloned()
    }

    /// The merge-status strip; a click shows the conversation, which ends in the merge box.
    fn render_merge_strip(&self, cx: &mut Context<'_, Self>) -> Option<AnyElement> {
        let status = self.merge_status.as_ref()?;
        let entity = cx.entity().downgrade();
        Some(merge::strip(
            status,
            move |window, cx| {
                // Gone with the detail: nothing to show.
                entity
                    .update(cx, |this, cx| this.show_tab(Tab::Conversation, window, cx))
                    .ok();
            },
            cx,
        ))
    }

    /// The shown tab under the merge-status strip, for the tabs that carry it.
    fn render_tab_page(&self, cx: &mut Context<'_, Self>) -> AnyElement {
        let content = self.render_tab(self.tab, cx);
        if !self.tab.shows_merge_strip() {
            return content;
        }
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .children(self.render_merge_strip(cx))
            .child(content)
            .into_any_element()
    }

    /// The pull request's panes for F6, in visiting order: the conversation (or the tab
    /// shown), the composer while the viewer may comment on the Conversation tab (scrolled
    /// into view first, like `c`), and the metadata column while the viewer may edit it; on
    /// the Files tab, the shown file's diff, where `Shift+C` comments on lines.
    pub(crate) fn panes(&self, cx: &App) -> Vec<Pane> {
        let mut panes = vec![Pane::new("Pull request", self.focus.clone())];
        if self.tab == Tab::Files
            && let Some(diff) = self.files.read(cx).diff_focus(cx)
        {
            panes.push(Pane::new("Diff", diff));
        }
        if self.tab == Tab::Conversation && self.conversation(cx).is_some() {
            if !self.composer.read(cx).is_locked() {
                panes.push(
                    Pane::new("Comment", self.composer.focus_handle(cx)).reveal({
                        let timeline = self.timeline.clone();
                        move |_, cx| timeline.update(cx, Timeline::reveal_composer)
                    }),
                );
            }
            if self.sidebar.read(cx).can_edit() {
                panes.push(Pane::new("Details", self.sidebar.focus_handle(cx)));
            }
        }
        panes
    }

    /// Shows the conversation and focuses the composer ("Comment", `c`), where Ctrl+Enter
    /// posts. The composer is the timeline's last row, so on a long conversation it is not
    /// drawn until scrolled to; the timeline scrolls it into view, or the shell would take
    /// the focus back from an element that stays undrawn.
    fn focus_composer(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.tab != Tab::Conversation {
            self.show_tab(Tab::Conversation, window, cx);
        }
        self.timeline.update(cx, Timeline::reveal_composer);
        self.composer.focus_handle(cx).focus(window, cx);
    }

    /// The viewer's review was submitted: GitHub has a new review decision and merge state,
    /// and lists the review's line comments as threads. The pull request is read again at
    /// once, as after a write of its own (`ScopeSync::refresh_after_write`: a poll already
    /// running predates the review and is dropped, and the probe goes without its ETag, so a
    /// "304 unchanged" cannot skip the read), so the merge box moves on without
    /// waiting for the next poll; a conversation that shows line comments then has the threads
    /// read once (`ReviewThreads::follow_conversation`), so the posted comments stay on their
    /// lines. Asking the threads here too would read them twice.
    fn review_submitted(&mut self, cx: &mut Context<'_, Self>) {
        self.sync.update(cx, ScopeSync::refresh_after_write);
    }

    /// Asks GitHub for the pull request again (F5): the conversation, and the commits, files
    /// and checks tabs read so far (a tab never opened is read when it first shows).
    pub(crate) fn refresh(&mut self, cx: &mut Context<'_, Self>) {
        self.sync.update(cx, ScopeSync::refresh);
        if let Some(value) = &self.value {
            self.stack_map
                .update(cx, |map, cx| map.refresh(&value.conversation.pull, cx));
        }
        // The threads change without the conversation changing (a reply, a resolve): asked
        // too, as the conversation's read would not ask for them when GitHub answers that
        // nothing changed.
        if self
            .value
            .as_ref()
            .is_some_and(|value| has_inline_comments(&value.conversation))
        {
            self.threads.update(cx, ReviewThreads::refresh);
        }
        self.commits.update(cx, CommitsTab::refresh);
        self.files.update(cx, files::PullFilesView::refresh);
        if let Some((_, checks)) = &self.checks {
            checks.update(cx, ChecksView::refresh);
        }
    }

    /// Nothing cached and the pull request could not be read: why, with Retry.
    fn render_problem(&self, problem: &ScopeProblem) -> AnyElement {
        let text = match problem {
            ScopeProblem::NoAccess => {
                "This pull request doesn't exist, or this account can't see it.".to_owned()
            }
            ScopeProblem::NoAccount | ScopeProblem::SignedOut => {
                format!("Sign in to {} to see this pull request.", self.repo.host)
            }
            other => github_status::message(other),
        };
        let sync = self.sync.downgrade();
        github_status::problem_state_with(
            "pull-detail-problem",
            "pull-detail-retry",
            problem,
            text,
            move |_, cx| {
                // Gone with the detail: nothing left to ask for.
                sync.update(cx, ScopeSync::refresh).ok();
            },
        )
    }
}

/// The open repository when one of its remotes is `head` (the pull request's head
/// repository): a suggestion is then committed there when its branch is checked out at the
/// head (`suggestions::local_target` checks that), with undo.
fn head_clone(head: &RemoteRepo, cx: &App) -> Option<Entity<lycoris_state::RepositoryModel>> {
    let model = AppState::global(cx)
        .workspace
        .read(cx)
        .active(cx)
        .cloned()?;
    let ours = model.read(cx).snapshot()?.remotes.iter().any(|remote| {
        crate::pull_requests::context::remote_repo(remote).is_some_and(|hosted| {
            hosted.host == head.host
                && hosted.owner.eq_ignore_ascii_case(&head.owner)
                && hosted.name.eq_ignore_ascii_case(&head.name)
        })
    });
    ours.then_some(model)
}

/// Whether a review in `conversation` has inline comments, which the threads draw.
fn has_inline_comments(conversation: &Conversation) -> bool {
    conversation.timeline.iter().any(|item| {
        matches!(item, lycoris_github::TimelineItem::Review(review) if review.comment_count > 0)
    })
}

/// Puts a reply that was not sent back under `thread`: as the thread's draft, unless
/// something new was written there meanwhile, in its reply field (opened again so it reads
/// the draft), and posts `notice` (why it was not sent, or that it may have been).
fn restore_reply(
    repo: &RemoteRepo,
    threads: &Entity<ReviewThreads>,
    thread: &str,
    body: &str,
    notice: lycoris_state::NewNotice,
    window: &mut Window,
    cx: &mut App,
) {
    let number = threads.read(cx).number();
    if let Some((account, _)) = viewer_account(repo, cx) {
        let key = DraftKey::GitHub(GitHubDraftKey {
            account,
            repo: repo.clone(),
            item: DraftItem::Pull(number),
            slot: DraftSlot::Reply(thread.to_owned()),
        });
        let drafts = AppState::global(cx).drafts.clone();
        drafts.update(cx, |drafts, cx| {
            if drafts.get(&key).is_none() {
                drafts.set(key, Draft::text(body), cx);
            }
        });
    }
    threads.update(cx, |threads, cx| {
        threads.close_reply(thread, cx);
        threads.open_reply(thread, window, cx);
    });
    crate::notices::post(notice, cx);
}

/// The notice beside a reply handed back because it was not sent.
fn reply_not_sent(error: &lycoris_state::WriteError) -> lycoris_state::NewNotice {
    lycoris_state::NewNotice::error(format!("Your reply wasn't sent. {error}"))
}

/// The account that acts in `repo` (the one it is bound to, else the host's default)
/// and the viewer as a comment's author, or `None` when nobody is signed in there.
pub(crate) fn viewer_account(
    repo: &RemoteRepo,
    cx: &App,
) -> Option<(lycoris_store::AccountKey, Actor)> {
    let session = AppState::global(cx).session.read(cx);
    session.account_for_repo(repo).map(|account| {
        let actor = account.viewer.as_ref().map_or_else(
            || Actor {
                login: account.key.login.clone(),
                avatar_url: String::new(),
                is_bot: false,
            },
            |viewer| Actor {
                login: viewer.login.clone(),
                avatar_url: viewer.avatar_url.clone(),
                is_bot: false,
            },
        );
        (account.key.clone(), actor)
    })
}

/// The reads made while GitHub computes the merge state ([`RECHECK_DELAYS`]).
#[derive(Default)]
struct Recheck {
    /// How many were made since the state was last known.
    made: usize,
    /// The next one, waiting.
    timer: Option<Task<()>>,
}

impl Focusable for PullRequestDetail {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for PullRequestDetail {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let sidebar = gpui::AnyView::from(self.sidebar.clone());
        self.placement.place(&self.timeline, &sidebar, window, cx);
        let problem = self.problem.clone();
        let synced_at = self.synced_at;
        let has_value = self.value.is_some();
        let loading = !has_value && problem.is_none();
        let skeleton = self.skeleton.visible(loading, cx);
        let body = match (&problem, has_value) {
            (Some(problem), false) => self.render_problem(problem),
            (_, false) if skeleton => github_status::skeleton(
                "pull-detail-loading",
                github_status::SkeletonColumn::Page,
                cx,
            ),
            (_, false) => div().flex_1().into_any_element(),
            (_, true) => self.render_tab_page(cx),
        };
        let banner = problem.as_ref().filter(|_| has_value).and_then(|problem| {
            let sync = self.sync.downgrade();
            github_status::banner("pull-detail-banner", problem, synced_at, move |_, cx| {
                sync.update(cx, ScopeSync::refresh).ok();
            })
        });
        // Close and reopen are handled only while the viewer may make that change, so the
        // palette offers exactly what the composer's buttons offer.
        let close = self.state_actions.contains(&PullStateChange::Closed);
        let reopen = self.state_actions.contains(&PullStateChange::Open);
        // `R` opens the review panel exactly where the header draws its button: on an open
        // pull request.
        let reviewable = self
            .conversation(cx)
            .is_some_and(|conversation| conversation.pull.state == lycoris_github::PullState::Open);
        div()
            .id("pull-detail")
            .key_context("PullRequestDetail")
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &Back, window, cx| {
                // Esc closes the title's field (it passes Esc on) or the review panel first.
                if this.title_editor.is_some() {
                    this.cancel_title(window, cx);
                } else if this.review_panel.is_some() {
                    this.toggle_review_panel(window, cx);
                } else {
                    cx.emit(DetailEvent::Back);
                }
            }))
            .on_action(cx.listener(|this, _: &CommentAction, window, cx| {
                this.focus_composer(window, cx);
            }))
            // `N` walks the threads drawn: the conversation's, only while it shows; on
            // another tab the key goes on to that tab.
            .when(self.tab == Tab::Conversation, |detail| {
                detail
                    .on_action(cx.listener(|this, _: &NextThread, _, cx| {
                        this.timeline
                            .update(cx, |timeline, cx| timeline.walk_threads(true, cx));
                    }))
                    .on_action(cx.listener(|this, _: &PreviousThread, _, cx| {
                        this.timeline
                            .update(cx, |timeline, cx| timeline.walk_threads(false, cx));
                    }))
            })
            .when(close, |detail| {
                detail.on_action(cx.listener(|this, _: &Close, _, cx| {
                    this.send(PullChange::State(PullStateChange::Closed), cx);
                }))
            })
            .when(reopen, |detail| {
                detail.on_action(cx.listener(|this, _: &Reopen, _, cx| {
                    this.send(PullChange::State(PullStateChange::Open), cx);
                }))
            })
            .on_action(cx.listener(|this, _: &ShowConversation, window, cx| {
                this.show_tab(Tab::Conversation, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ShowCommits, window, cx| {
                this.show_tab(Tab::Commits, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ShowChecks, window, cx| {
                this.show_tab(Tab::Checks, window, cx);
            }))
            .on_action(cx.listener(|this, _: &files::ShowFiles, window, cx| {
                this.show_tab(Tab::Files, window, cx);
            }))
            .on_action(cx.listener(Self::on_open_pull_commit))
            .on_action(cx.listener(|this, _: &EditTitle, window, cx| this.edit_title(window, cx)))
            .on_action(cx.listener(|this, _: &CopyLink, _, cx| {
                if let Some(conversation) = this.conversation(cx) {
                    let url = conversation.pull.url.clone();
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(url));
                }
            }))
            // Ctrl+Shift+G here is the pull request shown, not the checked-out branch's
            // (which the same action opens from anywhere else).
            .on_action(cx.listener(|this, _: &OpenOnGitHub, _, cx| {
                match this.conversation(cx).map(|conversation| conversation.pull.url.clone()) {
                    Some(url) => github_status::open_web(&url, cx),
                    // Not read yet: the branch's own pull request, as elsewhere.
                    None => cx.propagate(),
                }
            }))
            .when(reviewable, |detail| {
                detail.on_action(cx.listener(|this, _: &OpenReview, window, cx| {
                    if this.review_panel.is_none() {
                        this.toggle_review_panel(window, cx);
                    }
                }))
            })
            .when(self.merge_box.read(cx).conflicts().is_some(), |detail| {
                detail.on_action(cx.listener(|this, _: &ResolveConflicts, _, cx| {
                    let conflicts = this.merge_box.read(cx).conflicts().cloned();
                    if let Some(conflicts) = conflicts {
                        crate::pull_requests::resolve::resolve(&conflicts, cx);
                    }
                }))
            })
            .map(|detail| self.stack_actions(detail, cx))
            .when(self.base_editable(cx), |detail| {
                detail.on_action(cx.listener(|this, _: &ChangeBase, window, cx| {
                    if this.base_picker.is_none() {
                        this.toggle_base_picker(window, cx);
                    }
                }))
            })
            .flex()
            .flex_col()
            .size_full()
            .child(self.render_header(
                window.viewport_size().height < metrics::COMPACT_HEADER_BELOW,
                cx,
            ))
            .when(has_value, |detail| detail.child(self.render_tabs(cx)))
            .children(
                banner.map(|banner| conversation::page_column().flex_none().pt_2().child(banner)),
            )
            .child(body)
    }
}

/// Whether `sync` holds anything from GitHub (a value, read or cached, or a problem): a tab
/// read so far, which a refresh asks again. A tab never opened holds nothing and is read when
/// it first shows; refreshing it would ask GitHub for what nobody looks at.
fn read_so_far<S: GitHubScope>(sync: &ScopeSync<S>) -> bool {
    sync.latest().is_some() || sync.problem().is_some()
}
