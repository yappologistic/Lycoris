//! A pull request's Files tab as GitHub scopes: the files it changes
//! ([`PullFilesScope`], REST, with their patches) and the viewer's viewed marks
//! ([`PullViewedScope`], GraphQL), with [`set_viewed`] ticking a file at once and sending
//! `markFileAsViewed` or `unmarkFileAsViewed` through [`GitHubWrites`](crate::GitHubWrites).
//!
//! # Revalidation
//!
//! Both are gated by the conditional REST probe of the pull request itself (`GET
//! /repos/{owner}/{repo}/pulls/{number}`), whose ETag changes with its head and base: an
//! unchanged pull request costs a free 304 per scope and draws nothing. They revalidate when
//! the Files tab shows, on focus and on refresh; an answer younger than [`DETAIL_POLL`] is
//! good enough on show and focus, and neither polls. The two reads are independent and go out
//! together when the tab shows. The files listing also sends its own ETag (kept while it fits
//! one page). A mark changed on github.com shows after the pull request next changes, or on
//! refresh; a mark changed here refetches the marks once GitHub confirms it.
//!
//! # Cache
//!
//! Both are cached in the `details` table (files under [`PullFilesScope::detail_key`] as
//! REST's raw pages, marks under [`PullViewedScope::detail_key`]), so the tab's file list and
//! ticks are in its first frame. Rows are written as closed items, so they age out
//! [`DETAIL_MAX_AGE`](lycoris_store::DETAIL_MAX_AGE) after the tab was last refreshed. A body
//! this build cannot read is ignored.

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use chrono::Utc;
use futures::future::BoxFuture;
use gpui::{Context, Task};
use lycoris_git::RemoteRepo;
use lycoris_github::{
    ApiError, Client, Fetched, FromBody, PullFiles, RepoRef, ViewedFiles, ViewedState, WriteRequest,
};
use lycoris_store::{AccountKey, CacheDb, CachedDetail, StoreError};

use crate::github::pull_detail::DETAIL_POLL;
use crate::github::scope::{FetchContext, GitHubScope, ProbeRequest, ScopeAnswer, ScopeSync};
use crate::github::writes::{NewWrite, WriteError};

/// A pull request's files with the raw answer they were decoded from (kept for the cache).
/// Cheap to clone: both are shared.
#[derive(Debug, Clone, Default)]
pub struct PullFilesValue {
    /// The files, in GitHub's order.
    pub files: Arc<PullFiles>,
    body: Bytes,
}

impl PullFilesValue {
    /// A value holding `files` and no cache body (tests, measurements).
    pub fn new(files: PullFiles) -> PullFilesValue {
        PullFilesValue {
            files: Arc::new(files),
            body: Bytes::new(),
        }
    }
}

/// The files pull request `number` in `repo` changes.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PullFilesScope {
    /// The repository: host, owner and name.
    pub repo: RemoteRepo,
    /// The pull request's number.
    pub number: u64,
}

/// The viewer's viewed marks on the files of pull request `number` in `repo`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PullViewedScope {
    /// The repository: host, owner and name.
    pub repo: RemoteRepo,
    /// The pull request's number.
    pub number: u64,
}

/// The probe both scopes share: the pull request's REST object.
fn pull_probe(repo: &RemoteRepo, number: u64) -> ProbeRequest {
    let number = number.to_string();
    ProbeRequest::new(&["repos", &repo.owner, &repo.name, "pulls", &number], &[])
}

/// Stores `body` under `scope` as a closed item synced now (see the module docs).
fn put(cache: &CacheDb, scope: String, host: &str, body: Vec<u8>) -> Result<(), StoreError> {
    let now = Utc::now();
    cache.put_detail(&CachedDetail {
        scope,
        host: host.to_owned(),
        closed: true,
        updated_at: now,
        synced_at: now,
        body,
    })
}

impl PullFilesScope {
    /// The key of the cached files in the `details` table.
    pub fn detail_key(&self) -> String {
        format!(
            "pull-files:{}/{}/{}#{}",
            self.repo.host, self.repo.owner, self.repo.name, self.number
        )
    }

    /// The repository as the client names it.
    pub fn repo_ref(&self) -> RepoRef {
        RepoRef::new(&self.repo.owner, &self.repo.name)
    }
}

impl GitHubScope for PullFilesScope {
    type Value = PullFilesValue;

    fn host(&self) -> &str {
        &self.repo.host
    }

    fn key(&self) -> String {
        format!(
            "repos/{}/{}/pulls/{}#files",
            self.repo.owner, self.repo.name, self.number
        )
    }

    fn read_cache(&self, cache: &CacheDb) -> Result<Option<PullFilesValue>, StoreError> {
        let Some(row) = cache.detail(&self.detail_key())? else {
            return Ok(None);
        };
        match PullFiles::from_body(&row.body) {
            Ok(files) => Ok(Some(PullFilesValue {
                files: Arc::new(files),
                body: row.body.into(),
            })),
            Err(error) => {
                tracing::warn!(%error, "ignoring cached pull request files this build cannot read");
                Ok(None)
            }
        }
    }

