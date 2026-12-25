//! [`IssueDetailView`]: one issue, laid out like a pull request's
//! conversation without checks or a merge box.
//!
//! - **Header**: a back link, the title in the large type with `#n` (a click or F2 renames
//!   it in place when the viewer may edit the issue), then the state pill and
//!   "mkovac opened this 3 days ago", "4 comments" as separate quiet spans. At the
//!   right, a more menu (Copy link, Open on GitHub, Create branch for this issue, and Close
//!   as duplicate of… while the issue is open).
//! - **Conversation**: the shared [`Timeline`] (description, comments, events) with the
//!   shared [`Composer`] at its end, whose secondary buttons close (as completed or not
//!   planned) or reopen, with or without a comment. That is the one place those live, as on
//!   the pull request detail.
//! - **Metadata column**: the shared [`MetaSidebar`] (assignees, labels and milestone, each
//!   editable with its picker, and the pull requests that close the issue), then the parent
//!   issue and the sub-issue progress ("2 of 5 done"), read-only. On a page too narrow for
//!   it beside the timeline ([`metrics::CONVERSATION_STACK_WIDTH`]) the column moves under
//!   the composer, inside the timeline's scroll ([`Timeline::set_footer_below`]).
//!
//! Every change (comment, edit, reaction, label, assignee, milestone, close, reopen) goes
//! through the issue's [`ScopeSync`] with an optimistic edit that rolls back if GitHub
//! refuses. Closing sends the documented `state` and `state_reason` (and
//! `duplicate_issue_id`) and posts a toast whose Reopen undoes it. The issue's data is an
//! [`IssueDetailScope`]: cached first, fetched when opened, and polled while shown. Opening
//! it draws at once: the list's row in the header until the detail is read, a skeleton only
//! after [`lycoris_theme::motion::LOADING_DELAY`], and what GitHub has answered so far while
//! a long conversation is still being fetched. The screen keeps the issues it opened lately
//! alive, so reopening one draws it complete in its first frame.

use gpui::{
    AnyElement, AnyView, App, AppContext as _, Context, DismissEvent, Entity, EventEmitter,
    FocusHandle, Focusable, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div,
    prelude::FluentBuilder as _,
};
use lycoris_assets::IconName;
use lycoris_git::RemoteRepo;
use lycoris_github::{
    Actor, BodyOf, Comment, CommentNodeId, IssueDetail, IssueState, IssueSummary, IssueUpdate,
    IssueViewer, LockReason, Reaction, ReactionContent, Reference, RelatedIssue, RelatedIssues,
    RepoPermission, RepoRef, StateChange, SubIssueProgress, TimelineItem, WriteRequest,
};
use lycoris_state::{
    IssueDetailScope, IssueDetailValue, IssueListScope, NewNotice, NewWrite, ScopeEvent,
    ScopeProblem, ScopeSync, TaskToggle, WriteError, toggle_issue_task,
};
use lycoris_theme::{ActiveTheme as _, Typography, metrics};
use lycoris_ui::github::StatePill;
use lycoris_ui::{
    Button, ButtonSize, Dialog, Icon, IconButton, Menu, MenuEntry, PopoverAnchor, PopoverPlacement,
    StyledExt as _, Surface, TextInput, TextInputEvent, Tooltip,
};

use super::actions::{
    Back, Close, CloseNotPlanned, Comment as CommentAction, CopyLink, CreateBranch, EditTitle,
    OpenIssue, OpenOnGitHub, Pin, Reopen, Unpin,
};
use super::branch::{BranchTarget, LinkTarget};
use super::row::item_state;
use crate::AppState;
use crate::clock::Age;
use crate::conversation::lock::{self, LockDialog};
use crate::conversation::{
    self, Composer, ComposerAction, ComposerEvent, MetaPlacement, MetaSection, MetaSidebar,
    MetaSidebarEvent, Metadata, Timeline, TimelineEvent, TimelineItems,
};
use crate::github_status;
use crate::inline_text::TitleText;
use crate::panes::Pane;
use crate::shell::{Shell, close_dialog, close_if_shown, dialog_handler};

/// What the detail asks its screen to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DetailEvent {
    /// Return to the list.
    Back,
    /// The issue was closed or reopened (optimistically).
    StateChanged {
        /// The issue.
        number: u64,
        /// Its new state.
        state: IssueState,
    },
}

/// One issue's view.
pub struct IssueDetailView {
    focus: FocusHandle,
    repo: RemoteRepo,
    number: u64,
    /// The list's row for the issue, drawn until the detail arrives.
    summary: Option<IssueSummary>,
    /// Whether the issue belongs to the active repository (a branch can be made for it).
    in_active_repo: bool,
    sync: Entity<ScopeSync<IssueDetailScope>>,
    /// Shown since its last explicit open: only the first show after an open (the list, a
    /// link, the Inbox, the command line) asks GitHub at once; a passive re-show does not.
    opened: bool,
    /// Whether the detail is shown now (`set_shown`).
    shown: bool,
    /// The scope generation last handed to the timeline, composer and sidebar.
    fed: Option<u64>,
    /// When the loading skeleton may show.
    skeleton: github_status::SkeletonDelay,
    timeline: Entity<Timeline>,
    composer: Entity<Composer>,
    sidebar: Entity<MetaSidebar>,
    /// The metadata column, beside the timeline or under it.
    meta: Entity<IssueMeta>,
    /// Where the metadata column goes: beside the timeline or, on a narrow page, under it.
    placement: MetaPlacement,
    /// How many frames drew the page (speed guards: a settled page draws none).
    frames_drawn: usize,
    /// What each of the composer's secondary buttons does, by index.
    composer_changes: Vec<StateChange>,
    /// Numbers the optimistic comments' ids, which start `pending:`.
    pending: u64,
    more_menu: Option<Entity<Menu>>,
    /// The title's field while the title is edited in place (F2 or a click), with its events.
    title_editor: Option<(Entity<TextInput>, Subscription)>,
    /// Why the last change failed.
    error: Option<SharedString>,
    /// Comments that got no clear answer, waiting for the issue to be read again
    /// (`conversation::Unsure`): what to look for.
    unsure_comments: conversation::Unsure<conversation::Sent>,
    _sync_events: Subscription,
    _timeline_events: Subscription,
    _composer_events: Subscription,
    _sidebar_events: Subscription,
}

impl EventEmitter<DetailEvent> for IssueDetailView {}

impl std::fmt::Debug for IssueDetailView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IssueDetailView")
            .field("repo", &self.repo)
            .field("number", &self.number)
            .finish_non_exhaustive()
    }
}

/// The toast after closing with `change`.
pub(crate) fn closed_text(number: u64, change: StateChange) -> String {
    match change {
        StateChange::CloseCompleted => format!("Closed #{number} as completed"),
        StateChange::CloseNotPlanned => format!("Closed #{number} as not planned"),
        StateChange::CloseDuplicate { .. } => format!("Closed #{number} as a duplicate"),
        StateChange::Reopen => format!("Reopened #{number}"),
    }
}

/// What a pending write is called in lists of unsent changes.
fn write_label(number: u64, change: StateChange) -> String {
    match change {
        StateChange::Reopen => format!("Reopen #{number}"),
        _ => format!("Close #{number}"),
    }
}

/// The composer's secondary buttons for an issue in `state`, and what each does.
pub(crate) fn composer_actions(
    state: IssueState,
    viewer: IssueViewer,
) -> Vec<(ComposerAction, StateChange)> {
    let action = |label: &'static str, with_comment: &'static str, change| {
        (
            ComposerAction {
                label: label.into(),
                with_comment: with_comment.into(),
            },
            change,
        )
    };
    match state {
        IssueState::Open if viewer.can_close => vec![
            action(
                "Close issue",
                "Close with comment",
                StateChange::CloseCompleted,
            ),
            action(
                "Close as not planned",
                "Close as not planned with comment",
                StateChange::CloseNotPlanned,
            ),
        ],
        IssueState::Closed(_) if viewer.can_reopen => vec![action(
            "Reopen issue",
            "Reopen with comment",
            StateChange::Reopen,
        )],
        _ => Vec::new(),
    }
}

/// Why the viewer can't comment, if they can't: signed out, or a locked conversation (where
/// only collaborators with write access may comment).
pub(crate) fn comment_lock(
    detail: &IssueDetail,
    signed_in: bool,
    host: &str,
) -> Option<SharedString> {
    if !signed_in {
        return Some(format!("Sign in to {host} to comment.").into());
    }
    let reason = detail.locked?;
    if detail.viewer.permission >= RepoPermission::Write {
        return None;
    }
    Some(
        match reason.words() {
            Some(words) => {
                format!("This conversation is locked as {words}. Only collaborators can comment.")
            }
            None => "This conversation is locked. Only collaborators can comment.".to_owned(),
        }
        .into(),
    )
}

/// Adds (`add`) or removes the viewer's `content` reaction in `reactions`, as GitHub will.
pub(crate) fn apply_reaction(reactions: &mut Vec<Reaction>, content: ReactionContent, add: bool) {
    if let Some(reaction) = reactions
        .iter_mut()
        .find(|reaction| reaction.content == content)
    {
        if reaction.viewer_reacted == add {
            return;
        }
        reaction.viewer_reacted = add;
        reaction.count = if add {
            reaction.count + 1
        } else {
            reaction.count.saturating_sub(1)
        };
        reactions.retain(|reaction| reaction.count > 0);
    } else if add {
        reactions.push(Reaction {
            content,
            count: 1,
            viewer_reacted: true,
        });
    }
}

