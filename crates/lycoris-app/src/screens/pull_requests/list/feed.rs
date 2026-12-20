//! [`PullFeed`]: what a pull request list renders, shared by the Pull requests screen and the
//! dashboard. It owns the [`ScopeSync`] of the list's first page (cached first, revalidated
//! on GitHub's terms), the pages read as the list scrolls to its end, and the unread markers
//! of the rows.
//!
//! Later pages are read with the user's own client (scrolling is the user asking) and kept
//! when the first page refreshes: rows the new first page already holds are not repeated.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use chrono::{DateTime, TimeZone as _, Utc};
use futures::future::BoxFuture;
use gpui::{AppContext as _, Context, Entity, EventEmitter, Subscription, Task};
use lycoris_git::RemoteRepo;
use lycoris_github::{ApiError, Client, PullPage, PullRow, RepoRef};
use lycoris_state::{
    DashboardScope, GitHubScope, PullList, PullListScope, ScopeEvent, ScopeProblem, ScopeSync,
    is_unread, mark_pull_viewed, pull_views,
};
use lycoris_store::DataDb;

use crate::AppState;

/// A list scope whose later pages can be read by cursor.
pub(crate) trait PagedScope: GitHubScope<Value = PullList> {
    /// Reads the page after `cursor`.
    fn page(
        &self,
        client: Client,
        cursor: String,
    ) -> BoxFuture<'static, Result<PullPage, ApiError>>;
}

impl PagedScope for PullListScope {
    fn page(
        &self,
        client: Client,
        cursor: String,
    ) -> BoxFuture<'static, Result<PullPage, ApiError>> {
        PullListScope::page(self, client, cursor)
    }
}

impl PagedScope for DashboardScope {
    fn page(
        &self,
        client: Client,
        cursor: String,
    ) -> BoxFuture<'static, Result<PullPage, ApiError>> {
        DashboardScope::page(self, client, cursor)
    }
}

/// When each pull request was last opened in Lycoris, by repository and number.
type Views = HashMap<(RepoRef, u64), DateTime<Utc>>;

/// The rows of one pull request list and how up to date they are.
pub(crate) struct PullFeed<S: PagedScope> {
    sync: Entity<ScopeSync<S>>,
    db: Arc<DataDb>,
    /// The first page followed by the later pages, without repeats.
    rows: Vec<PullRow>,
    /// Rows of the later pages read so far.
    extra: Vec<PullRow>,
    /// Whether a later page was read (until then the first page's cursor applies).
    extra_read: bool,
    /// The cursor after the later pages read; `None` after the last page.
    extra_next: Option<String>,
    /// Reading the next page.
    more: Option<Task<()>>,
    /// Why the last attempt to read the next page failed.
    more_error: Option<String>,
    views: Views,
    /// The repositories whose views were read.
    viewed_repos: HashSet<RepoRef>,
    views_task: Option<Task<()>>,
    _subscription: Subscription,
}

/// The feed's rows or state changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FeedChanged;

impl<S: PagedScope> EventEmitter<FeedChanged> for PullFeed<S> {}

impl<S: PagedScope> std::fmt::Debug for PullFeed<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PullFeed")
            .field("rows", &self.rows.len())
            .finish_non_exhaustive()
    }
}

impl<S: PagedScope> PullFeed<S> {
    /// A feed of `scope`, reading its cache now and asking GitHub once shown.
    pub(crate) fn new(scope: S, cx: &mut Context<'_, Self>) -> PullFeed<S> {
        let state = AppState::global(cx);
        let context = state.github.clone();
        let db = state.workspace.read(cx).services().db.clone();
        let sync = cx.new(|cx| ScopeSync::new(scope, context, cx));
        let subscription = cx.subscribe(&sync, |this, _, event, cx| {
            if *event == ScopeEvent::Changed {
                this.rebuild(cx);
            }
        });
        let mut feed = PullFeed {
            sync,
            db,
            rows: Vec::new(),
            extra: Vec::new(),
            extra_read: false,
            extra_next: None,
            more: None,
            more_error: None,
            views: Views::new(),
            viewed_repos: HashSet::new(),
            views_task: None,
            _subscription: subscription,
        };
        feed.rebuild(cx);
        feed
    }

