//! Pull request lists in the state layer: the scopes the Pull requests
//! screen and the dashboard render ([`PullListScope`] for a tab and filter of one repository,
//! [`DashboardScope`] for one search across every repository, both over
//! [`ScopeSync`](crate::ScopeSync)), which request a tab and filter make ([`PullQuery`]), the
//! groupings of the user's own pull requests ([`MyPullGroup`]) and the unread dot ([`is_unread`],
//! [`mark_pull_viewed`]).
//!
//! # Tabs and filters
//!
//! The Open and Closed tabs with an empty filter read the repository's list (GraphQL
//! `repository.pullRequests`), refreshed only when the REST probe
//! `GET /repos/{o}/{r}/pulls?state=all&sort=updated&direction=desc&per_page=1` changed, so an
//! unchanged list costs a free 304 every two minutes. Any other tab, or any filter text, is a
//! search inside the repository: "Needs my review" is `review-requested:@me`, "Mine"
//! `author:@me`, each limited to open pull requests unless the filter names a state itself.
//! Searches have no ETag; they poll every five minutes while shown, and a search answered
//! less than a minute ago is left alone on focus.
//!
//! A filter the user typed or picked from the filter menus ([`PullQuery::Filtered`]) asks for
//! its first page and, in the same request, how many pull requests match it open and closed
//! ([`PullList::counts`], github.com's "Open 12 / Closed 340"). The filter text is read as
//! GitHub's search syntax ([`SearchQuery`]) and sent with single spaces between its terms, so
//! two spellings of one filter share a cache entry.
//!
//! # Cache
//!
//! List rows go to the `pulls` table (with the node JSON the row is drawn from, so the model
//! can change without a migration) and to the offline search index; a search's first page is
//! one `details` body. The cache shows the first page only: later pages are read when the list
//! scrolls to its end ([`PullListScope::page`]).
//!
//! # Unread
//!
//! A row has the unread dot when GitHub updated it after the user last opened it in Lycoris
//! (`item_views` in the app database). A pull request never opened here has no dot: "since I
//! last opened it" has no meaning for it, and a first run would otherwise mark every row.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use chrono::{DateTime, Utc};
use futures::FutureExt as _;
use futures::future::BoxFuture;
use lycoris_git::RemoteRepo;
use lycoris_github::{
    ApiError, Client, FilteredQueries, FromBody as _, PullListState, PullPage, PullRow, PullSearch,
    PullState, RepoRef, ReviewDecision, RollupState, SearchQuery, StateCounts,
};
use lycoris_store::{
    CacheDb, CachedDetail, CachedPull, CachedRepoId, DataDb, SearchEntry, StoreError,
};

use super::{cached_repo_id, repo_ref};
use crate::github::scope::{FetchContext, GitHubScope, ProbeRequest, ScopeAnswer};

/// How often a shown pull request list is probed again: its state tabs,
/// gated by a free conditional probe.
pub const PULL_LIST_INTERVAL: Duration = Duration::from_secs(120);

/// How often a shown search tab of the list (Mine, Review requested, …) searches again: as
/// the dashboard's searches, since a search has no free probe and
/// GitHub allows 30 a minute.
pub const PULL_SEARCH_INTERVAL: Duration = Duration::from_secs(300);

/// How often the shown dashboard searches again.
pub const DASHBOARD_INTERVAL: Duration = Duration::from_secs(300);

/// How long a search's answer is good enough on show and focus: searches have no free
/// probe, and their rate limit is stricter.
pub const SEARCH_FRESH_FOR: Duration = Duration::from_secs(60);

/// How many cached rows a list shows before its first fetch: one page.
pub const CACHED_PULLS: usize = 50;

/// The `kind` of pull requests in `item_views` and the search index.
const KIND: &str = "pull";

/// The generation of `PullRowFields` the list keys carry, bumped when rows gain a field they
/// show (`/rows2`: the diffstat). A new key has no stored probe ETag, so the first
/// revalidation after an upgrade refetches the list instead of trusting the probe's 304 over
/// rows cached without the field; the cached rows still show meanwhile.
const ROW_FIELDS: &str = "/rows2";