/// The people in the conversation, offered first for `@` completion: the author, the
/// assignees and everyone who commented, each once.
fn participants(detail: &IssueDetail) -> Vec<Actor> {
    let commenters = detail.timeline.iter().filter_map(|item| match item {
        TimelineItem::Comment(comment) => comment.author.clone(),
        _ => None,
    });
    let mut people: Vec<Actor> = Vec::new();
    for actor in detail
        .summary
        .author
        .clone()
        .into_iter()
        .chain(detail.assignees.iter().cloned())
        .chain(commenters)
    {
        if !people.iter().any(|known| known.login == actor.login) {
            people.push(actor);
        }
    }
    people
}

/// The first comment in the timeline that `matches`.
fn comment_mut(
    detail: &mut IssueDetail,
    matches: impl Fn(&Comment) -> bool,
) -> Option<&mut Comment> {
    detail.timeline.iter_mut().find_map(|item| match item {
        TimelineItem::Comment(comment) if matches(comment) => Some(comment),
        _ => None,
    })
}

impl IssueDetailView {
    /// The view of issue `number` of `repo`, drawing `summary` (the list's row) until the
    /// detail arrives.
    pub(crate) fn new(
        repo: RemoteRepo,
        number: u64,
        summary: Option<IssueSummary>,
        in_active_repo: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let scope = IssueDetailScope {
            host: repo.host.clone(),
            repo: RepoRef::new(repo.owner.clone(), repo.name.clone()),
            number,
        };
        let context = AppState::global(cx).github.clone();
        let sync = cx.new(|cx| ScopeSync::new(scope, context, cx));
        let sync_events =
            cx.subscribe_in(&sync, window, |this, _, event, window, cx| match event {
                ScopeEvent::Changed => {
                    this.feed(window, cx);
                    cx.notify();
                }
                ScopeEvent::WriteFailed { error, .. } => {
                    this.error = Some(error.to_string().into());
                    cx.notify();
                }
            });
        let timeline = cx.new(|cx| Timeline::new(repo.clone(), window, cx));
        let composer = cx.new(|cx| Composer::new(repo.clone(), window, cx));
        // The unsent comment is kept per issue, across issue switches and restarts.
        composer.update(cx, |composer, cx| {
            composer.keep_drafts(
                lycoris_state::DraftItem::Issue(number),
                lycoris_state::DraftSlot::Comment,
                window,
                cx,
            );
        });
        let sidebar = cx.new(|cx| MetaSidebar::new(repo.clone(), window, cx));
        let meta = cx.new(|_| IssueMeta {
            repo: repo.clone(),
            sync: sync.clone(),
            sidebar: sidebar.clone(),
            stacked: false,
        });
        timeline.update(cx, |timeline, cx| {
            timeline.set_footer(Some(composer.clone().into()), cx);
        });
        let timeline_events = cx.subscribe(&timeline, |this, _, event: &TimelineEvent, cx| {
            this.on_timeline_event(event.clone(), cx);
        });
        let composer_events = cx.subscribe(&composer, |this, _, event: &ComposerEvent, cx| {
            let ComposerEvent::Submit { body, action } = event;
            this.submit(body.clone(), *action, cx);
        });
        let sidebar_events = cx.subscribe(&sidebar, |this, _, event: &MetaSidebarEvent, cx| {
            this.on_sidebar_event(event.clone(), cx);
        });
        let mut view = Self {
            focus: cx.focus_handle(),
            repo,
            number,
            summary,
            in_active_repo,
            sync,
            opened: false,
            shown: false,
            fed: None,
            skeleton: github_status::SkeletonDelay::default(),
            timeline,
            composer,
            sidebar,
            meta,
            placement: MetaPlacement::default(),
            frames_drawn: 0,
            composer_changes: Vec::new(),
            pending: 0,
            more_menu: None,
            title_editor: None,
            error: None,
            unsure_comments: conversation::Unsure::default(),
            _sync_events: sync_events,
            _timeline_events: timeline_events,
            _composer_events: composer_events,
            _sidebar_events: sidebar_events,
        };
        view.feed(window, cx);
        view
    }

    /// The issue's repository.
    pub fn repo(&self) -> &RemoteRepo {
        &self.repo
    }

    /// The issue's number.
    pub fn number(&self) -> u64 {
        self.number
    }