    /// The scope description.
    pub(crate) fn scope<'a>(&self, cx: &'a gpui::App) -> &'a S {
        self.sync.read(cx).scope()
    }

    /// The rows to draw.
    pub(crate) fn rows(&self) -> &[PullRow] {
        &self.rows
    }

    /// Whether `row` changed since it was last opened in Lycoris.
    pub(crate) fn is_unread(&self, row: &PullRow) -> bool {
        let viewed_at = self.views.get(&(row.repo.clone(), row.number)).copied();
        is_unread(row, viewed_at)
    }

    /// How many pull requests match in all, once GitHub answered.
    pub(crate) fn total(&self, cx: &gpui::App) -> Option<u64> {
        self.sync.read(cx).value().and_then(|list| list.total)
    }

    /// How many pull requests match the feed's filter open and closed, when its scope asked
    /// for the counts (a filtered list) and GitHub answered.
    pub(crate) fn counts(&self, cx: &gpui::App) -> Option<lycoris_github::StateCounts> {
        self.sync.read(cx).value().and_then(|list| list.counts)
    }

    /// Why the rows may be out of date.
    pub(crate) fn problem<'a>(&self, cx: &'a gpui::App) -> Option<&'a ScopeProblem> {
        self.sync.read(cx).problem()
    }

    /// When GitHub last confirmed the rows.
    pub(crate) fn synced_at(&self, cx: &gpui::App) -> Option<DateTime<Utc>> {
        self.sync.read(cx).synced_at()
    }

    /// Whether there is nothing to show yet but something is on its way.
    pub(crate) fn is_loading(&self, cx: &gpui::App) -> bool {
        self.sync.read(cx).is_loading()
    }

    /// Whether neither the cache nor GitHub has given rows yet (no value at all).
    pub(crate) fn has_value(&self, cx: &gpui::App) -> bool {
        self.sync.read(cx).value().is_some()
    }

    /// The list started (`true`) or stopped being shown.
    pub(crate) fn set_shown(&mut self, shown: bool, cx: &mut Context<'_, Self>) {
        self.sync.update(cx, |sync, cx| sync.set_shown(shown, cx));
    }

    /// Asks GitHub now (F5, Retry).
    pub(crate) fn refresh(&mut self, cx: &mut Context<'_, Self>) {
        self.more_error = None;
        self.sync.update(cx, ScopeSync::refresh);
    }

    /// The cursor of the page after the rows shown; `None` on the last page.
    fn next_cursor(&self, cx: &gpui::App) -> Option<String> {
        if self.extra_read {
            self.extra_next.clone()
        } else {
            self.sync
                .read(cx)
                .value()
                .and_then(|list| list.next.clone())
        }
    }

    /// Whether more rows can be read.
    pub(crate) fn has_more(&self, cx: &gpui::App) -> bool {
        self.next_cursor(cx).is_some()
    }

    /// Why reading the next page failed.
    pub(crate) fn more_error(&self) -> Option<&str> {
        self.more_error.as_deref()
    }

    /// Reads the next page, unless one is on its way, the last page is shown, or the last
    /// attempt failed (Retry clears that with [`PullFeed::retry_more`]).
    pub(crate) fn load_more(&mut self, cx: &mut Context<'_, Self>) {
        if self.more.is_some() || self.more_error.is_some() {
            return;
        }
        let Some(cursor) = self.next_cursor(cx) else {
            return;
        };
        let scope = self.sync.read(cx).scope().clone();
        // The scope's own client: the repository's bound account, as the first page had.
        let Some(client) = self.sync.read(cx).client(cx) else {
            return;
        };
        let read = scope.page(client, cursor);
        self.more = Some(cx.spawn(async move |this, cx| {
            let result = read.await;
            let _ = this.update(cx, |this, cx| {
                this.more = None;
                match result {
                    Ok(page) => {
                        for cached in page.rows {
                            if !this.extra.iter().any(|row| row.id == cached.row.id) {
                                this.extra.push(cached.row);
                            }
                        }
                        this.extra_read = true;
                        this.extra_next = page.next;
                    }
                    Err(error) => this.more_error = Some(more_error_text(&error)),
                }
                this.rebuild(cx);
            });
        }));
        cx.emit(FeedChanged);
        cx.notify();
    }

    /// Tries the next page again after a failure.
    pub(crate) fn retry_more(&mut self, cx: &mut Context<'_, Self>) {
        self.more_error = None;
        self.load_more(cx);
    }

    /// Records that the user opened `row` now, clearing its unread dot.
    pub(crate) fn mark_viewed(
        &mut self,
        repo: &RemoteRepo,
        number: u64,
        cx: &mut Context<'_, Self>,
    ) {
        let at = Utc
            .timestamp_opt(crate::clock::now(), 0)
            .single()
            .unwrap_or_else(Utc::now);
        self.views
            .insert((RepoRef::new(&repo.owner, &repo.name), number), at);
        let db = self.db.clone();
        let repo = repo.clone();
        cx.background_spawn(async move {
            if let Err(error) = mark_pull_viewed(&db, &repo, number, at) {
                tracing::warn!(%error, "could not record that a pull request was opened");
            }
        })
        .detach();
        cx.emit(FeedChanged);
        cx.notify();
    }

    /// Merges the first page with the later ones and reads the views of new repositories.
    fn rebuild(&mut self, cx: &mut Context<'_, Self>) {
        let first: Vec<PullRow> = self
            .sync
            .read(cx)
            .value()
            .map_or_else(Vec::new, |list| list.rows.clone());
        let mut rows = first;
        for row in &self.extra {
            if !rows.iter().any(|shown| shown.id == row.id) {
                rows.push(row.clone());
            }
        }
        self.rows = rows;
        self.read_views(cx);
        cx.emit(FeedChanged);
        cx.notify();
    }

    /// Reads when the rows' repositories' pull requests were last opened, for repositories
    /// not read yet.
    fn read_views(&mut self, cx: &mut Context<'_, Self>) {
        let host = self.sync.read(cx).scope().host().to_owned();
        let missing: Vec<RepoRef> = self
            .rows
            .iter()
            .map(|row| row.repo.clone())
            .filter(|repo| !self.viewed_repos.contains(repo))
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        if missing.is_empty() {
            return;
        }
        self.viewed_repos.extend(missing.iter().cloned());
        let db = self.db.clone();
        let read = cx.background_spawn(async move {
            let mut views = Views::new();
            for repo in missing {
                let remote = RemoteRepo {
                    host: host.clone(),
                    owner: repo.owner.clone(),
                    name: repo.name.clone(),
                };
                match pull_views(&db, &remote) {
                    Ok(found) => views.extend(
                        found
                            .into_iter()
                            .map(|(number, at)| ((repo.clone(), number), at)),
                    ),
                    Err(error) => tracing::warn!(%error, "could not read opened pull requests"),
                }
            }
            views
        });
        self.views_task = Some(cx.spawn(async move |this, cx| {
            let views = read.await;
            let _ = this.update(cx, |this, cx| {
                this.views_task = None;
                for (key, at) in views {
                    // A view recorded this run is newer than the stored one.
                    this.views.entry(key).or_insert(at);
                }
                cx.emit(FeedChanged);
                cx.notify();
            });
        }));
    }
}

/// The note under the last row when the next page could not be read.
fn more_error_text(error: &ApiError) -> String {
    match error {
        ApiError::Transport(_) => "Couldn't load more: GitHub can't be reached.".to_owned(),
        ApiError::RateLimited { .. } => "Couldn't load more: GitHub rate limit reached.".to_owned(),
        _ => "Couldn't load more pull requests.".to_owned(),
    }
}
