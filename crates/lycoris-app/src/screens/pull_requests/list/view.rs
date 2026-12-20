//! [`PullRequestList`]: the Pull requests screen's list for the active
//! repository's GitHub repository, or its parent for a fork (with a "Parent / Fork" switch).
//!
//! - **Header:** the tabs (Open, Needs my review, Mine, Closed) and the filter field, which
//!   completes GitHub's qualifiers ([`super::filter`]). Typing narrows the loaded rows at once
//!   and asks GitHub's search after a pause ([`FILTER_DEBOUNCE`]); a filter the tab's whole
//!   list answers itself is applied in the same frame and never asked ([`Self::apply_filter`]).
//!   The Open and Closed tabs count what matches.
//! - **Filter menus:** the [`FilterBar`] under the tabs (Author, Label, Milestone, Reviews,
//!   Assignee, Status, Sort, Views). Its menus read and edit the filter field's text, so the
//!   field and the menus always agree.
//! - **Rows:** a virtualized list of [`PullRequestRow`]s, the next page read when the last row
//!   comes into view. ↑/↓ select, Enter opens the detail
//!   ([`OpenPullRequest`](crate::pull_requests::OpenPullRequest)) and clears the unread dot,
//!   Ctrl+Enter checks the branch out through the checkout path, `/` and Ctrl+F go to the
//!   filter, Ctrl+Tab and Ctrl+Shift+Tab move between the tabs. A click opens; a right click
//!   (or Shift+F10 and Menu on the selection) opens the row's menu: Open, Open on GitHub,
//!   Copy link, Check out. Ctrl+Shift+G (`pull_requests::OpenOnGitHub`, which
//!   elsewhere opens the checked-out branch's pull request) and Ctrl+click open the selected
//!   or clicked row's page on GitHub and keep the list.
//! - **States:** [`super::states`]: skeleton rows while loading, the empty copy, signed out,
//!   no access, and banners over cached rows.
//!
//! The list's data is a [`PullFeed`] of a [`PullListScope`]; it is shown (polled) only while
//! the Pull requests screen is the current screen.
//!
//! # Switching without blanks
//!
//! The list keeps the feeds of the last [`KEPT_FEEDS`] tabs and filters it showed, hidden, so
//! switching back draws at once and revalidates; the other tabs' cached first pages are read
//! ahead when the list follows a repository. A filter that needs GitHub's search keeps the rows
//! shown (narrowed locally by the typed text) until the search answers, instead of blanking.
//!
//! # Which repository
//!
//! Whether the repository is a fork is asked once per repository and account for
//! `REPOSITORY_ANSWER_TTL` (`RepositoryAnswers`), so switching between repositories does
//! not ask again each time. The sidebar's "Needs my review" count follows the
//! repository the list shows, the parent of a fork included (`sync_badge`).

use std::cmp::Ordering;
use std::collections::HashMap;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, AppContext as _, Context, DismissEvent, Entity, EntityId, FocusHandle,
    Focusable, Global, InteractiveElement as _, IntoElement, MouseButton, MouseDownEvent,
    ParentElement as _, Pixels, Point, Render, ScrollStrategy, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, UniformListScrollHandle,
    WeakEntity, Window, deferred, div, prelude::FluentBuilder as _, uniform_list,
};
use lycoris_git::RemoteRepo;
use lycoris_github::{Fetched, Permissions, PullRow, RepoRef, SearchQuery, SortChoice};
use lycoris_state::{PullListScope, PullTab};
use lycoris_store::{AccountKey, ContributionTarget};
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::{
    Button, ButtonSize, Counter, Menu, MenuEntry, PopoverSurface, RowSelection, ScrollbarOverlay,
    Segmented, StyledExt as _, Tabs, TextInput, TextInputEvent, menu_actions, popover_at,
    row_menu_anchor,
};

use super::actions::{AcceptCompletion, Checkout, Filter, NextTab, Open, PreviousTab};
use super::feed::{FeedChanged, PullFeed};
use super::filter::{self, Completion, PullFacts, Vocabulary};
use super::filter_bar::{FilterBar, FilterBarEvent, ListKind, MenuId as FilterMenu, Seen};
use super::row::PullRequestRow;
use super::states;
use crate::github_status::{self, Body};
use crate::panes;
use crate::panes::ContextMenu;
use crate::pull_requests::OpenPullRequest;
use crate::pull_requests::{CopyLink, OpenOnGitHub};
use crate::shell::Refresh;
use crate::{AppState, Screen, active_github_repository};

/// How long the filter waits after the last keystroke before asking GitHub's search.
pub(crate) const FILTER_DEBOUNCE: Duration = Duration::from_millis(300);

/// How many feeds of other tabs and filters the list keeps for an instant switch back.
pub(crate) const KEPT_FEEDS: usize = 4;

/// The key context of the rows.
pub(crate) const LIST_CONTEXT: &str = "PullRequestList";

/// The key context of the filter field and its completions.
pub(crate) const FILTER_CONTEXT: &str = "PullRequestFilter";

/// How long GitHub's answer about a repository (its parent, the account's permissions) is
/// used again before it is asked anew: long enough that going back and forth between
/// repositories asks once, short enough that a new permission shows within minutes.
pub(crate) const REPOSITORY_ANSWER_TTL: Duration = Duration::from_mins(5);

/// GitHub's answers about repositories, by repository and the account that asked, with
/// when each came (the executor's clock). Only answers GitHub gave are kept: a failed read
/// is asked again next time.
#[derive(Default)]
struct RepositoryAnswers(HashMap<(RemoteRepo, AccountKey), (Instant, RepositoryAnswer)>);

impl Global for RepositoryAnswers {}

/// What the list needs from `GET /repos/{owner}/{repo}`.
#[derive(Clone)]
struct RepositoryAnswer {
    parent: Option<RepoRef>,
    permissions: Option<Permissions>,
}

impl RepositoryAnswers {
    /// The answer kept for `key`, if it is younger than [`REPOSITORY_ANSWER_TTL`] at `now`.
    fn fresh(cx: &App, key: &(RemoteRepo, AccountKey), now: Instant) -> Option<RepositoryAnswer> {
        let (at, answer) = cx.try_global::<RepositoryAnswers>()?.0.get(key)?;
        (now.saturating_duration_since(*at) < REPOSITORY_ANSWER_TTL).then(|| answer.clone())
    }

    fn keep(cx: &mut App, key: (RemoteRepo, AccountKey), now: Instant, answer: RepositoryAnswer) {
        let answers = cx.default_global::<RepositoryAnswers>();
        answers
            .0
            .retain(|_, (at, _)| now.saturating_duration_since(*at) < REPOSITORY_ANSWER_TTL);
        answers.0.insert(key, (now, answer));
    }
}

/// Which repository a fork's list shows. Remembered per repository
/// (`DataDb::contribution_target`): read with the repository's GitHub answer, written when the
/// switch changes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Target {
    /// The repository the fork was made from (the default).
    #[default]
    Parent,
    /// The fork itself.
    Fork,
}

impl From<ContributionTarget> for Target {
    fn from(stored: ContributionTarget) -> Target {
        match stored {
            ContributionTarget::Parent => Target::Parent,
            ContributionTarget::Fork => Target::Fork,
        }
    }
}

