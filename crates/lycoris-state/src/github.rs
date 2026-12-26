//! GitHub data outside the branch poll: which GitHub repository a local repository is
//! ([`github_remote`]), the user's repositories for the clone dialog and the switcher
//! ([`RepoList`]), publishing a local repository ([`publish`]), and the
//! people who can review a repository's pull requests ([`Collaborators`]).
//!
//! The platform every GitHub screen builds on:
//!
//! - [`ScopeSync`] over a [`GitHubScope`]: one piece of GitHub data, rendered from the cache and
//!   revalidated (probe, conditional fetch, cadence, pauses) the same way for every screen;
//! - [`GitHubWrites`]: the serial write queue per account, with optimistic edits through
//!   [`ScopeSync::write`], rollback on failure, and writes left over from a quit shown as "Not
//!   sent" with Retry and Discard;
//! - [`GitHubContext`]: the models both need, and [`WindowActivity`], the window's visibility
//!   and focus that pause and resume polling.
//!
//! Features add `github/<feature>.rs` with their scopes (append-only `mod` and `pub use` lines
//! here, one package's lines together).

mod collaborators;
mod issues;
mod logs;
mod merge;
mod notifications;
mod publish;
mod pull_detail;
mod pull_list;
mod review;
mod runs;
mod scope;
mod stack;
mod task_toggle;
mod warm;
mod writes;

use std::collections::HashSet;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use gpui::{AppContext as _, Context, Entity, EventEmitter, Subscription, Task};
use lycoris_git::{Remote, RemoteRepo, parse_remote_url};
use lycoris_github::{ApiError, PageCursor, RepoRef, RepoSummary};
use lycoris_store::{AccountKey, CacheDb, CachedRepo, CachedRepoId, CachedResponse, StoreError};
use serde::{Deserialize, Serialize};

pub use collaborators::Collaborators;
pub use issues::{
    CACHED_ROWS, Completion, CompletionValues, ISSUE_DETAIL_INTERVAL, ISSUE_LIST_INTERVAL,
    IssueDetailScope, IssueDetailValue, IssueList, IssueListScope, IssueQuery, IssueTab, MAX_SLUG,
    QUALIFIERS, apply_completion, branch_name_for_issue, closing_reference, complete_qualifier,
    create_issue_branch, issue_branch_start, issue_for_branch, issue_link_key,
    link_branch_to_issue, load_issue_templates, toggle_issue_task,
};
// An issue's linked branch.
pub use issues::check_out_linked_branch;
pub use logs::{
    JobLogRequest, LOG_MEMORY_BUDGET, LogError, load_job_log, load_step_log, recent_job_log,
    set_log_memory_budget,
};
pub use merge::{
    MAX_MERGE_POLL, MERGE_POLL, MergeJob, MergeJobEvent, MergeLine, MergeOffer, MergeRoute,
    MergeStatus, MergeTone, RECHECK_DELAYS, method_label, method_verb,
};
pub use notifications::{
    Arrival, Inbox, InboxEvent, InboxFilter, InboxProblem, InboxThread, InboxView, MAX_PAGES,
    MIN_POLL_INTERVAL, NotificationsScope, ReadHold, ReasonGroup, RepoKey, ThreadKey, arrivals,
    merge_listing, poll_delay, wants_next_page,
};
pub use publish::{PublishError, PublishRequest, Published, publish};
pub use pull_detail::base_refusal;
pub use pull_detail::{
    DETAIL_POLL, PullChange, PullCommitsScope, PullConversation, PullDetailScope,
    is_pending_comment, submit as submit_pull_change, toggle_task as toggle_pull_task,
};
pub use pull_list::{
    CACHED_PULLS, DASHBOARD_INTERVAL, DashboardScope, MyPullGroup, PULL_LIST_INTERVAL,
    PULL_SEARCH_INTERVAL, PullList, PullListScope, PullQuery, PullTab, SEARCH_FRESH_FOR, is_unread,
    mark_pull_viewed, pull_views,
};
pub use review::{
    ReviewThreadsScope, ReviewThreadsValue, ThreadChange, submit as submit_thread_change,
};
pub use runs::{
    COMMIT_CHECKS_POLL, CommitChecks, CommitChecksScope, JobAnnotation, RUN_DETAIL_POLL,
    RUN_LIST_ACTIVE_POLL, RUN_LIST_IDLE_POLL, RunDetail, RunDetailScope, RunList, RunListScope,
    RunListWatch, RunLists, RunWithJobs, WorkflowsScope, run_matches, submit_run_write,
};
pub use scope::Seed;
pub use scope::UNAVAILABLE_RETRIES;
pub use scope::{
    ActivityEvent, Capabilities, FAILED_MAX_RETRY, FetchContext, GitHubContext, GitHubScope,
    Partial, ProbeRequest, ScopeAnswer, ScopeEvent, ScopeProblem, ScopeSync, WindowActivity,
};
pub use stack::{Blocker, StackLink, link_to_stack, numbers as stack_numbers};
pub use task_toggle::{TaskToggle, current_toggle};
pub use warm::{WARM_SCOPES, warm_list_scopes, warm_scope};
pub use writes::{
    GitHubWrites, NewWrite, SubmittedWrite, WriteEntry, WriteError, WriteEvent, WriteId, WriteState,
};
mod pending_review;
pub use pending_review::{
    PendingReview, PendingReviewEvent, PendingReviewScope, PendingReviewValue,
    is_unconfirmed_comment,
};
// Files changed and viewed marks.
mod pull_files;
pub use pull_files::{PullFilesScope, PullFilesValue, PullViewedScope, set_viewed};
// Attachment uploads.
mod uploads;
pub use uploads::{
    PROGRESS_INTERVAL, Upload, UploadId, UploadProgress, UploadRefused, UploadState, Uploads,
    UploadsEvent,
};
// The choices of the lists' filter menus.
mod filter_options;
pub use filter_options::{FILTER_OPTIONS_FRESH_FOR, FilterOptions, FilterOptionsScope};
// Hover cards and the kind of a referenced item.
mod hovercards;
pub use hovercards::{HOVERCARD_CAPACITY, Hovercards, Known};
// Search across repositories.
mod search;
pub use search::{
    ItemSearch, SEARCH_CAPACITY, SEARCH_DEBOUNCE, SEARCH_MIN_INTERVAL, SEARCH_REFRESH,
    SearchResults,
};