    /// The issue's detail, once cached or fetched; while a long conversation is still being
    /// fetched, what GitHub has answered so far.
    pub fn detail<'a>(&self, cx: &'a App) -> Option<&'a IssueDetail> {
        self.sync.read(cx).latest().map(|value| &value.detail)
    }

    /// The message after a failed change.
    pub fn error(&self) -> Option<&SharedString> {
        self.error.as_ref()
    }

    /// The composer at the end of the conversation.
    pub fn composer(&self) -> &Entity<Composer> {
        &self.composer
    }

    /// The conversation.
    pub fn timeline(&self) -> &Entity<Timeline> {
        &self.timeline
    }

    /// Focuses the view (its keys: Esc goes back).
    pub(crate) fn focus(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.focus.focus(window, cx);
    }

    /// The issue's panes for F6, in visiting order: the conversation, the composer while the
    /// viewer may comment (scrolled into view first, like `c`), and the metadata column while
    /// the viewer may edit it.
    pub(crate) fn panes(&self, cx: &App) -> Vec<Pane> {
        let mut panes = vec![Pane::new("Issue", self.focus.clone())];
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
        panes
    }

    /// Focuses the composer ("Comment", `c`), where Ctrl+Enter posts. The composer is the
    /// timeline's last row, so on a long conversation it is not drawn until scrolled to; the
    /// timeline scrolls it into view, or the shell would take the focus back from an element
    /// that stays undrawn.
    fn focus_composer(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.timeline.update(cx, Timeline::reveal_composer);
        self.composer.focus_handle(cx).focus(window, cx);
    }

    /// The user opened this issue again (the list's row, a link, an Inbox notification, the
    /// command line) while it was kept: ask GitHub once, now if it shows, else when it next
    /// shows. The ask is conditional, so an unchanged issue costs one 304. A passive re-show never
    /// comes here.
    pub(crate) fn open_again(&mut self, cx: &mut Context<'_, Self>) {
        if self.shown {
            self.refresh(cx);
        } else {
            self.opened = false;
        }
    }

    /// Asks GitHub for the issue again (F5, Retry).
    pub(crate) fn refresh(&mut self, cx: &mut Context<'_, Self>) {
        self.sync.update(cx, ScopeSync::refresh);
    }

    /// The detail started (`true`) or stopped being shown: only a shown issue polls. The
    /// first show after an open asks GitHub at once ([`Self::open_again`]); a passive
    /// re-show (Back, another screen and back) asks only once its answer is older than the
    /// detail poll.
    pub(crate) fn set_shown(&mut self, shown: bool, cx: &mut Context<'_, Self>) {
        self.shown = shown;
        let first_open = shown && !self.opened;
        self.opened |= shown;
        self.sync.update(cx, |sync, cx| {
            sync.set_shown(shown, cx);
            if first_open {
                // Opening an issue is the user asking: ask GitHub now (not again on
                // every return to it, which re-read the whole issue).
                sync.refresh(cx);
            }
        });
    }

    /// Says whether the issue belongs to the active repository now: a detail is kept while
    /// repositories are switched.
    pub(crate) fn set_in_active_repo(&mut self, here: bool, cx: &mut Context<'_, Self>) {
        if self.in_active_repo != here {
            self.in_active_repo = here;
            cx.notify();
        }
    }

    /// What "Create branch for this issue" needs, while the issue is in the active
    /// repository.
    pub(crate) fn branch_target(&self, cx: &App) -> Option<BranchTarget> {
        if !self.in_active_repo {
            return None;
        }
        let detail = self.detail(cx);
        let title = detail
            .map(|detail| detail.summary.title.clone())
            .or_else(|| self.summary.as_ref().map(|summary| summary.title.clone()))?;
        Some(BranchTarget {
            repo: self.repo.clone(),
            number: self.number,
            title,
            default_branch: detail.and_then(|detail| detail.default_branch.clone()),
            // GitHub makes and links the branch when the viewer can push.
            linked: detail
                .filter(|detail| detail.viewer.permission.can_write())
                .and_then(|detail| {
                    Some(LinkTarget {
                        issue_id: detail.id.clone(),
                        oid: detail.default_branch_oid.clone()?,
                    })
                }),
        })
    }

    /// The summary drawn: the detail's, else the list's row.
    fn shown_summary<'a>(&'a self, cx: &'a App) -> Option<&'a IssueSummary> {
        self.detail(cx)
            .map(|detail| &detail.summary)
            .or(self.summary.as_ref())
    }

    /// The signed-in account's login on the issue's host.
    fn viewer_login(&self, cx: &App) -> Option<String> {
        AppState::global(cx)
            .session
            .read(cx)
            .account_for_repo(&self.repo)
            .map(|account| account.key.login.clone())
    }

    /// Hands the current detail to the timeline, the composer and the metadata column,
    /// unless they already have this generation of it. The timeline shares the value.
    fn feed(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let sync = self.sync.read(cx);
        let generation = sync.generation();
        let Some(value) = sync.latest_arc() else {
            return;
        };
        if self.fed == Some(generation) {
            return;
        }
        self.fed = Some(generation);
        let detail = &value.detail;
        let login = self.viewer_login(cx);
        let lock = comment_lock(detail, login.is_some(), &self.repo.host);
        let description = Comment {
            id: detail.id.clone(),
            database_id: None,
            author: detail.summary.author.clone(),
            body: detail.body.clone(),
            body_html: detail.body_html.clone(),
            created_at: detail.summary.created_at,
            edited: detail.edited,
            url: detail.summary.url.clone(),
            minimized: None,
            viewer_can_update: detail.viewer.can_update,
            viewer_can_react: detail.viewer.can_react,
            viewer_did_author: detail
                .summary
                .author
                .as_ref()
                .is_some_and(|author| Some(&author.login) == login.as_ref()),
            reactions: detail.reactions.clone(),
        };
        let (actions, changes): (Vec<_>, Vec<_>) =
            composer_actions(detail.summary.state, detail.viewer)
                .into_iter()
                .unzip();
        self.composer_changes = changes;
        self.composer.update(cx, |composer, cx| {
            composer.set_actions(actions, cx);
            composer.set_locked(lock, window, cx);
            composer.set_participants(participants(detail), cx);
        });
        let viewer = crate::screens::pull_requests::detail::viewer_account(&self.repo, cx);
        let myself = viewer.map(|(_, viewer)| viewer);
        self.sidebar.update(cx, |sidebar, cx| {
            sidebar.set_metadata(
                Metadata {
                    assignees: detail.assignees.clone(),
                    labels: detail.labels.clone(),
                    milestone: detail.milestone.clone(),
                    linked: detail.linked_pulls.clone(),
                    subscription: detail.subscription,
                    can_edit: detail.viewer.can_label || detail.viewer.can_assign,
                    self_assignable: myself.filter(|_| detail.viewer.can_assign),
                    author: detail
                        .summary
                        .author
                        .as_ref()
                        .map(|author| author.login.clone()),
                    ..Metadata::default()
                },
                cx,
            );
            sidebar.set_branches(detail.linked_branches.clone(), cx);
        });
        let items = TimelineItems::of(value.clone(), |value| &value.detail.timeline);
        self.timeline.update(cx, |timeline, cx| {
            timeline.set_content(description, items, cx);
        });
    }

    // Writes.

    /// Sends `request` (called `label` while it waits) with `edit` applied to the issue at
    /// once; `None`, with a message, when signed out. The task ends with the write.
    fn send(
        &mut self,
        label: String,
        request: WriteRequest,
        edit: impl Fn(&mut IssueDetail) + 'static,
        cx: &mut Context<'_, Self>,
    ) -> Option<Task<Result<(), WriteError>>> {
        self.send_refreshing(label, request, None, edit, cx)
    }

    /// [`Self::send`]; `also` is the sync key of another scope the write changes.
    fn send_refreshing(
        &mut self,
        label: String,
        request: WriteRequest,
        also: Option<String>,
        edit: impl Fn(&mut IssueDetail) + 'static,
        cx: &mut Context<'_, Self>,
    ) -> Option<Task<Result<(), WriteError>>> {
        let Some(account) = AppState::global(cx)
            .session
            .read(cx)
            .account_for_repo(&self.repo)
            .map(|account| account.key.clone())
        else {
            self.error =
                Some(format!("Sign in to {} to change this issue.", self.repo.host).into());
            cx.notify();
            return None;
        };
        self.error = None;
        let mut write = NewWrite::new(account, label, request);
        if let Some(key) = also {
            write = write.refreshes(key);
        }
        let task = self.sync.update(cx, |sync, cx| {
            sync.write(
                write,
                move |value: &mut IssueDetailValue| edit(&mut value.detail),
                cx,
            )
        });
        cx.notify();
        Some(cx.spawn(async move |_, _| task.await.map(drop)))
    }

    fn repo_ref(&self) -> RepoRef {
        RepoRef::new(self.repo.owner.clone(), self.repo.name.clone())
    }

    // Title editing, as on the pull request detail.

    /// Whether the viewer may rename the issue: GitHub says they may update it.
    fn title_editable(&self, cx: &App) -> bool {
        self.detail(cx)
            .is_some_and(|detail| detail.viewer.can_update)
    }

    /// Turns the title into a field (F2, or a click on the title) when the viewer may edit.
    /// Enter saves a changed, non-empty title; Escape or leaving the field keeps the old one.
    pub(crate) fn edit_title(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if !self.title_editable(cx) || self.title_editor.is_some() {
            return;
        }
        let Some(title) = self.detail(cx).map(|detail| detail.summary.title.clone()) else {
            return;
        };
        let editor = cx.new(|cx| TextInput::new(window, cx).with_text(&title));
        editor.update(cx, TextInput::select_all);
        let subscription =
            cx.subscribe_in(
                &editor,
                window,
                |this, editor, event, window, cx| match event {
                    TextInputEvent::Confirmed => {
                        let title = editor.read(cx).text().trim().to_owned();
                        this.save_title(title, window, cx);
                    }
                    TextInputEvent::Cancelled | TextInputEvent::Blurred => {
                        this.cancel_title(window, cx);
                    }
                    _ => {}
                },
            );
        editor.focus_handle(cx).focus(window, cx);
        self.title_editor = Some((editor, subscription));
        cx.notify();
    }

    /// Sends `title` when it is not empty and differs from the issue's, shown at once; the
    /// scope rolls it back if GitHub refuses.
    fn save_title(&mut self, title: String, window: &mut Window, cx: &mut Context<'_, Self>) {
        let current = self.detail(cx).map(|detail| detail.summary.title.clone());
        self.title_editor = None;
        if !title.is_empty() && current.as_deref() != Some(title.as_str()) {
            let request = IssueUpdate {
                title: Some(title.clone()),
                ..IssueUpdate::default()
            }
            .write(&self.repo_ref(), self.number);
            let label = format!("Rename #{}", self.number);
            if let Some(task) = self.send(
                label,
                request,
                move |detail| detail.summary.title.clone_from(&title),
                cx,
            ) {
                // The outcome shows through the scope (`WriteFailed` rolls the edit back).
                task.detach();
            }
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

    /// Sends `change` with an optimistic edit; a close posts a toast whose Reopen undoes it.
    pub(crate) fn change_state(&mut self, change: StateChange, cx: &mut Context<'_, Self>) {
        let update = IssueUpdate {
            state: Some(change),
            ..IssueUpdate::default()
        };
        let request = update.write(&self.repo_ref(), self.number);
        let state = change.result();
        let Some(task) = self.send(
            write_label(self.number, change),
            request,
            move |detail| detail.summary.state = state,
            cx,
        ) else {
            return;
        };
        cx.emit(DetailEvent::StateChanged {
            number: self.number,
            state,
        });
        let toast = (change != StateChange::Reopen).then(|| {
            let view = cx.entity().downgrade();
            crate::undo::post_with_undo(
                NewNotice::success(closed_text(self.number, change)),
                move |_, cx| {
                    let _ = view.update(cx, |view, cx| view.change_state(StateChange::Reopen, cx));
                },
                cx,
            )
        });
        // The scope rolls its own edit back and says why (`WriteFailed`); the list's row and
        // the toast are taken back here.
        cx.spawn(async move |this, cx| {
            if task.await.is_ok() {
                return;
            }
            this.update(cx, |this, cx| {
                // Read now: the scope has taken this edit back and kept the others.
                let state = this.detail(cx).map(|detail| detail.summary.state);
                if let Some(state) = state {
                    cx.emit(DetailEvent::StateChanged {
                        number: this.number,
                        state,
                    });
                }
                if let Some(toast) = toast {
                    let notices = AppState::global(cx).notices.clone();
                    notices.update(cx, |notices, cx| notices.dismiss(toast, cx));
                }
            })
            .ok();
        })
        .detach();
    }

    /// The composer's Comment or one of its close or reopen buttons: posts `body` (when
    /// there is one) as a pending comment, then changes the state.
    fn submit(&mut self, body: String, action: Option<usize>, cx: &mut Context<'_, Self>) {
        let change = action.and_then(|index| self.composer_changes.get(index).copied());
        if !body.trim().is_empty() {
            self.post_comment(body, cx);
        }
        if let Some(change) = change {
            self.change_state(change, cx);
        }
    }

    fn post_comment(&mut self, body: String, cx: &mut Context<'_, Self>) {
        let viewer = AppState::global(cx)
            .session
            .read(cx)
            .account_for_repo(&self.repo)
            .map(|account| Actor {
                login: account.key.login.clone(),
                avatar_url: account
                    .viewer
                    .as_ref()
                    .map_or_default(|viewer| viewer.avatar_url.clone()),
                is_bot: false,
            });
        self.pending += 1;
        // The viewer's copies shown before it went are not it, whatever GitHub answers.
        let sent = conversation::Sent::comment(
            body,
            chrono::DateTime::from_timestamp(crate::clock::now(), 0).unwrap_or_default(),
            self.sync
                .read(cx)
                .latest()
                .map_or(&[][..], |value| value.detail.timeline.as_slice()),
        );
        let pending = Comment {
            id: format!("pending:{}", self.pending),
            database_id: None,
            author: viewer,
            body: sent.body.clone(),
            body_html: String::new(),
            created_at: sent.at,
            edited: false,
            url: String::new(),
            minimized: None,
            viewer_can_update: false,
            viewer_can_react: false,
            viewer_did_author: true,
            reactions: Vec::new(),
        };
        let request = WriteRequest::add_comment(&self.repo_ref(), self.number, &sent.body);
        let Some(task) = self.send(
            format!("Comment on #{}", self.number),
            request,
            move |detail| {
                detail.timeline.push(TimelineItem::Comment(pending.clone()));
                detail.summary.comments += 1;
            },
            cx,
        ) else {
            self.composer
                .update(cx, |composer, cx| composer.restore(&sent.body, cx));
            return;
        };
        self.timeline.update(cx, Timeline::scroll_to_end);
        cx.spawn(async move |this, cx| {
            // A refused comment comes back to the composer, so nothing typed is lost; one
            // that may be on GitHub only once the issue is read again without it.
            if let Err(error) = task.await
                && error != WriteError::Discarded
            {
                let _ = this.update(cx, |this, cx| this.comment_failed(sent, &error, cx));
            }
        })
        .detach();
    }

    /// The comment was not posted, or may not have been: a refusal hands the text back at
    /// once; no clear answer reads the issue again first, with a read that starts after the
    /// write (`ScopeSync::refresh_after_write`: never one already running, never a "304
    /// unchanged"), and hands it back only when the comment is not there
    /// (`conversation::Unsure`).
    fn comment_failed(
        &mut self,
        sent: conversation::Sent,
        error: &WriteError,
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

    /// Once the issue was read again, hands back each held comment it does not show, all of
    /// them (one after the other in the box), with a warning when the read failed too.
    /// A read GitHub failed that is about to be tried again quietly has not answered yet: the
    /// timeline is still the one read before the comment went, so the comments stay held.
    fn settle_comments(&mut self, cx: &mut Context<'_, Self>) {
        let sync = self.sync.read(cx);
        if self.unsure_comments.is_empty() || sync.is_fetching() || sync.is_retrying_quietly() {
            return;
        }
        let read_failed = sync.problem().is_some();
        let timeline = sync
            .latest()
            .map_or(&[][..], |value| value.detail.timeline.as_slice());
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
            crate::notices::post(NewNotice::warning(conversation::COMMENT_MAY_BE_POSTED), cx);
        }
    }

    fn on_timeline_event(&mut self, event: TimelineEvent, cx: &mut Context<'_, Self>) {
        let repo = self.repo_ref();
        let number = self.number;
        let task = match event {
            TimelineEvent::React {
                subject,
                content,
                add,
            } => {
                let request = if add {
                    WriteRequest::add_reaction(&subject, content)
                } else {
                    WriteRequest::remove_reaction(&subject, content)
                };
                let label = if add { "React" } else { "Remove a reaction" };
                self.send(
                    format!("{label} on #{number}"),
                    request,
                    move |detail| {
                        if detail.id == subject {
                            apply_reaction(&mut detail.reactions, content, add);
                        } else if let Some(comment) =
                            comment_mut(detail, |comment| comment.id == subject)
                        {
                            apply_reaction(&mut comment.reactions, content, add);
                        }
                    },
                    cx,
                )
            }
            TimelineEvent::EditDescription(body) => {
                let update = IssueUpdate {
                    body: Some(body.clone()),
                    ..IssueUpdate::default()
                };
                self.send(
                    format!("Edit #{number}"),
                    update.write(&repo, number),
                    move |detail| {
                        detail.body.clone_from(&body);
                        detail.edited = true;
                    },
                    cx,
                )
            }
            TimelineEvent::ToggleTask {
                comment,
                seen,
                toggled,
            } => {
                self.toggle_task(comment, seen, toggled, cx);
                None
            }
            // An issue has no reviews, so its timeline never offers to dismiss one.
            TimelineEvent::DismissReview { .. } => None,
            TimelineEvent::EditComment { id, body } => self.send(
                format!("Edit a comment on #{number}"),
                WriteRequest::edit_comment(&repo, id, &body),
                move |detail| {
                    if let Some(comment) =
                        comment_mut(detail, |comment| comment.database_id == Some(id))
                    {
                        comment.body.clone_from(&body);
                        comment.edited = true;
                    }
                },
                cx,
            ),
            TimelineEvent::DeleteComment { id } => self.send(
                format!("Delete a comment on #{number}"),
                WriteRequest::delete_comment(&repo, id),
                move |detail| {
                    detail.timeline.retain(|item| {
                        !matches!(item, TimelineItem::Comment(comment)
                            if comment.database_id == Some(id))
                    });
                },
                cx,
            ),
            TimelineEvent::HideComment { node, reason } => self.send(
                format!("Hide a comment on #{number}"),
                WriteRequest::hide_comment(&CommentNodeId::new(node.as_str()), reason),
                move |detail| {
                    if let Some(comment) = comment_mut(detail, |comment| comment.id == node) {
                        comment.minimized = Some(reason.reported().to_owned());
                    }
                },
                cx,
            ),
        };
        if let Some(task) = task {
            task.detach();
        }
    }

    /// Sends a flipped task checkbox of the description (`comment` `None`) or a comment, made
    /// on the body GitHub has now (`toggle_issue_task`). When the checkbox's line changed on
    /// GitHub nothing is sent, the error says so ("This changed on GitHub; refresh and try
    /// again") and the issue is read again.
    fn toggle_task(
        &mut self,
        comment: Option<u64>,
        seen: String,
        toggled: String,
        cx: &mut Context<'_, Self>,
    ) {
        let session = AppState::global(cx).session.read(cx);
        let signed_in = session
            .account_for_repo(&self.repo)
            .map(|account| account.key.clone())
            .zip(session.client_for_repo(&self.repo));
        let Some((account, client)) = signed_in else {
            self.error =
                Some(format!("Sign in to {} to change this issue.", self.repo.host).into());
            cx.notify();
            return;
        };
        self.error = None;
        let toggle = TaskToggle {
            of: comment.map_or(BodyOf::Issue(self.number), BodyOf::Comment),
            seen,
            toggled,
        };
        let task = toggle_issue_task(&self.sync, client, account, toggle, cx);
        cx.spawn(async move |this, cx| {
            if let Err(error) = task.await {
                let _ = this.update(cx, |this, cx| {
                    this.error = Some(error.to_string().into());
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn on_sidebar_event(&mut self, event: MetaSidebarEvent, cx: &mut Context<'_, Self>) {
        let repo = self.repo_ref();
        let number = self.number;
        let task = match event {
            MetaSidebarEvent::AddAssignees(people) => {
                let logins: Vec<String> = people.iter().map(|actor| actor.login.clone()).collect();
                self.send(
                    format!("Assign #{number}"),
                    WriteRequest::add_assignees(&repo, number, &logins),
                    move |detail| {
                        for actor in &people {
                            if !detail
                                .assignees
                                .iter()
                                .any(|known| known.login == actor.login)
                            {
                                detail.assignees.push(actor.clone());
                            }
                        }
                        detail.summary.assignees.clone_from(&detail.assignees);
                    },
                    cx,
                )
            }
            MetaSidebarEvent::RemoveAssignee(actor) => self.send(
                format!("Unassign #{number}"),
                WriteRequest::remove_assignees(&repo, number, std::slice::from_ref(&actor.login)),
                move |detail| {
                    detail.assignees.retain(|known| known.login != actor.login);
                    detail.summary.assignees.clone_from(&detail.assignees);
                },
                cx,
            ),
            MetaSidebarEvent::AddLabels(labels) => {
                let names: Vec<String> = labels.iter().map(|label| label.name.clone()).collect();
                self.send(
                    format!("Label #{number}"),
                    WriteRequest::add_labels(&repo, number, &names),
                    move |detail| {
                        for label in &labels {
                            if !detail.labels.iter().any(|known| known.name == label.name) {
                                detail.labels.push(label.clone());
                            }
                        }
                        detail.summary.labels.clone_from(&detail.labels);
                    },
                    cx,
                )
            }
            MetaSidebarEvent::RemoveLabel(label) => self.send(
                format!("Remove a label from #{number}"),
                WriteRequest::remove_label(&repo, number, &label.name),
                move |detail| {
                    detail.labels.retain(|known| known.name != label.name);
                    detail.summary.labels.clone_from(&detail.labels);
                },
                cx,
            ),
            MetaSidebarEvent::SetMilestone(milestone) => self.send(
                format!("Set the milestone of #{number}"),
                WriteRequest::set_milestone(
                    &repo,
                    number,
                    milestone.as_ref().map(|milestone| milestone.number),
                ),
                move |detail| {
                    detail.milestone.clone_from(&milestone);
                    detail.summary.milestone =
                        milestone.as_ref().map(|milestone| milestone.title.clone());
                },
                cx,
            ),
            MetaSidebarEvent::Subscribe(state) => {
                let Some(id) = self.detail(cx).map(|detail| detail.id.clone()) else {
                    return;
                };
                let label = match state {
                    lycoris_github::Subscription::Subscribed => format!("Subscribe to #{number}"),
                    _ => format!("Unsubscribe from #{number}"),
                };
                self.send(
                    label,
                    WriteRequest::set_subscription(&id, state),
                    move |detail| detail.subscription = Some(state),
                    cx,
                )
            }
            // The issue's sidebar has no reviewers or draft state.
            _ => None,
        };
        if let Some(task) = task {
            task.detach();
        }
    }

    fn open_more_menu(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let branch = self.branch_target(cx).is_some();
        // The composer closes as completed or not planned; a duplicate needs the other issue's
        // number, so it lives here and asks in a dialog.
        let duplicate = (self
            .detail(cx)
            .is_some_and(|detail| detail.viewer.can_close)
            && self
                .shown_summary(cx)
                .is_some_and(|summary| summary.state.is_open()))
        .then(|| cx.entity().downgrade());
        let pin = self
            .can_pin(cx)
            .map(|pinned| (pinned, cx.entity().downgrade()));
        // Lock and Unlock for write access; `Some(locked)` when offered.
        let lock = self
            .detail(cx)
            .filter(|detail| lock::can_lock(detail.viewer.permission))
            .map(|detail| (detail.locked.is_some(), cx.entity().downgrade()));
        let menu = Menu::build(window, cx, |menu| {
            let menu = menu
                .entry(MenuEntry::new("Copy link", |window, cx| {
                    window.dispatch_action(Box::new(CopyLink), cx);
                }))
                .entry(MenuEntry::new("Open on GitHub", |window, cx| {
                    window.dispatch_action(Box::new(OpenOnGitHub), cx);
                }));
            let menu = if branch {
                menu.separator().entry(MenuEntry::new(
                    "Create branch for this issue…",
                    |window, cx| {
                        window.dispatch_action(Box::new(CreateBranch), cx);
                    },
                ))
            } else {
                menu
            };
            let menu = if pin.is_some() || lock.is_some() {
                menu.separator()
            } else {
                menu
            };
            let menu = match pin {
                Some((pinned, view)) => {
                    let label = if pinned { "Unpin issue" } else { "Pin issue" };
                    menu.entry(MenuEntry::new(label, move |_, cx| {
                        let _ = view.update(cx, |view, cx| view.set_pinned(!pinned, cx));
                    }))
                }
                None => menu,
            };
            let menu = match lock {
                Some((true, view)) => {
                    menu.entry(MenuEntry::new(lock::UNLOCK_ENTRY, move |_, cx| {
                        let _ = view.update(cx, |view, cx| view.set_locked(None, cx));
                    }))
                }
                Some((false, view)) => {
                    menu.entry(MenuEntry::new(lock::LOCK_ENTRY, move |window, cx| {
                        let _ = view.update(cx, |view, cx| view.open_lock_dialog(window, cx));
                    }))
                }
                None => menu,
            };
            match duplicate {
                Some(view) => menu.separator().entry(MenuEntry::new(
                    "Close as duplicate of…",
                    move |window, cx| {
                        let _ = view.update(cx, |view, cx| view.open_duplicate_dialog(window, cx));
                    },
                )),
                None => menu,
            }
        });
        cx.subscribe(&menu, |this, _, _: &DismissEvent, cx| {
            this.more_menu = None;
            cx.notify();
        })
        .detach();
        self.more_menu = Some(menu);
        cx.notify();
    }

    fn open_lock_dialog(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let view = cx.entity().downgrade();
        LockDialog::open(
            self.number,
            move |reason, _, cx| {
                let reason = reason.unwrap_or(LockReason::Unknown);
                let _ = view.update(cx, |view, cx| view.set_locked(Some(reason), cx));
            },
            window,
            cx,
        );
    }

    /// Locks the conversation for `Some(reason)` ([`LockReason::Unknown`]: no reason) or
    /// unlocks it for `None`. The header and the composer change at once; a refusal
    /// rolls them back and shows GitHub's error under the title.
    pub(crate) fn set_locked(&mut self, locked: Option<LockReason>, cx: &mut Context<'_, Self>) {
        let repo = self.repo_ref();
        let (label, request) = match locked {
            Some(reason) => (
                format!("Lock #{}", self.number),
                WriteRequest::lock_conversation(
                    &repo,
                    self.number,
                    (reason != LockReason::Unknown).then_some(reason),
                ),
            ),
            None => (
                format!("Unlock #{}", self.number),
                WriteRequest::unlock_conversation(&repo, self.number),
            ),
        };
        // The outcome shows through the scope (`WriteFailed` rolls the edit back).
        if let Some(task) = self.send(label, request, move |detail| detail.locked = locked, cx) {
            task.detach();
        }
    }

    /// Whether the issue is pinned, when the viewer may change that (write access, as GitHub
    /// asks for); `None` also on a server that does not say.
    fn can_pin(&self, cx: &App) -> Option<bool> {
        self.detail(cx)
            .filter(|detail| lock::can_lock(detail.viewer.permission))
            .and_then(|detail| detail.pinned)
    }

    /// Pins the issue above the repository's issue list, or unpins it. A refusal (GitHub keeps
    /// at most three pinned) shows under the title.
    pub(crate) fn set_pinned(&mut self, pinned: bool, cx: &mut Context<'_, Self>) {
        let Some(id) = self.detail(cx).map(|detail| detail.id.clone()) else {
            return;
        };
        let (label, request) = if pinned {
            (
                format!("Pin #{}", self.number),
                WriteRequest::pin_issue(&id),
            )
        } else {
            (
                format!("Unpin #{}", self.number),
                WriteRequest::unpin_issue(&id),
            )
        };
        let edit = move |detail: &mut IssueDetail| detail.pinned = Some(pinned);
        // The pinned issues are read with the open ones, whoever shows them by then.
        let list = IssueListScope::open_issues_key(&self.repo.host, self.repo_ref());
        if let Some(task) = self.send_refreshing(label, request, Some(list), edit, cx) {
            cx.spawn(async move |this, cx| {
                if task.await.is_err() {
                    // No answer, or a refusal because it is so already: ask what it is now.
                    this.update(cx, |this, cx| {
                        this.sync.update(cx, ScopeSync::refresh_after_write);
                    })
                    .ok();
                }
            })
            .detach();
        }
    }

    fn open_duplicate_dialog(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let view = cx.entity().downgrade();
        let repo = self.repo.clone();
        let number = self.number;
        Shell::open_dialog(window, cx, |window, cx| {
            DuplicateDialog::new(view, repo, number, window, cx)
        });
    }

    // Drawing.

    /// The header: back, title and actions, byline. `compact` (a short window,
    /// [`metrics::COMPACT_HEADER_BELOW`]) puts the back button beside the title and keeps the
    /// title on one line.
    fn render_header(&self, compact: bool, cx: &mut Context<'_, Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let typography = cx.theme().typography.clone();
        let summary = self.shown_summary(cx).cloned();
        let title = summary.as_ref().map_or_else(
            || format!("Issue #{}", self.number),
            |summary| summary.title.clone(),
        );
        let other_repo =
            (!self.in_active_repo).then(|| format!("{}/{}", self.repo.owner, self.repo.name));
        let byline = summary.as_ref().map(|summary| {
            let author = summary
                .author
                .as_ref()
                .map_or("a deleted user", |author| author.login.as_str());
            // The timeline's words ("2 days ago"), so the header and the card agree.
            let opened = summary.created_at;
            let comments = match summary.comments {
                1 => "1 comment".to_owned(),
                count => format!("{count} comments"),
            };
            // Separate spans with a gap, never "a · b".
            div()
                .flex()
                .items_center()
                .gap_4()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .map(|line| {
                            match conversation::bot::chip("issue-author", summary.author.as_ref()) {
                                Some(bot) => line
                                    .child(author.to_owned())
                                    .child(bot)
                                    .child("opened this"),
                                None => line.child(format!("{author} opened this")),
                            }
                        })
                        .child(Age::sentence("issue-opened", opened)),
                )
                .child(comments)
        });

        let back = Button::new("issue-back", "Issues")
            .icon(IconName::ChevronLeft)
            .ghost()
            .flush()
            .size(ButtonSize::Sm)
            .on_click(cx.listener(|_, _, _, cx| cx.emit(DetailEvent::Back)));
        let (back_row, back_beside) = if compact {
            (None, Some(div().flex_none().child(back)))
        } else {
            (Some(div().flex().items_center().child(back)), None)
        };
        let title_text = TitleText::new(title, typography.xxl(), colors.text_primary);

        // The hairline spans the window; the header's content lines up with the page column.
        let header = conversation::page_column()
            .flex()
            .flex_col()
            .gap_2()
            .when(compact, |header| header.pt_2().pb_2())
            .when(!compact, |header| header.pt_4().pb_3())
            .children(back_row)
            .child(
                div()
                    .flex()
                    // A wrapped title keeps the actions at its first line.
                    .when(compact, gpui::Styled::items_center)
                    .when(!compact, gpui::Styled::items_start)
                    .gap_3()
                    .children(back_beside)
                    .child(match &self.title_editor {
                        Some((editor, _)) => div()
                            .flex_1()
                            .min_w_0()
                            .child(editor.clone())
                            .into_any_element(),
                        None => div()
                            .id("issue-detail-title")
                            .flex_1()
                            .min_w_0()
                            .debug_selector(|| "issue-detail-title".into())
                            .type_style(typography.xxl())
                            .text_color(colors.text_primary)
                            .map(|row| {
                                if compact {
                                    row.child(div().min_w_0().truncate().child(title_text))
                                } else {
                                    row.child(title_text)
                                }
                            })
                            .child(
                                div()
                                    .debug_selector(|| "issue-detail-number".into())
                                    .flex_none()
                                    .font_weight(gpui::FontWeight::NORMAL)
                                    .text_color(colors.text_tertiary)
                                    .child(format!("#{}", self.number)),
                            )
                            .flex()
                            .when(!compact, gpui::Styled::flex_wrap)
                            .items_baseline()
                            // A column gap, not a margin: a wrapped number starts on the
                            // title's edge.
                            .gap_x_2()
                            .when(self.title_editable(cx), |title| {
                                title
                                    .cursor_text()
                                    .tooltip(Tooltip::builder("Edit title", Some("F2".into())))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.edit_title(window, cx);
                                    }))
                            })
                            .into_any_element(),
                    })
                    .child(
                        div().flex().flex_none().items_center().gap_2().child(
                            PopoverAnchor::new(
                                IconButton::new("issue-more", IconName::Ellipsis)
                                    .tooltip("More", None)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_more_menu(window, cx);
                                    })),
                            )
                            .placement(PopoverPlacement::BelowEnd)
                            .popover(self.more_menu.clone()),
                        ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .type_style(typography.md())
                    .text_color(colors.text_secondary)
                    .children(summary.as_ref().map(|summary| {
                        div()
                            .debug_selector(|| "issue-detail-state".into())
                            .child(StatePill::new(item_state(summary.state)))
                    }))
                    .children(
                        self.detail(cx)
                            .and_then(|detail| detail.locked)
                            .map(|reason| {
                                div()
                                    .debug_selector(|| "issue-detail-locked".into())
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .text_color(colors.text_tertiary)
                                    .child(
                                        Icon::new(IconName::Lock)
                                            .size(metrics::ICON_SM)
                                            .color(colors.text_tertiary),
                                    )
                                    .child(lock::locked_words(reason))
                            }),
                    )
                    .children(byline)
                    .children(
                        other_repo.map(|repo| div().text_color(colors.text_tertiary).child(repo)),
                    ),
            )
            .children(self.error.clone().map(|error| {
                div()
                    .debug_selector(|| "issue-detail-error".into())
                    .type_style(typography.sm())
                    .text_color(colors.danger)
                    .child(error)
            }));
        div()
            .flex_none()
            .border_b(metrics::HAIRLINE)
            .border_color(colors.border_subtle)
            .child(header)
            .into_any_element()
    }

    /// Whether the metadata column is under the timeline, inside its scroll.
    pub fn is_stacked(&self) -> bool {
        self.placement.stacked()
    }

    /// How many frames have drawn the page; speed guards check a settled page draws none.
    pub fn frames_drawn(&self) -> usize {
        self.frames_drawn
    }

    /// Nothing cached and the detail could not be read: why, with Retry.
    fn render_problem(&self, problem: &ScopeProblem) -> AnyElement {
        let text = match problem {
            ScopeProblem::NoAccess => {
                "This issue doesn't exist, or this account can't see it.".to_owned()
            }
            ScopeProblem::NoAccount | ScopeProblem::SignedOut => {
                format!("Sign in to {} to see this issue.", self.repo.host)
            }
            other => github_status::message(other),
        };
        let sync = self.sync.downgrade();
        github_status::problem_state_with(
            "issue-detail-problem",
            "issue-detail-retry",
            problem,
            text,
            move |_, cx| {
                // Gone with the issue: nothing left to ask for.
                sync.update(cx, ScopeSync::refresh).ok();
            },
        )
    }
}

impl Focusable for IssueDetailView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for IssueDetailView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        self.frames_drawn += 1;
        let meta = AnyView::from(self.meta.clone());
        let stacked = self.placement.place(&self.timeline, &meta, window, cx);
        if self.meta.read(cx).stacked != stacked {
            self.meta.update(cx, |meta, cx| {
                meta.stacked = stacked;
                cx.notify();
            });
        }
        let sync = self.sync.read(cx);
        let problem = sync.problem().cloned();
        let synced_at = sync.synced_at();
        let has_value = sync.latest().is_some();
        let skeleton = self.skeleton.visible(!has_value && problem.is_none(), cx);
        let body = match (&problem, has_value) {
            (Some(problem), false) => self.render_problem(problem),
            (_, false) if skeleton => github_status::skeleton(
                "issue-detail-loading",
                github_status::SkeletonColumn::Page,
                cx,
            ),
            (_, false) => div().flex_1().into_any_element(),
            // One page column, as on the pull request detail: the timeline takes what the
            // column leaves, the metadata column keeps its width a fixed gap beside it, or,
            // on a narrow page, goes under the composer inside the timeline's scroll.
            (_, true) => conversation::page_column()
                .relative()
                .flex()
                .h_full()
                .gap(metrics::CONVERSATION_SIDEBAR_GAP)
                .child(
                    // The timeline scrolls on its own, with the composer at its end; it
                    // starts the same 16 px under the header as the pull request's.
                    conversation::timeline_column()
                        .debug_selector(|| "issue-timeline".into())
                        .h_full()
                        .pt_4()
                        .child(self.timeline.clone()),
                )
                .when(!stacked, |page| page.child(self.meta.clone()))
                .child(self.placement.watcher(cx.entity_id()))
                .into_any_element(),
        };
        let banner = problem.as_ref().filter(|_| has_value).and_then(|problem| {
            let sync = self.sync.downgrade();
            github_status::banner("issue-detail-banner", problem, synced_at, move |_, cx| {
                sync.update(cx, ScopeSync::refresh).ok();
            })
        });
        // Close and reopen are handled only while the viewer may make that change, so the
        // palette offers exactly what the composer's buttons offer.
        let can = |change: StateChange| self.composer_changes.contains(&change);
        let pin = self.can_pin(cx);
        let (close, close_not_planned, reopen) = (
            can(StateChange::CloseCompleted),
            can(StateChange::CloseNotPlanned),
            can(StateChange::Reopen),
        );
        div()
            .id("issue-detail")
            .key_context("IssueDetail")
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &Back, window, cx| {
                // Esc in the title's field (it passes Esc on) keeps the issue open.
                if this.title_editor.is_some() {
                    this.cancel_title(window, cx);
                } else {
                    cx.emit(DetailEvent::Back);
                }
            }))
            .on_action(cx.listener(|this, _: &CommentAction, window, cx| {
                this.focus_composer(window, cx);
            }))
            .when(self.title_editable(cx), |detail| {
                detail.on_action(cx.listener(|this, _: &EditTitle, window, cx| {
                    this.edit_title(window, cx);
                }))
            })
            .when(pin == Some(false), |detail| {
                detail.on_action(cx.listener(|this, _: &Pin, _, cx| this.set_pinned(true, cx)))
            })
            .when(pin == Some(true), |detail| {
                detail.on_action(cx.listener(|this, _: &Unpin, _, cx| this.set_pinned(false, cx)))
            })
            .when(close, |detail| {
                detail.on_action(cx.listener(|this, _: &Close, _, cx| {
                    this.change_state(StateChange::CloseCompleted, cx);
                }))
            })
            .when(close_not_planned, |detail| {
                detail.on_action(cx.listener(|this, _: &CloseNotPlanned, _, cx| {
                    this.change_state(StateChange::CloseNotPlanned, cx);
                }))
            })
            .when(reopen, |detail| {
                detail.on_action(cx.listener(|this, _: &Reopen, _, cx| {
                    this.change_state(StateChange::Reopen, cx);
                }))
            })
            .flex()
            .flex_col()
            .size_full()
            .child(self.render_header(
                window.viewport_size().height < metrics::COMPACT_HEADER_BELOW,
                cx,
            ))
            .children(
                banner.map(|banner| conversation::page_column().flex_none().pt_2().child(banner)),
            )
            .child(div().flex_1().min_h_0().child(body))
    }
}

