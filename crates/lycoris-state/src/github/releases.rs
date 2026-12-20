//! [`ReleasesScope`]: the newest releases of a repository, for the Releases screen.
//!
//! The list is one GraphQL request ([`Client::releases`], the first page), cached as one
//! `details` body so the screen draws from disk in its first frame on the next run.
//!
//! GraphQL has no ETags, so a REST probe gates the refresh ([`GitHubScope::probe`]): a
//! conditional `GET` of the newest release. While nothing was published it answers 304,
//! which is free of rate limit and changes nothing on screen. The scope revalidates when
//! the screen is shown, when the window regains focus, and every [`RELEASES_INTERVAL`]
//! while shown; hidden, it asks nothing.
//!
//! Older pages are not part of the scope: the screen reads them on request ("Show older
//! releases") and keeps them for as long as it lives.

use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use futures::FutureExt as _;
use futures::future::BoxFuture;
use lycoris_github::{ApiError, Client, FromBody as _, ReleasesPage, RepoRef};
use lycoris_store::{CacheDb, CachedDetail, StoreError};

use crate::github::scope::{FetchContext, GitHubScope, ProbeRequest, ScopeAnswer};

/// How often the list revalidates while the Releases screen is shown.
pub const RELEASES_INTERVAL: Duration = Duration::from_mins(10);

/// The newest releases of one repository ([`ScopeSync`](crate::ScopeSync) scope).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ReleasesScope {
    /// The host (`github.com`).
    pub host: String,
    /// The repository.
    pub repo: RepoRef,
}

impl ReleasesScope {
    /// The scope of `repo` on `host`.
    pub fn new(host: impl Into<String>, repo: RepoRef) -> ReleasesScope {
        ReleasesScope {
            host: host.into(),
            repo,
        }
    }
}

/// A repository's newest releases as the scope holds them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Releases {
    /// The first page, newest first, with the total and the cursor of the next page.
    pub page: ReleasesPage,
    /// The answer's `data` JSON for the cache (empty for a value read from the cache).
    body: Arc<[u8]>,
}

impl Releases {
    /// Releases built by hand, with nothing to cache.
    pub fn new(page: ReleasesPage) -> Releases {
        Releases {
            page,
            body: Arc::from([]),
        }
    }
}

impl GitHubScope for ReleasesScope {
    type Value = Releases;

    fn host(&self) -> &str {
        &self.host
    }

    fn key(&self) -> String {
        format!("repos/{}/{}/releases", self.repo.owner, self.repo.name)
    }

    fn read_cache(&self, cache: &CacheDb) -> Result<Option<Releases>, StoreError> {
        let Some(detail) = cache.detail(&self.key())? else {
            return Ok(None);
        };
        // A body this build cannot read is ignored; the next fetch replaces it.
        Ok(ReleasesPage::from_body(&detail.body)
            .ok()
            .map(Releases::new))
    }

    fn write_cache(&self, cache: &CacheDb, value: &Releases) -> Result<(), StoreError> {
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

    /// The newest release: its ETag changes when a release is published, edited or removed
    /// at the top of the list.
    fn probe(&self) -> Option<ProbeRequest> {
        Some(ProbeRequest::new(
            &["repos", &self.repo.owner, &self.repo.name, "releases"],
            &[("per_page", "1")],
        ))
    }

    fn fetch(
        &self,
        client: Client,
        _context: FetchContext,
    ) -> BoxFuture<'static, Result<ScopeAnswer<Releases>, ApiError>> {
        let repo = self.repo.clone();
        async move {
            let (page, body) = client.releases(&repo, None).await?;
            Ok(ScopeAnswer::fresh(Releases {
                page,
                body: body.into(),
            }))
        }
        .boxed()
    }

    fn next_poll(&self, _value: Option<&Releases>) -> Option<Duration> {
        Some(RELEASES_INTERVAL)
    }
}