/// The list tabs of the Pull requests screen, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PullTab {
    /// Open pull requests.
    Open,
    /// Open pull requests waiting for the user's review (or one of their teams').
    NeedsMyReview,
    /// The user's own open pull requests.
    Mine,
    /// Closed and merged pull requests.
    Closed,
}

impl PullTab {
    /// Every tab, in order.
    pub const ALL: [PullTab; 4] = [
        PullTab::Open,
        PullTab::NeedsMyReview,
        PullTab::Mine,
        PullTab::Closed,
    ];

    /// The tab's name.
    pub fn label(self) -> &'static str {
        match self {
            PullTab::Open => "Open",
            PullTab::NeedsMyReview => "Needs my review",
            PullTab::Mine => "Mine",
            PullTab::Closed => "Closed",
        }
    }
}

/// The request a tab and filter make: the repository's list, or a search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PullQuery {
    /// The repository's open or closed list, behind the probe.
    List(PullListState),
    /// A search inside the repository: a tab that is one (Needs my review, Mine).
    Search(PullSearch),
    /// The user's filter inside the repository: its first page and, in the same request,
    /// how many pull requests match it open and closed.
    Filtered {
        /// The rows' search, which later pages follow.
        search: PullSearch,
        /// The rows' search as text, with the same filter over open and over closed pull
        /// requests.
        queries: FilteredQueries,
    },
}

impl PullQuery {
    /// The request for `tab` with the user's `filter` text in `repo`.
    pub fn new(repo: &RepoRef, tab: PullTab, filter: &str) -> PullQuery {
        let filter = SearchQuery::parse(filter);
        match tab {
            PullTab::Open if filter.is_empty() => return PullQuery::List(PullListState::Open),
            PullTab::Closed if filter.is_empty() => return PullQuery::List(PullListState::Closed),
            _ => {}
        }
        let base = || {
            let search = PullSearch::new().repo(repo);
            match tab {
                PullTab::Open | PullTab::Closed => search,
                PullTab::NeedsMyReview => search.qualifier("review-requested", "@me"),
                PullTab::Mine => search.qualifier("author", "@me"),
            }
        };
        let text = filter.to_string();
        let search = if names_a_state(&text) {
            base()
        } else if tab == PullTab::Closed {
            base().closed()
        } else {
            base().open()
        }
        .text(&text);
        if filter.is_empty() {
            return PullQuery::Search(search);
        }
        // The counts ask about the same filter whatever state it or its tab names.
        let mut stateless = filter;
        stateless.set_state(None);
        let stateless = stateless.to_string();
        let queries = FilteredQueries {
            rows: search.query(),
            open: base().open().text(&stateless).query(),
            closed: base().closed().text(&stateless).query(),
        };
        PullQuery::Filtered { search, queries }
    }

    /// The search behind the request; `None` for the repository's own list.
    fn search(&self) -> Option<&PullSearch> {
        match self {
            PullQuery::List(_) => None,
            PullQuery::Search(search) | PullQuery::Filtered { search, .. } => Some(search),
        }
    }
}

/// Whether `filter` chooses open, closed or merged pull requests itself (`is:merged`,
/// `state:open`), so the tab's own state is left out.
fn names_a_state(filter: &str) -> bool {
    filter.split_whitespace().any(|word| {
        let word = word.trim_start_matches('-').to_ascii_lowercase();
        matches!(
            word.as_str(),
            "is:open" | "is:closed" | "is:merged" | "is:unmerged" | "state:open" | "state:closed"
        )
    })
}

/// What a pull request list shows: its first page, then the pages read as it scrolls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullList {
    /// The pull requests, in the query's order.
    pub rows: Vec<PullRow>,
    /// How many match in all (`None` while only the cache was read).
    pub total: Option<u64>,
    /// The cursor of the next page; `None` on the last page and for a cached value.
    pub next: Option<String>,
    /// How many pull requests match the filter open and closed; `None` for a list without
    /// a filter (its tabs' own totals say) and for a filter cached before counts were read.
    pub counts: Option<StateCounts>,
    /// The node JSON of each fetched row, parallel to `rows`, for the cache (empty for a
    /// value read from the cache).
    bodies: Arc<[Bytes]>,
}

