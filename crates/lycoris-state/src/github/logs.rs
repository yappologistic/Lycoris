//! Job logs for the log viewer.
//!
//! A finished job's log never changes, so it is downloaded once per job and attempt and kept
//! on disk by the cache (`<cache>/logs/<host>/<owner>/<repo>/<job>-<attempt>.log`, indexed,
//! least recently used logs evicted beyond 256 MB): [`load_job_log`] reads the stored file
//! when there is one and otherwise downloads the log (following GitHub's one-minute redirect
//! without the token, see `lycoris_github::Client::job_log`), stores it, and returns the
//! text. While a job runs its whole log is not served, but each finished step's log is:
//! [`load_step_log`] reads one (not stored, as the job's log replaces it when the job ends).
//!
//! Downloads are user requests (the user opened the log), so they use the client's user
//! priority. File reads and writes run on the background executor. A downloaded log is
//! written to its file from the transport's buffer, which is freed once the viewer's copy is
//! made, so one copy stays in memory. A log is read whole because the viewer shows all of it;
//! what is saved to a file without being shown (an artifact) streams instead, see
//! `github/downloads.rs`.
//!
//! # Memory
//!
//! The logs read last stay in memory up to [`LOG_MEMORY_BUDGET`] bytes in all, least recently
//! used first out, so going back to a job a moment ago shows its log at once
//! ([`recent_job_log`] answers on the spot) while memory stays bounded however many jobs are
//! opened. A log bigger than the whole budget is never kept: it is read from its file again.
//! The kept bytes are the same allocation the viewer was handed, never a copy, so a viewer
//! should keep only the log it shows and ask again for the others.
//! Signing out of a host and "Clear cache" drop the kept logs ([`crate::clear_github_memory`]),
//! including those of reads still running when they land.

use std::collections::VecDeque;
use std::sync::Arc;

use chrono::Utc;
use gpui::{App, AppContext as _, Global, Task};
use lycoris_git::RemoteRepo;
use lycoris_github::{ApiError, Client, RepoRef};
use lycoris_store::{CacheDb, JobLogKey};

use crate::github::scope::GitHubContext;

/// Why a log could not be shown.
#[derive(Debug, thiserror::Error)]
pub enum LogError {
    /// Nobody is signed in to the repository's host.
    #[error("sign in to {0} to read logs")]
    NoAccount(String),
    /// GitHub refused or failed: [`ApiError::NotFound`] while the job runs, after retention
    /// removed the log, or when the token cannot see it.
    #[error(transparent)]
    Api(#[from] ApiError),
    /// The stored log could not be read.
    #[error("could not read the stored log: {0}")]
    Read(String),
    /// The logs were cleared while this one was read: an account signed out, or "Clear
    /// cache". The account that asked may be gone, so its answer is shown to nobody; asking
    /// again asks as the account there is now.
    #[error("the stored data was cleared while the log was read")]
    Cleared,
}

/// One attempt of one job.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct JobLogRequest {
    /// The repository.
    pub repo: RemoteRepo,
    /// The job.
    pub job_id: u64,
    /// The run attempt the job belongs to.
    pub attempt: u32,
}

impl JobLogRequest {
    fn key(&self) -> JobLogKey {
        JobLogKey {
            host: self.repo.host.clone(),
            owner: self.repo.owner.clone(),
            name: self.repo.name.clone(),
            job_id: i64::try_from(self.job_id).unwrap_or(i64::MAX),
            attempt: self.attempt,
        }
    }
}

/// How many bytes of logs stay in memory at most, by default (see [`set_log_memory_budget`]).
pub const LOG_MEMORY_BUDGET: usize = 32 * 1024 * 1024;

/// Which log is kept: a job's whole log (`step` is `None`) or one of its steps' logs. Job ids
/// are unique per attempt, so a step's key carries attempt 0.
#[derive(Debug, Clone, PartialEq, Eq)]
struct MemoryKey {
    log: JobLogKey,
    step: Option<u32>,
}