use crate::session::{Session, SessionEvent};
use crate::sync::{api_root, off_ui_thread};

/// The GitHub repository a local repository belongs to, read from its remotes: `origin`
/// when it names a hosted repository, else the first remote (by name) that does. The
/// caller checks that the host has an account.
pub fn github_remote(remotes: &[Remote]) -> Option<RemoteRepo> {
    let parse = |remote: &Remote| {
        let url = if remote.fetch_url.is_empty() {
            &remote.push_url
        } else {
            &remote.fetch_url
        };
        parse_remote_url(url.as_ref())
    };
    remotes
        .iter()
        .find(|remote| remote.name == "origin")
        .and_then(parse)
        .or_else(|| remotes.iter().find_map(parse))
}

/// Pages of the user's repositories read at most (100 each).
const MAX_REPO_PAGES: usize = 50;

/// Where a [`RepoList`] stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepoListState {
    /// Showing what is cached; no refresh has run.
    Cached,
    /// Pages are streaming in.
    Loading,
    /// The list is complete as of this time.
    Loaded(DateTime<Utc>),
    /// The last refresh failed; the list is what was cached or loaded before. The message
    /// is plain words for the dialog.
    Failed(String),
}

/// The user's repositories on one host: cached, refreshed page by page, and
/// filtered by name as they stream in.
///
/// The list belongs to one account. When that account signs out, the list is emptied, private
/// repositories and all, and the host's next account gets its own.
pub struct RepoList {
    host: String,
    session: Entity<Session>,
    cache: Arc<CacheDb>,
    repos: Vec<RepoSummary>,
    state: RepoListState,
    task: Option<Task<()>>,
    /// The account the list belongs to.
    account: Option<AccountKey>,
    /// Whether anyone asked for a refresh yet: then another account's list is read at once.
    wanted: bool,
    _session_events: Subscription,
}

impl EventEmitter<RepoListState> for RepoList {}

impl std::fmt::Debug for RepoList {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RepoList")
            .field("host", &self.host)
            .field("repos", &self.repos.len())
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}