impl PullList {
    /// A list of `rows` with nothing to cache (a value built by hand, or read from the cache).
    pub fn new(rows: Vec<PullRow>, total: Option<u64>, next: Option<String>) -> PullList {
        PullList {
            rows,
            total,
            next,
            counts: None,
            bodies: Arc::from([]),
        }
    }

    /// The first page GitHub answered.
    pub fn from_page(page: PullPage) -> PullList {
        let (rows, bodies) = page
            .rows
            .into_iter()
            .map(|cached| (cached.row, cached.body))
            .unzip::<_, _, Vec<_>, Vec<_>>();
        PullList {
            rows,
            total: Some(page.total),
            next: page.next,
            counts: None,
            bodies: bodies.into(),
        }
    }

    /// The first page of a filter, with its counts.
    pub fn from_filtered(page: PullPage, counts: StateCounts) -> PullList {
        PullList {
            counts: Some(counts),
            ..PullList::from_page(page)
        }
    }

    /// Adds the next page: rows already shown (a pull request that moved up between the two
    /// reads) are not repeated, and the cursor moves on.
    pub fn append(&mut self, page: PullPage) {
        for cached in page.rows {
            if !self.rows.iter().any(|row| row.id == cached.row.id) {
                self.rows.push(cached.row);
            }
        }
        self.next = page.next;
        self.total = Some(page.total);
        // Later pages are not cached; the bodies no longer line up with the rows.
        self.bodies = Arc::from([]);
    }

    /// Whether the rows came with their bodies, so the cache can store them.
    fn cacheable(&self) -> bool {
        !self.rows.is_empty() && self.bodies.len() == self.rows.len()
            || self.rows.is_empty() && self.total.is_some()
    }
}

/// The first page of one tab and filter of a repository's pull requests
/// ([`ScopeSync`](crate::ScopeSync) scope).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullListScope {
    /// The repository: host, owner and name.
    pub repo: RemoteRepo,
    /// The tab and filter, as a request.
    pub query: PullQuery,
}

impl PullListScope {
    /// The scope of `tab` with `filter` in `repo`.
    pub fn new(repo: RemoteRepo, tab: PullTab, filter: &str) -> PullListScope {
        let query = PullQuery::new(&repo_ref(&repo), tab, filter);
        PullListScope { repo, query }
    }

    /// Reads the page after `cursor` with `client` (the user's own client: scrolling to the
    /// end is the user asking).
    pub fn page(
        &self,
        client: Client,
        cursor: String,
    ) -> BoxFuture<'static, Result<PullPage, ApiError>> {
        let repo = repo_ref(&self.repo);
        let query = self.query.clone();
        async move {
            match query {
                PullQuery::List(state) => client.pull_list(&repo, state, Some(&cursor)).await,
                PullQuery::Search(search) | PullQuery::Filtered { search, .. } => {
                    client.search_pulls(&search, Some(&cursor)).await
                }
            }
        }
        .boxed()
    }
}

impl GitHubScope for PullListScope {
    type Value = PullList;

    fn host(&self) -> &str {
        &self.repo.host
    }

    fn key(&self) -> String {
        let base = format!("repos/{}/{}/pulls", self.repo.owner, self.repo.name);
        match &self.query {
            PullQuery::List(PullListState::Open) => format!("{base}#open{ROW_FIELDS}"),
            PullQuery::List(PullListState::Closed) => format!("{base}#closed{ROW_FIELDS}"),
            PullQuery::Search(search) | PullQuery::Filtered { search, .. } => {
                format!("{base}?q={}", search.query())
            }
        }
    }

    fn read_cache(&self, cache: &CacheDb) -> Result<Option<PullList>, StoreError> {
        match &self.query {
            PullQuery::List(state) => {
                let Some(repo) =
                    cache.repo_id(&self.repo.host, &self.repo.owner, &self.repo.name)?
                else {
                    return Ok(None);
                };
                let pulls = match state {
                    PullListState::Open => cache.pulls(repo, Some("open"))?,
                    PullListState::Closed => cache
                        .pulls(repo, None)?
                        .into_iter()
                        .filter(|pull| pull.state != "open")
                        .collect(),
                };
                let rows = decode_rows(
                    pulls
                        .iter()
                        .take(CACHED_PULLS)
                        .map(|pull| pull.list_json.as_bytes()),
                );
                Ok((!rows.is_empty()).then(|| PullList::new(rows, None, None)))
            }
            PullQuery::Search(_) | PullQuery::Filtered { .. } => read_search(cache, &self.key()),
        }
    }

