//! The Issues screen: the active repository's issues by tab and filter,
//! one issue's conversation, the new-issue sheet, and creating a branch for an issue.
//!
//! - `list.rs` (`IssueListView`): tabs, the filter with qualifier completion, the virtualized
//!   rows ([`IssueRow`]) and every state of the list.
//! - `detail.rs` (`IssueDetailView`): one issue: header with the close split button, the
//!   conversation, linked pull requests and sub-issue progress.
//! - `create.rs` (`IssueCreateView`): the new-issue sheet with templates and issue forms.
//! - `branch.rs` ([`IssueBranchDialog`]): "Create branch for this issue".
//!
//! The screen shows one page at a time in the sheet: the list, an issue, or the new-issue
//! sheet. Esc (or the back link) returns to the list with its selection kept, or, for an
//! issue opened from another screen (the Inbox), to that screen. Esc on the new-issue sheet
//! returns to the issue it was opened over, else to the list.
//!
//! # Keys
//!
//! Ctrl+4 shows the screen and Ctrl+I opens the new-issue sheet from anywhere (`Workspace`).
//! In the list (`IssueList`) Enter opens the selected issue, `/` and Ctrl+F go to the filter;
//! in the filter (`IssueFilter`) ↑/↓ move through the suggestions and Tab takes one. In the
//! sheet (`IssueCreate`) Ctrl+Enter creates the issue; in an issue (`IssueDetail`) Esc goes
//! back.
//!
//! [`OpenIssue`] opens any issue, of any repository, from other features (the Inbox).

mod actions;
mod branch;
mod create;
mod detail;
mod filter;
mod list;
mod row;

use std::collections::HashMap;
use std::rc::Rc;

use gpui::{
    App, AppContext as _, ClipboardItem, Context, Entity, EntityId, FocusHandle, Focusable, Global,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, Styled as _, Subscription,
    WeakEntity, Window, div,
};
use lycoris_git::RemoteRepo;
use lycoris_github::IssueState;
use lycoris_ui::{EmptyState, Placeholder};

pub use actions::{
    AcceptCompletion, Back, Close, CloseNotPlanned, Comment, CopyLink, Create, CreateBranch,
    EditTitle, Filter, Issues, Open, OpenIssue, OpenOnGitHub, Pin, Reopen, SubmitIssue, Unpin,
};
pub use branch::IssueBranchDialog;
pub use create::IssueCreateView;
pub use detail::IssueDetailView;
pub use list::IssueListView;
pub use row::IssueRow;

use self::branch::BranchTarget;
use self::create::CreateEvent;
use self::detail::DetailEvent;
use self::list::IssueListEvent;
use crate::commands::{Availability, Category, Command, CommandRegistry};
use crate::conversation::recent::RecentDetails;
use crate::navigation::in_main_window;
use crate::panes::{self, Pane};
use crate::screens::Opening;
use crate::shell::{Refresh, ScreenStatus};
use crate::{AppState, Screen, Shell, active_github_repository};

/// The page of an issue on GitHub.
pub(crate) fn issue_url(repo: &RemoteRepo, number: u64) -> String {
    format!(
        "https://{}/{}/{}/issues/{number}",
        repo.host, repo.owner, repo.name
    )
}