impl RepoList {
    /// The list for `host`, filled from the cache in the background. Call
    /// [`RepoList::refresh`] to fetch it from GitHub.
    pub fn new(
        host: String,
        session: Entity<Session>,
        cache: Arc<CacheDb>,
        cx: &mut Context<'_, Self>,
    ) -> RepoList {
        let key = repos_key(&host);
        let reader = cache.clone();
        let read = cx.background_spawn(async move { read_cached_repos(&reader, &key) });
        let task = cx.spawn(async move |this, cx| {
            let cached = read.await;
            let _ = this.update(cx, |list, cx| {
                if list.state == RepoListState::Cached && list.repos.is_empty() {
                    list.repos = cached;
                    cx.notify();
                }
                list.task = None;
            });
        });
        let subscription = cx.subscribe(&session, |list, _, event, cx| {
            if matches!(event, SessionEvent::AccountsChanged) {
                list.follow_account(cx);
            }
        });
        let mut list = RepoList {
            host,
            session,
            cache,
            repos: Vec::new(),
            state: RepoListState::Cached,
            task: Some(task),
            account: None,
            wanted: false,
            _session_events: subscription,
        };
        list.account = list.host_account(cx);
        list
    }

    /// The account the host's requests use.
    fn host_account(&self, cx: &Context<'_, Self>) -> Option<AccountKey> {
        let account = self.session.read(cx).account_for_host(&self.host)?;
        Some(account.key.clone())
    }

    /// Drops the list, and a read of it that is still out, once its account no longer speaks
    /// for the host. When anyone asked for the list before, the next account's is read, or the
    /// list says that there is no account.
    fn follow_account(&mut self, cx: &mut Context<'_, Self>) {
        let account = self.host_account(cx);
        if account == self.account {
            return;
        }
        if self.account.is_some() {
            self.task = None;
            self.repos = Vec::new();
            self.set_state(RepoListState::Cached, cx);
        }
        self.account = account;
        if self.wanted {
            self.refresh(cx);
        }
    }

    /// Every repository known, most recently pushed first.
    pub fn repos(&self) -> &[RepoSummary] {
        &self.repos
    }

    /// Where the list stands.
    pub fn state(&self) -> &RepoListState {
        &self.state
    }

    /// The repositories whose `owner/name` contains every word of `query` (case-insensitive),
    /// best first: a name equal to the first word, then names starting with it, then the
    /// rest, each group in list order.
    pub fn filter(&self, query: &str) -> Vec<&RepoSummary> {
        let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
        let Some(first) = words.first() else {
            return self.repos.iter().collect();
        };
        let mut matches: Vec<(u8, &RepoSummary)> = self
            .repos
            .iter()
            .filter(|repo| {
                let full = repo.full_name.to_string().to_lowercase();
                words.iter().all(|word| full.contains(word.as_str()))
            })
            .map(|repo| {
                let name = repo.full_name.name.to_lowercase();
                let rank = if name == *first {
                    0
                } else if name.starts_with(first.as_str()) {
                    1
                } else {
                    2
                };
                (rank, repo)
            })
            .collect();
        matches.sort_by_key(|(rank, _)| *rank);
        matches.into_iter().map(|(_, repo)| repo).collect()
    }

