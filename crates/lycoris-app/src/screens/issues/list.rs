//! [`IssueListView`]: the Issues screen's list.
//!
//! - **Tabs**: Open, Assigned to me, Created by me, Mentioned, Closed ([`IssueTab`]).
//! - **Filter** (`/`, Ctrl+F): GitHub's search qualifiers, completed as they are typed
//!   (↓/↑ pick a suggestion, Tab or Enter takes it). The filter applies 300 ms after the
//!   last keystroke or at once on Enter; Esc returns to the list. A filter the tab's whole
//!   list answers itself is applied in the same frame and GitHub is not asked
//!   ([`IssueListView::answers_locally`]). The Open and Closed tabs count what matches.
//! - **Filter menus**: the [`FilterBar`] under the tabs (Author, Label, Milestone, Assignee,
//!   Linked, Sort, Views). Its menus read and edit the filter field's text, so the field
//!   and the menus always agree.
//! - **Pinned**: the repository's pinned issues (at most three) as compact rows above
//!   the Open tab's unfiltered list, also when that list is empty; they come in the list's
//!   own query and cache. Each leads with its state, and the arrows walk them before the
//!   list's rows (↑ from the first row, Home).
//! - **Rows**: [`IssueRow`], virtualized; the next page is read when the list nears its end.
//!   ↑/↓ move the selection, Enter opens the selected issue ([`Open`]). A right click (or
//!   Shift+F10 and Menu on the selection) opens the row's menu: Open, Open on GitHub, Copy
//!   link and Create branch for issue, the same actions the palette offers.
//!
//! The first page of each tab and filter is an [`IssueListScope`] behind [`ScopeSync`]:
//! cached rows show at once, GitHub is asked when the screen is shown and on its terms after
//! that. Later pages are read with the user's client (scrolling is the user asking) and
//! dropped when the tab or filter changes.
//!
//! Switching never blanks the list: typing narrows the rows shown at once (by title, number,
//! author and the qualifiers it can check, [`narrows`]); while GitHub's search for a new
//! filter is on its way the rows shown before stand in, narrowed the same way; the last
//! [`KEPT_SCOPES`] tabs and filters stay alive, hidden, so switching back draws at once; the
//! other tabs' cached first pages are read ahead; and the skeleton waits for the loading delay.
//!
//! Every state draws something: loading skeleton rows, "No open issues.", issues turned off
//! for the repository, signed out, no access, and the offline, rate-limited and failed
//! banners over cached rows.

use std::time::Duration;

use gpui::{
    AnyElement, App, AppContext as _, Context, DismissEvent, Entity, EventEmitter, FocusHandle,
    Focusable, InteractiveElement as _, IntoElement, MouseButton, MouseDownEvent,
    ParentElement as _, Pixels, Point, Render, ScrollStrategy, StatefulInteractiveElement as _,
    Styled as _, Subscription, Task, UniformListScrollHandle, Window, div,
    prelude::FluentBuilder as _, uniform_list,
};
use lycoris_git::RemoteRepo;
use lycoris_github::{IssueState, IssueSummary, RepoPermission, RepoRef, SearchQuery};
use lycoris_state::{
    Completion, CompletionValues, IssueList, IssueListScope, IssueTab, ScopeEvent, ScopeProblem,
    ScopeSync, apply_completion, complete_qualifier,
};
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::github::StateIcon;
use lycoris_ui::{
    Button, ButtonSize, Counter, Menu, MenuEntry, PopoverSurface, RowSelection, ScrollbarOverlay,
    StyledExt as _, Surface, Tabs, TextInput, TextInputEvent, menu_actions, popover_at,
    row_menu_anchor,
};

use super::actions::{CopyLink, Create, CreateBranch, Filter, Open, OpenOnGitHub};
use super::filter::IssueFacts;
use super::issue_url;
use super::row::{IssueRow, TypeChip, item_state};
use crate::AppState;
use crate::accounts::SignIn;
use crate::github_status::{self, Body};
use crate::panes::ContextMenu;
use crate::screens::pull_requests::list::filter_bar::{
    FilterBar, FilterBarEvent, ListKind, MenuId as FilterMenu, Seen,
};

/// How long the filter waits after a keystroke before asking GitHub.
const FILTER_DELAY: Duration = Duration::from_millis(300);

/// How many scopes of other tabs and filters the list keeps for an instant switch back.
pub(crate) const KEPT_SCOPES: usize = 4;

/// How many suggestions the filter offers at once.
const MAX_COMPLETIONS: usize = 8;

/// How close to the end of the rows (in rows) the next page is read.
const PAGE_AHEAD: usize = 10;

/// What the list asks its screen to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum IssueListEvent {
    /// Open issue `number` of the list's repository.
    Open(u64),
}

/// How far the pages after the first have been read.
#[derive(Debug, Clone, PartialEq, Eq)]
enum LaterPages {
    /// None yet: the first page's cursor leads on.
    Unread,
    /// Some, and more follow after this cursor.
    More(String),
    /// All of them.
    Done,
}

/// The issue list of one repository.
pub struct IssueListView {
    focus: FocusHandle,
    repo: RemoteRepo,
    tab: IssueTab,
    filter: Entity<TextInput>,
    /// The filter menus under the tabs; they read and edit `filter`'s text.
    bar: Entity<FilterBar>,
    /// The filter text the scope was built from. Empty while the tab's own rows answer the
    /// filter (`local`).
    applied: String,
    /// Whether the filter field's text is answered by the tab's own rows, narrowed here,
    /// rather than by a search of its own.
    local: bool,
    /// How many issues the repository has open and closed, as the Open and Closed tabs'
    /// own lists last said, for the tabs' counts.
    totals: [Option<u64>; 2],
    sync: Entity<ScopeSync<IssueListScope>>,
    /// The scope drawn before, and the filter it was built with, while `sync` (a new search
    /// in the same tab) has no rows yet.
    standin: Option<(Entity<ScopeSync<IssueListScope>>, String)>,
    /// Scopes of other tabs and filters, hidden, newest last.
    kept: Vec<Entity<ScopeSync<IssueListScope>>>,
    /// Reading the other tabs' cached first pages ahead.
    warming: Vec<Task<()>>,
    /// When the loading skeleton may show.
    skeleton: github_status::SkeletonDelay,
    shown: bool,
    /// Rows of the pages after the first, without repeats of the first page.
    extra: Vec<IssueSummary>,
    /// Where the later pages stand.
    later: LaterPages,
    more: Option<Task<()>>,
    more_error: Option<String>,
    /// The selected issue, by number, so a refresh keeps it.
    selected: Option<u64>,
    scroll: UniformListScrollHandle,
    completions: Vec<Completion>,
    highlighted: Option<usize>,
    /// Labels and milestones for the completions, read once per list.
    values: CompletionValues,
    values_task: Option<Task<()>>,
    filter_delay: Option<Task<()>>,
    /// The scope's events, replaced with the scope.
    sync_events: Vec<Subscription>,
    /// The open row menu, where it opened.
    row_menu: Option<(Point<Pixels>, Entity<Menu>)>,
    /// The pinned row under the keyboard cursor, by its position; `selected` then names its
    /// issue. The pinned rows come before the list's rows in the order the arrows walk.
    pinned_cursor: Option<usize>,
    _filter_events: Subscription,
    _bar_events: Subscription,
}