impl From<Target> for ContributionTarget {
    fn from(target: Target) -> ContributionTarget {
        match target {
            Target::Parent => ContributionTarget::Parent,
            Target::Fork => ContributionTarget::Fork,
        }
    }
}

/// The completions offered under the filter field.
#[derive(Debug, Default)]
struct Completions {
    items: Vec<Completion>,
    highlighted: usize,
}

/// The Pull requests screen's list.
pub struct PullRequestList {
    focus: FocusHandle,
    filter: Entity<TextInput>,
    /// The filter menus under the tabs; they read and edit `filter`'s text.
    bar: Entity<FilterBar>,
    /// The repository `bar` offers the labels, milestones and people of.
    bar_repo: Option<RemoteRepo>,
    tab: PullTab,
    /// The active repository's GitHub repository.
    origin: Option<RemoteRepo>,
    /// The repository `origin` was forked from, once GitHub said.
    parent: Option<RemoteRepo>,
    target: Target,
    /// Asking GitHub whether `origin` is a fork. Meanwhile the feed draws what the cache holds
    /// but asks GitHub nothing ([`Self::feed_asks`]).
    repo_info: Option<Task<()>>,
    /// The list's data, with the subscription that redraws the rows when it changes.
    feed: Option<(Entity<PullFeed<PullListScope>>, Subscription)>,
    /// The tab and filter text the drawn feed's scope was built with.
    feed_query: Option<(PullTab, String)>,
    /// The feed of the tab and filter asked for, while it loads and `feed` stands in for it
    /// (a new search in the same tab: module docs).
    incoming: Option<(Entity<PullFeed<PullListScope>>, Subscription)>,
    /// Feeds shown before, hidden, newest last.
    kept: Vec<(PullListScope, Entity<PullFeed<PullListScope>>)>,
    /// Reading the other tabs' cached first pages ahead.
    warming: Vec<Task<()>>,
    /// What the filter completes from the drawn rows, built on the first keystroke after the
    /// rows changed rather than on every keystroke.
    vocabulary: Option<Vocabulary>,
    /// The filter text the scope asked for was built with. Empty while the tab's own rows
    /// answer the filter (`local`).
    applied: String,
    /// Whether the filter field's text is answered by the tab's own rows, narrowed here,
    /// rather than by a search of its own.
    local: bool,
    /// How many pull requests the repository has open and closed, as the Open and Closed
    /// tabs' own lists last said, for the tabs' counts.
    totals: [Option<u64>; 2],
    /// Waiting for the filter to settle.
    debounce: Option<Task<()>>,
    /// Indexes into the feed's rows of the rows drawn.
    visible: Vec<usize>,
    /// The selected row, by node id.
    selected: Option<String>,
    scroll: UniformListScrollHandle,
    completions: Completions,
    /// Skeleton rows wait for the loading delay; the loading state is read while drawing,
    /// since a fetch starts without an event from the feed.
    skeleton: github_status::SkeletonDelay,
    /// The active repository's model, observed so the list follows its remotes when they
    /// arrive after the switch (a repository just opened).
    active_model: Option<(EntityId, Subscription)>,
    shown: bool,
    checkout: Option<Task<()>>,
    summary: Entity<ListSummary>,
    /// The open row menu, where it opened.
    row_menu: Option<(Point<Pixels>, Entity<Menu>)>,
    _subscriptions: Vec<Subscription>,
}

impl std::fmt::Debug for PullRequestList {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PullRequestList")
            .field("tab", &self.tab)
            .field("origin", &self.origin)
            .field("visible", &self.visible.len())
            .finish_non_exhaustive()
    }
}

impl PullRequestList {
    /// The list for the main window, following the active repository.
    pub fn new(window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let filter = cx.new(|cx| {
            TextInput::new(window, cx)
                .search()
                .placeholder("Filter pull requests")
        });
        let list = cx.weak_entity();
        let bar = cx.new(|cx| {
            FilterBar::new(
                ListKind::Pulls,
                filter.clone(),
                move |cx| {
                    list.upgrade()
                        .map_or_else(Seen::default, |list| list.read(cx).seen(cx))
                },
                window,
                cx,
            )
        });
        let workspace = AppState::global(cx).workspace.clone();
        let session = AppState::global(cx).session.clone();
        let mut subscriptions = vec![
            cx.subscribe_in(&filter, window, Self::on_filter_event),
            // A menu rewrote the filter: no typing to wait out.
            cx.subscribe(&bar, |this, _, FilterBarEvent::Edited, cx| {
                this.completions = Completions::default();
                this.apply_filter(cx);
            }),
            cx.observe(&workspace, |this, _, cx| this.follow_repository(cx)),
            cx.observe(&session, |this, _, cx| this.follow_repository(cx)),
        ];
        if let Some(shell) = AppState::global(cx).shell() {
            subscriptions.push(cx.observe(&shell, |this, shell, cx| {
                let shown = shell.read(cx).screen() == Screen::PullRequests;
                this.set_shown(shown, cx);
            }));
        }
        let mut list = PullRequestList {
            focus: cx.focus_handle(),
            filter,
            bar,
            bar_repo: None,
            tab: PullTab::Open,
            origin: None,
            parent: None,
            target: Target::default(),
            repo_info: None,
            feed: None,
            feed_query: None,
            incoming: None,
            kept: Vec::new(),
            warming: Vec::new(),
            vocabulary: None,
            applied: String::new(),
            local: false,
            totals: [None, None],
            debounce: None,
            visible: Vec::new(),
            selected: None,
            scroll: UniformListScrollHandle::new(),
            row_menu: None,
            completions: Completions::default(),
            skeleton: github_status::SkeletonDelay::default(),
            active_model: None,
            shown: false,
            checkout: None,
            summary: cx.new(|_| ListSummary::default()),
            _subscriptions: subscriptions,
        };
        list.follow_repository(cx);
        list
    }

    /// The list's data, once there is a repository to list.
    fn feed(&self) -> Option<&Entity<PullFeed<PullListScope>>> {
        self.feed.as_ref().map(|(feed, _)| feed)
    }

    /// The status bar summary view.
    pub(crate) fn summary(&self) -> Entity<ListSummary> {
        self.summary.clone()
    }