/// "Close as duplicate of…": asks for the other issue's number, then closes this one as its
/// duplicate (GitHub needs the other issue's id, read from GitHub).
pub(crate) struct DuplicateDialog {
    view: gpui::WeakEntity<IssueDetailView>,
    repo: RemoteRepo,
    number: u64,
    field: Entity<TextInput>,
    error: Option<SharedString>,
    task: Option<Task<()>>,
    _field_events: Subscription,
}

impl std::fmt::Debug for DuplicateDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DuplicateDialog")
            .field("number", &self.number)
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

/// The issue named in the duplicate dialog: `123` or `#123` in `repo`, or an issue's address,
/// which may be in another repository. The address of anything but an issue is `None`.
pub(crate) fn parse_original(text: &str, repo: &RemoteRepo) -> Option<(RemoteRepo, u64)> {
    let text = text.trim();
    let (repo, number) = if let Ok(number) = text.strip_prefix('#').unwrap_or(text).parse() {
        (repo.clone(), number)
    } else {
        let address = crate::goto::url::parse(text)?;
        let crate::goto::url::Link::Issue(number) = address.link else {
            return None;
        };
        let repo = RemoteRepo {
            host: address.host,
            owner: address.owner,
            name: address.repo,
        };
        (repo, number)
    };
    (number > 0).then_some((repo, number))
}