    /// Fetches the list from GitHub page by page. While pages stream in, repositories not
    /// seen yet stay listed from before; when the last page arrives the list is exactly what
    /// GitHub returned, and it is cached.
    pub fn refresh(&mut self, cx: &mut Context<'_, Self>) {
        self.wanted = true;
        let Some(client) = self.session.read(cx).client_for(&self.host) else {
            self.set_state(
                RepoListState::Failed(format!(
                    "Sign in to {} to list your repositories.",
                    self.host
                )),
                cx,
            );
            return;
        };
        self.set_state(RepoListState::Loading, cx);
        let cache = self.cache.clone();
        let key = repos_key(&self.host);
        let since = logs::clears(cx);
        self.task = Some(cx.spawn(async move |this, cx| {
            let mut read = 0;
            let mut cursor = Some(PageCursor::first());
            for _ in 0..MAX_REPO_PAGES {
                let Some(page) = cursor.take() else { break };
                let client = client.clone();
                let asking = async move { client.my_repos(page).await };
                match off_ui_thread(asking, cx).await {
                    Ok(page) => {
                        cursor = page.next;
                        let items = page.items;
                        let shown = this.update(cx, |list, cx| {
                            let end =
                                insert_page(&mut list.repos, read, items, |repo| &repo.full_name);
                            cx.notify();
                            end
                        });
                        let Ok(end) = shown else { return };
                        read = end;
                    }
                    Err(error) => {
                        let _ = this.update(cx, |list, cx| list.failed(&error, cx));
                        return;
                    }
                }
            }
            // Signing out meanwhile cleared the cache: this account's list stays out of it.
            if cx.update(|cx| logs::clears(cx) == since) {
                let stored = this.update(cx, |list, _| {
                    let fetched = list.repos.iter().take(read);
                    fetched.map(StoredRepo::from).collect::<Vec<_>>()
                });
                let Ok(stored) = stored else { return };
                cx.background_spawn(async move { write_cached_repos(&cache, &key, &stored) })
                    .await;
            }
            let _ = this.update(cx, |list, cx| {
                // What is left of the earlier list is not among the user's repositories now.
                list.repos.truncate(read);
                list.task = None;
                list.session.update(cx, Session::report_success);
                list.set_state(RepoListState::Loaded(Utc::now()), cx);
            });
        }));
    }

    fn failed(&mut self, error: &ApiError, cx: &mut Context<'_, Self>) {
        self.task = None;
        // The account that asked, which another one may have replaced since.
        if let Some(key) = self.account.clone() {
            self.session
                .update(cx, |session, cx| session.report_error(&key, error, cx));
        }
        tracing::warn!(host = %self.host, %error, "listing the user's repositories failed");
        let message = match error {
            ApiError::Unauthorized => format!(
                "Signed out of {}. Sign in again to list your repositories.",
                self.host
            ),
            ApiError::RateLimited { reset_at } => format!(
                "GitHub is rate-limiting Lycoris until {}.",
                reset_at.with_timezone(&chrono::Local).format("%H:%M")
            ),
            ApiError::Transport(_) => {
                "Couldn't reach GitHub. Showing the repositories listed before.".to_owned()
            }
            _ => "Couldn't list your repositories.".to_owned(),
        };
        self.set_state(RepoListState::Failed(message), cx);
    }

    fn set_state(&mut self, state: RepoListState, cx: &mut Context<'_, Self>) {
        self.state = state.clone();
        cx.emit(state);
        cx.notify();
    }
}

/// Puts a `page` just read into `shown`, whose first `read` entries are the pages before it and
/// whose others were listed earlier and are not read yet: the page follows the ones before, and
/// what it names leaves the earlier entries. Returns how many entries are read now.
fn insert_page<T, K: Eq + std::hash::Hash>(
    shown: &mut Vec<T>,
    read: usize,
    page: Vec<T>,
    key: impl Fn(&T) -> &K,
) -> usize {
    let read = read.min(shown.len());
    let earlier = shown.split_off(read);
    shown.extend(page);
    let end = shown.len();
    let named: HashSet<&K> = shown.iter().skip(read).map(&key).collect();
    let kept: Vec<T> = earlier
        .into_iter()
        .filter(|entry| !named.contains(key(entry)))
        .collect();
    shown.extend(kept);
    end
}

/// The cache key of the user's repository list.
fn repos_key(host: &str) -> String {
    format!("{}user/repos", api_root(host))
}

/// A cached [`RepoSummary`]. The list endpoint is paginated without a whole-list ETag, so
/// the list is cached in this shape rather than as raw response bodies.
#[derive(Serialize, Deserialize)]
struct StoredRepo {
    owner: String,
    name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    private: bool,
    fork: bool,
    archived: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pushed_at: Option<DateTime<Utc>>,
    clone_url: String,
    ssh_url: String,
}

impl From<&RepoSummary> for StoredRepo {
    fn from(repo: &RepoSummary) -> StoredRepo {
        StoredRepo {
            owner: repo.full_name.owner.clone(),
            name: repo.full_name.name.clone(),
            description: repo.description.clone(),
            private: repo.private,
            fork: repo.fork,
            archived: repo.archived,
            pushed_at: repo.pushed_at,
            clone_url: repo.clone_url.clone(),
            ssh_url: repo.ssh_url.clone(),
        }
    }
}