    /// The rows drawn now, in order (for tests and the status bar).
    pub fn visible_rows<'a>(&self, cx: &'a App) -> Vec<&'a PullRow> {
        let Some(feed) = self.feed() else {
            return Vec::new();
        };
        let rows = feed.read(cx).rows();
        self.visible
            .iter()
            .filter_map(|index| rows.get(*index))
            .collect()
    }

    /// The row of pull request `number` of `repo`, when the list holds it: what a detail
    /// draws until its conversation is read.
    pub(crate) fn row_of<'a>(
        &self,
        repo: &RemoteRepo,
        number: u64,
        cx: &'a App,
    ) -> Option<&'a PullRow> {
        let feed = self.feed()?;
        feed.read(cx).rows().iter().find(|row| {
            row.number == number
                && row.repo.owner.eq_ignore_ascii_case(&repo.owner)
                && row.repo.name.eq_ignore_ascii_case(&repo.name)
        })
    }

    /// The selected tab.
    pub fn tab(&self) -> PullTab {
        self.tab
    }

    /// The filter field's text.
    pub fn filter_text(&self, cx: &App) -> String {
        self.filter.read(cx).text().to_owned()
    }

    /// Whether the tab's own rows answer the filter, so GitHub's search is not asked.
    pub fn filters_locally(&self) -> bool {
        self.local
    }

    /// The open row menu (right click, Shift+F10), if any.
    pub fn row_menu(&self) -> Option<&Entity<Menu>> {
        self.row_menu.as_ref().map(|(_, menu)| menu)
    }

    /// Replaces the filter field's text and applies it now, as choosing a saved view does.
    pub fn set_filter(&mut self, text: &str, cx: &mut Context<'_, Self>) {
        self.filter
            .update(cx, |filter, cx| filter.set_text(text, cx));
        self.completions = Completions::default();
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
    /// without a filter how many pull requests the repository has there. `None` where the
    /// list does not know (the Closed tab before it was read, a search on its way).
    pub fn tab_counts(&self, cx: &App) -> [Option<usize>; 2] {
        let count = |count: u64| usize::try_from(count).ok();
        let text = self.filter.read(cx).text().trim();
        if text.is_empty() {
            return self.totals.map(|total| total.and_then(count));
        }
        let shown = Some(self.visible.len());
        match (self.tab, self.local) {
            (PullTab::Open, true) => return [shown, None],
            (PullTab::Closed, true) => return [None, shown],
            (PullTab::Open | PullTab::Closed, false) => {}
            // The other tabs' counts would be of their own narrower lists.
            (PullTab::NeedsMyReview | PullTab::Mine, _) => return [None, None],
        }
        let drawn = self.feed_query.as_ref().map(|(_, filter)| filter.trim());
        if drawn != Some(text) {
            return [None, None];
        }
        self.feed()
            .and_then(|feed| feed.read(cx).counts(cx))
            .map_or([None, None], |counts| {
                [count(counts.open), count(counts.closed)]
            })
    }

    /// The login `@me` stands for in the shown repository.
    fn viewer(&self, cx: &App) -> Option<String> {
        let repo = self.repository()?;
        let session = AppState::global(cx).session.read(cx);
        session
            .account_for_repo(repo)
            .map(|account| account.key.login.clone())
    }

    /// What the rows on screen offer the filter menus: their authors, reviewers and labels.
    fn seen(&self, cx: &App) -> Seen {
        let mut seen = Seen::default();
        let Some(feed) = self.feed() else {
            return seen;
        };
        for row in feed.read(cx).rows() {
            seen.people
                .extend(row.author.as_ref().map(|author| author.login.clone()));
            // A reviewer without an avatar is a team, which no people filter takes.
            seen.people.extend(
                row.reviewers
                    .iter()
                    .filter(|reviewer| reviewer.avatar_url.is_some())
                    .map(|reviewer| reviewer.login.clone()),
            );
            seen.labels.extend(
                row.labels
                    .iter()
                    .map(|label| (label.name.clone(), label.color.clone())),
            );
        }
        seen.people.sort();
        seen.people.dedup();
        seen.labels.sort();
        seen.labels.dedup();
        seen
    }

    /// The repository the list shows.
    pub fn repository(&self) -> Option<&RemoteRepo> {
        match (self.target, &self.parent) {
            (Target::Parent, Some(parent)) => Some(parent),
            _ => self.origin.as_ref(),
        }
    }

    /// Starts or stops polling: the list is shown while its screen is current.
    pub(crate) fn set_shown(&mut self, shown: bool, cx: &mut Context<'_, Self>) {
        if self.shown == shown {
            return;
        }
        self.shown = shown;
        self.sync_badge(cx);
        super::badge::set_shown(shown, cx);
        self.show_feeds(cx);
    }

    /// Tells the sidebar's review count which repository the list shows, or that it is not
    /// known yet (GitHub has not said whether `origin` is a fork).
    fn sync_badge(&self, cx: &mut App) {
        let shows = self
            .repo_info
            .is_none()
            .then(|| self.repository().cloned())
            .flatten();
        super::badge::follow_list(self.origin.clone(), shows, cx);
    }

    /// Whether the feed may ask GitHub: the list is shown, and it is known which repository
    /// it lists. Until GitHub says whether `origin` is a fork, a read of `origin`'s list may
    /// be for nothing: a fork's list targets the parent.
    fn feed_asks(&self) -> bool {
        self.shown && self.repo_info.is_none()
    }

    /// Hands [`Self::feed_asks`] to the drawn feed and the one coming in.
    fn show_feeds(&mut self, cx: &mut Context<'_, Self>) {
        let asks = self.feed_asks();
        if let Some(feed) = self.feed() {
            feed.update(cx, |feed, cx| feed.set_shown(asks, cx));
        }
        if let Some((incoming, _)) = &self.incoming {
            incoming.update(cx, |feed, cx| feed.set_shown(asks, cx));
        }
    }

    /// Re-reads which GitHub repository the active repository belongs to; a different one
    /// starts over (tab and filter kept).
    fn follow_repository(&mut self, cx: &mut Context<'_, Self>) {
        self.observe_active_model(cx);
        let origin = active_github_repository(cx);
        if origin == self.origin {
            return;
        }
        self.origin = origin;
        self.parent = None;
        self.target = Target::default();
        self.selected = None;
        self.kept.clear();
        self.incoming = None;
        self.read_repository(cx);
        self.applied = self.asked_filter(cx);
        self.rebuild_feed(cx);
        self.warm_tabs(cx);
        self.sync_badge(cx);
    }

    /// Observes the active repository's model (once per repository).
    fn observe_active_model(&mut self, cx: &mut Context<'_, Self>) {
        let model = AppState::global(cx).workspace.read(cx).active(cx).cloned();
        let id = model.as_ref().map(Entity::entity_id);
        if self.active_model.as_ref().map(|(observed, _)| *observed) == id {
            return;
        }
        self.active_model = model.map(|model| {
            let observing = cx.observe(&model, |this, _, cx| this.follow_repository(cx));
            (model.entity_id(), observing)
        });
    }

    /// Reads the cached first page of every other tab ahead (no request), so its first
    /// visit draws at once.
    fn warm_tabs(&mut self, cx: &mut Context<'_, Self>) {
        self.warming.clear();
        let Some(repo) = self.repository().cloned() else {
            return;
        };
        let context = AppState::global(cx).github.clone();
        for tab in PullTab::ALL.into_iter().filter(|tab| *tab != self.tab) {
            let scope = PullListScope::new(repo.clone(), tab, "");
            self.warming
                .push(lycoris_state::warm_scope(scope, &context, cx));
        }
    }

    /// Asks GitHub whether the repository is a fork, to list the parent's pull requests, and
    /// what the account may do there (recorded for Actions' run controls). An answer kept
    /// from the last [`REPOSITORY_ANSWER_TTL`] is used instead of asking again.
    fn read_repository(&mut self, cx: &mut Context<'_, Self>) {
        self.repo_info = None;
        let Some(origin) = self.origin.clone() else {
            return;
        };
        let session = AppState::global(cx).session.read(cx);
        let (Some(client), Some(account)) = (
            session.client_for_repo(&origin),
            session
                .account_for_repo(&origin)
                .map(|account| account.key.clone()),
        ) else {
            return;
        };
        let key = (origin.clone(), account);
        let kept = RepositoryAnswers::fresh(cx, &key, cx.background_executor().now());
        // The fork's remembered target is read beside GitHub's answer, so the list starts on it.
        let repo_id = crate::screens::branches::active_model(cx).map(|model| model.read(cx).id);
        let data = AppState::global(cx)
            .workspace
            .read(cx)
            .services()
            .db
            .clone();
        self.repo_info = Some(cx.spawn(async move |this, cx| {
            let stored = match repo_id {
                Some(id) => cx
                    .background_spawn(async move { data.contribution_target(id) })
                    .await
                    .unwrap_or_else(|error| {
                        tracing::debug!(%error, "reading the contribution target failed");
                        ContributionTarget::Parent
                    }),
                None => ContributionTarget::Parent,
            };
            let answer = match kept {
                Some(kept) => Some(kept),
                None => match client.repo(&origin.owner, &origin.name, None).await {
                    Ok(Fetched::Fresh { value, .. }) => {
                        let answer = RepositoryAnswer {
                            parent: value.parent,
                            permissions: value.permissions,
                        };
                        let now = cx.background_executor().now();
                        cx.update(|cx| RepositoryAnswers::keep(cx, key, now, answer.clone()));
                        Some(answer)
                    }
                    Ok(Fetched::NotModified) => None,
                    Err(error) => {
                        tracing::debug!(%error, "reading the repository failed");
                        None
                    }
                },
            };
            let (parent, permissions) =
                answer.map_or_default(|answer| (answer.parent, answer.permissions));
            let _ = this.update(cx, |this, cx| {
                // Actions offers run controls by the same answer (no second read).
                let access = crate::screens::actions::repo_access(cx);
                access.update(cx, |access, cx| access.record(&origin, permissions, cx));
                this.repo_info = None;
                if this.origin.as_ref() != Some(&origin) {
                    return;
                }
                this.parent = parent.map(|parent| RemoteRepo {
                    host: origin.host.clone(),
                    owner: parent.owner,
                    name: parent.name,
                });
                if this.parent.is_some() {
                    this.target = stored.into();
                    this.rebuild_feed(cx);
                    this.warm_tabs(cx);
                }
                // Whichever repository it lists, the feed and the count may ask GitHub now.
                this.show_feeds(cx);
                this.sync_badge(cx);
            });
        }));
    }

    /// Makes the feed for the repository, tab and applied filter, unless it already is.
    fn rebuild_feed(&mut self, cx: &mut Context<'_, Self>) {
        if self.bar_repo.as_ref() != self.repository() {
            self.bar_repo = self.repository().cloned();
            self.totals = [None, None];
            let repo = self.bar_repo.clone();
            self.bar
                .update(cx, |bar, cx| bar.set_repo(repo.as_ref(), cx));
        }
        let Some(repo) = self.repository().cloned() else {
            self.feed = None;
            self.feed_query = None;
            self.vocabulary = None;
            self.rebuild_rows(cx);
            return;
        };
        let scope = PullListScope::new(repo.clone(), self.tab, &self.applied);
        if let Some(feed) = self.feed()
            && *feed.read(cx).scope(cx) == scope
        {
            self.incoming = None;
            self.rebuild_rows(cx);
            return;
        }
        if let Some((incoming, _)) = &self.incoming
            && *incoming.read(cx).scope(cx) == scope
        {
            return;
        }
        self.incoming = None;
        let shown = self.feed_asks();
        let kept = self
            .kept
            .iter()
            .position(|(kept, _)| *kept == scope)
            .map(|index| self.kept.remove(index).1);
        let fresh = kept.is_none();
        let feed = kept.unwrap_or_else(|| cx.new(|cx| PullFeed::new(scope, cx)));
        feed.update(cx, |feed, cx| feed.set_shown(shown, cx));
        // A new search in the same tab and repository: the rows shown stand in until it
        // answers (module docs).
        let same_list = self.feed().is_some_and(|current| {
            let current = current.read(cx);
            current.has_value(cx) && current.scope(cx).repo == repo
        }) && self
            .feed_query
            .as_ref()
            .is_some_and(|(tab, _)| *tab == self.tab);
        if fresh && same_list && feed.read(cx).is_loading(cx) {
            let subscription = cx.subscribe(&feed, |this, incoming, FeedChanged, cx| {
                if !incoming.read(cx).is_loading(cx) {
                    this.promote_incoming(cx);
                }
            });
            self.incoming = Some((feed, subscription));
            self.rebuild_rows(cx);
            return;
        }
        self.show_feed(feed, cx);
    }

    /// The feed asked for has answered: it replaces the stand-in.
    fn promote_incoming(&mut self, cx: &mut Context<'_, Self>) {
        if let Some((feed, _)) = self.incoming.take() {
            self.show_feed(feed, cx);
        }
    }

    /// Draws `feed` (built for the current tab and applied filter); the feed drawn before is
    /// hidden and kept for a switch back.
    fn show_feed(&mut self, feed: Entity<PullFeed<PullListScope>>, cx: &mut Context<'_, Self>) {
        let subscription = cx.subscribe(&feed, |this, _, FeedChanged, cx| {
            this.vocabulary = None;
            // Rows that no longer answer the filter themselves (a page more than before)
            // hand it to GitHub's search.
            if this.local && this.debounce.is_none() {
                this.apply_filter(cx);
            } else {
                this.rebuild_rows(cx);
            }
        });
        self.vocabulary = None;
        if let Some((old, _)) = self.feed.replace((feed, subscription)) {
            old.update(cx, |old, cx| old.set_shown(false, cx));
            let scope = old.read(cx).scope(cx).clone();
            self.kept.retain(|(kept, _)| *kept != scope);
            self.kept.push((scope, old));
            if self.kept.len() > KEPT_FEEDS {
                self.kept.remove(0);
            }
        }
        self.feed_query = Some((self.tab, self.applied.clone()));
        self.rebuild_rows(cx);
    }

    /// How many feeds of other tabs and filters the list keeps (tests).
    pub fn kept_feeds(&self) -> usize {
        self.kept.len()
    }

    /// Works out the rows to draw: the feed's, narrowed by the filter text while GitHub's
    /// answer for it is on its way.
    fn rebuild_rows(&mut self, cx: &mut Context<'_, Self>) {
        let text = self.filter.read(cx).text().trim().to_owned();
        let drawn_filter = self
            .feed_query
            .as_ref()
            .map_or("", |(_, filter)| filter.as_str());
        let pending = text != drawn_filter.trim();
        let query = SearchQuery::parse(&text);
        let viewer = self.viewer(cx);
        self.visible = match self.feed() {
            Some(feed) => {
                let rows = feed.read(cx).rows();
                let mut visible: Vec<usize> = rows
                    .iter()
                    .enumerate()
                    .filter(|(_, row)| {
                        let facts = PullFacts {
                            row,
                            viewer: viewer.as_deref(),
                        };
                        !pending || query.may_match(&facts)
                    })
                    .map(|(index, _)| index)
                    .collect();
                // Rows GitHub did not order for this filter take its order here.
                if pending
                    && let SortChoice::Menu(sort) = query.sort()
                    && let Some(order) = filter::order(sort)
                {
                    visible.sort_by(|a, b| match (rows.get(*a), rows.get(*b)) {
                        (Some(a), Some(b)) => order(a, b),
                        _ => Ordering::Equal,
                    });
                }
                visible
            }
            None => Vec::new(),
        };
        self.remember_total(cx);
        if self.selected_index(cx).is_none() {
            self.selected = None;
            // A row menu was opened on the selected row. Its entries act on the selection,
            // which now falls back to the first row: the menu goes with its pull request.
            self.row_menu = None;
        }
        let total = self.feed().and_then(|feed| feed.read(cx).total(cx));
        let text = summary_text(self.visible.len(), total);
        self.summary
            .update(cx, |summary, cx| summary.set_text(text, cx));
        cx.notify();
    }

    /// Records the drawn tab's total while it lists the repository unfiltered, for the
    /// counts on the Open and Closed tabs.
    fn remember_total(&mut self, cx: &App) {
        let slot = match self.feed_query.as_ref() {
            Some((PullTab::Open, filter)) if filter.is_empty() => 0,
            Some((PullTab::Closed, filter)) if filter.is_empty() => 1,
            _ => return,
        };
        let total = self.feed().and_then(|feed| feed.read(cx).total(cx));
        if let (Some(total), Some(known)) = (total, self.totals.get_mut(slot)) {
            *known = Some(total);
        }
    }

    /// Whether the rows of the tab's own list answer the filter `text` exactly: the list is
    /// whole (GitHub gave its total this run and no page is left to read) and each row
    /// decides every term ([`filter::answers_locally`]).
    fn answers_locally(&self, text: &str, cx: &App) -> bool {
        let Some(repo) = self.repository() else {
            return false;
        };
        let query = SearchQuery::parse(text);
        if query.is_empty() {
            return false;
        }
        let own = PullListScope::new(repo.clone(), self.tab, "");
        let feed = self
            .feed()
            .filter(|feed| *feed.read(cx).scope(cx) == own)
            .or_else(|| {
                self.kept
                    .iter()
                    .find(|(scope, _)| *scope == own)
                    .map(|(_, feed)| feed)
            });
        let Some(feed) = feed.map(|feed| feed.read(cx)) else {
            return false;
        };
        if feed.total(cx).is_none() || feed.has_more(cx) {
            return false;
        }
        let viewer = self.viewer(cx);
        filter::answers_locally(&query, feed.rows(), viewer.as_deref())
    }

    /// The filter text to build the scope with: the field's, or none while the tab's own
    /// rows answer it (`local` is set to say which).
    fn asked_filter(&mut self, cx: &App) -> String {
        let text = self.filter.read(cx).text().trim().to_owned();
        self.local = self.answers_locally(&text, cx);
        if self.local { String::new() } else { text }
    }

    fn set_tab(&mut self, tab: PullTab, cx: &mut Context<'_, Self>) {
        if self.tab == tab {
            return;
        }
        self.tab = tab;
        self.selected = None;
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        // Another tab's list may or may not answer the filter itself.
        self.applied = self.asked_filter(cx);
        self.rebuild_feed(cx);
    }

    /// Ctrl+Tab and Ctrl+Shift+Tab: the next or previous tab, wrapping around.
    fn cycle_tab(&mut self, forward: bool, cx: &mut Context<'_, Self>) {
        let count = PullTab::ALL.len();
        let current = PullTab::ALL
            .iter()
            .position(|tab| *tab == self.tab)
            .unwrap_or(0);
        let next = if forward {
            (current + 1) % count
        } else {
            (current + count - 1) % count
        };
        if let Some(tab) = PullTab::ALL.get(next) {
            self.set_tab(*tab, cx);
        }
    }

    fn set_target(&mut self, target: Target, cx: &mut Context<'_, Self>) {
        if self.target != target {
            self.target = target;
            if let Some(model) = crate::screens::branches::active_model(cx) {
                let id = model.read(cx).id;
                let data = AppState::global(cx)
                    .workspace
                    .read(cx)
                    .services()
                    .db
                    .clone();
                cx.background_spawn(async move {
                    if let Err(error) = data.set_contribution_target(id, target.into()) {
                        tracing::debug!(%error, "remembering the contribution target failed");
                    }
                })
                .detach();
            }
            self.selected = None;
            self.applied = self.asked_filter(cx);
            self.rebuild_feed(cx);
            self.sync_badge(cx);
        }
    }

    fn on_filter_event(
        &mut self,
        _: &Entity<TextInput>,
        event: &TextInputEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        match event {
            TextInputEvent::Changed => self.filter_changed(cx),
            TextInputEvent::Confirmed => {
                if self.completions.items.is_empty() {
                    self.apply_filter(cx);
                    self.focus.focus(window, cx);
                } else {
                    self.accept_completion(cx);
                }
            }
            TextInputEvent::Cancelled => {
                if self.completions.items.is_empty() {
                    self.focus.focus(window, cx);
                } else {
                    self.completions = Completions::default();
                    cx.notify();
                }
            }
            TextInputEvent::Blurred => {
                self.completions = Completions::default();
                cx.notify();
            }
            TextInputEvent::Focused => {}
        }
    }

    /// The filter text changed: narrows the loaded rows, offers completions, and asks
    /// GitHub once typing pauses.
    fn filter_changed(&mut self, cx: &mut Context<'_, Self>) {
        self.update_completions(cx);
        let text = self.filter.read(cx).text().trim().to_owned();
        if self.answers_locally(&text, cx) {
            // The rows here answer it: this frame, and GitHub is not asked.
            self.apply_filter(cx);
            return;
        }
        self.local = false;
        self.rebuild_rows(cx);
        self.debounce = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(FILTER_DEBOUNCE).await;
            let _ = this.update(cx, |this, cx| {
                this.debounce = None;
                this.apply_filter(cx);
            });
        }));
    }

    /// Applies the filter text now. A filter the tab's own whole list answers
    /// ([`Self::answers_locally`]) keeps that list and narrows its rows here, with no
    /// request; any other builds the feed of GitHub's search for it.
    fn apply_filter(&mut self, cx: &mut Context<'_, Self>) {
        self.debounce = None;
        let asked = self.asked_filter(cx);
        if asked != self.applied {
            self.applied = asked;
            self.rebuild_feed(cx);
        }
        self.rebuild_rows(cx);
    }

    fn update_completions(&mut self, cx: &mut Context<'_, Self>) {
        if self.vocabulary.is_none() {
            let rows = match self.feed() {
                Some(feed) => Vocabulary::of(feed.read(cx).rows()),
                None => Vocabulary::default(),
            };
            // The repository's own labels, milestones and people, once a menu read them.
            self.vocabulary = Some(match self.bar.read(cx).options(cx) {
                Some(options) => rows.with_options(options),
                None => rows,
            });
        }
        let items = self.vocabulary.as_ref().map_or_default(|vocabulary| {
            filter::completions(self.filter.read(cx).text(), vocabulary)
        });
        self.completions = Completions {
            items,
            highlighted: 0,
        };
        cx.notify();
    }

    fn accept_completion(&mut self, cx: &mut Context<'_, Self>) {
        let Some(completion) = self
            .completions
            .items
            .get(self.completions.highlighted)
            .cloned()
        else {
            return;
        };
        self.filter
            .update(cx, |filter, cx| filter.set_text(&completion.text, cx));
        self.filter_changed(cx);
    }

    /// Tab in the filter: accepts the highlighted completion, or moves the focus on.
    fn on_accept_completion(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.completions.items.is_empty() {
            window.focus_next(cx);
        } else {
            self.accept_completion(cx);
        }
    }

    /// ↑/↓ in the filter: moves through the completions while they show, else the rows.
    fn step_from_filter(&mut self, down: bool, cx: &mut Context<'_, Self>) {
        let count = self.completions.items.len();
        if count == 0 {
            self.step(down, cx);
            return;
        }
        let current = self.completions.highlighted;
        self.completions.highlighted = if down {
            (current + 1) % count
        } else {
            (current + count - 1) % count
        };
        cx.notify();
    }

    fn focus_filter(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let handle = self.filter.focus_handle(cx);
        handle.focus(window, cx);
        self.filter.update(cx, TextInput::select_all);
    }

    fn selected_index(&self, cx: &App) -> Option<usize> {
        let selected = self.selected.as_ref()?;
        let rows = self.feed()?.read(cx).rows();
        self.visible
            .iter()
            .position(|index| rows.get(*index).is_some_and(|row| &row.id == selected))
    }

    fn row_at(&self, position: usize, cx: &App) -> Option<PullRow> {
        let index = *self.visible.get(position)?;
        self.feed()?.read(cx).rows().get(index).cloned()
    }

    fn select(&mut self, position: usize, cx: &mut Context<'_, Self>) {
        if let Some(row) = self.row_at(position, cx) {
            self.selected = Some(row.id);
            self.scroll
                .scroll_to_item(position, ScrollStrategy::Nearest);
            cx.notify();
        }
    }

    fn step(&mut self, down: bool, cx: &mut Context<'_, Self>) {
        let count = self.visible.len();
        if count == 0 {
            return;
        }
        let next = match (self.selected_index(cx), down) {
            (None, true) => 0,
            (None, false) => count - 1,
            (Some(index), true) => (index + 1).min(count - 1),
            (Some(index), false) => index.saturating_sub(1),
        };
        self.select(next, cx);
    }

    /// Copies the selected pull request's link.
    fn copy_selected_link(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(row) = self
            .selected_index(cx)
            .and_then(|position| self.row_at(position, cx))
        {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(row.url));
        }
    }

    /// Ctrl+Shift+G: the selected pull request's page on GitHub (the first row's when none
    /// is selected), the list stays.
    fn open_selected_on_github(&mut self, cx: &mut Context<'_, Self>) {
        let position = self.selected_index(cx).unwrap_or(0);
        if let Some(row) = self.row_at(position, cx) {
            github_status::open_web(&row.url, cx);
        }
    }

    /// The menu of the row at `position`, opened at `at`: the row is selected first, so
    /// each entry acts on it through the list's own actions.
    fn open_row_menu(
        &mut self,
        position: usize,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(row) = self.row_at(position, cx) else {
            return;
        };
        self.select(position, cx);
        let shortcut = |action: &dyn gpui::Action, window: &Window, cx: &App| {
            crate::diff_pane::shortcut_text(action, &self.focus, window, cx)
        };
        let (open_key, checkout_key, web_key) = (
            shortcut(&Open, window, cx),
            shortcut(&Checkout, window, cx),
            shortcut(&OpenOnGitHub, window, cx),
        );
        let url = row.url;
        let menu = Menu::build(window, cx, move |menu| {
            let dispatch = |action: fn() -> Box<dyn gpui::Action>| {
                move |window: &mut Window, cx: &mut App| window.dispatch_action(action(), cx)
            };
            let mut open = MenuEntry::new("Open", dispatch(|| Box::new(Open)));
            if let Some(key) = open_key {
                open = open.shortcut(key);
            }
            let mut checkout = MenuEntry::new("Check out", dispatch(|| Box::new(Checkout)));
            if let Some(key) = checkout_key {
                checkout = checkout.shortcut(key);
            }
            let mut web = MenuEntry::new("Open on GitHub", move |_, cx| {
                github_status::open_web(&url, cx);
            });
            if let Some(key) = web_key {
                web = web.shortcut(key);
            }
            menu.entry(open)
                .entry(web)
                .entry(MenuEntry::new("Copy link", dispatch(|| Box::new(CopyLink))))
                .separator()
                .entry(checkout)
        });
        cx.subscribe(&menu, |this, _, _: &DismissEvent, cx| {
            this.row_menu = None;
            cx.notify();
        })
        .detach();
        self.row_menu = Some((at, menu));
        cx.notify();
    }

    /// Shift+F10 or Menu: the selected row's menu (the first row's when none is selected),
    /// below the row.
    fn open_row_menu_from_keyboard(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let position = self.selected_index(cx).unwrap_or(0);
        if self.row_at(position, cx).is_none() {
            return;
        }
        if let Some(at) = row_menu_anchor(&self.scroll, position, metrics::KEYBOARD_MENU_INSET) {
            self.open_row_menu(position, at, window, cx);
        }
    }

    /// Enter: opens the selected pull request (the first row when none is selected).
    fn open_selected(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let position = self.selected_index(cx).unwrap_or(0);
        self.open_at(position, window, cx);
    }

    fn open_at(&mut self, position: usize, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(row) = self.row_at(position, cx) else {
            return;
        };
        let Some(host) = self.repository().map(|repo| repo.host.clone()) else {
            return;
        };
        self.select(position, cx);
        let repo = RemoteRepo {
            host,
            owner: row.repo.owner.clone(),
            name: row.repo.name.clone(),
        };
        if let Some(feed) = self.feed() {
            feed.update(cx, |feed, cx| feed.mark_viewed(&repo, row.number, cx));
        }
        window.dispatch_action(
            Box::new(OpenPullRequest {
                repo,
                number: row.number,
            }),
            cx,
        );
    }

    /// Ctrl+Enter: checks out the selected pull request's branch.
    fn checkout_selected(&mut self, cx: &mut Context<'_, Self>) {
        let Some(row) = self
            .selected_index(cx)
            .and_then(|position| self.row_at(position, cx))
        else {
            return;
        };
        let Some(model) = crate::screens::branches::active_model(cx) else {
            return;
        };
        self.checkout = Some(crate::pull_requests::check_out(&model, &row.summary(), cx));
    }

    /// The title row ("Pull requests 12" and New pull request) and the toolbar under it
    /// (underline tabs, the filter, Parent | Fork), in the Issues list's anatomy.
    fn render_header(&self, cx: &mut Context<'_, Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let typography = cx.theme().typography.clone();
        let this = cx.entity().downgrade();
        let [open, closed] = self.tab_counts(cx);
        let tabs = PullTab::ALL
            .iter()
            .fold(Tabs::new("pull-tabs"), |tabs, tab| {
                let count = match tab {
                    PullTab::Open => open,
                    PullTab::Closed => closed,
                    PullTab::NeedsMyReview | PullTab::Mine => None,
                };
                tabs.tab(tab.label(), count)
            });
        let selected = PullTab::ALL
            .iter()
            .position(|tab| *tab == self.tab)
            .unwrap_or(0);
        let tabs = tabs.selected(selected).on_host_divider().on_select({
            let this = this.clone();
            move |index, _, cx| {
                if let Some(tab) = PullTab::ALL.get(index) {
                    update(&this, cx, |list, cx| list.set_tab(*tab, cx));
                }
            }
        });
        let fork = self.parent.as_ref().map(|_| {
            let selected = match self.target {
                Target::Parent => 0,
                Target::Fork => 1,
            };
            Segmented::new("pull-target")
                .segment("Parent")
                .segment("Fork")
                .selected(selected)
                .on_select(move |index, _, cx| {
                    let target = if index == 0 {
                        Target::Parent
                    } else {
                        Target::Fork
                    };
                    update(&this, cx, |list, cx| list.set_target(target, cx));
                })
        });
        // Narrowed here, the list knows exactly how many match.
        let total = if self.local {
            u64::try_from(self.visible.len()).ok()
        } else {
            self.feed().and_then(|feed| feed.read(cx).total(cx))
        };
        let title = div()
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
            .child("Pull requests")
            .children(
                total
                    .and_then(|total| usize::try_from(total).ok())
                    .map(Counter::new),
            )
            .child(div().flex_1())
            .child(
                Button::new("pull-list-new", "New pull request")
                    .size(ButtonSize::Sm)
                    .on_click(|_, window, cx| {
                        window.dispatch_action(Box::new(crate::pull_requests::Create), cx);
                    }),
            );
        let toolbar = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_3()
            .px_4()
            .border_b(metrics::HAIRLINE)
            .border_color(colors.border_subtle)
            .child(tabs)
            .child(
                div()
                    .key_context(FILTER_CONTEXT)
                    .on_action(cx.listener(|this, _: &menu_actions::SelectNext, _, cx| {
                        this.step_from_filter(true, cx);
                    }))
                    .on_action(
                        cx.listener(|this, _: &menu_actions::SelectPrevious, _, cx| {
                            this.step_from_filter(false, cx);
                        }),
                    )
                    .on_action(cx.listener(|this, _: &AcceptCompletion, window, cx| {
                        this.on_accept_completion(window, cx);
                    }))
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .child(self.filter.clone())
                    .children(self.render_completions(cx)),
            )
            .children(fork);
        div()
            .flex()
            .flex_col()
            .flex_none()
            .child(title)
            .child(toolbar)
            .into_any_element()
    }

    /// The completion menu under the filter field.
    fn render_completions(&self, cx: &mut Context<'_, Self>) -> Option<AnyElement> {
        if self.completions.items.is_empty() {
            return None;
        }
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let this = cx.entity().downgrade();
        let rows = self
            .completions
            .items
            .iter()
            .enumerate()
            .map(|(index, completion)| {
                let highlighted = index == self.completions.highlighted;
                let this = this.clone();
                div()
                    .id(("pull-completion", index))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .h(cx.theme().list_row_height())
                    .px_2()
                    .rounded(metrics::RADIUS_SM)
                    .when(highlighted, |row| row.bg(colors.sel_panel))
                    .hover(|style| style.bg(colors.hover_raised))
                    .on_click(move |_, _, cx| {
                        update(&this, cx, |list, cx| {
                            list.completions.highlighted = index;
                            list.accept_completion(cx);
                        });
                    })
                    .child(
                        div()
                            .font_family(typography.code_family.clone())
                            .type_style(typography.code_sm())
                            .child(completion.label.clone()),
                    )
                    .children(completion.detail.map(|detail| {
                        div()
                            .type_style(typography.sm())
                            .text_color(colors.text_tertiary)
                            .whitespace_nowrap()
                            .child(detail)
                    }))
            });
        Some(
            deferred(
                div()
                    .absolute()
                    .top_full()
                    .left_0()
                    .mt_1()
                    .debug_selector(|| "pull-filter-completions".into())
                    .child(
                        PopoverSurface::new()
                            .w(metrics::COMPLETION_MENU_WIDTH)
                            .children(rows),
                    ),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }

    fn render_banner(&self, cx: &mut Context<'_, Self>) -> Option<AnyElement> {
        let feed = self.feed()?.read(cx);
        let problem = feed.problem(cx)?;
        let this = cx.entity().downgrade();
        let banner = github_status::banner(
            "pull-list-banner",
            problem,
            feed.synced_at(cx),
            move |_, cx| update(&this, cx, PullRequestList::refresh),
        )?;
        Some(
            div()
                .flex_none()
                .px_3()
                .pt_2()
                .child(banner)
                .into_any_element(),
        )
    }

    fn refresh(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(feed) = self.feed() {
            feed.update(cx, PullFeed::refresh);
        }
        self.bar.update(cx, FilterBar::refresh);
    }

    fn body(&self, cx: &App) -> Body {
        let Some(feed) = self.feed() else {
            return Body::Loading;
        };
        let feed = feed.read(cx);
        github_status::body(
            self.visible.len(),
            feed.has_value(cx),
            feed.is_loading(cx),
            feed.problem(cx),
        )
    }

    fn render_body(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> AnyElement {
        let body = self.body(cx);
        let late = self.skeleton.visible(body == Body::Loading, cx);
        match body {
            Body::Rows => self.render_rows(window, cx),
            Body::Loading => {
                if late {
                    github_status::skeleton(
                        "pull-list-loading",
                        github_status::SkeletonColumn::Parent,
                        cx,
                    )
                } else {
                    div().into_any_element()
                }
            }
            Body::Empty => self.render_empty(cx),
            Body::SignedOut => states::signed_out("pull-list-sign-in"),
            Body::NoAccess => {
                let name = self
                    .repository()
                    .map_or_else(String::new, |repo| format!("{}/{}", repo.owner, repo.name));
                states::no_access(&format!("pull requests in {name}"))
            }
            Body::Problem(problem) => {
                let this = cx.entity().downgrade();
                github_status::problem_state(
                    "pull-list-problem",
                    "pull-list-retry",
                    &problem,
                    move |_, cx| update(&this, cx, PullRequestList::refresh),
                )
            }
        }
    }

    fn render_empty(&self, cx: &App) -> AnyElement {
        let name = self.repository().map_or("", |repo| repo.name.as_str());
        let filtered = !self.filter.read(cx).text().trim().is_empty();
        let title = if filtered {
            "No pull requests match this filter.".to_owned()
        } else {
            match self.tab {
                PullTab::Open => format!("No open pull requests in {name}."),
                PullTab::NeedsMyReview => {
                    "No pull requests are waiting for your review.".to_owned()
                }
                PullTab::Mine => format!("You have no open pull requests in {name}."),
                PullTab::Closed => format!("No closed pull requests in {name}."),
            }
        };
        github_status::empty("pull-list-empty", title, None, None)
    }

    fn render_rows(&self, window: &mut Window, cx: &mut Context<'_, Self>) -> AnyElement {
        let focused = self.focus.contains_focused(window, cx);
        let list = cx.entity();
        let feed = self.feed().cloned();
        let footer = feed.as_ref().is_some_and(|feed| {
            let feed = feed.read(cx);
            feed.has_more(cx) || feed.more_error().is_some()
        });
        let count = self.visible.len() + usize::from(footer);
        let rows = uniform_list("pull-list", count, move |range, window, cx| {
            list.update(cx, |list, cx| {
                let selected = list.selected_index(cx);
                let rows: Vec<AnyElement> = range
                    .clone()
                    .map(|position| list.render_row(position, selected, focused, window, cx))
                    .collect();
                if footer
                    && range.end >= count
                    && let Some(feed) = feed.clone()
                {
                    cx.defer(move |cx| feed.update(cx, PullFeed::load_more));
                }
                rows
            })
        })
        .track_scroll(&self.scroll)
        .size_full();
        let scroll = self.scroll.0.borrow().base_handle.clone();
        div()
            .relative()
            .size_full()
            .child(rows)
            .child(ScrollbarOverlay::new("pull-list-scrollbar", scroll).persistent())
            .into_any_element()
    }

    fn render_row(
        &self,
        position: usize,
        selected: Option<usize>,
        focused: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let Some(row) = self.row_at(position, cx) else {
            return self.render_footer(cx);
        };
        // A window narrow enough to fold the sidebar to a rail leaves rows little room: the
        // title keeps it and the labels collapse to their count.
        let compact = window.viewport_size().width < metrics::SIDEBAR_RAIL_BREAKPOINT;
        let unread = self
            .feed()
            .is_some_and(|feed| feed.read(cx).is_unread(&row));
        let selection = match (selected == Some(position), focused) {
            (false, _) => RowSelection::None,
            (true, true) => RowSelection::Focused,
            (true, false) => RowSelection::Unfocused,
        };
        let this = cx.entity().downgrade();
        let url = row.url.clone();
        let row = PullRequestRow::new(("pull-row", position), &row)
            .selection(selection)
            .unread(unread)
            .compact(compact)
            .on_click(move |event, window, cx| {
                // Ctrl+click: the pull request's page on GitHub, the list stays.
                if event.modifiers().secondary(cx) {
                    github_status::open_web(&url, cx);
                } else if let Some(this) = this.upgrade() {
                    this.update(cx, |list, cx| list.open_at(position, window, cx));
                }
            });
        div()
            .id(("pull-row-menu-target", position))
            .debug_selector(move || format!("pull-row-{position}"))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |list, event: &MouseDownEvent, window, cx| {
                    // The list takes focus first, so the menu gives it back when it closes;
                    // the press stops here, or the list would take it again from the menu.
                    list.focus.focus(window, cx);
                    window.prevent_default();
                    cx.stop_propagation();
                    list.open_row_menu(position, event.position, window, cx);
                }),
            )
            .child(row)
            .into_any_element()
    }

    /// The row after the last one: "Loading more…", or why the next page failed with Retry.
    fn render_footer(&self, cx: &mut Context<'_, Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let typography = cx.theme().typography.clone();
        let error = self
            .feed()
            .and_then(|feed| feed.read(cx).more_error().map(str::to_owned));
        let this = cx.entity().downgrade();
        div()
            .id("pull-list-more")
            .flex()
            .items_center()
            .justify_center()
            .gap_2()
            .h(cx.theme().two_line_row_height())
            .type_style(typography.sm())
            .text_color(colors.text_tertiary)
            .map(|footer| match error {
                Some(error) => footer.child(error).child(
                    Button::new("pull-list-more-retry", "Retry")
                        .size(ButtonSize::Sm)
                        .on_click(move |_, _, cx| {
                            update(&this, cx, |list, cx| {
                                if let Some(feed) = list.feed() {
                                    feed.update(cx, PullFeed::retry_more);
                                }
                            });
                        }),
                ),
                None => footer.child("Loading more…"),
            })
            .into_any_element()
    }
}