    fn write_cache(&self, cache: &CacheDb, value: &PullList) -> Result<(), StoreError> {
        if !value.cacheable() {
            return Ok(());
        }
        index_rows(cache, &self.repo.host, value)?;
        match &self.query {
            PullQuery::List(state) => {
                let repo =
                    cached_repo_id(cache, &self.repo.host, &self.repo.owner, &self.repo.name)?;
                let pulls: Vec<CachedPull> = value
                    .rows
                    .iter()
                    .zip(value.bodies.iter())
                    .map(|(row, body)| cached_pull(repo, row, body))
                    .collect();
                cache.upsert_pulls(&pulls)?;
                // Rows this page no longer lists left the tab (closed, merged or reopened):
                // drop them, or the cache would draw them in the wrong tab after a restart,
                // and the probe's 304 would keep them there.
                let states: &[&str] = match state {
                    PullListState::Open => &["open"],
                    PullListState::Closed => &["closed", "merged"],
                };
                let kept: Vec<u32> = value
                    .rows
                    .iter()
                    .map(|row| u32::try_from(row.number).unwrap_or(u32::MAX))
                    .collect();
                let oldest = value.rows.iter().map(|row| row.updated_at).min();
                let since = match (&value.next, oldest) {
                    (None, _) => None,
                    (Some(_), Some(oldest)) => Some(oldest),
                    // More pages but none of them read: nothing to compare against.
                    (Some(_), None) => return Ok(()),
                };
                cache.prune_pulls(repo, states, &kept, since)?;
                Ok(())
            }
            PullQuery::Search(_) | PullQuery::Filtered { .. } => {
                write_search(cache, &self.repo.host, &self.key(), value)
            }
        }
    }

    fn probe(&self) -> Option<ProbeRequest> {
        match self.query {
            PullQuery::List(_) => Some(ProbeRequest::new(
                &["repos", &self.repo.owner, &self.repo.name, "pulls"],
                &[
                    ("state", "all"),
                    ("sort", "updated"),
                    ("direction", "desc"),
                    ("per_page", "1"),
                ],
            )),
            PullQuery::Search(_) | PullQuery::Filtered { .. } => None,
        }
    }

    fn fetch(
        &self,
        client: Client,
        _context: FetchContext,
    ) -> BoxFuture<'static, Result<ScopeAnswer<PullList>, ApiError>> {
        let repo = repo_ref(&self.repo);
        let query = self.query.clone();
        async move {
            let list = match query {
                PullQuery::List(state) => {
                    PullList::from_page(client.pull_list(&repo, state, None).await?)
                }
                PullQuery::Search(search) => {
                    PullList::from_page(client.search_pulls(&search, None).await?)
                }
                PullQuery::Filtered { queries, .. } => {
                    let (page, counts) = client.filtered_pulls(&queries).await?;
                    PullList::from_filtered(page, counts)
                }
            };
            Ok(ScopeAnswer::fresh(list))
        }
        .boxed()
    }

    fn next_poll(&self, _value: Option<&PullList>) -> Option<Duration> {
        Some(match self.query.search() {
            None => PULL_LIST_INTERVAL,
            Some(_) => PULL_SEARCH_INTERVAL,
        })
    }

    fn fresh_for(&self) -> Duration {
        match self.query.search() {
            None => Duration::ZERO,
            Some(_) => SEARCH_FRESH_FOR,
        }
    }
}

/// One search of the pull request dashboard, across every repository the account
/// can see: a fixed section or a saved query ([`ScopeSync`](crate::ScopeSync) scope).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DashboardScope {
    /// The host searched (`github.com`).
    pub host: String,
    /// The search.
    pub search: PullSearch,
}

impl DashboardScope {
    /// The scope of `search` on `host`.
    pub fn new(host: impl Into<String>, search: PullSearch) -> DashboardScope {
        DashboardScope {
            host: host.into(),
            search,
        }
    }