impl From<StoredRepo> for RepoSummary {
    fn from(stored: StoredRepo) -> RepoSummary {
        RepoSummary {
            full_name: RepoRef::new(stored.owner, stored.name),
            description: stored.description,
            private: stored.private,
            fork: stored.fork,
            archived: stored.archived,
            pushed_at: stored.pushed_at,
            clone_url: stored.clone_url,
            ssh_url: stored.ssh_url,
        }
    }
}

/// Blocking.
fn read_cached_repos(cache: &CacheDb, key: &str) -> Vec<RepoSummary> {
    let body = match cache.get_response(key) {
        Ok(Some(CachedResponse {
            body: Some(body), ..
        })) => body,
        Ok(_) => return Vec::new(),
        Err(error) => {
            tracing::warn!(%error, "could not read the cached repository list");
            return Vec::new();
        }
    };
    match serde_json::from_slice::<Vec<StoredRepo>>(&body) {
        Ok(stored) => stored.into_iter().map(RepoSummary::from).collect(),
        Err(error) => {
            tracing::debug!(%error, "ignoring a cached repository list that no longer decodes");
            Vec::new()
        }
    }
}

/// Blocking.
fn write_cached_repos(cache: &CacheDb, key: &str, repos: &[StoredRepo]) {
    let body = match serde_json::to_vec(repos) {
        Ok(body) => body,
        Err(error) => {
            tracing::warn!(%error, "could not encode the repository list");
            return;
        }
    };
    let response = CachedResponse {
        etag: None,
        last_modified: None,
        fetched_at: Utc::now(),
        status: 200,
        body: Some(body),
    };
    if let Err(error) = cache.put_response(key, &response) {
        tracing::warn!(%error, "could not cache the repository list");
    }
}

/// The `owner/name` reference of a local remote repository.
pub(super) fn repo_ref(repo: &RemoteRepo) -> RepoRef {
    RepoRef::new(&repo.owner, &repo.name)
}

/// The id of `(host, owner, name)` in `cache`, adding a bare row when it is not cached yet.
/// Blocking.
pub(super) fn cached_repo_id(
    cache: &CacheDb,
    host: &str,
    owner: &str,
    name: &str,
) -> Result<CachedRepoId, StoreError> {
    if let Some(id) = cache.repo_id(host, owner, name)? {
        return Ok(id);
    }
    cache.upsert_repo(&CachedRepo {
        host: host.to_owned(),
        owner: owner.to_owned(),
        name: name.to_owned(),
        node_id: None,
        json: "{}".to_owned(),
        synced_at: Utc::now(),
    })
}

