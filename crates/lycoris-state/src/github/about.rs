//! [`AboutScope`] and [`ContributorsScope`]: what the Code screen's About column shows of a
//! repository on GitHub.
//!
//! - **About** is one GraphQL request ([`Client::repo_about`]), cached as one `details`
//!   body.
//! - **Contributors** is one REST `GET` ([`Client::contributors`]) that sends the stored
//!   ETag, so asking again for an unchanged list is a 304, free of rate limit.
//!
//! Both are **never polled** ([`GitHubScope::next_poll`] is `None`) and stay good for
//! [`ABOUT_FRESH_FOR`]: a run asks GitHub once per repository, the first time its overview
//! is shown, and again only when the user refreshes (F5). The column fills from the cache
//! at once on the next run.

use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use futures::FutureExt as _;
use futures::future::BoxFuture;
use lycoris_github::{
    ApiError, Client, Contributor, Contributors, Fetched, FromBody as _, RepoAbout, RepoRef,
};
use lycoris_store::{CacheDb, CachedDetail, StoreError};

use crate::github::scope::{FetchContext, GitHubScope, ScopeAnswer};

/// How long a repository's About facts and contributors stay good enough on show and
/// focus: they change rarely, and F5 asks again.
pub const ABOUT_FRESH_FOR: Duration = Duration::from_hours(24);

/// The About facts of one repository ([`ScopeSync`](crate::ScopeSync) scope).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AboutScope {
    /// The host (`github.com`).
    pub host: String,
    /// The repository.
    pub repo: RepoRef,
}

impl AboutScope {
    /// The scope of `repo` on `host`.
    pub fn new(host: impl Into<String>, repo: RepoRef) -> AboutScope {
        AboutScope {
            host: host.into(),
            repo,
        }
    }
}

/// A repository's About facts as the scope holds them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct About {
    /// The facts.
    pub about: RepoAbout,
    /// The answer's `data` JSON for the cache (empty for a value read from the cache).
    body: Arc<[u8]>,
}

impl About {
    /// Facts built by hand, with nothing to cache.
    pub fn new(about: RepoAbout) -> About {
        About {
            about,
            body: Arc::from([]),
        }
    }
}

impl GitHubScope for AboutScope {
    type Value = About;

    fn host(&self) -> &str {
        &self.host
    }

    fn key(&self) -> String {
        format!("repos/{}/{}/about", self.repo.owner, self.repo.name)
    }

    fn read_cache(&self, cache: &CacheDb) -> Result<Option<About>, StoreError> {
        let Some(detail) = cache.detail(&self.key())? else {
            return Ok(None);
        };
        // A body this build cannot read is ignored; the next fetch replaces it.
        Ok(RepoAbout::from_body(&detail.body).ok().map(About::new))
    }

    fn write_cache(&self, cache: &CacheDb, value: &About) -> Result<(), StoreError> {
        put(cache, &self.key(), &self.host, &value.body)
    }

    fn fetch(
        &self,
        client: Client,
        _context: FetchContext,
    ) -> BoxFuture<'static, Result<ScopeAnswer<About>, ApiError>> {
        let repo = self.repo.clone();
        async move {
            let (about, body) = client.repo_about(&repo).await?;
            Ok(ScopeAnswer::fresh(About {
                about,
                body: body.into(),
            }))
        }
        .boxed()
    }

    fn next_poll(&self, _value: Option<&About>) -> Option<Duration> {
        None
    }

    fn fresh_for(&self) -> Duration {
        ABOUT_FRESH_FOR
    }
}

/// The top contributors of one repository ([`ScopeSync`](crate::ScopeSync) scope).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ContributorsScope {
    /// The host (`github.com`).
    pub host: String,
    /// The repository.
    pub repo: RepoRef,
}

impl ContributorsScope {
    /// The scope of `repo` on `host`.
    pub fn new(host: impl Into<String>, repo: RepoRef) -> ContributorsScope {
        ContributorsScope {
            host: host.into(),
            repo,
        }
    }
}

/// A repository's top contributors as the scope holds them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopContributors {
    /// The contributors, the most commits first.
    pub contributors: Vec<Contributor>,
    /// The answer's JSON for the cache (empty for a value read from the cache).
    body: Arc<[u8]>,
}

impl TopContributors {
    /// Contributors built by hand, with nothing to cache.
    pub fn new(contributors: Vec<Contributor>) -> TopContributors {
        TopContributors {
            contributors,
            body: Arc::from([]),
        }
    }
}

impl GitHubScope for ContributorsScope {
    type Value = TopContributors;

    fn host(&self) -> &str {
        &self.host
    }

    fn key(&self) -> String {
        format!("repos/{}/{}/contributors", self.repo.owner, self.repo.name)
    }

    fn read_cache(&self, cache: &CacheDb) -> Result<Option<TopContributors>, StoreError> {
        let Some(detail) = cache.detail(&self.key())? else {
            return Ok(None);
        };
        Ok(Contributors::from_body(&detail.body)
            .ok()
            .map(|contributors| TopContributors::new(contributors.0)))
    }

    fn write_cache(&self, cache: &CacheDb, value: &TopContributors) -> Result<(), StoreError> {
        put(cache, &self.key(), &self.host, &value.body)
    }

    fn fetch(
        &self,
        client: Client,
        context: FetchContext,
    ) -> BoxFuture<'static, Result<ScopeAnswer<TopContributors>, ApiError>> {
        let repo = self.repo.clone();
        async move {
            match client.contributors(&repo, context.etag.as_deref()).await? {
                Fetched::NotModified => Ok(ScopeAnswer::NotModified),
                Fetched::Fresh { value, etag, body } => Ok(ScopeAnswer::Fresh {
                    value: TopContributors {
                        contributors: value.0,
                        body: body.to_vec().into(),
                    },
                    etag,
                    last_modified: None,
                    cursor: None,
                }),
            }
        }
        .boxed()
    }

    fn next_poll(&self, _value: Option<&TopContributors>) -> Option<Duration> {
        None
    }

    fn fresh_for(&self) -> Duration {
        ABOUT_FRESH_FOR
    }
}

/// Stores `body` as the `details` row of `key`. A value without a body (read from the
/// cache, or built by hand) has nothing to store.
fn put(cache: &CacheDb, key: &str, host: &str, body: &[u8]) -> Result<(), StoreError> {
    if body.is_empty() {
        return Ok(());
    }
    let now = Utc::now();
    cache.put_detail(&CachedDetail {
        scope: key.to_owned(),
        host: host.to_owned(),
        closed: false,
        updated_at: now,
        synced_at: now,
        body: body.to_vec(),
    })
}