/// Registers the issue actions and palette commands.
pub(crate) fn init(cx: &mut App) {
    cx.on_action(|_: &Issues, cx| {
        crate::navigate(Screen::Issues, cx);
    });
    cx.on_action(|_: &Create, cx| {
        with_screen(cx, IssuesScreen::open_create);
    });
    cx.on_action(|action: &OpenIssue, cx| {
        let action = action.clone();
        if active_github_repository(cx).is_none() {
            // No Issues screen to show it in: GitHub shows it.
            crate::github_status::open_web(&issue_url(&action.repo, action.number), cx);
            return;
        }
        with_screen_from(cx, move |screen, from, window, cx| {
            screen.open_issue(action.repo, action.number, Opening::ByUser, window, cx);
            screen.set_origin(from);
        });
    });
    cx.on_action(|_: &CreateBranch, cx| {
        with_screen(cx, IssuesScreen::create_branch);
    });
    cx.on_action(|_: &OpenOnGitHub, cx| {
        if let Some(url) = current_url(cx) {
            crate::github_status::open_web(&url, cx);
        }
    });
    cx.on_action(|_: &CopyLink, cx| {
        if let Some(url) = current_url(cx) {
            cx.write_to_clipboard(ClipboardItem::new_string(url));
        }
    });

    let has_github = Availability::When(Rc::new(|_, cx| active_github_repository(cx).is_some()));
    let on_issue = Availability::When(Rc::new(|_, cx| current_url(cx).is_some()));
    let commands = [
        Command::new(Issues, "Show issues", Category::Issues)
            .synonyms(&["issue list", "bugs", "tickets"])
            .available(has_github.clone()),
        Command::new(Create, "New issue…", Category::Issues)
            .synonyms(&["create issue", "open issue", "report bug", "file issue"])
            .available(has_github),
        Command::new(Open, "Open selected issue", Category::Issues)
            .available(Availability::InFocus),
        Command::new(Filter, "Filter issues", Category::Issues)
            .synonyms(&["search issues"])
            .available(Availability::InFocus),
        Command::new(CreateBranch, "Create branch for issue…", Category::Issues)
            .synonyms(&["branch for issue", "start work on issue"])
            .available(on_issue.clone()),
        Command::new(OpenOnGitHub, "Open issue on GitHub", Category::Issues)
            .synonyms(&["browser", "web"])
            .available(on_issue.clone()),
        Command::new(CopyLink, "Copy issue link", Category::Issues)
            .synonyms(&["url", "share"])
            .available(on_issue),
        Command::new(Close, "Close issue", Category::Issues)
            .synonyms(&["complete issue", "resolve issue"])
            .available(Availability::InFocus),
        Command::new(
            CloseNotPlanned,
            "Close issue as not planned",
            Category::Issues,
        )
        .synonyms(&["won't fix", "wontfix", "reject issue"])
        .available(Availability::InFocus),
        Command::new(Reopen, "Reopen issue", Category::Issues).available(Availability::InFocus),
        Command::new(Pin, "Pin issue", Category::Issues)
            .synonyms(&["stick issue to the top"])
            .available(Availability::InFocus),
        Command::new(Unpin, "Unpin issue", Category::Issues).available(Availability::InFocus),
        Command::new(Comment, "Comment on issue", Category::Issues)
            .synonyms(&["reply", "write comment", "composer"])
            .available(Availability::InFocus),
        Command::new(EditTitle, "Edit issue title", Category::Issues)
            .synonyms(&["rename issue", "change title"])
            .available(Availability::InFocus),
    ];
    for command in commands {
        CommandRegistry::register(command, cx);
    }
}

