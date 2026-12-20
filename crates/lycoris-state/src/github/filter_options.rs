//! [`FilterOptionsScope`]: what a repository's list filters offer to choose from (labels,
//! open milestones, assignable people), for the filter menus of the pull request and issue
//! lists.
//!
//! One GraphQL request per repository ([`Client::repo_filter_options`]), cached as one
//! `details` body so the menus fill from disk at once on the next run. The scope is **never
//! polled** ([`GitHubScope::next_poll`] is `None`) and an answer stays good for
//! [`FILTER_OPTIONS_FRESH_FOR`], so showing it again, or the window regaining focus, asks
//! nothing: GitHub is asked the first time a run shows the scope (a filter menu opens, the
//! filter field takes focus) and when the user refreshes (F5).

use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use futures::FutureExt as _;
use futures::future::BoxFuture;
use lycoris_github::{ApiError, Client, FromBody as _, RepoFilterOptions, RepoRef};
use lycoris_store::{CacheDb, CachedDetail, StoreError};

use crate::github::scope::{FetchContext, GitHubScope, ScopeAnswer};

/// How long a repository's filter choices stay good enough on show and focus: labels,
/// milestones and collaborators change rarely, and F5 asks again.
pub const FILTER_OPTIONS_FRESH_FOR: Duration = Duration::from_hours(24);

/// The filter choices of one repository ([`ScopeSync`](crate::ScopeSync) scope).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FilterOptionsScope {
    /// The host (`github.com`).
    pub host: String,
    /// The repository.
    pub repo: RepoRef,
}

impl FilterOptionsScope {
    /// The scope of `repo` on `host`.
    pub fn new(host: impl Into<String>, repo: RepoRef) -> FilterOptionsScope {
        FilterOptionsScope {
            host: host.into(),
            repo,
        }
    }
}

/// A repository's filter choices as the scope holds them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilterOptions {
    /// The choices.
    pub options: RepoFilterOptions,
    /// The answer's `data` JSON for the cache (empty for a value read from the cache).
    body: Arc<[u8]>,
}

impl FilterOptions {
    /// Choices built by hand, with nothing to cache.
    pub fn new(options: RepoFilterOptions) -> FilterOptions {
        FilterOptions {
            options,
            body: Arc::from([]),
        }
    }
}

impl GitHubScope for FilterOptionsScope {
    type Value = FilterOptions;

    fn host(&self) -> &str {
        &self.host
    }

    fn key(&self) -> String {
        format!(
            "repos/{}/{}/filter-options",
            self.repo.owner, self.repo.name
        )
    }

    fn read_cache(&self, cache: &CacheDb) -> Result<Option<FilterOptions>, StoreError> {
        let Some(detail) = cache.detail(&self.key())? else {
            return Ok(None);
        };
        // A body this build cannot read is ignored; the next fetch replaces it.
        Ok(RepoFilterOptions::from_body(&detail.body)
            .ok()
            .map(FilterOptions::new))
    }

    fn write_cache(&self, cache: &CacheDb, value: &FilterOptions) -> Result<(), StoreError> {
        if value.body.is_empty() {
            return Ok(());
        }
        let now = Utc::now();
        cache.put_detail(&CachedDetail {
            scope: self.key(),
            host: self.host.clone(),
            closed: false,
            updated_at: now,
            synced_at: now,
            body: value.body.to_vec(),
        })
    }

    fn fetch(
        &self,
        client: Client,
        _context: FetchContext,
    ) -> BoxFuture<'static, Result<ScopeAnswer<FilterOptions>, ApiError>> {
        let repo = self.repo.clone();
        async move {
            let (options, body) = client.repo_filter_options(&repo).await?;
            Ok(ScopeAnswer::fresh(FilterOptions {
                options,
                body: body.into(),
            }))
        }
        .boxed()
    }

    fn next_poll(&self, _value: Option<&FilterOptions>) -> Option<Duration> {
        None
    }

    fn fresh_for(&self) -> Duration {
        FILTER_OPTIONS_FRESH_FOR
    }
}