    /// Reads the page after `cursor` with `client`.
    pub fn page(
        &self,
        client: Client,
        cursor: String,
    ) -> BoxFuture<'static, Result<PullPage, ApiError>> {
        let search = self.search.clone();
        async move { client.search_pulls(&search, Some(&cursor)).await }.boxed()
    }
}

impl GitHubScope for DashboardScope {
    type Value = PullList;

    fn host(&self) -> &str {
        &self.host
    }

    fn key(&self) -> String {
        format!("search/pulls?q={}", self.search.query())
    }

    fn read_cache(&self, cache: &CacheDb) -> Result<Option<PullList>, StoreError> {
        read_search(cache, &self.key())
    }

    fn write_cache(&self, cache: &CacheDb, value: &PullList) -> Result<(), StoreError> {
        if !value.cacheable() {
            return Ok(());
        }
        index_rows(cache, &self.host, value)?;
        write_search(cache, &self.host, &self.key(), value)
    }

    fn fetch(
        &self,
        client: Client,
        _context: FetchContext,
    ) -> BoxFuture<'static, Result<ScopeAnswer<PullList>, ApiError>> {
        let search = self.search.clone();
        async move {
            let page = client.search_pulls(&search, None).await?;
            Ok(ScopeAnswer::fresh(PullList::from_page(page)))
        }
        .boxed()
    }

    fn next_poll(&self, _value: Option<&PullList>) -> Option<Duration> {
        Some(DASHBOARD_INTERVAL)
    }

    fn fresh_for(&self) -> Duration {
        SEARCH_FRESH_FOR
    }
}

/// Where one of the user's own open pull requests stands, for the dashboard's groupings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MyPullGroup {
    /// Not a draft, approved (or needing no review), and no check failing or running.
    ReadyToMerge,
    /// A reviewer asked for changes.
    ChangesRequested,
    /// At least one check failed.
    ChecksFailing,
    /// Anything else: a draft, waiting for review or for its checks.
    Waiting,
}

impl MyPullGroup {
    /// Every group, in the order the dashboard shows them.
    pub const ALL: [MyPullGroup; 4] = [
        MyPullGroup::ReadyToMerge,
        MyPullGroup::ChangesRequested,
        MyPullGroup::ChecksFailing,
        MyPullGroup::Waiting,
    ];

    /// The group's heading.
    pub fn label(self) -> &'static str {
        match self {
            MyPullGroup::ReadyToMerge => "Ready to merge",
            MyPullGroup::ChangesRequested => "Changes requested",
            MyPullGroup::ChecksFailing => "Checks failing",
            MyPullGroup::Waiting => "Waiting",
        }
    }

    /// The group of `row`. Failing checks come first (they block merging whatever the
    /// reviews say), then requested changes.
    pub fn of(row: &PullRow) -> MyPullGroup {
        let checks = row.checks.map(|checks| checks.state);
        if checks == Some(RollupState::Failure) {
            return MyPullGroup::ChecksFailing;
        }
        match row.review_decision {
            Some(ReviewDecision::ChangesRequested) => MyPullGroup::ChangesRequested,
            Some(ReviewDecision::Approved) | None
                if !row.draft && checks != Some(RollupState::Pending) =>
            {
                MyPullGroup::ReadyToMerge
            }
            _ => MyPullGroup::Waiting,
        }
    }
}

/// Whether `row` has the unread dot: GitHub updated it after the user last opened it in
/// Lycoris at `viewed_at` (from [`pull_views`]; `None` when never opened here).
pub fn is_unread(row: &PullRow, viewed_at: Option<DateTime<Utc>>) -> bool {
    viewed_at.is_some_and(|viewed| row.updated_at > viewed)
}

/// When each pull request of `repo` was last opened in Lycoris, by number. Blocking.
pub fn pull_views(
    db: &DataDb,
    repo: &RemoteRepo,
) -> Result<HashMap<u64, DateTime<Utc>>, StoreError> {
    db.views(&repo.host, &repo.owner, &repo.name, KIND)
}

/// Records that the user opened pull request `number` of `repo` at `at`, which clears its
/// unread dot until GitHub updates it again. Blocking; the detail calls it when it opens.
pub fn mark_pull_viewed(
    db: &DataDb,
    repo: &RemoteRepo,
    number: u64,
    at: DateTime<Utc>,
) -> Result<(), StoreError> {
    db.mark_viewed(&repo.host, &repo.owner, &repo.name, KIND, number, at)
}