    fn write_cache(&self, cache: &CacheDb, value: &PullFilesValue) -> Result<(), StoreError> {
        put(
            cache,
            self.detail_key(),
            &self.repo.host,
            value.body.to_vec(),
        )
    }

    fn probe(&self) -> Option<ProbeRequest> {
        Some(pull_probe(&self.repo, self.number))
    }

    fn fetch(
        &self,
        client: Client,
        context: FetchContext,
    ) -> BoxFuture<'static, Result<ScopeAnswer<PullFilesValue>, ApiError>> {
        let repo = self.repo_ref();
        let number = self.number;
        Box::pin(async move {
            match client
                .pull_files(&repo, number, context.etag.as_deref())
                .await?
            {
                Fetched::Fresh { value, etag, body } => Ok(ScopeAnswer::Fresh {
                    value: PullFilesValue {
                        files: Arc::new(value),
                        body,
                    },
                    etag,
                    last_modified: None,
                    cursor: None,
                }),
                Fetched::NotModified => Ok(ScopeAnswer::NotModified),
            }
        })
    }

    fn next_poll(&self, _value: Option<&PullFilesValue>) -> Option<Duration> {
        None
    }

    fn fresh_for(&self) -> Duration {
        DETAIL_POLL
    }
}

impl PullViewedScope {
    /// The key of the cached marks in the `details` table.
    pub fn detail_key(&self) -> String {
        format!(
            "pull-viewed:{}/{}/{}#{}",
            self.repo.host, self.repo.owner, self.repo.name, self.number
        )
    }
}

impl GitHubScope for PullViewedScope {
    type Value = ViewedFiles;

    fn host(&self) -> &str {
        &self.repo.host
    }

    fn key(&self) -> String {
        format!(
            "repos/{}/{}/pulls/{}#viewed",
            self.repo.owner, self.repo.name, self.number
        )
    }

    fn read_cache(&self, cache: &CacheDb) -> Result<Option<ViewedFiles>, StoreError> {
        let Some(row) = cache.detail(&self.detail_key())? else {
            return Ok(None);
        };
        match ViewedFiles::from_body(&row.body) {
            Ok(viewed) => Ok(Some(viewed)),
            Err(error) => {
                tracing::warn!(%error, "ignoring cached viewed marks this build cannot read");
                Ok(None)
            }
        }
    }

    fn write_cache(&self, cache: &CacheDb, value: &ViewedFiles) -> Result<(), StoreError> {
        match serde_json::to_vec(value) {
            Ok(body) => put(cache, self.detail_key(), &self.repo.host, body),
            // A map of paths to marks always serializes; were it not to, the marks are simply
            // not cached and the next show reads them again.
            Err(error) => {
                tracing::warn!(%error, "not caching viewed marks");
                Ok(())
            }
        }
    }

    fn probe(&self) -> Option<ProbeRequest> {
        Some(pull_probe(&self.repo, self.number))
    }

    fn fetch(
        &self,
        client: Client,
        _context: FetchContext,
    ) -> BoxFuture<'static, Result<ScopeAnswer<ViewedFiles>, ApiError>> {
        let repo = RepoRef::new(&self.repo.owner, &self.repo.name);
        let number = self.number;
        Box::pin(async move { Ok(client.viewed_files(&repo, number).await?.into()) })
    }

    fn next_poll(&self, _value: Option<&ViewedFiles>) -> Option<Duration> {
        None
    }

    fn fresh_for(&self) -> Duration {
        DETAIL_POLL
    }
}

/// Marks `path` viewed (or not) by `account` on the pull request with node id `pull_id`:
/// the tick changes on the shown marks at once and the mutation is sent through
/// [`GitHubWrites`](crate::GitHubWrites); a refusal unticks it again and ends the task with
/// the [`WriteError`] for the inline message. `None` when the marks are not loaded yet.
pub fn set_viewed(
    sync: &mut ScopeSync<PullViewedScope>,
    account: AccountKey,
    pull_id: &str,
    path: &str,
    viewed: bool,
    cx: &mut Context<'_, ScopeSync<PullViewedScope>>,
) -> Option<Task<Result<Bytes, WriteError>>> {
    sync.latest()?;
    let number = sync.scope().number;
    let (request, label) = if viewed {
        (
            WriteRequest::mark_file_viewed(pull_id, path),
            format!("Mark {path} viewed on #{number}"),
        )
    } else {
        (
            WriteRequest::unmark_file_viewed(pull_id, path),
            format!("Unmark {path} viewed on #{number}"),
        )
    };
    let state = if viewed {
        ViewedState::Viewed
    } else {
        ViewedState::Unviewed
    };
    let path = path.to_owned();
    Some(sync.write(
        NewWrite::new(account, label, request),
        move |value: &mut ViewedFiles| {
            value.states.insert(path.clone(), state);
        },
        cx,
    ))
}