impl EventEmitter<IssueListEvent> for IssueListView {}

impl std::fmt::Debug for IssueListView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IssueListView")
            .field("repo", &self.repo)
            .field("tab", &self.tab)
            .field("applied", &self.applied)
            .field("selected", &self.selected)
            .finish_non_exhaustive()
    }
}

/// The scope of `tab` and `filter` in `repo`.
fn scope_of(repo: &RemoteRepo, tab: IssueTab, filter: &str) -> IssueListScope {
    IssueListScope::new(
        repo.host.clone(),
        RepoRef::new(repo.owner.clone(), repo.name.clone()),
        tab,
        filter,
    )
}

/// The empty-list copy for `tab`, or for a filter that matched nothing.
pub(crate) fn empty_text(tab: IssueTab, filtered: bool) -> &'static str {
    if filtered {
        return "No issues match this filter.";
    }
    match tab {
        IssueTab::Open => "No open issues.",
        IssueTab::AssignedToMe => "No open issues are assigned to you.",
        IssueTab::CreatedByMe => "You haven't opened any issues here.",
        IssueTab::Mentioned => "No open issues mention you.",
        IssueTab::Closed => "No closed issues.",
    }
}

impl IssueListView {
    /// The Open tab of `repo`'s issues, reading the cache now and asking GitHub once shown.
    /// `focus` is the screen's list handle, which outlives lists of other repositories.
    pub(crate) fn new(
        repo: RemoteRepo,
        focus: FocusHandle,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let filter = cx.new(|cx| {
            TextInput::new(window, cx)
                .search()
                .placeholder("Filter issues: label:bug assignee:@me")
        });
        let tab = IssueTab::Open;
        let sync = Self::new_sync(&repo, tab, "", cx);
        let filter_events = cx.subscribe_in(&filter, window, Self::on_filter_event);
        let list = cx.weak_entity();
        let bar = cx.new(|cx| {
            let mut bar = FilterBar::new(
                ListKind::Issues,
                filter.clone(),
                move |cx| {
                    list.upgrade().map_or_else(Seen::default, |list| {
                        super::filter::seen(list.read(cx).rows(cx))
                    })
                },
                window,
                cx,
            );
            bar.set_repo(Some(&repo), cx);
            bar
        });
        // A menu rewrote the filter: no typing to wait out.
        let bar_events = cx.subscribe(&bar, |this, _, FilterBarEvent::Edited, cx| {
            this.completions.clear();
            this.highlighted = None;
            this.apply_filter(cx);
        });
        let mut list = Self {
            focus,
            repo,
            tab,
            filter,
            bar,
            applied: String::new(),
            local: false,
            totals: [None, None],
            sync: sync.0,
            standin: None,
            kept: Vec::new(),
            warming: Vec::new(),
            skeleton: github_status::SkeletonDelay::default(),
            shown: false,
            extra: Vec::new(),
            later: LaterPages::Unread,
            more: None,
            more_error: None,
            selected: None,
            scroll: UniformListScrollHandle::new(),
            row_menu: None,
            pinned_cursor: None,
            completions: Vec::new(),
            highlighted: None,
            values: CompletionValues::default(),
            values_task: None,
            filter_delay: None,
            sync_events: vec![sync.1],
            _filter_events: filter_events,
            _bar_events: bar_events,
        };
        list.select_first_if_none(cx);
        list.warm_tabs(cx);
        list
    }

    /// Reads the cached first page of every other tab ahead (no request), so its first
    /// visit draws at once.
    fn warm_tabs(&mut self, cx: &mut Context<'_, Self>) {
        let context = AppState::global(cx).github.clone();
        for tab in IssueTab::ALL.into_iter().filter(|tab| *tab != self.tab) {
            let scope = scope_of(&self.repo, tab, "");
            self.warming
                .push(lycoris_state::warm_scope(scope, &context, cx));
        }
    }

    fn new_sync(
        repo: &RemoteRepo,
        tab: IssueTab,
        filter: &str,
        cx: &mut Context<'_, Self>,
    ) -> (Entity<ScopeSync<IssueListScope>>, Subscription) {
        let context = AppState::global(cx).github.clone();
        let scope = scope_of(repo, tab, filter);
        let sync = cx.new(|cx| ScopeSync::new(scope, context, cx));
        let subscription = Self::subscribe_sync(&sync, cx);
        (sync, subscription)
    }

    /// Follows `sync`'s changes.
    fn subscribe_sync(
        sync: &Entity<ScopeSync<IssueListScope>>,
        cx: &mut Context<'_, Self>,
    ) -> Subscription {
        cx.subscribe(sync, |this, _, event, cx| {
            if matches!(event, ScopeEvent::Changed | ScopeEvent::WriteFailed { .. }) {
                // The search answered: the rows standing in for it step aside.
                if this.sync.read(cx).value().is_some()
                    && let Some((standin, _)) = this.standin.take()
                {
                    this.keep(standin, cx);
                }
                this.remember_total(cx);
                // Rows that no longer answer the filter themselves (a page more than
                // before) hand it to GitHub's search.
                if this.local && this.filter_delay.is_none() {
                    this.apply_filter(cx);
                }
                this.select_first_if_none(cx);
                cx.notify();
            }
        })
    }

    /// The repository the list shows.
    pub fn repo(&self) -> &RemoteRepo {
        &self.repo
    }

    /// The tab shown.
    pub fn tab(&self) -> IssueTab {
        self.tab
    }

    /// The filter field.
    pub fn filter_field(&self) -> &Entity<TextInput> {
        &self.filter
    }