impl DuplicateDialog {
    fn new(
        view: gpui::WeakEntity<IssueDetailView>,
        repo: RemoteRepo,
        number: u64,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let field = cx.new(|cx| {
            TextInput::new(window, cx)
                .surface(Surface::Raised)
                .placeholder("#123")
        });
        field.focus_handle(cx).focus(window, cx);
        let field_events = cx.subscribe(&field, |this, _, event, cx| {
            if matches!(event, TextInputEvent::Changed) && this.error.take().is_some() {
                cx.notify();
            }
        });
        Self {
            view,
            repo,
            number,
            field,
            error: None,
            task: None,
            _field_events: field_events,
        }
    }

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.task.is_some() {
            return;
        }
        let Some((repo, original)) = parse_original(self.field.read(cx).text(), &self.repo) else {
            self.error =
                Some("Enter the number or the link of the issue this one duplicates.".into());
            cx.notify();
            return;
        };
        if !repo.host.eq_ignore_ascii_case(&self.repo.host) {
            self.error = Some(format!("That issue is not on {}.", self.repo.host).into());
            cx.notify();
            return;
        }
        let here = repo.owner.eq_ignore_ascii_case(&self.repo.owner)
            && repo.name.eq_ignore_ascii_case(&self.repo.name);
        if here && original == self.number {
            self.error = Some("An issue can't duplicate itself.".into());
            cx.notify();
            return;
        }
        let Some(client) = AppState::global(cx)
            .session
            .read(cx)
            .client_for_repo(&self.repo)
        else {
            self.error = Some(format!("Sign in to {}.", self.repo.host).into());
            cx.notify();
            return;
        };
        let place = if here {
            "here".to_owned()
        } else {
            format!("in {}/{}", repo.owner, repo.name)
        };
        let repo = RepoRef::new(repo.owner, repo.name);
        let view = self.view.clone();
        self.task = Some(cx.spawn_in(window, async move |this, cx| {
            let answer = client.issue_detail(&repo, original).await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.task = None;
                match answer.map(|(detail, _)| detail.summary.database_id) {
                    Ok(Some(id)) => {
                        let _ = view.update(cx, |view, cx| {
                            view.change_state(StateChange::CloseDuplicate { duplicate_of: id }, cx);
                        });
                        close_if_shown(cx.entity_id(), window, cx);
                    }
                    Ok(None) => this.error = Some("GitHub didn't give that issue's id.".into()),
                    Err(lycoris_github::ApiError::NotFound) => {
                        this.error = Some(format!("There is no issue #{original} {place}.").into());
                    }
                    Err(error) => this.error = Some(error.to_string().into()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    #[expect(
        clippy::unused_self,
        reason = "the dialog's cancel handler takes the view"
    )]
    fn cancel(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        close_dialog(window, cx);
    }
}

impl Focusable for DuplicateDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.field.focus_handle(cx)
    }
}

impl Render for DuplicateDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let colors = cx.theme().colors;
        let typography = cx.theme().typography.clone();
        Dialog::new(
            "issue-duplicate",
            format!("Close #{} as a duplicate", self.number),
        )
        .on_confirm(dialog_handler(cx, Self::confirm))
        .on_cancel(dialog_handler(cx, Self::cancel))
        .child(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .text_color(colors.text_secondary)
                        .child("Duplicate of"),
                )
                .child(self.field.clone())
                .when_some(self.error.clone(), |body, error| {
                    body.child(
                        div()
                            .debug_selector(|| "issue-duplicate-error".into())
                            .type_style(typography.sm())
                            .text_color(colors.danger)
                            .child(error),
                    )
                }),
        )
        .footer(
            Button::new("issue-duplicate-cancel", "Cancel")
                .ghost()
                .on_click(cx.listener(|this, _, window, cx| this.cancel(window, cx))),
        )
        .footer(
            Button::new("issue-duplicate-confirm", "Close issue")
                .primary()
                .loading(self.task.is_some())
                .on_click(cx.listener(|this, _, window, cx| this.confirm(window, cx))),
        )
    }
}