/// Forgets the GitHub data kept in memory outside the cache database: the scopes read ahead
/// ([`warm_scope`]) and the recent job logs ([`recent_job_log`]), of `host` or, with `None`, of
/// every host. Reads still running when this is called are dropped when they land. Signing out
/// ([`Session::sign_out`]) calls it for the host; "Clear cache" calls it with `None` beside
/// [`CacheDb::clear`], so nothing cleared from disk comes back from memory.
pub fn clear_github_memory(host: Option<&str>, cx: &mut gpui::App) {
    warm::clear_warm(host, cx);
    logs::clear_logs(host, cx);
    runs::clear_dispatch_triggers(host, cx);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    use proptest::prelude::*;

    proptest! {
        /// Page by page, the list is every page read followed by the earlier entries none of
        /// them names (whatever the case of a name), in their order; in the end the pages are
        /// its head. Each page looks once at every entry shown, not at every pair of a read
        /// and an earlier one.
        #[test]
        fn pages_lead_and_earlier_entries_follow_until_they_are_read(
            earlier in proptest::collection::vec((0..24u8, any::<bool>()), 0..24),
            pages in proptest::collection::vec(
                proptest::collection::vec((0..24u8, any::<bool>()), 0..8),
                1..6,
            ),
        ) {
            let repo = |(number, upper): (u8, bool), at: usize| {
                let name = if upper { "Widget" } else { "widget" };
                (RepoRef::new("octo", format!("{name}{number}")), at)
            };
            let mut at = 0..;
            let mut list = |names: Vec<(u8, bool)>| -> Vec<(RepoRef, usize)> {
                names.into_iter().zip(&mut at).map(|(name, at)| repo(name, at)).collect()
            };
            let mut shown = list(earlier);
            let mut expected = shown.clone();
            let mut fetched: Vec<(RepoRef, usize)> = Vec::new();
            let mut read = 0;
            for page in pages {
                let page = list(page);
                fetched.extend(page.iter().cloned());
                let left: Vec<_> = expected
                    .into_iter()
                    .filter(|old| !fetched.iter().any(|new| new.0 == old.0))
                    .collect();
                expected = fetched.iter().cloned().chain(left).collect();

                let entries = shown.len() + page.len();
                let looks = Cell::new(0);
                read = insert_page(&mut shown, read, page, |entry| {
                    looks.set(looks.get() + 1);
                    &entry.0
                });
                prop_assert_eq!(&shown, &expected);
                prop_assert_eq!(read, fetched.len());
                prop_assert!(looks.get() <= entries, "{} looks at {entries}", looks.get());
            }
            shown.truncate(read);
            prop_assert_eq!(shown, fetched);
        }
    }

    fn remote(name: &str, fetch_url: &str, push_url: &str) -> Remote {
        Remote {
            name: name.into(),
            fetch_url: fetch_url.into(),
            push_url: push_url.into(),
        }
    }

    #[test]
    fn origin_names_the_github_repository_when_it_points_at_one() {
        let remotes = [
            remote(
                "fork",
                "git@github.com:me/hello.git",
                "git@github.com:me/hello.git",
            ),
            remote(
                "origin",
                "https://github.com/octocat/hello.git",
                "https://github.com/octocat/hello.git",
            ),
        ];
        let repo = github_remote(&remotes).unwrap();
        assert_eq!(
            (repo.host.as_str(), repo.owner.as_str(), repo.name.as_str()),
            ("github.com", "octocat", "hello")
        );
    }

    #[test]
    fn another_remote_names_it_when_origin_is_not_hosted() {
        let remotes = [
            remote("backup", "/srv/git/hello.git", "/srv/git/hello.git"),
            remote("origin", "/srv/git/hello.git", "/srv/git/hello.git"),
            remote("upstream", "", "git@ghe.example.com:team/hello.git"),
        ];
        let repo = github_remote(&remotes).unwrap();
        assert_eq!(
            (repo.host.as_str(), repo.owner.as_str()),
            ("ghe.example.com", "team")
        );
        assert_eq!(github_remote(&remotes[..2]), None);
    }
}
// Saved replies for the composer's picker.
mod saved_replies;
pub use saved_replies::{SavedReplies, SavedRepliesState};
// Actions: artifact downloads, deployment review, earlier attempts, running a workflow.
mod downloads;
pub use downloads::{
    ArtifactRequest, AssetRequest, DOWNLOAD_PROGRESS_TICK, Destination, DownloadState, Downloads,
};
pub use runs::{
    ActionsReadError, DispatchFormKey, cached_dispatch_trigger, load_dispatch_trigger,
    load_run_attempt, submit_deployment_review, submit_workflow_dispatch,
};
// History: the pull requests a commit belongs to.
mod commit_pulls;
pub use commit_pulls::{COMMIT_PULLS_CAPACITY, CommitPulls, CommitPullsForgotten};
// Branch rules and forks.
mod branch_rules;
mod forks;
pub use branch_rules::BranchRulesCache;
pub use forks::{FORK_POLL_INTERVAL, FORK_POLL_LIMIT, ForkState, Forking, sync_fork};
// Commit attribution and signing-key checks.
mod identity;
pub use identity::{AccountIdentities, AccountIdentity};
// The Code screen's About column and the Releases screen.
mod about;
mod releases;
pub use about::{ABOUT_FRESH_FOR, About, AboutScope, ContributorsScope, TopContributors};
pub use releases::{RELEASES_INTERVAL, Releases, ReleasesScope};
mod release_uploads;
pub use release_uploads::{
    LocalFile, NewReleaseJob, ReleaseDone, ReleaseFile, ReleaseFileId, ReleaseFileState,
    ReleaseJob, ReleaseJobId, ReleaseUploads, ReleaseUploadsEvent, SaveWrite,
};