    /// The rows drawn: the first page, then the later pages; while the filter field holds
    /// text GitHub has not answered for yet, those (or the rows standing in) that it can
    /// match (`narrows`).
    pub fn rows<'a>(&'a self, cx: &'a App) -> impl Iterator<Item = &'a IssueSummary> {
        let (source, extra, filter) = match &self.standin {
            Some((standin, filter)) if self.sync.read(cx).value().is_none() => {
                (standin, &[][..], filter.as_str())
            }
            _ => (&self.sync, self.extra.as_slice(), self.applied.as_str()),
        };
        let typed = self.filter.read(cx).text().trim();
        // Parsed once for all the rows.
        let narrowing = (typed != filter.trim()).then(|| SearchQuery::parse(typed));
        let viewer = narrowing.as_ref().and_then(|_| self.viewer(cx));
        source
            .read(cx)
            .value()
            .map_or_default(|list| list.issues.as_slice())
            .iter()
            .chain(extra)
            .filter(move |issue| {
                narrowing.as_ref().is_none_or(|query| {
                    query.may_match(&IssueFacts {
                        issue,
                        viewer: viewer.as_deref(),
                    })
                })
            })
    }

    /// The login `@me` stands for in the list's repository.
    fn viewer(&self, cx: &App) -> Option<String> {
        let session = AppState::global(cx).session.read(cx);
        session
            .account_for_repo(&self.repo)
            .map(|account| account.key.login.clone())
    }

    /// Whether the tab's own rows answer the filter, so GitHub's search is not asked.
    pub fn filters_locally(&self) -> bool {
        self.local
    }

    /// Replaces the filter field's text and applies it now, as choosing a saved view does.
    pub fn set_filter(&mut self, text: &str, cx: &mut Context<'_, Self>) {
        self.filter
            .update(cx, |filter, cx| filter.set_text(text, cx));
        self.completions.clear();
        self.highlighted = None;
        self.apply_filter(cx);
    }

    /// Opens one of the filter menus under the tabs, its field focused.
    pub fn open_filter_menu(
        &mut self,
        menu: FilterMenu,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.bar.update(cx, |bar, cx| bar.open(menu, window, cx));
    }

    /// The counts on the Open and Closed tabs: what matches the filter in each state, or
    /// without a filter how many issues the repository has there. `None` where the list
    /// does not know (the Closed tab before it was read, a search on its way).
    pub fn tab_counts(&self, cx: &App) -> [Option<usize>; 2] {
        let count = |count: u64| usize::try_from(count).ok();
        let typed = self.filter.read(cx).text().trim();
        if typed.is_empty() {
            return self.totals.map(|total| total.and_then(count));
        }
        let shown = Some(self.row_count(cx));
        match (self.tab, self.local) {
            (IssueTab::Open, true) => return [shown, None],
            (IssueTab::Closed, true) => return [None, shown],
            (IssueTab::Open | IssueTab::Closed, false) => {}
            // The other tabs' counts would be of their own narrower lists.
            _ => return [None, None],
        }
        if typed != self.applied {
            return [None, None];
        }
        self.sync
            .read(cx)
            .value()
            .and_then(|list| list.counts)
            .map_or([None, None], |counts| {
                [count(counts.open), count(counts.closed)]
            })
    }

    /// Records the drawn tab's total while it lists the repository unfiltered, for the
    /// counts on the Open and Closed tabs.
    fn remember_total(&mut self, cx: &App) {
        let slot = match self.tab {
            IssueTab::Open if self.applied.is_empty() => 0,
            IssueTab::Closed if self.applied.is_empty() => 1,
            _ => return,
        };
        let total = self.sync.read(cx).value().and_then(|list| list.total);
        if let (Some(total), Some(known)) = (total, self.totals.get_mut(slot)) {
            *known = Some(total);
        }
    }

    /// Whether the rows of the tab's own list answer the filter `text` exactly: the list is
    /// whole (GitHub gave its total this run and no page is left to read) and each row
    /// decides every term ([`super::filter::answers_locally`]).
    fn answers_locally(&self, text: &str, cx: &App) -> bool {
        let query = SearchQuery::parse(text);
        if query.is_empty() {
            return false;
        }
        let own = scope_of(&self.repo, self.tab, "");
        let drawn = *self.sync.read(cx).scope() == own;
        let list = if drawn {
            self.sync.read(cx).value()
        } else {
            self.kept
                .iter()
                .find(|kept| *kept.read(cx).scope() == own)
                .and_then(|kept| kept.read(cx).value())
        };
        let Some(list) = list.filter(|list| list.total.is_some()) else {
            return false;
        };
        let (whole, later) = if drawn {
            (
                self.next_cursor(cx).is_none() && self.more.is_none(),
                self.extra.as_slice(),
            )
        } else {
            (list.next.is_none(), &[][..])
        };
        let viewer = self.viewer(cx);
        whole
            && super::filter::answers_locally(
                &query,
                list.issues.iter().chain(later),
                viewer.as_deref(),
            )
    }

    /// The filter text to build the scope with: the field's, or none while the tab's own
    /// rows answer it (`local` is set to say which).
    fn asked_filter(&mut self, cx: &App) -> String {
        let text = self.filter.read(cx).text().trim().to_owned();
        self.local = self.answers_locally(&text, cx);
        if self.local { String::new() } else { text }
    }

    fn row_count(&self, cx: &App) -> usize {
        self.rows(cx).count()
    }

    fn row_at<'a>(&'a self, index: usize, cx: &'a App) -> Option<&'a IssueSummary> {
        self.rows(cx).nth(index)
    }