/// The issue's metadata column: the shared sidebar (assignees, labels, milestone, and
/// "Development" with the linked pull requests and branches), then what GitHub's issue page
/// shows read-only: the issue type, the parent issue, the sub-issues with their progress
/// ("Sub-issues 2/5"), the dependencies ("Blocked by 1", "Blocking 2") and one section per
/// issue field with a value. Sections without content are left out. A
/// related issue opens in the app. Its own view, so the same column draws beside the
/// timeline or, on a narrow page, as the end of the timeline's scroll.
struct IssueMeta {
    repo: RemoteRepo,
    sync: Entity<ScopeSync<IssueDetailScope>>,
    sidebar: Entity<MetaSidebar>,
    /// Under the timeline: as wide as the timeline, without a scroll of its own.
    stacked: bool,
}

/// Opens `issue` in the app's issue detail (it may be in another repository on the same
/// host).
fn open_related(issue: &Reference, host: &str, window: &mut Window, cx: &mut App) {
    let Some((owner, name)) = issue.repository.split_once('/') else {
        github_status::open_web(&issue.url, cx);
        return;
    };
    window.dispatch_action(
        Box::new(OpenIssue {
            repo: RemoteRepo {
                host: host.to_owned(),
                owner: owner.to_owned(),
                name: name.to_owned(),
            },
            number: issue.number,
        }),
        cx,
    );
}