/// Navigates to the Issues screen and runs `f` on it there, once the current update ends.
/// Nothing happens while the screen is unavailable (no active GitHub repository).
fn with_screen(
    cx: &mut App,
    f: impl FnOnce(&mut IssuesScreen, &mut Window, &mut Context<'_, IssuesScreen>) + 'static,
) {
    with_screen_from(cx, move |screen, _, window, cx| f(screen, window, cx));
}

/// [`with_screen`], also telling `f` which screen was current before.
fn with_screen_from(
    cx: &mut App,
    f: impl FnOnce(&mut IssuesScreen, Screen, &mut Window, &mut Context<'_, IssuesScreen>) + 'static,
) {
    in_main_window(cx, move |window, cx| {
        let Some(shell) = AppState::global(cx).shell() else {
            return;
        };
        let (from, screen) = shell.update(cx, |shell, cx| {
            let from = shell.screen();
            shell.navigate(Screen::Issues, window, cx);
            let screen = (shell.screen() == Screen::Issues)
                .then(|| shell.screen_view(Screen::Issues))
                .flatten();
            (from, screen)
        });
        if let Some(screen) = screen.and_then(|view| view.downcast::<IssuesScreen>().ok()) {
            screen.update(cx, |screen, cx| f(screen, from, window, cx));
        }
    });
}

/// The main window's Issues screen, once built. Commands' availability reads the screen
/// through it, never through the shell, which may be mid-update when the palette asks.
struct ScreenHandle(WeakEntity<IssuesScreen>);

impl Global for ScreenHandle {}

/// The page of the issue the screen shows, or of the list's selected issue, while the screen
/// is current.
fn current_url(cx: &App) -> Option<String> {
    let screen = cx.try_global::<ScreenHandle>()?.0.upgrade()?;
    let screen = screen.read(cx);
    if !screen.shown {
        return None;
    }
    match &screen.page {
        Page::Detail(detail) => {
            let detail = detail.read(cx);
            Some(issue_url(detail.repo(), detail.number()))
        }
        Page::List => {
            let list = screen.list.as_ref()?.read(cx);
            Some(issue_url(list.repo(), list.selected()?))
        }
        Page::Create(_) => None,
    }
}

/// What the screen shows.
enum Page {
    List,
    Detail(Entity<IssueDetailView>),
    Create(Entity<IssueCreateView>),
}

/// The Issues screen.
pub struct IssuesScreen {
    /// The screen's own focus, drawn on every page: the shell focuses it when the screen is
    /// shown or the keyboard would go dead, and the screen hands focus on to the page shown
    /// (`focus_page`). A page's own handle is drawn only with its page.
    focus_handle: FocusHandle,
    /// The list's focus handle, kept across repositories.
    list_focus: FocusHandle,
    /// The GitHub repository the list follows (the active repository's).
    repo: Option<RemoteRepo>,
    list: Option<Entity<IssueListView>>,
    page: Page,
    /// Issues opened lately, hidden, for an instant reopen.
    recent: RecentDetails<IssueDetailView>,
    shown: bool,
    /// The screen the shown issue was opened from (the Inbox), which Back returns to;
    /// `None` when it was opened here. Forgotten when another screen is shown.
    origin: Option<Screen>,
    /// The issue (repository, number) that was open when the screen left each GitHub
    /// repository, reopened (from `recent`, complete) when that repository is active again.
    left: HashMap<RemoteRepo, (RemoteRepo, u64)>,
    /// The new-issue sheet left open in each GitHub repository with answers no draft keeps,
    /// shown again when that repository is active again or a new issue is asked for there.
    left_sheets: HashMap<RemoteRepo, Entity<IssueCreateView>>,
    /// The active repository's model, observed so the screen follows its remotes when they
    /// arrive after the switch (a repository just opened has none yet).
    active_model: Option<(EntityId, Subscription)>,
    /// The list's events, replaced with the list.
    list_events: Vec<Subscription>,
    /// The shown issue's or the new-issue sheet's events, replaced with the page.
    page_events: Vec<Subscription>,
    _subscriptions: Vec<Subscription>,
}

impl std::fmt::Debug for IssuesScreen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let page = match self.page {
            Page::List => "list",
            Page::Detail(_) => "detail",
            Page::Create(_) => "create",
        };
        f.debug_struct("IssuesScreen")
            .field("repo", &self.repo)
            .field("page", &page)
            .finish_non_exhaustive()
    }
}

impl IssuesScreen {
    /// Creates the screen for the main window, following the active repository.
    pub fn new(window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let state = AppState::global(cx);
        let workspace = state.workspace.clone();
        let session = state.session.clone();
        let shell = state.shell();
        let mut subscriptions = vec![
            cx.observe_in(&workspace, window, |this, _, window, cx| {
                this.follow_repository(window, cx);
            }),
            cx.observe_in(&session, window, |this, _, window, cx| {
                this.follow_repository(window, cx);
            }),
        ];
        if let Some(shell) = shell {
            subscriptions.push(cx.observe(&shell, |this, shell, cx| {
                let shown = shell.read(cx).screen() == Screen::Issues;
                this.set_shown(shown, cx);
            }));
        }
        let mut screen = Self {
            focus_handle: cx.focus_handle(),
            list_focus: cx.focus_handle(),
            repo: None,
            list: None,
            page: Page::List,
            recent: RecentDetails::default(),
            shown: false,
            origin: None,
            left: HashMap::new(),
            left_sheets: HashMap::new(),
            active_model: None,
            list_events: Vec::new(),
            page_events: Vec::new(),
            _subscriptions: subscriptions,
        };
        screen.follow_repository(window, cx);
        panes::register(cx, |screen: &Self, cx| screen.panes(cx));
        let handle = ScreenHandle(cx.entity().downgrade());
        cx.set_global(handle);
        screen
    }