    /// The first page drawn: the scope's, or the one standing in for it.
    fn value<'a>(&self, cx: &'a App) -> Option<&'a IssueList> {
        self.sync.read(cx).value().or_else(|| {
            self.standin
                .as_ref()
                .and_then(|(standin, _)| standin.read(cx).value())
        })
    }

    /// The pinned issues drawn above the rows: the repository's, on the Open tab without a
    /// filter; none elsewhere.
    pub fn pinned<'a>(&self, cx: &'a App) -> &'a [IssueSummary] {
        let unfiltered = self.tab == IssueTab::Open
            && self.applied.is_empty()
            && !self.local
            && self.filter.read(cx).text().trim().is_empty();
        match self.value(cx) {
            Some(value) if unfiltered => &value.pinned,
            _ => &[],
        }
    }

    /// Whether GitHub has answered (or the cache had a page): the permission is known.
    pub(crate) fn has_loaded(&self, cx: &App) -> bool {
        self.value(cx).is_some()
    }

    /// Whether the repository has issues turned on (assumed until GitHub says otherwise).
    pub fn has_issues_enabled(&self, cx: &App) -> bool {
        self.value(cx).is_none_or(|list| list.has_issues_enabled)
    }

    /// The signed-in user's permission, once a list read reported it.
    pub(crate) fn permission(&self, cx: &App) -> RepoPermission {
        self.value(cx).map_or_default(|list| list.permission)
    }

    /// The selected issue.
    pub fn selected(&self) -> Option<u64> {
        self.selected
    }

    /// The open row menu (right click, Shift+F10), if any.
    pub fn row_menu(&self) -> Option<&Entity<Menu>> {
        self.row_menu.as_ref().map(|(_, menu)| menu)
    }

    /// A summary of issue `number` from the rows, first page or later.
    pub(crate) fn find(&self, number: u64, cx: &App) -> Option<IssueSummary> {
        self.rows(cx).find(|issue| issue.number == number).cloned()
    }

    /// The list started (`true`) or stopped being shown: only a shown list polls.
    pub(crate) fn set_shown(&mut self, shown: bool, cx: &mut Context<'_, Self>) {
        self.shown = shown;
        self.sync.update(cx, |sync, cx| sync.set_shown(shown, cx));
    }

    /// Asks GitHub now (F5, Retry).
    pub(crate) fn refresh(&mut self, cx: &mut Context<'_, Self>) {
        self.more_error = None;
        self.sync.update(cx, ScopeSync::refresh);
        self.bar.update(cx, FilterBar::refresh);
    }

    /// Shows `tab`, keeping the filter.
    pub(crate) fn set_tab(&mut self, tab: IssueTab, cx: &mut Context<'_, Self>) {
        if tab != self.tab {
            self.tab = tab;
            // Another tab's list may or may not answer the filter itself.
            self.applied = self.asked_filter(cx);
            self.rebuild_scope(None, cx);
        }
    }

    /// Applies the filter field's text now. A filter the tab's own whole list answers
    /// ([`Self::answers_locally`]) keeps that list and narrows its rows here, with no
    /// request; any other moves to the scope of GitHub's search for it.
    fn apply_filter(&mut self, cx: &mut Context<'_, Self>) {
        self.filter_delay = None;
        let asked = self.asked_filter(cx);
        if asked != self.applied {
            let before = std::mem::replace(&mut self.applied, asked);
            self.rebuild_scope(Some(before), cx);
        }
        self.select_first_if_none(cx);
        cx.notify();
    }

    /// Hides `sync` and keeps it for a switch back, the oldest kept going first.
    fn keep(&mut self, sync: Entity<ScopeSync<IssueListScope>>, cx: &mut Context<'_, Self>) {
        sync.update(cx, |sync, cx| sync.set_shown(false, cx));
        self.kept
            .retain(|kept| kept.entity_id() != sync.entity_id());
        self.kept.push(sync);
        if self.kept.len() > KEPT_SCOPES {
            self.kept.remove(0);
        }
    }

    /// How many scopes of other tabs and filters the list keeps (tests).
    pub fn kept_scopes(&self) -> usize {
        self.kept.len()
    }

    /// Moves to the scope of the tab and applied filter: a kept one when there is one, else
    /// a new one. For a new search in the same tab (`replaced_filter`, the filter of the rows
    /// shown) those rows stand in until it answers.
    fn rebuild_scope(&mut self, replaced_filter: Option<String>, cx: &mut Context<'_, Self>) {
        let same_tab = replaced_filter.is_some();
        let scope = scope_of(&self.repo, self.tab, &self.applied);
        let kept = self
            .kept
            .iter()
            .position(|kept| *kept.read(cx).scope() == scope)
            .map(|index| self.kept.remove(index));
        let (sync, subscription) = match kept {
            Some(sync) => {
                let subscription = Self::subscribe_sync(&sync, cx);
                (sync, subscription)
            }
            None => Self::new_sync(&self.repo, self.tab, &self.applied, cx),
        };
        let old = std::mem::replace(&mut self.sync, sync);
        let previous = self.standin.take();
        if let Some(old_filter) = replaced_filter.filter(|_| {
            previous.is_none()
                && old.read(cx).value().is_some()
                && self.sync.read(cx).value().is_none()
        }) {
            old.update(cx, |old, cx| old.set_shown(false, cx));
            self.standin = Some((old, old_filter));
        } else {
            match previous {
                // Typing on while a search is out: the same rows keep standing in.
                Some(standin) if same_tab => self.standin = Some(standin),
                Some((standin, _)) => self.keep(standin, cx),
                None => {}
            }
            self.keep(old, cx);
        }
        self.sync_events.clear();
        self.sync_events.push(subscription);
        self.extra.clear();
        self.later = LaterPages::Unread;
        self.more = None;
        self.more_error = None;
        self.selected = None;
        self.pinned_cursor = None;
        let shown = self.shown;
        self.sync.update(cx, |sync, cx| sync.set_shown(shown, cx));
        self.remember_total(cx);
        self.select_first_if_none(cx);
        cx.notify();
    }

    fn select_first_if_none(&mut self, cx: &mut Context<'_, Self>) {
        if self.pinned_cursor(cx).is_some() {
            return;
        }
        let present = self
            .selected
            .is_some_and(|number| self.rows(cx).any(|issue| issue.number == number));
        if !present {
            let first = self.rows(cx).next().map(|issue| issue.number);
            self.selected = first;
            // A row menu was opened on the issue that was selected. Its entries act on the
            // selection, now another row: the menu goes with its issue.
            self.row_menu = None;
        }
    }

    /// The menu of issue `number`, opened at `at`. The issue is selected first, so each
    /// entry is the action the palette runs on the selected issue.
    fn open_row_menu(
        &mut self,
        number: u64,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.select(number, cx);
        let open_key = crate::diff_pane::shortcut_text(&Open, &self.focus, window, cx);
        let web_key = crate::diff_pane::shortcut_text(&OpenOnGitHub, &self.focus, window, cx);
        let menu = Menu::build(window, cx, move |menu| {
            let dispatch = |action: fn() -> Box<dyn gpui::Action>| {
                move |window: &mut Window, cx: &mut App| window.dispatch_action(action(), cx)
            };
            let mut open = MenuEntry::new("Open", dispatch(|| Box::new(Open)));
            if let Some(key) = open_key {
                open = open.shortcut(key);
            }
            let mut web = MenuEntry::new("Open on GitHub", dispatch(|| Box::new(OpenOnGitHub)));
            if let Some(key) = web_key {
                web = web.shortcut(key);
            }
            menu.entry(open)
                .entry(web)
                .entry(MenuEntry::new("Copy link", dispatch(|| Box::new(CopyLink))))
                .separator()
                .entry(MenuEntry::new(
                    "Create branch for issue…",
                    dispatch(|| Box::new(CreateBranch)),
                ))
        });
        cx.subscribe(&menu, |this, _, _: &DismissEvent, cx| {
            this.row_menu = None;
            cx.notify();
        })
        .detach();
        self.row_menu = Some((at, menu));
        cx.notify();
    }

    /// Shift+F10 or Menu: the selected issue's menu, below its row. The pinned rows have no
    /// menu.
    fn open_row_menu_from_keyboard(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.pinned_cursor(cx).is_some() {
            return;
        }
        let Some(number) = self.selected else {
            return;
        };
        let Some(index) = self.rows(cx).position(|issue| issue.number == number) else {
            return;
        };
        if let Some(at) = row_menu_anchor(&self.scroll, index, metrics::KEYBOARD_MENU_INSET) {
            self.open_row_menu(number, at, window, cx);
        }
    }

    /// Selects issue `number` in the list's rows and scrolls it into view.
    pub(crate) fn select(&mut self, number: u64, cx: &mut Context<'_, Self>) {
        self.selected = Some(number);
        self.pinned_cursor = None;
        if let Some(index) = self.rows(cx).position(|issue| issue.number == number) {
            self.scroll.scroll_to_item(index, ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    /// The pinned row under the keyboard cursor, while the pinned rows show.
    fn pinned_cursor(&self, cx: &App) -> Option<usize> {
        self.pinned_cursor
            .filter(|index| *index < self.pinned(cx).len())
    }

    /// Puts the cursor on the row at `position` of the order the arrows walk: the pinned
    /// rows, then the list's.
    fn select_position(&mut self, position: usize, cx: &mut Context<'_, Self>) {
        let pinned = self.pinned(cx).len();
        if let Some(number) = self.pinned(cx).get(position).map(|issue| issue.number) {
            self.selected = Some(number);
            self.pinned_cursor = Some(position);
            cx.notify();
        } else if let Some(number) = self
            .row_at(position.saturating_sub(pinned), cx)
            .map(|issue| issue.number)
        {
            self.select(number, cx);
        }
    }

    fn step(&mut self, forward: bool, cx: &mut Context<'_, Self>) {
        let pinned = self.pinned(cx).len();
        let count = self.row_count(cx);
        let total = pinned + count;
        if total == 0 {
            return;
        }
        let current = self.pinned_cursor(cx).or_else(|| {
            let number = self.selected?;
            let index = self.rows(cx).position(|issue| issue.number == number)?;
            Some(pinned + index)
        });
        let position = match (current, forward) {
            // Nothing under the cursor: the first row of the list, or of the pinned rows
            // when the list is empty.
            (None, _) => pinned.min(total - 1),
            (Some(position), true) => (position + 1).min(total - 1),
            (Some(position), false) => position.saturating_sub(1),
        };
        self.select_position(position, cx);
        if position + PAGE_AHEAD >= total {
            self.load_more(cx);
        }
    }

    fn jump(&mut self, last: bool, cx: &mut Context<'_, Self>) {
        let total = self.pinned(cx).len() + self.row_count(cx);
        if total > 0 {
            self.select_position(if last { total - 1 } else { 0 }, cx);
        }
    }

    fn open_selected(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(number) = self.selected {
            cx.emit(IssueListEvent::Open(number));
        }
    }

    /// Applies an issue's new state to its row wherever it shows. Used by the detail's
    /// optimistic close and reopen for rows of later pages, which no scope holds.
    pub(crate) fn set_extra_state(
        &mut self,
        number: u64,
        state: IssueState,
        cx: &mut Context<'_, Self>,
    ) {
        for issue in &mut self.extra {
            if issue.number == number {
                issue.state = state;
            }
        }
        cx.notify();
    }

    // Paging.

    fn next_cursor(&self, cx: &App) -> Option<String> {
        match &self.later {
            LaterPages::Unread => self.value(cx).and_then(|list| list.next.clone()),
            LaterPages::More(cursor) => Some(cursor.clone()),
            LaterPages::Done => None,
        }
    }

    fn load_more(&mut self, cx: &mut Context<'_, Self>) {
        if self.more.is_some() || self.more_error.is_some() {
            return;
        }
        let Some(cursor) = self.next_cursor(cx) else {
            return;
        };
        let Some(client) = AppState::global(cx)
            .session
            .read(cx)
            .client_for_repo(&self.repo)
        else {
            return;
        };
        let page = self.sync.read(cx).scope().page(client, cursor);
        self.more = Some(cx.spawn(async move |this, cx| {
            let result = page.await;
            let _ = this.update(cx, |this, cx| {
                this.more = None;
                match result {
                    Ok(page) => {
                        let known: Vec<u64> = this.rows(cx).map(|issue| issue.number).collect();
                        this.extra.extend(
                            page.issues
                                .into_iter()
                                .filter(|issue| !known.contains(&issue.number)),
                        );
                        this.later = page.next.map_or(LaterPages::Done, LaterPages::More);
                    }
                    Err(error) => this.more_error = Some(error.to_string()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    // The filter.

    fn on_filter_event(
        &mut self,
        _: &Entity<TextInput>,
        event: &TextInputEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        match event {
            TextInputEvent::Changed => {
                self.update_completions(cx);
                let text = self.filter.read(cx).text().trim().to_owned();
                if self.answers_locally(&text, cx) {
                    // The rows here answer it: this frame, and GitHub is not asked.
                    self.apply_filter(cx);
                    return;
                }
                self.local = false;
                self.filter_delay = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(FILTER_DELAY).await;
                    let _ = this.update(cx, Self::apply_filter);
                }));
            }
            TextInputEvent::Confirmed => {
                if self.highlighted.is_some() {
                    self.accept_completion(window, cx);
                } else {
                    self.completions.clear();
                    self.apply_filter(cx);
                    self.focus.focus(window, cx);
                }
            }
            TextInputEvent::Cancelled => {
                if self.completions.is_empty() {
                    self.focus.focus(window, cx);
                } else {
                    self.completions.clear();
                    self.highlighted = None;
                }
                cx.notify();
            }
            TextInputEvent::Focused => {
                self.load_values(cx);
                self.update_completions(cx);
            }
            TextInputEvent::Blurred => {
                self.completions.clear();
                self.highlighted = None;
                cx.notify();
            }
        }
    }

    /// Focuses the filter field with its text selected ([`Filter`]).
    pub(crate) fn focus_filter(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.filter.update(cx, TextInput::select_all);
        self.filter.focus_handle(cx).focus(window, cx);
    }

    fn update_completions(&mut self, cx: &mut Context<'_, Self>) {
        let mut values = self.values.clone();
        for issue in self.rows(cx) {
            values.people.extend(
                issue
                    .author
                    .iter()
                    .chain(&issue.assignees)
                    .map(|actor| actor.login.clone()),
            );
        }
        values.people.sort_by_key(|login| login.to_lowercase());
        values.people.dedup();
        let pinned = self
            .value(cx)
            .map_or(&[][..], |value| value.pinned.as_slice());
        values.types = self
            .rows(cx)
            .chain(pinned)
            .filter_map(|issue| issue.issue_type.as_ref().map(|kind| kind.name.clone()))
            .collect();
        values.types.sort_by_key(|name| name.to_lowercase());
        values.types.dedup();
        let text = self.filter.read(cx).text().to_owned();
        self.completions = complete_qualifier(&text, &values, MAX_COMPLETIONS);
        self.highlighted = None;
        cx.notify();
    }

    /// Reads the repository's labels and milestones once, for the completions.
    fn load_values(&mut self, cx: &mut Context<'_, Self>) {
        if self.values_task.is_some() {
            return;
        }
        let Some(client) = AppState::global(cx)
            .session
            .read(cx)
            .client_for_repo(&self.repo)
        else {
            return;
        };
        let repo = RepoRef::new(self.repo.owner.clone(), self.repo.name.clone());
        self.values_task = Some(cx.spawn(async move |this, cx| {
            let labels = client.labels(&repo).await.unwrap_or_default();
            let milestones = client.milestones(&repo).await.unwrap_or_default();
            let _ = this.update(cx, |this, cx| {
                this.values.labels = labels.into_iter().map(|label| label.name).collect();
                this.values.milestones = milestones
                    .into_iter()
                    .map(|milestone| milestone.title)
                    .collect();
                cx.notify();
            });
        }));
    }

    fn move_completion(&mut self, forward: bool, cx: &mut Context<'_, Self>) {
        let count = self.completions.len();
        if count == 0 {
            return;
        }
        self.highlighted = Some(match (self.highlighted, forward) {
            (None, true) => 0,
            (None, false) => count - 1,
            (Some(index), true) => (index + 1) % count,
            (Some(index), false) => (index + count - 1) % count,
        });
        cx.notify();
    }

    fn accept_completion(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(completion) = self.completions.get(self.highlighted.unwrap_or(0)).cloned() else {
            return;
        };
        self.take_completion(&completion, window, cx);
    }

    fn take_completion(
        &mut self,
        completion: &Completion,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let text = apply_completion(self.filter.read(cx).text(), completion);
        self.filter
            .update(cx, |filter, cx| filter.set_text(&text, cx));
        self.filter.focus_handle(cx).focus(window, cx);
        // A completed value ends with a space: apply it now; a qualifier name waits for its
        // value.
        if text.ends_with(' ') {
            self.apply_filter(cx);
        }
        self.update_completions(cx);
    }

    // Drawing.

    fn render_header(&self, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let colors = cx.theme().colors;
        let typography = cx.theme().typography.clone();
        let total = if self.local {
            // Narrowed here, the list knows exactly how many match.
            Some(self.row_count(cx))
        } else {
            self.value(cx)
                .and_then(|list| list.total)
                .map(|total| usize::try_from(total).unwrap_or(usize::MAX))
        };
        let can_create = self.has_issues_enabled(cx);
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .h(cx.theme().panel_header_height())
            .px(cx.theme().row_text_inset())
            .border_b(metrics::HAIRLINE)
            .border_color(colors.border_subtle)
            .type_style(typography.md_medium())
            .text_color(colors.text_primary)
            .child("Issues")
            .children(total.map(Counter::new))
            .child(div().flex_1())
            .when(can_create, |header| {
                header.child(
                    Button::new("issues-new", "New issue")
                        .size(ButtonSize::Sm)
                        .on_click(|_, window, cx| window.dispatch_action(Box::new(Create), cx)),
                )
            })
    }

    fn render_toolbar(&self, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let colors = cx.theme().colors;
        let list = cx.entity().downgrade();
        let selected = IssueTab::ALL
            .iter()
            .position(|tab| *tab == self.tab)
            .unwrap_or(0);
        let [open, closed] = self.tab_counts(cx);
        let tabs = IssueTab::ALL
            .iter()
            .fold(Tabs::new("issue-tabs"), |tabs, tab| {
                let count = match tab {
                    IssueTab::Open => open,
                    IssueTab::Closed => closed,
                    _ => None,
                };
                tabs.tab(tab.label(), count)
            });
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_3()
            .px_4()
            .border_b(metrics::HAIRLINE)
            .border_color(colors.border_subtle)
            .child(
                tabs.selected(selected)
                    .on_host_divider()
                    .on_select(move |index, _, cx| {
                        if let Some(tab) = IssueTab::ALL.get(index).copied() {
                            let _ = list.update(cx, |list, cx| list.set_tab(tab, cx));
                        }
                    }),
            )
            .child(
                div()
                    .id("issue-filter")
                    .key_context("IssueFilter")
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .on_action(cx.listener(|this, _: &menu_actions::SelectNext, _, cx| {
                        this.move_completion(true, cx);
                    }))
                    .on_action(
                        cx.listener(|this, _: &menu_actions::SelectPrevious, _, cx| {
                            this.move_completion(false, cx);
                        }),
                    )
                    .on_action(cx.listener(
                        |this, _: &super::actions::AcceptCompletion, window, cx| {
                            this.accept_completion(window, cx);
                        },
                    ))
                    .child(self.filter.clone())
                    .when(!self.completions.is_empty(), |field| {
                        field.child(self.render_completions(cx))
                    }),
            )
    }

    fn render_completions(&self, cx: &mut Context<'_, Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let typography = cx.theme().typography.clone();
        let rows = self
            .completions
            .iter()
            .enumerate()
            .map(|(index, completion)| {
                let highlighted = self.highlighted == Some(index);
                let taken = completion.clone();
                div()
                    .id(("issue-completion", index))
                    .debug_selector(move || format!("issue-completion-{index}"))
                    .flex()
                    .items_center()
                    .gap_3()
                    .h(cx.theme().list_row_height())
                    .px_2()
                    .rounded(metrics::RADIUS_SM)
                    .when(highlighted, |row| row.bg(colors.accent_subtle_raised))
                    .when(!highlighted, |row| {
                        row.hover(move |style| style.bg(colors.hover_raised))
                    })
                    .on_mouse_down(MouseButton::Left, |_, window, _| {
                        // Keep the field focused: the click takes the suggestion.
                        window.prevent_default();
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.take_completion(&taken, window, cx);
                    }))
                    .child(
                        div()
                            .flex_none()
                            .font_family(typography.code_family.clone())
                            .type_style(typography.code_sm())
                            .text_color(colors.text_primary)
                            .child(completion.insert.trim_end().to_owned()),
                    )
                    .when(!completion.detail.is_empty(), |row| {
                        row.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .type_style(typography.sm())
                                .text_color(colors.text_tertiary)
                                .child(completion.detail),
                        )
                    })
            });
        div()
            .debug_selector(|| "issue-completions".into())
            .absolute()
            .top_full()
            .left_0()
            .mt_1()
            .child(
                PopoverSurface::new()
                    .w(metrics::COMPLETION_MENU_WIDTH)
                    .children(rows),
            )
            .into_any_element()
    }

    fn render_rows(&self, window: &mut Window, cx: &mut Context<'_, Self>) -> AnyElement {
        let count = self.row_count(cx);
        let view = cx.entity();
        let focused = self.focus.contains_focused(window, cx);
        let list = uniform_list("issue-rows", count, move |range, _, cx| {
            view.update(cx, |this, cx| {
                if range.end + PAGE_AHEAD >= count {
                    this.load_more(cx);
                }
                range
                    .filter_map(|index| {
                        let issue = this.row_at(index, cx)?.clone();
                        let at_cursor =
                            this.selected == Some(issue.number) && this.pinned_cursor(cx).is_none();
                        let selection = match (at_cursor, focused) {
                            (false, _) => RowSelection::None,
                            (true, true) => RowSelection::Focused,
                            (true, false) => RowSelection::Unfocused,
                        };
                        let number = issue.number;
                        Some(
                            div()
                                .id(("issue-row-menu-target", index))
                                .debug_selector(move || format!("issue-row-{index}"))
                                .on_mouse_down(
                                    MouseButton::Right,
                                    cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                                        // The list takes focus first, so the menu gives it back
                                        // when it closes; the press stops here, or the list
                                        // would take it again from the menu.
                                        this.focus.focus(window, cx);
                                        window.prevent_default();
                                        cx.stop_propagation();
                                        this.open_row_menu(number, event.position, window, cx);
                                    }),
                                )
                                .child(
                                    IssueRow::new(("issue-row", index), &issue)
                                        .selection(selection)
                                        .on_click({
                                            let view = cx.entity().downgrade();
                                            // One click opens, as in the pull request
                                            // list: the list has no preview to select for.
                                            // Ctrl+click: the issue's page on GitHub, the
                                            // list stays.
                                            move |event, window, cx| {
                                                let _ = view.update(cx, |this, cx| {
                                                    this.focus.focus(window, cx);
                                                    this.select(number, cx);
                                                    if event.modifiers().secondary(cx) {
                                                        let url = issue_url(&this.repo, number);
                                                        github_status::open_web(&url, cx);
                                                    } else {
                                                        cx.emit(IssueListEvent::Open(number));
                                                    }
                                                });
                                            }
                                        }),
                                )
                                .into_any_element(),
                        )
                    })
                    .collect::<Vec<_>>()
            })
        })
        .track_scroll(&self.scroll)
        .size_full();
        let footer = self.render_more(cx);
        let pinned = self.render_pinned(focused, cx);
        let scroll = self.scroll.0.borrow().base_handle.clone();
        div()
            .flex()
            .flex_col()
            .size_full()
            .children(pinned)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .px_2()
                    .py_1()
                    .child(list)
                    .child(ScrollbarOverlay::new("issue-rows-scrollbar", scroll).persistent()),
            )
            .children(footer)
            .into_any_element()
    }

    /// The pinned issues as compact one-line rows under a quiet "Pinned" heading, above the
    /// list (GitHub shows them as cards above the issues). Each leads with its state, as a
    /// list row does: a pinned issue may be closed. A click opens the issue; the arrows reach
    /// the rows from the top of the list.
    fn render_pinned(&self, focused: bool, cx: &mut Context<'_, Self>) -> Option<AnyElement> {
        let pinned = self.pinned(cx).to_vec();
        if pinned.is_empty() {
            return None;
        }
        let cursor = self.pinned_cursor(cx);
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let height = theme.list_row_height();
        let rows = pinned.into_iter().enumerate().map(|(index, issue)| {
            let number = issue.number;
            let fill = match (cursor == Some(index), focused) {
                (false, _) => None,
                (true, true) => Some(Surface::Panel.selection(&colors)),
                (true, false) => Some(colors.sel_panel),
            };
            let state = match issue.state {
                IssueState::Open => "open",
                IssueState::Closed(_) => "closed",
            };
            div()
                .id(("issue-pinned", index))
                .debug_selector(move || format!("issue-pinned-{number}"))
                .flex()
                .items_center()
                .gap_2()
                .h(height)
                .px_2()
                .min_w_0()
                .rounded(metrics::RADIUS_MD)
                .cursor_pointer()
                .when_some(fill, gpui::Styled::bg)
                .when(fill.is_none(), |row| {
                    row.hover(move |row| row.bg(colors.hover_panel))
                })
                .child(
                    div()
                        .flex_none()
                        .debug_selector(move || format!("issue-pinned-{number}-{state}"))
                        .child(StateIcon::new(item_state(issue.state)).size(metrics::ICON_SM)),
                )
                .child(
                    div()
                        .flex_shrink(1.)
                        .min_w_0()
                        .truncate()
                        .type_style(typography.md())
                        .text_color(colors.text_primary)
                        .child(issue.title.clone()),
                )
                .children(issue.issue_type.as_ref().map(TypeChip::new))
                .child(
                    div()
                        .flex_none()
                        .type_style(typography.sm())
                        .text_color(colors.text_tertiary)
                        .child(format!("#{number}")),
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.focus.focus(window, cx);
                    this.select_position(index, cx);
                    cx.emit(IssueListEvent::Open(number));
                }))
        });
        Some(
            div()
                .debug_selector(|| "issue-pinned".into())
                .flex()
                .flex_col()
                .flex_none()
                .px_2()
                .pt_2()
                .pb_1()
                .border_b(metrics::HAIRLINE)
                .border_color(colors.border_subtle)
                .child(
                    div()
                        .px_2()
                        .pb_1()
                        .type_style(typography.sm())
                        .text_color(colors.text_tertiary)
                        .child("Pinned"),
                )
                .children(rows)
                .into_any_element(),
        )
    }

    /// The line under the rows while the next page loads or after it failed.
    fn render_more(&self, cx: &mut Context<'_, Self>) -> Option<AnyElement> {
        let colors = cx.theme().colors;
        let typography = cx.theme().typography.clone();
        let line = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .h(cx.theme().list_row_height())
            .px_4()
            .type_style(typography.sm())
            .text_color(colors.text_secondary);
        if let Some(error) = &self.more_error {
            return Some(
                line.debug_selector(|| "issue-more-error".into())
                    .child(format!("Couldn't load more issues: {error}"))
                    .child(
                        Button::new("issue-more-retry", "Retry")
                            .ghost()
                            .size(ButtonSize::Sm)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.more_error = None;
                                this.load_more(cx);
                            })),
                    )
                    .into_any_element(),
            );
        }
        self.more
            .is_some()
            .then(|| line.child("Loading more issues…").into_any_element())
    }

    fn render_body(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> AnyElement {
        let sync = self.sync.read(cx);
        let problem = sync.problem().cloned();
        let synced_at = sync.synced_at();
        let has_value = self.value(cx).is_some();
        let loading = sync.is_loading() || sync.is_fetching();
        let rows = self.row_count(cx);
        if !self.has_issues_enabled(cx) {
            return github_status::empty(
                "issues-disabled",
                "Issues are turned off for this repository.",
                Some(
                    "A repository admin can turn them on in the repository's settings.".to_owned(),
                ),
                None,
            );
        }
        let mut body = github_status::body(rows, has_value, loading, problem.as_ref());
        // The skeleton waits for the loading delay; until then the body stays empty.
        let late = self.skeleton.visible(body == Body::Loading, cx);
        if body == Body::Loading && !late {
            body = Body::Rows;
        }
        let banner = match (&body, &problem) {
            (Body::Rows, Some(problem)) => {
                let this = cx.entity().downgrade();
                github_status::banner("issues-banner", problem, synced_at, move |_, cx| {
                    // Gone with the list: nothing left to ask for.
                    this.update(cx, Self::refresh).ok();
                })
            }
            _ => None,
        };
        let content = match body {
            Body::Rows => self.render_rows(window, cx),
            Body::Loading => {
                github_status::skeleton("issues-loading", github_status::SkeletonColumn::Parent, cx)
            }
            Body::Empty => {
                let empty = github_status::empty(
                    "issues-empty",
                    empty_text(self.tab, !self.applied.is_empty() || self.local),
                    None,
                    None,
                );
                // A repository's pinned issues stay above an Open list with nothing in it
                // (they may all be closed).
                let focused = self.focus.contains_focused(window, cx);
                match self.render_pinned(focused, cx) {
                    Some(pinned) => div()
                        .flex()
                        .flex_col()
                        .size_full()
                        .child(pinned)
                        .child(empty)
                        .into_any_element(),
                    None => empty,
                }
            }
            Body::SignedOut => github_status::empty(
                "issues-signed-out",
                "Sign in to see issues.",
                None,
                Some(
                    Button::new("issues-sign-in", "Sign in")
                        .size(ButtonSize::Sm)
                        .on_click(|_, window, cx| window.dispatch_action(Box::new(SignIn), cx))
                        .into_any_element(),
                ),
            ),
            Body::NoAccess => github_status::empty(
                "issues-no-access",
                "This account can't see this repository's issues.",
                Some("Ask for access, or sign in with an account that has it.".to_owned()),
                None,
            ),
            Body::Problem(problem) => Self::render_problem(&problem, cx),
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .children(banner.map(|banner| div().flex_none().px_2().pt_2().child(banner)))
            .child(content)
            .into_any_element()
    }

    /// Nothing cached and a problem in the way: the problem's words fill the body, with
    /// Retry.
    fn render_problem(problem: &ScopeProblem, cx: &mut Context<'_, Self>) -> AnyElement {
        let this = cx.entity().downgrade();
        github_status::problem_state("issues-problem", "issues-retry", problem, move |_, cx| {
            this.update(cx, Self::refresh).ok();
        })
    }
}

impl Focusable for IssueListView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for IssueListView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let body = self.render_body(window, cx);
        let row_menu = self
            .row_menu
            .as_ref()
            .map(|(at, menu)| popover_at(*at, menu.clone()));
        div()
            .id("issue-list")
            .flex()
            .flex_col()
            .size_full()
            .child(crate::item_row::list_band().child(self.render_header(cx)))
            .child(crate::item_row::list_band().child(self.render_toolbar(cx)))
            .child(crate::item_row::list_band().child(self.bar.clone()))
            .child(
                // `Menu` gives the list ↑/↓, Home and End; `IssueList` (nearer the focus)
                // wins for Enter, `/` and Ctrl+F.
                crate::item_row::list_band()
                    .key_context("Menu")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .id("issue-list-rows")
                            .key_context("IssueList")
                            .track_focus(&self.focus)
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_h_0()
                            .on_action(cx.listener(|this, _: &menu_actions::SelectNext, _, cx| {
                                this.step(true, cx);
                            }))
                            .on_action(cx.listener(
                                |this, _: &menu_actions::SelectPrevious, _, cx| {
                                    this.step(false, cx);
                                },
                            ))
                            .on_action(cx.listener(|this, _: &menu_actions::SelectFirst, _, cx| {
                                this.jump(false, cx);
                            }))
                            .on_action(cx.listener(|this, _: &menu_actions::SelectLast, _, cx| {
                                this.jump(true, cx);
                            }))
                            .on_action(cx.listener(|this, _: &Open, _, cx| this.open_selected(cx)))
                            .on_action(cx.listener(|this, _: &ContextMenu, window, cx| {
                                this.open_row_menu_from_keyboard(window, cx);
                            }))
                            .on_action(cx.listener(|this, _: &Filter, window, cx| {
                                this.focus_filter(window, cx);
                            }))
                            .child(body),
                    ),
            )
            .children(row_menu)
    }
}

#[cfg(test)]
mod tests {
    use lycoris_state::IssueTab;

    use super::empty_text;

    #[test]
    fn each_tab_says_what_is_missing_and_a_filter_says_it_matched_nothing() {
        assert_eq!(empty_text(IssueTab::Open, false), "No open issues.");
        assert_eq!(empty_text(IssueTab::Closed, false), "No closed issues.");
        assert_eq!(
            empty_text(IssueTab::Open, true),
            "No issues match this filter."
        );
    }
}