/// The logs read last, least recently used first, within a byte budget. A GPUI global.
struct RecentLogs {
    entries: VecDeque<(MemoryKey, Arc<[u8]>)>,
    bytes: usize,
    budget: usize,
    /// Counts [`RecentLogs::clear`]s: a read that started before one is not kept when it
    /// lands.
    clears: u64,
}

impl Default for RecentLogs {
    fn default() -> RecentLogs {
        RecentLogs {
            entries: VecDeque::new(),
            bytes: 0,
            budget: LOG_MEMORY_BUDGET,
            clears: 0,
        }
    }
}

impl Global for RecentLogs {}

impl RecentLogs {
    /// The kept log of `key`, now the most recently used.
    fn get(&mut self, key: &MemoryKey) -> Option<Arc<[u8]>> {
        let index = self.entries.iter().position(|(known, _)| known == key)?;
        let entry = self.entries.remove(index)?;
        let bytes = entry.1.clone();
        self.entries.push_back(entry);
        Some(bytes)
    }

    /// Keeps `bytes` as the most recently used log, dropping the least recently used ones
    /// until the budget holds. A log bigger than the budget is not kept.
    fn insert(&mut self, key: MemoryKey, bytes: Arc<[u8]>) {
        if let Some(index) = self.entries.iter().position(|(known, _)| *known == key)
            && let Some((_, old)) = self.entries.remove(index)
        {
            self.bytes -= old.len();
        }
        if bytes.len() > self.budget {
            return;
        }
        self.bytes += bytes.len();
        self.entries.push_back((key, bytes));
        self.trim();
    }

    fn trim(&mut self) {
        while self.bytes > self.budget {
            let Some((_, old)) = self.entries.pop_front() else {
                break;
            };
            self.bytes -= old.len();
        }
    }

    /// Drops the logs of `host` (every host when `None`).
    fn clear(&mut self, host: Option<&str>) {
        self.entries
            .retain(|(key, _)| host.is_some_and(|host| key.log.host != host));
        self.bytes = self.entries.iter().map(|(_, bytes)| bytes.len()).sum();
        self.clears = self.clears.wrapping_add(1);
    }
}

/// The current [`RecentLogs::clears`], taken when a read starts.
pub(crate) fn clears(cx: &mut App) -> u64 {
    cx.default_global::<RecentLogs>().clears
}

/// Keeps `bytes` for `key` and gives them back, unless the logs were cleared since the read
/// started at `since` (a sign-out or "Clear cache" happened meanwhile).
fn remember(
    key: MemoryKey,
    bytes: Arc<[u8]>,
    since: u64,
    cx: &mut App,
) -> Result<Arc<[u8]>, LogError> {
    let logs = cx.default_global::<RecentLogs>();
    if logs.clears != since {
        return Err(LogError::Cleared);
    }
    logs.insert(key, bytes.clone());
    Ok(bytes)
}

/// Drops the logs kept in memory for `host` (every host when `None`).
pub(crate) fn clear_logs(host: Option<&str>, cx: &mut App) {
    if cx.has_global::<RecentLogs>() {
        cx.global_mut::<RecentLogs>().clear(host);
    }
}

fn recall(key: &MemoryKey, cx: &mut App) -> Option<Arc<[u8]>> {
    if !cx.has_global::<RecentLogs>() {
        return None;
    }
    cx.global_mut::<RecentLogs>().get(key)
}

/// Sets how many bytes of logs stay in memory at most, dropping the least recently used ones
/// beyond it at once; 0 keeps none. [`LOG_MEMORY_BUDGET`] until set.
pub fn set_log_memory_budget(bytes: usize, cx: &mut App) {
    let logs = cx.default_global::<RecentLogs>();
    logs.budget = bytes;
    logs.trim();
}

/// The log of `request` if it is still in memory, now the most recently used; `None` means
/// [`load_job_log`] reads it from disk or downloads it. Never blocks, so a view can draw a log
/// opened a moment ago in the same frame.
pub fn recent_job_log(request: &JobLogRequest, cx: &mut App) -> Option<Arc<[u8]>> {
    recall(
        &MemoryKey {
            log: request.key(),
            step: None,
        },
        cx,
    )
}