/// The rows of cached node bodies; a body this build cannot read is left out rather than
/// failing the whole list (the next fetch replaces it).
fn decode_rows<'a>(bodies: impl Iterator<Item = &'a [u8]>) -> Vec<PullRow> {
    bodies
        .filter_map(|body| PullRow::from_body(body).ok())
        .collect()
}

/// The cached body of a search's first page: its total and row bodies.
#[derive(serde::Serialize, serde::Deserialize)]
struct CachedSearch {
    total: u64,
    rows: Vec<String>,
    /// The filter's open and closed counts; absent for a tab's search and in bodies cached
    /// before counts were read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    counts: Option<StateCounts>,
}

fn read_search(cache: &CacheDb, key: &str) -> Result<Option<PullList>, StoreError> {
    let Some(detail) = cache.detail(key)? else {
        return Ok(None);
    };
    let Ok(search) = serde_json::from_slice::<CachedSearch>(&detail.body) else {
        tracing::warn!("ignoring a cached pull request search this build cannot read");
        return Ok(None);
    };
    let rows = decode_rows(search.rows.iter().map(String::as_bytes));
    Ok(Some(PullList {
        counts: search.counts,
        ..PullList::new(rows, Some(search.total), None)
    }))
}

fn write_search(
    cache: &CacheDb,
    host: &str,
    key: &str,
    value: &PullList,
) -> Result<(), StoreError> {
    let search = CachedSearch {
        counts: value.counts,
        total: value.total.unwrap_or_default(),
        rows: value
            .bodies
            .iter()
            .map(|body| String::from_utf8_lossy(body).into_owned())
            .collect(),
    };
    let Ok(body) = serde_json::to_vec(&search) else {
        return Ok(());
    };
    let now = Utc::now();
    cache.put_detail(&CachedDetail {
        scope: key.to_owned(),
        host: host.to_owned(),
        closed: false,
        updated_at: value
            .rows
            .iter()
            .map(|row| row.updated_at)
            .max()
            .unwrap_or(now),
        synced_at: now,
        body,
    })
}

/// Adds fetched rows to the offline search index in one transaction (titles only: list rows
/// carry no body).
fn index_rows(cache: &CacheDb, host: &str, value: &PullList) -> Result<(), StoreError> {
    let entries: Vec<SearchEntry> = value
        .rows
        .iter()
        .map(|row| SearchEntry {
            host: host.to_owned(),
            kind: KIND.to_owned(),
            repo: row.repo.to_string(),
            number: u32::try_from(row.number).unwrap_or(u32::MAX),
            title: row.title.clone(),
            body: String::new(),
        })
        .collect();
    cache.index_search_batch(&entries)
}