/// The title of the sub-issues section: "Sub-issues 2/5" once GitHub has counted them.
pub(crate) fn sub_issues_title(progress: Option<SubIssueProgress>, total: u64) -> String {
    match progress {
        Some(progress) => format!("Sub-issues {}/{}", progress.completed, progress.total),
        None => format!("Sub-issues {total}"),
    }
}

impl IssueMeta {
    /// One related issue: its state icon, `#n` (with the repository when it is another),
    /// the title, and its own sub-issue progress at the end.
    fn related_row(
        &self,
        id: &'static str,
        index: usize,
        related: &RelatedIssue,
        cx: &App,
    ) -> impl IntoElement + use<> {
        let colors = cx.theme().colors;
        let typography = cx.theme().typography.clone();
        let issue = related.issue.clone();
        let (icon, color) = conversation::reference_icon(&issue, &colors);
        let here = format!("{}/{}", self.repo.owner, self.repo.name);
        let number = if issue.repository.eq_ignore_ascii_case(&here) {
            format!("#{}", issue.number)
        } else {
            format!("{}#{}", issue.repository, issue.number)
        };
        let host = self.repo.host.clone();
        div()
            .id((id, index))
            .debug_selector(move || format!("{id}-{index}"))
            .flex()
            .items_center()
            .gap_1p5()
            .min_w_0()
            .cursor_pointer()
            .type_style(typography.sm())
            .text_color(colors.text_secondary)
            .hover(move |row| row.text_color(colors.text_primary))
            .child(Icon::new(icon).size(metrics::ICON_SM).color(color))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(format!("{number} {}", issue.title)),
            )
            .children(related.sub_issues.map(|progress| {
                div()
                    .flex_none()
                    .font_features(Typography::tabular_features())
                    .text_color(colors.text_tertiary)
                    .child(format!("{}/{}", progress.completed, progress.total))
            }))
            .on_click(move |_, window, cx| open_related(&issue, &host, window, cx))
    }

    /// A section of related issues titled `title`, left out when there are none.
    fn related_section(
        &self,
        id: &'static str,
        title: String,
        related: &RelatedIssues,
        number: u64,
        cx: &App,
    ) -> Option<MetaSection> {
        if related.is_empty() {
            return None;
        }
        let colors = cx.theme().colors;
        let typography = cx.theme().typography.clone();
        let shown = u64::try_from(related.issues.len()).unwrap_or(u64::MAX);
        let hidden = related.total.saturating_sub(shown);
        // The rest are listed on the issue's own page, which the line opens.
        let more = (hidden > 0).then(|| {
            let url = super::issue_url(&self.repo, number);
            div()
                .id(SharedString::from(format!("{id}-more")))
                .debug_selector(move || format!("{id}-more"))
                .cursor_pointer()
                .type_style(typography.sm())
                .text_color(colors.text_tertiary)
                .hover(move |line| line.text_color(colors.text_primary))
                .child(format!(
                    "and {} more on GitHub",
                    lycoris_ui::count(hidden, cx)
                ))
                .on_click(move |_, _, cx| github_status::open_web(&url, cx))
        });
        Some(
            MetaSection::new(id, title)
                .children(
                    related
                        .issues
                        .iter()
                        .enumerate()
                        .map(|(index, issue)| self.related_row(id, index, issue, cx)),
                )
                .children(more),
        )
    }
}