/// Runs `f` on the list behind `this`, if it still exists.
fn update(
    this: &WeakEntity<PullRequestList>,
    cx: &mut App,
    f: impl FnOnce(&mut PullRequestList, &mut Context<'_, PullRequestList>),
) {
    if let Some(this) = this.upgrade() {
        this.update(cx, f);
    }
}

/// The status bar's summary: "12 pull requests", "50 of 214 pull requests".
fn summary_text(shown: usize, total: Option<u64>) -> SharedString {
    let noun = |count: u64| {
        if count == 1 {
            "pull request"
        } else {
            "pull requests"
        }
    };
    let shown_count = u64::try_from(shown).unwrap_or(u64::MAX);
    match total {
        Some(total) if total > shown_count => format!("{shown} of {total} {}", noun(total)).into(),
        _ => format!("{shown} {}", noun(shown_count)).into(),
    }
}

/// The summary view; the list updates its text.
#[derive(Debug, Default)]
pub(crate) struct ListSummary {
    text: SharedString,
}

impl ListSummary {
    fn set_text(&mut self, text: SharedString, cx: &mut Context<'_, Self>) {
        if self.text != text {
            self.text = text;
            cx.notify();
        }
    }
}

impl Render for ListSummary {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        div()
            .debug_selector(|| "pull-requests-summary".into())
            .child(self.text.clone())
    }
}