/// The `pulls` table row of a fetched list row.
fn cached_pull(repo: CachedRepoId, row: &PullRow, body: &Bytes) -> CachedPull {
    CachedPull {
        repo,
        number: u32::try_from(row.number).unwrap_or(u32::MAX),
        node_id: Some(row.id.clone()),
        state: match row.state {
            PullState::Open => "open",
            PullState::Closed => "closed",
            PullState::Merged => "merged",
        }
        .to_owned(),
        is_draft: row.draft,
        title: row.title.clone(),
        author: row.author.as_ref().map(|author| author.login.clone()),
        head_ref: Some(row.head.clone()),
        head_oid: None,
        updated_at: row.updated_at,
        review_decision: row.review_decision.and_then(|decision| {
            Some(
                match decision {
                    ReviewDecision::Approved => "APPROVED",
                    ReviewDecision::ChangesRequested => "CHANGES_REQUESTED",
                    ReviewDecision::ReviewRequired => "REVIEW_REQUIRED",
                    _ => return None,
                }
                .to_owned(),
            )
        }),
        checks_state: row.checks.map(|checks| {
            match checks.state {
                RollupState::Pending => "PENDING",
                RollupState::Success => "SUCCESS",
                RollupState::Failure => "FAILURE",
            }
            .to_owned()
        }),
        list_json: String::from_utf8_lossy(body).into_owned(),
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone as _;
    use lycoris_github::{CheckCounts, ChecksSummary};

    use super::*;

    /// Rows cached before the line counts were asked for have no counts, and their stored
    /// probe answers "unchanged" forever: the list keys carry the row fields' generation, so
    /// the first look after an upgrade fetches the rows again (the cached ones show meanwhile).
    #[test]
    fn the_list_keys_name_the_row_fields_so_an_upgrade_refetches() {
        let repo = RemoteRepo {
            host: "github.com".to_owned(),
            owner: "ada".to_owned(),
            name: "widgets".to_owned(),
        };
        let open = PullListScope::new(repo.clone(), PullTab::Open, "").key();
        let closed = PullListScope::new(repo, PullTab::Closed, "").key();
        assert_eq!(open, "repos/ada/widgets/pulls#open/rows2");
        assert_eq!(closed, "repos/ada/widgets/pulls#closed/rows2");
        assert_ne!(
            open, "repos/ada/widgets/pulls#open",
            "not the key of the older rows"
        );
    }

    fn hello() -> RepoRef {
        RepoRef::new("octo-org", "hello")
    }

    fn query(tab: PullTab, filter: &str) -> String {
        match PullQuery::new(&hello(), tab, filter) {
            PullQuery::List(PullListState::Open) => "list:open".to_owned(),
            PullQuery::List(PullListState::Closed) => "list:closed".to_owned(),
            PullQuery::Search(search) => search.query(),
            PullQuery::Filtered { search, queries } => {
                assert_eq!(
                    queries.rows,
                    search.query(),
                    "the rows ask the search itself"
                );
                search.query()
            }
        }
    }

    /// The open and closed count searches of a filtered request.
    fn counts(tab: PullTab, filter: &str) -> (String, String) {
        match PullQuery::new(&hello(), tab, filter) {
            PullQuery::Filtered { queries, .. } => (queries.open, queries.closed),
            other => panic!("{filter:?} is no filter: {other:?}"),
        }
    }

    #[test]
    fn a_filter_asks_its_counts_over_both_states_whatever_state_it_names() {
        assert_eq!(
            counts(PullTab::Closed, "label:bug"),
            (
                "is:pr repo:octo-org/hello is:open label:bug archived:false sort:updated-desc"
                    .to_owned(),
                "is:pr repo:octo-org/hello is:closed label:bug archived:false sort:updated-desc"
                    .to_owned()
            )
        );
        let (open, closed) = counts(PullTab::Mine, "is:merged  sort:created-asc  fetch");
        assert_eq!(
            open,
            "is:pr repo:octo-org/hello author:@me is:open sort:created-asc fetch archived:false"
        );
        assert_eq!(
            closed,
            "is:pr repo:octo-org/hello author:@me is:closed sort:created-asc fetch archived:false"
        );
        assert!(
            matches!(
                PullQuery::new(&hello(), PullTab::Mine, " "),
                PullQuery::Search(_)
            ),
            "a tab's own search has no filter to count"
        );
    }

    #[test]
    fn two_spellings_of_a_filter_are_one_request_and_one_cache_entry() {
        let repo = RemoteRepo {
            host: "github.com".to_owned(),
            owner: "octo-org".to_owned(),
            name: "hello".to_owned(),
        };
        let tidy = PullListScope::new(repo.clone(), PullTab::Open, "label:bug author:ada");
        let loose = PullListScope::new(repo, PullTab::Open, "  label:bug \t author:ada ");
        assert_eq!(tidy, loose);
        assert_eq!(tidy.key(), loose.key());
    }

    #[test]
    fn plain_open_and_closed_tabs_read_the_list_and_the_rest_search() {
        assert_eq!(query(PullTab::Open, ""), "list:open");
        assert_eq!(query(PullTab::Closed, "  "), "list:closed");
        assert_eq!(
            query(PullTab::NeedsMyReview, ""),
            "is:pr repo:octo-org/hello review-requested:@me is:open archived:false sort:updated-desc"
        );
        assert_eq!(
            query(PullTab::Mine, "fetch"),
            "is:pr repo:octo-org/hello author:@me is:open fetch archived:false sort:updated-desc"
        );
        assert_eq!(
            query(PullTab::Closed, "label:bug"),
            "is:pr repo:octo-org/hello is:closed label:bug archived:false sort:updated-desc"
        );
    }

    #[test]
    fn a_filter_naming_a_state_replaces_the_tabs_state() {
        assert_eq!(
            query(PullTab::Open, "is:merged"),
            "is:pr repo:octo-org/hello is:merged archived:false sort:updated-desc"
        );
        assert_eq!(
            query(PullTab::Mine, "-IS:OPEN"),
            "is:pr repo:octo-org/hello author:@me -IS:OPEN archived:false sort:updated-desc"
        );
        assert!(
            query(PullTab::Open, "is:draft").contains("is:open"),
            "draft is no state"
        );
    }

    fn row(number: u64, updated: i64) -> PullRow {
        PullRow {
            id: format!("PR_{number}"),
            repo: hello(),
            number,
            title: "Back off fetches".to_owned(),
            state: PullState::Open,
            draft: false,
            url: String::new(),
            author: None,
            base: "main".to_owned(),
            head: "topic".to_owned(),
            head_sha: "0".repeat(40),
            head_repo: Some(RepoRef::new("octo-org", "hello")),
            maintainer_can_modify: false,
            created_at: Utc.timestamp_opt(0, 0).unwrap(),
            updated_at: Utc.timestamp_opt(updated, 0).unwrap(),
            review_decision: None,
            comments: 0,
            labels: Vec::new(),
            label_count: 0,
            reviewers: Vec::new(),
            checks: None,
            diffstat: None,
            stack: None,
        }
    }

    fn checks(state: RollupState) -> ChecksSummary {
        ChecksSummary {
            state,
            counts: CheckCounts::default(),
        }
    }

    #[test]
    fn my_pull_requests_group_by_what_blocks_them() {
        let group = |edit: fn(&mut PullRow)| {
            let mut row = row(1, 0);
            edit(&mut row);
            MyPullGroup::of(&row)
        };
        assert_eq!(group(|_| {}), MyPullGroup::ReadyToMerge, "no review needed");
        assert_eq!(
            group(|row| {
                row.review_decision = Some(ReviewDecision::Approved);
                row.checks = Some(checks(RollupState::Success));
            }),
            MyPullGroup::ReadyToMerge
        );
        assert_eq!(
            group(|row| row.review_decision = Some(ReviewDecision::ChangesRequested)),
            MyPullGroup::ChangesRequested
        );
        assert_eq!(
            group(|row| {
                row.review_decision = Some(ReviewDecision::ChangesRequested);
                row.checks = Some(checks(RollupState::Failure));
            }),
            MyPullGroup::ChecksFailing,
            "failing checks win"
        );
        assert_eq!(
            group(|row| row.review_decision = Some(ReviewDecision::ReviewRequired)),
            MyPullGroup::Waiting
        );
        assert_eq!(group(|row| row.draft = true), MyPullGroup::Waiting);
        assert_eq!(
            group(|row| row.checks = Some(checks(RollupState::Pending))),
            MyPullGroup::Waiting
        );
    }

    #[test]
    fn a_row_is_unread_only_when_updated_after_it_was_last_opened() {
        let viewed = Utc.timestamp_opt(100, 0).single();
        assert!(is_unread(&row(1, 101), viewed));
        assert!(!is_unread(&row(1, 100), viewed));
        assert!(!is_unread(&row(1, 50), viewed));
        assert!(!is_unread(&row(2, 500), None), "never opened here");
    }

    #[test]
    fn later_pages_append_without_repeating_rows() {
        let mut list = PullList::new(vec![row(3, 30), row(2, 20)], Some(3), Some("c1".into()));
        let page = |rows: Vec<PullRow>| PullPage {
            rows: rows
                .into_iter()
                .map(|row| lycoris_github::CachedRow {
                    row,
                    body: Bytes::new(),
                })
                .collect(),
            total: 4,
            next: None,
        };
        list.append(page(vec![row(2, 20), row(1, 10)]));
        let numbers: Vec<u64> = list.rows.iter().map(|row| row.number).collect();
        assert_eq!(numbers, [3, 2, 1]);
        assert_eq!((list.total, list.next.as_deref()), (Some(4), None));
        assert!(!list.cacheable(), "only first pages are cached");
    }
}