    /// The list, while the active repository has a GitHub repository.
    pub fn list(&self) -> Option<&Entity<IssueListView>> {
        self.list.as_ref()
    }

    /// The issue shown, if any.
    pub fn detail(&self) -> Option<&Entity<IssueDetailView>> {
        match &self.page {
            Page::Detail(detail) => Some(detail),
            Page::List | Page::Create(_) => None,
        }
    }

    /// The new-issue sheet, while it is open.
    pub fn create_sheet(&self) -> Option<&Entity<IssueCreateView>> {
        match &self.page {
            Page::Create(sheet) => Some(sheet),
            Page::List | Page::Detail(_) => None,
        }
    }

    /// What the status bar shows while the screen is current: the list's hints, or the
    /// detail's and the create sheet's own.
    #[expect(
        clippy::unused_self,
        reason = "every screen's status is read from the screen, as the shell does"
    )]
    pub(crate) fn status(&self) -> ScreenStatus {
        ScreenStatus::new()
            .hint(Open, "Open")
            .hint(Create, "New issue")
            .page(|screen: &Self, _| screen.page_status())
    }

    /// The status of the page shown, unless it is the list.
    fn page_status(&self) -> Option<ScreenStatus> {
        match &self.page {
            Page::List => None,
            Page::Detail(_) => Some(
                ScreenStatus::new()
                    .hint(Back, "Back")
                    .hint(Comment, "Comment"),
            ),
            Page::Create(_) => Some(
                ScreenStatus::new()
                    .hint(SubmitIssue, "Create")
                    .hint(Back, "Cancel"),
            ),
        }
    }

    /// Re-reads which GitHub repository the active repository belongs to; a different one
    /// starts a new list and returns to it.
    /// Observes the active repository's model (once per repository).
    fn observe_active_model(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let model = AppState::global(cx).workspace.read(cx).active(cx).cloned();
        let id = model.as_ref().map(Entity::entity_id);
        if self.active_model.as_ref().map(|(observed, _)| *observed) == id {
            return;
        }
        self.active_model = model.map(|model| {
            let observing = cx.observe_in(&model, window, |this, _, window, cx| {
                this.follow_repository(window, cx);
            });
            (model.entity_id(), observing)
        });
    }

    fn follow_repository(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.observe_active_model(window, cx);
        let repo = active_github_repository(cx);
        if repo == self.repo {
            return;
        }
        // The issue open here comes back with this repository (`left`); it stays among the
        // recent ones, which are not cleared, so the round trip draws it complete.
        if let (Some(old), Page::Detail(detail)) = (self.repo.clone(), &self.page) {
            let detail = detail.read(cx);
            self.left
                .insert(old, (detail.repo().clone(), detail.number()));
        }
        let back_to = repo.as_ref().and_then(|repo| self.left.remove(repo));
        self.put_sheet_aside(cx);
        self.put_detail_aside(cx);
        self.repo.clone_from(&repo);
        self.page = Page::List;
        self.page_events.clear();
        let focus = self.list_focus.clone();
        let shown = self.shown;
        self.list = repo.map(|repo| {
            cx.new(|cx| {
                let mut list = IssueListView::new(repo, focus, window, cx);
                list.set_shown(shown, cx);
                list
            })
        });
        self.list_events.clear();
        if let Some(list) = &self.list {
            self.list_events
                .push(
                    cx.subscribe_in(list, window, |this, _, event, window, cx| match event {
                        IssueListEvent::Open(number) => {
                            if let Some(repo) = this.repo.clone() {
                                this.open_issue(repo, *number, Opening::ByUser, window, cx);
                            }
                        }
                    }),
                );
        }
        if let Some((repo, number)) = back_to {
            self.open_issue(repo, number, Opening::Restored, window, cx);
        }
        if let Some(repo) = self.repo.clone()
            && self.left_sheets.contains_key(&repo)
        {
            self.show_sheet(repo, None, window, cx);
        }
        cx.notify();
    }

    fn set_shown(&mut self, shown: bool, cx: &mut Context<'_, Self>) {
        if self.shown == shown {
            return;
        }
        self.shown = shown;
        if !shown {
            self.origin = None;
        }
        let list_shown = shown && matches!(self.page, Page::List);
        if let Some(list) = &self.list {
            list.update(cx, |list, cx| list.set_shown(list_shown, cx));
        }
        if let Page::Detail(detail) = &self.page {
            detail.update(cx, |detail, cx| detail.set_shown(shown, cx));
        }
    }

    /// Shows issue `number` of `repo`: the one kept from an earlier visit when there is one,
    /// else a new detail. A kept one the user opens asks GitHub once ([`Opening`]).
    pub(crate) fn open_issue(
        &mut self,
        repo: RemoteRepo,
        number: u64,
        opening: Opening,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if let Page::Detail(detail) = &self.page
            && detail.read(cx).repo() == &repo
            && detail.read(cx).number() == number
        {
            detail.update(cx, |detail, cx| {
                if opening == Opening::ByUser {
                    detail.open_again(cx);
                }
                detail.focus(window, cx);
            });
            return;
        }
        self.origin = None;
        let same_repo = self.repo.as_ref() == Some(&repo);
        let list = self.list.clone().filter(|_| same_repo);
        let summary = list
            .as_ref()
            .and_then(|list| list.read(cx).find(number, cx));
        if let Some(list) = &self.list {
            list.update(cx, |list, cx| {
                if same_repo {
                    list.select(number, cx);
                }
                list.set_shown(false, cx);
            });
        }
        self.put_sheet_aside(cx);
        self.put_detail_aside(cx);
        let shown = self.shown;
        let detail = match self.recent.take(&repo, number) {
            Some(kept) => {
                if opening == Opening::ByUser {
                    kept.update(cx, IssueDetailView::open_again);
                }
                kept
            }
            None => cx.new(|cx| IssueDetailView::new(repo, number, summary, same_repo, window, cx)),
        };
        detail.update(cx, |detail, cx| {
            detail.set_in_active_repo(same_repo, cx);
            detail.set_shown(shown, cx);
            detail.focus(window, cx);
        });
        self.page_events.clear();
        self.page_events
            .push(cx.subscribe_in(&detail, window, Self::on_detail_event));
        self.page = Page::Detail(detail);
        cx.notify();
    }

    /// Records that the issue shown was opened from `origin`, so Back returns there (ignored
    /// when `origin` is this screen or no issue is shown).
    pub(crate) fn set_origin(&mut self, origin: Screen) {
        self.origin =
            (origin != Screen::Issues && matches!(self.page, Page::Detail(_))).then_some(origin);
    }

    fn on_detail_event(
        &mut self,
        detail: &Entity<IssueDetailView>,
        event: &DetailEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        match event {
            DetailEvent::Back => self.back(window, cx),
            // An issue of another repository (from the Inbox) may share a listed one's number.
            DetailEvent::StateChanged { number, state }
                if self.repo.as_ref() == Some(detail.read(cx).repo()) =>
            {
                self.state_changed(*number, *state, cx);
            }
            DetailEvent::StateChanged { .. } => {}
        }
    }

    /// A close or reopen from the detail: rows of the list's later pages, which no scope
    /// holds, follow at once; the first page follows when the write refreshes it.
    fn state_changed(&mut self, number: u64, state: IssueState, cx: &mut Context<'_, Self>) {
        if let Some(list) = &self.list {
            list.update(cx, |list, cx| list.set_extra_state(number, state, cx));
        }
    }

    /// Opens the new-issue sheet for the active repository.
    pub(crate) fn open_create(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if let Page::Create(sheet) = &self.page {
            sheet
                .read(cx)
                .title_field()
                .focus_handle(cx)
                .focus(window, cx);
            return;
        }
        let Some(repo) = self.repo.clone() else {
            return;
        };
        // Esc on the sheet reopens the issue it covers (kept aside, so instantly).
        let under = match &self.page {
            Page::Detail(detail) => {
                let detail = detail.read(cx);
                Some((detail.repo().clone(), detail.number()))
            }
            Page::List | Page::Create(_) => None,
        };
        self.show_sheet(repo, under, window, cx);
    }

    /// Shows the new-issue sheet for `repo`, the listed one: the sheet left there with its
    /// answers, else a new one. `under` is the issue it covers.
    fn show_sheet(
        &mut self,
        repo: RemoteRepo,
        under: Option<(RemoteRepo, u64)>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(list) = self.list.clone() else {
            return;
        };
        let can_write = list.read(cx).permission(cx).can_write();
        let kept = self.left_sheets.remove(&repo);
        // Opened before the list was read: read it anyway, for the permission. A sheet that
        // comes back knows it.
        let read = kept.is_none() && !list.read(cx).has_loaded(cx);
        list.update(cx, |list, cx| {
            list.set_shown(false, cx);
            if read {
                list.refresh(cx);
            }
        });
        self.put_detail_aside(cx);
        let sheet = kept.unwrap_or_else(|| {
            cx.new(|cx| IssueCreateView::new(repo.clone(), can_write, window, cx))
        });
        self.page_events.clear();
        self.page_events.push(cx.subscribe_in(
            &sheet,
            window,
            move |this, _, event, window, cx| {
                // Sent or discarded: not a sheet to come back to.
                this.page = Page::List;
                match event {
                    CreateEvent::Created(number) => {
                        if let Some(list) = &this.list {
                            list.update(cx, IssueListView::refresh);
                        }
                        this.open_issue(repo.clone(), *number, Opening::ByUser, window, cx);
                    }
                    CreateEvent::Cancelled => match under.clone() {
                        Some((repo, number)) => {
                            // The issue keeps where it was opened from.
                            let origin = this.origin;
                            this.open_issue(repo, number, Opening::Restored, window, cx);
                            this.origin = origin;
                        }
                        None => this.back(window, cx),
                    },
                }
            },
        ));
        self.page_events.push(cx.observe(&list, |this, list, cx| {
            if let Page::Create(sheet) = &this.page
                && list.read(cx).has_loaded(cx)
            {
                let can_write = list.read(cx).permission(cx).can_write();
                sheet.update(cx, |sheet, cx| sheet.set_can_write(can_write, cx));
            }
        }));
        self.page = Page::Create(sheet);
        cx.notify();
    }

    /// The page's panes for F6: the list, the issue's (conversation, composer, metadata),
    /// or the new-issue sheet.
    fn panes(&self, cx: &App) -> Vec<Pane> {
        match &self.page {
            Page::List => vec![Pane::new("Issues", self.list_focus.clone())],
            Page::Detail(detail) => detail.read(cx).panes(cx),
            Page::Create(sheet) => vec![Pane::new("New issue", sheet.focus_handle(cx))],
        }
    }

    /// Asks GitHub again for what the page shows: the issue, else the list.
    fn refresh(&mut self, cx: &mut Context<'_, Self>) {
        match &self.page {
            Page::Detail(detail) => detail.update(cx, IssueDetailView::refresh),
            Page::List | Page::Create(_) => {
                if let Some(list) = &self.list {
                    list.update(cx, IssueListView::refresh);
                }
            }
        }
    }

    /// Focuses the page shown: the list, the issue, or the new-issue sheet's title.
    fn focus_page(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        match &self.page {
            Page::List => self.list_focus.focus(window, cx),
            Page::Detail(detail) => detail.update(cx, |detail, cx| detail.focus(window, cx)),
            Page::Create(sheet) => sheet
                .read(cx)
                .title_field()
                .focus_handle(cx)
                .focus(window, cx),
        }
    }

    /// Returns to the list, keeping its selection, and focuses it; from an issue opened in
    /// another screen (the Inbox), goes on to that screen.
    pub(crate) fn back(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let origin = self
            .origin
            .take()
            .filter(|_| matches!(self.page, Page::Detail(_)));
        if let Some(origin) = origin {
            crate::navigate(origin, cx);
        }
        self.put_detail_aside(cx);
        self.page = Page::List;
        self.page_events.clear();
        let shown = self.shown;
        if let Some(list) = &self.list {
            list.update(cx, |list, cx| list.set_shown(shown, cx));
        }
        self.list_focus.focus(window, cx);
        cx.notify();
    }

    /// Keeps the new-issue sheet shown, if any, when it holds answers no draft keeps; the
    /// page becomes the list until the caller sets another.
    fn put_sheet_aside(&mut self, cx: &mut Context<'_, Self>) {
        let (Page::Create(sheet), Some(repo)) = (&self.page, &self.repo) else {
            return;
        };
        if sheet.read(cx).holds_answers(cx) {
            self.left_sheets.insert(repo.clone(), sheet.clone());
        }
        self.page = Page::List;
    }

    /// Hides the issue shown, if any, and keeps it with the recent ones for an instant
    /// reopen; the page becomes the list until the caller sets another.
    fn put_detail_aside(&mut self, cx: &mut Context<'_, Self>) {
        if !matches!(self.page, Page::Detail(_)) {
            return;
        }
        let Page::Detail(detail) = std::mem::replace(&mut self.page, Page::List) else {
            return;
        };
        let (repo, number) = detail.update(cx, |detail, cx| {
            detail.set_shown(false, cx);
            (detail.repo().clone(), detail.number())
        });
        self.recent.keep(repo, number, detail);
    }

    /// How many issues are kept for an instant reopen (tests).
    pub fn kept_details(&self) -> usize {
        self.recent.len()
    }

    /// "Create branch for this issue": for the issue shown, or the list's selected issue.
    pub(crate) fn create_branch(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let target = match &self.page {
            Page::Detail(detail) => detail.read(cx).branch_target(cx),
            Page::List => self.list.as_ref().and_then(|list| {
                let list = list.read(cx);
                let issue = list.find(list.selected()?, cx)?;
                Some(BranchTarget {
                    repo: list.repo().clone(),
                    number: issue.number,
                    title: issue.title,
                    default_branch: None,
                    linked: None,
                })
            }),
            Page::Create(_) => None,
        };
        if let Some(target) = target {
            self.open_branch_dialog(target, window, cx);
        }
    }

    #[expect(
        clippy::unused_self,
        reason = "a method so every page action reads the same"
    )]
    fn open_branch_dialog(
        &mut self,
        target: BranchTarget,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        // The branch goes into the active repository, which must be the issue's.
        if active_github_repository(cx).as_ref() != Some(&target.repo) {
            return;
        }
        let Some(model) = AppState::global(cx).workspace.read(cx).active(cx).cloned() else {
            return;
        };
        Shell::open_dialog(window, cx, |window, cx| {
            IssueBranchDialog::new(model, target, window, cx)
        });
    }
}

impl Focusable for IssuesScreen {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for IssuesScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        // Drawn means shown (the observer of the shell tells when it is hidden again).
        if !self.shown {
            let entity = cx.entity();
            cx.defer(move |cx| entity.update(cx, |screen, cx| screen.set_shown(true, cx)));
        }
        if self.focus_handle.is_focused(window) {
            cx.defer_in(window, Self::focus_page);
        }
        let content = match (&self.page, &self.list) {
            (Page::Detail(detail), _) => detail.clone().into_any_element(),
            (Page::Create(sheet), _) => sheet.clone().into_any_element(),
            (Page::List, Some(list)) => list.clone().into_any_element(),
            (Page::List, None) => Placeholder::new(
                "issues-no-repository",
                EmptyState::new("This repository has no GitHub remote."),
            )
            .track_focus(&self.list_focus)
            .into_any_element(),
        };
        div()
            .id("issues")
            .track_focus(&self.focus_handle)
            // F5 refreshes this screen: the list, or the issue shown.
            .on_action(cx.listener(|this, _: &Refresh, _, cx| this.refresh(cx)))
            .size_full()
            .flex()
            .flex_col()
            .child(content)
    }
}