impl Focusable for PullRequestList {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for PullRequestList {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        // Drawn means shown (the observer of the shell tells when it is hidden again).
        if !self.shown {
            let entity = cx.entity();
            cx.defer(move |cx| entity.update(cx, |list, cx| list.set_shown(true, cx)));
        }
        let header = self.render_header(cx);
        let banner = self.render_banner(cx);
        let row_menu = self
            .row_menu
            .as_ref()
            .map(|(at, menu)| popover_at(*at, menu.clone()));
        let body = self.render_body(window, cx);
        let ring = panes::ring(&self.focus, window, cx);
        div()
            .id("pull-requests")
            .debug_selector(|| "pull-requests".into())
            .size_full()
            .flex()
            .flex_col()
            .on_action(cx.listener(|this, _: &Refresh, _, cx| {
                this.refresh(cx);
                cx.propagate();
            }))
            .on_action(cx.listener(|this, _: &NextTab, _, cx| this.cycle_tab(true, cx)))
            .on_action(cx.listener(|this, _: &PreviousTab, _, cx| this.cycle_tab(false, cx)))
            .child(crate::item_row::list_band().child(header))
            .child(crate::item_row::list_band().child(self.bar.clone()))
            .children(banner.map(|banner| crate::item_row::list_band().child(banner)))
            .child(
                crate::item_row::list_band()
                    .id("pull-list-area")
                    .debug_selector(|| "pull-list-area".into())
                    .key_context(LIST_CONTEXT)
                    .track_focus(&self.focus)
                    .on_action(cx.listener(|this, _: &menu_actions::SelectNext, _, cx| {
                        this.step(true, cx);
                    }))
                    .on_action(
                        cx.listener(|this, _: &menu_actions::SelectPrevious, _, cx| {
                            this.step(false, cx);
                        }),
                    )
                    .on_action(cx.listener(|this, _: &Open, window, cx| {
                        this.open_selected(window, cx);
                    }))
                    .on_action(cx.listener(|this, _: &Checkout, _, cx| this.checkout_selected(cx)))
                    .on_action(cx.listener(|this, _: &CopyLink, _, cx| {
                        this.copy_selected_link(cx);
                    }))
                    .on_action(cx.listener(|this, _: &OpenOnGitHub, _, cx| {
                        this.open_selected_on_github(cx);
                    }))
                    .on_action(cx.listener(|this, _: &ContextMenu, window, cx| {
                        this.open_row_menu_from_keyboard(window, cx);
                    }))
                    .on_action(cx.listener(|this, _: &Filter, window, cx| {
                        this.focus_filter(window, cx);
                    }))
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .px_2()
                    .py_1()
                    .child(body)
                    .children(ring),
            )
            .children(row_menu)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_summary_counts_what_is_shown_and_what_matches() {
        assert_eq!(summary_text(1, Some(1)), "1 pull request");
        assert_eq!(summary_text(12, None), "12 pull requests");
        assert_eq!(summary_text(50, Some(214)), "50 of 214 pull requests");
        assert_eq!(summary_text(0, Some(0)), "0 pull requests");
    }
}