impl Render for IssueMeta {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let colors = cx.theme().colors;
        let typography = cx.theme().typography.clone();
        let detail = self
            .sync
            .read(cx)
            .latest()
            .map(|value| value.detail.clone());
        let mut sections: Vec<MetaSection> = Vec::new();
        if let Some(detail) = &detail {
            if let Some(kind) = &detail.summary.issue_type {
                sections.push(
                    MetaSection::new("issue-type-section", "Type")
                        .child(div().flex().child(super::row::TypeChip::new(kind))),
                );
            }
            if let Some(parent) = &detail.parent {
                let parent = RelatedIssue {
                    issue: parent.clone(),
                    sub_issues: None,
                };
                sections.push(
                    MetaSection::new("issue-parent", "Parent").child(self.related_row(
                        "issue-parent-link",
                        0,
                        &parent,
                        cx,
                    )),
                );
            }
            let sub_title = sub_issues_title(detail.summary.sub_issues, detail.sub_issues.total);
            let subs = self
                .related_section(
                    "issue-sub-issue",
                    sub_title,
                    &detail.sub_issues,
                    detail.summary.number,
                    cx,
                )
                .or_else(|| {
                    // A cached detail from before sub-issues were listed still has the count.
                    detail.summary.sub_issues.map(|progress| {
                        MetaSection::new(
                            "issue-sub-issues-section",
                            sub_issues_title(Some(progress), progress.total),
                        )
                        .child(
                            div()
                                .debug_selector(|| "issue-sub-issues".into())
                                .type_style(typography.sm())
                                .font_features(Typography::tabular_features())
                                .text_color(colors.text_secondary)
                                .child(format!(
                                    "{} of {} done",
                                    progress.completed, progress.total
                                )),
                        )
                    })
                });
            sections.extend(subs);
            sections.extend(self.related_section(
                "issue-blocked-by",
                format!(
                    "Blocked by {}",
                    lycoris_ui::count(detail.blocked_by.total, cx)
                ),
                &detail.blocked_by,
                detail.summary.number,
                cx,
            ));
            sections.extend(self.related_section(
                "issue-blocking",
                format!("Blocking {}", lycoris_ui::count(detail.blocking.total, cx)),
                &detail.blocking,
                detail.summary.number,
                cx,
            ));
            for (index, field) in detail.fields.iter().enumerate() {
                sections.push(
                    MetaSection::new(("issue-field", index), field.name.clone()).child(
                        div()
                            .debug_selector(move || format!("issue-field-{index}"))
                            .type_style(typography.sm())
                            .text_color(colors.text_primary)
                            .child(field.value.clone()),
                    ),
                );
            }
        }
        let column = if self.stacked {
            // The timeline's footer row gives the space above and below.
            div().id("issue-detail-meta").w_full()
        } else {
            conversation::sidebar_column()
                .id("issue-detail-meta")
                .h_full()
                .pt_4()
                .pb_6()
                .overflow_y_scroll()
        };
        column
            .debug_selector(|| "issue-detail-meta".into())
            .flex()
            .flex_col()
            .gap_4()
            .child(self.sidebar.clone())
            .children(sections)
    }
}

#[cfg(test)]
mod tests {
    use lycoris_git::RemoteRepo;
    use lycoris_github::{
        CloseReason, FromBody as _, IssueDetail, IssueState, IssueViewer, LockReason, Reaction,
        ReactionContent, RepoPermission, StateChange, SubIssueProgress,
    };

    use super::{
        apply_reaction, closed_text, comment_lock, composer_actions, parse_original,
        sub_issues_title,
    };

    #[test]
    fn the_sub_issues_section_is_titled_with_the_progress_github_counted() {
        let progress = SubIssueProgress {
            completed: 2,
            total: 5,
        };
        assert_eq!(sub_issues_title(Some(progress), 5), "Sub-issues 2/5");
        assert_eq!(
            sub_issues_title(None, 3),
            "Sub-issues 3",
            "before GitHub has counted the done ones"
        );
    }

    /// Issue #231 of lycoris-github's `issues_extras` fixture.
    fn issue() -> IssueDetail {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../lycoris-github/tests/fixtures/issues_extras.json"
        ))
        .unwrap();
        let data = &fixture["exchanges"][0]["response"]["body"]["data"];
        IssueDetail::from_body(data.to_string().as_bytes()).unwrap()
    }

    #[test]
    fn a_locked_issue_takes_comments_from_write_access_only_and_unlocking_reopens_it() {
        let mut detail = issue();
        detail.viewer.permission = RepoPermission::Read;
        detail.locked = None;
        assert_eq!(comment_lock(&detail, true, "github.com"), None);
        assert_eq!(
            comment_lock(&detail, false, "github.com").as_deref(),
            Some("Sign in to github.com to comment.")
        );

        // Locked: a reader's composer is disabled with GitHub's reason.
        detail.locked = Some(LockReason::TooHeated);
        assert_eq!(
            comment_lock(&detail, true, "github.com").as_deref(),
            Some("This conversation is locked as too heated. Only collaborators can comment.")
        );
        detail.locked = Some(LockReason::Unknown);
        assert_eq!(
            comment_lock(&detail, true, "github.com").as_deref(),
            Some("This conversation is locked. Only collaborators can comment.")
        );
        // Whoever may lock (write access) keeps commenting.
        detail.viewer.permission = RepoPermission::Write;
        assert_eq!(comment_lock(&detail, true, "github.com"), None);
        // Unlocked again: the reader's composer comes back.
        detail.viewer.permission = RepoPermission::Read;
        detail.locked = None;
        assert_eq!(comment_lock(&detail, true, "github.com"), None);
    }

    fn viewer(can_close: bool, can_reopen: bool) -> IssueViewer {
        IssueViewer {
            can_close,
            can_reopen,
            permission: RepoPermission::Triage,
            ..IssueViewer::default()
        }
    }

    #[test]
    fn the_composer_closes_an_open_issue_two_ways_and_reopens_a_closed_one() {
        let open: Vec<_> = composer_actions(IssueState::Open, viewer(true, true))
            .into_iter()
            .map(|(action, change)| (action.label.to_string(), change))
            .collect();
        assert_eq!(
            open,
            [
                ("Close issue".to_owned(), StateChange::CloseCompleted),
                (
                    "Close as not planned".to_owned(),
                    StateChange::CloseNotPlanned
                ),
            ]
        );
        let closed = composer_actions(
            IssueState::Closed(Some(CloseReason::Completed)),
            viewer(true, true),
        );
        assert_eq!(closed.len(), 1);
        assert_eq!(closed[0].1, StateChange::Reopen);
        assert!(
            composer_actions(IssueState::Open, viewer(false, false)).is_empty(),
            "no buttons without the permission"
        );
    }

    #[test]
    fn reactions_count_the_viewer_once_and_vanish_at_zero() {
        let mut reactions = vec![Reaction {
            content: ReactionContent::ThumbsUp,
            count: 2,
            viewer_reacted: false,
        }];
        apply_reaction(&mut reactions, ReactionContent::ThumbsUp, true);
        apply_reaction(&mut reactions, ReactionContent::ThumbsUp, true);
        assert_eq!((reactions[0].count, reactions[0].viewer_reacted), (3, true));
        apply_reaction(&mut reactions, ReactionContent::Heart, true);
        assert_eq!(reactions.len(), 2, "a new kind is added");
        apply_reaction(&mut reactions, ReactionContent::Heart, false);
        assert_eq!(reactions.len(), 1, "the last of a kind removes it");
        apply_reaction(&mut reactions, ReactionContent::Eyes, false);
        assert_eq!(
            reactions.len(),
            1,
            "removing what isn't there changes nothing"
        );
    }

    #[test]
    fn the_toast_names_the_reason() {
        assert_eq!(
            closed_text(231, StateChange::CloseNotPlanned),
            "Closed #231 as not planned"
        );
        assert_eq!(
            closed_text(231, StateChange::CloseDuplicate { duplicate_of: 1 }),
            "Closed #231 as a duplicate"
        );
    }

    #[test]
    fn an_original_is_a_number_here_or_the_address_of_an_issue_anywhere() {
        let repo = |owner: &str, name: &str| RemoteRepo {
            host: "github.com".to_owned(),
            owner: owner.to_owned(),
            name: name.to_owned(),
        };
        let here = repo("octo-org", "hello-world");
        let parse = |text| parse_original(text, &here);
        assert_eq!(parse(" #198 "), Some((here.clone(), 198)));
        assert_eq!(parse("198"), Some((here.clone(), 198)));
        assert_eq!(
            parse("https://github.com/octo-org/hello-world/issues/198#issuecomment-1"),
            Some((here.clone(), 198))
        );
        // Never the issue of that number in this repository.
        assert_eq!(
            parse("https://github.com/octo-org/other/issues/198"),
            Some((repo("octo-org", "other"), 198))
        );
        for text in [
            "#0",
            "abc",
            "",
            "https://github.com/octo-org/hello-world/pull/198",
            "https://github.com/octo-org/hello-world/198",
        ] {
            assert_eq!(parse(text), None, "{text}");
        }
    }
}