/// The client of `repo`'s account: the one bound to it, else its host's default.
fn client_for(github: &GitHubContext, repo: &RemoteRepo, cx: &App) -> Result<Client, LogError> {
    github
        .session
        .read(cx)
        .client_for_repo(repo)
        .ok_or_else(|| LogError::NoAccount(repo.host.clone()))
}

/// The stored log of `key`, if any. Blocking.
fn read_stored(cache: &CacheDb, key: &JobLogKey) -> Result<Option<Arc<[u8]>>, LogError> {
    let path = match cache.job_log(key, Utc::now()) {
        Ok(path) => path,
        Err(error) => {
            // A broken index is not a reason to refuse the log: download it again.
            tracing::warn!(%error, "cannot look up a stored job log");
            None
        }
    };
    let Some(path) = path else {
        return Ok(None);
    };
    std::fs::read(&path)
        .map(|bytes| Some(Arc::from(bytes)))
        .map_err(|error| LogError::Read(error.to_string()))
}

/// The log of a finished job: the copy in memory, the stored copy, or downloaded and stored.
/// Kept in memory afterwards (see "Memory" in `github/logs.rs`). [`LogError::Cleared`] when an
/// account signed out meanwhile.
pub fn load_job_log(
    github: &GitHubContext,
    request: JobLogRequest,
    cx: &mut App,
) -> Task<Result<Arc<[u8]>, LogError>> {
    let client = match client_for(github, &request.repo, cx) {
        Ok(client) => client,
        Err(error) => return Task::ready(Err(error)),
    };
    if let Some(bytes) = recent_job_log(&request, cx) {
        return Task::ready(Ok(bytes));
    }
    let cache = github.cache.clone();
    let key = request.key();
    let memory = MemoryKey {
        log: key.clone(),
        step: None,
    };
    let since = clears(cx);
    let stored = cx.background_spawn({
        let cache = cache.clone();
        let key = key.clone();
        async move { read_stored(&cache, &key) }
    });
    cx.spawn(async move |cx| {
        if let Some(bytes) = stored.await? {
            return cx.update(|cx| remember(memory, bytes, since, cx));
        }
        let repo = RepoRef::new(&request.repo.owner, &request.repo.name);
        let downloaded = client.job_log(&repo, request.job_id).await?;
        if cx.update(|cx| clears(cx) != since) {
            return Err(LogError::Cleared);
        }
        // The file is written from the transport's buffer, which then becomes the viewer's
        // copy and is freed: one copy of the log stays in memory.
        let text = cx
            .background_spawn(async move {
                if let Err(error) = cache.store_job_log(&key, &downloaded, Utc::now()) {
                    tracing::warn!(%error, "cannot store a job log; it will be downloaded again");
                }
                Arc::<[u8]>::from(downloaded.as_ref())
            })
            .await;
        cx.update(|cx| remember(memory, text, since, cx))
    })
}

/// The log of finished step `step` of a job that may still run: the copy in memory, or
/// downloaded. Not stored on disk; kept in memory like a job's log (a finished step's log no
/// longer changes).
pub fn load_step_log(
    github: &GitHubContext,
    repo: &RemoteRepo,
    job_id: u64,
    step: u32,
    cx: &mut App,
) -> Task<Result<Arc<[u8]>, LogError>> {
    let client = match client_for(github, repo, cx) {
        Ok(client) => client,
        Err(error) => return Task::ready(Err(error)),
    };
    let memory = MemoryKey {
        log: JobLogRequest {
            repo: repo.clone(),
            job_id,
            attempt: 0,
        }
        .key(),
        step: Some(step),
    };
    if let Some(bytes) = recall(&memory, cx) {
        return Task::ready(Ok(bytes));
    }
    let repo = RepoRef::new(&repo.owner, &repo.name);
    let since = clears(cx);
    cx.spawn(async move |cx| {
        let bytes = client.step_log(&repo, job_id, step).await?;
        let bytes: Arc<[u8]> = Arc::from(bytes.as_ref());
        cx.update(|cx| remember(memory, bytes, since, cx))
    })
}
