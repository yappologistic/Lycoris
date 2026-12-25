//! [`BranchRulesCache`]: the rules GitHub applies to branches, read sparingly.
//!
//! # When GitHub is asked
//!
//! [`BranchRulesCache::load`] asks once per (repository, branch) per run of the app, when the
//! app calls it (on opening a repository and on switching branches); nothing polls. The
//! request is conditional: the answer of an earlier run is kept in the response cache with
//! its ETag, shown at once, and a 304 costs no rate limit.
//!
//! Nothing is asked while the window is hidden, without an account for the host, or after
//! the repository answered 404 or 403 (the token may not read its rules, or the server is too
//! old to have them): the repository's rules are then unknown for the run and
//! [`BranchRulesCache::rules`] is `None` for every branch of it, so the app shows nothing
//! (the capability rule).
//!
//! # Accounts
//!
//! A repository's rules are read with its account ([`Session::account_for_repo`]),
//! and what is known (rules, a 404 or 403, a failure) belongs to that account: when `load`
//! finds the repository's account changed (a new binding, the default account signed out),
//! everything known about the repository is dropped and read again with the new account.
//! The response cache keeps each account's answer apart, so a 304 never shows rules another
//! account read.
//!
//! A read that failed for another reason (offline, rate limit) keeps what the cache had; when
//! it had nothing, the branch counts as asked: `load` does not repeat it until the app calls
//! [`BranchRulesCache::forget_failed`] (it does on a branch switch or a repository opened), so
//! a failure is never retried by every notification of the caller.
//!
//! # Threading
//!
//! The model lives on the UI thread; the cache is read and written, and requests run, on the
//! background executor. One per app.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use gpui::{AppContext as _, Context, Entity, Task};
use lycoris_git::RemoteRepo;
use lycoris_github::{ApiError, BranchRules, Fetched, FromBody as _, RepoRef};
use lycoris_store::{AccountKey, CacheDb, CachedResponse};

use super::scope::WindowActivity;
use crate::session::Session;
use crate::sync::{api_root, put_response};

/// A repository's address: host and name in lower case.
type RepoKey = (String, RepoRef);
/// A branch of a repository.
type Key = (RepoKey, String);

fn repo_key(repo: &RemoteRepo) -> RepoKey {
    (
        repo.host.clone(),
        RepoRef::new(
            repo.owner.to_ascii_lowercase(),
            repo.name.to_ascii_lowercase(),
        ),
    )
}

/// Maximum settled `(repo, branch)` rule entries kept in memory. Active `Loading` tasks are
/// never evicted.
const BRANCH_RULES_CAPACITY: usize = 256;

/// Maximum per-repository account/hidden markers kept in memory.
const BRANCH_RULES_REPOS: usize = 128;

/// What is known about one branch.
enum Entry {
    /// The read is in flight; `shown` is the cached answer of an earlier run, if any.
    Loading {
        shown: Option<Arc<BranchRules>>,
        _task: Task<()>,
    },
    /// The read ended: GitHub's answer, or the cached one when GitHub could not be reached.
    Known { rules: Arc<BranchRules>, used: u64 },
    /// The read failed and no earlier answer was kept: nothing is known, and nothing is asked
    /// again until [`BranchRulesCache::forget_failed`].
    Failed { used: u64 },
}

impl Entry {
    fn settled_used(&self) -> Option<u64> {
        match self {
            Entry::Loading { .. } => None,
            Entry::Known { used, .. } | Entry::Failed { used } => Some(*used),
        }
    }
}

/// The branch rules read this run.
pub struct BranchRulesCache {
    session: Entity<Session>,
    cache: Arc<CacheDb>,
    activity: Entity<WindowActivity>,
    entries: HashMap<Key, Entry>,
    /// Repositories whose rules cannot be read (404 or 403).
    hidden: HashSet<RepoKey>,
    /// The account each repository's `entries` and `hidden` were read with (module docs).
    readers: HashMap<RepoKey, (AccountKey, u64)>,
    /// Monotonic usage counter for LRU eviction.
    clock: u64,
}

impl std::fmt::Debug for BranchRulesCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BranchRulesCache")
            .field("entries", &self.entries.len())
            .field("hidden", &self.hidden.len())
            .finish_non_exhaustive()
    }
}

/// How a read ended.
enum Read {
    Fresh(BranchRules),
    NotModified,
    /// 404 or 403: the rules of this repository are not this account's to read.
    Hidden,
    Failed,
}

impl BranchRulesCache {
    /// Nothing known yet. Reads go through `session`'s accounts, are kept in `cache`, and
    /// wait while `activity` says the window is hidden.
    pub fn new(
        session: Entity<Session>,
        cache: Arc<CacheDb>,
        activity: Entity<WindowActivity>,
    ) -> BranchRulesCache {
        BranchRulesCache {
            session,
            cache,
            activity,
            entries: HashMap::new(),
            hidden: HashSet::new(),
            readers: HashMap::new(),
            clock: 0,
        }
    }

    /// The rules of `branch` in `repo`, as far as known: the cached answer while GitHub is
    /// being asked, then GitHub's. `None` when nothing is known or the repository's rules
    /// cannot be read.
    pub fn rules(&self, repo: &RemoteRepo, branch: &str) -> Option<Arc<BranchRules>> {
        let repo = repo_key(repo);
        if self.hidden.contains(&repo) {
            return None;
        }
        match self.entries.get(&(repo, branch.to_owned()))? {
            Entry::Loading { shown, .. } => shown.clone(),
            Entry::Known { rules, .. } => Some(rules.clone()),
            Entry::Failed { .. } => None,
        }
    }

    /// Lets the next [`load`](Self::load) of a branch whose read failed ask again. The app
    /// calls it when the followed branch changes (module docs).
    pub fn forget_failed(&mut self) {
        self.entries
            .retain(|_, entry| !matches!(entry, Entry::Failed { .. }));
    }

    /// Asks GitHub for the rules of `branch` in `repo` unless this run already did (module
    /// docs). The entity notifies when the cached answer is read and when GitHub's arrives.
    pub fn load(&mut self, repo: &RemoteRepo, branch: &str, cx: &mut Context<'_, Self>) {
        let repo_key = repo_key(repo);
        let key = (repo_key.clone(), branch.to_owned());
        let Some(account) = self
            .session
            .read(cx)
            .account_for_repo(repo)
            .map(|account| account.key.clone())
        else {
            return;
        };
        self.read_with(&repo_key, &account);
        if let Some(entry) = self.entries.get_mut(&key) {
            self.clock += 1;
            match entry {
                Entry::Known { used, .. } | Entry::Failed { used } => *used = self.clock,
                Entry::Loading { .. } => {}
            }
            return;
        }
        if self.hidden.contains(&repo_key) || !self.activity.read(cx).visible() {
            return;
        }
        let Some(client) = self.session.read(cx).client_for_repo(repo) else {
            return;
        };
        let cache = self.cache.clone();
        let cache_key = rules_key(&repo.host, &repo_key.1, branch, &account);
        let asked = RepoRef::new(repo.owner.clone(), repo.name.clone());
        let branch = branch.to_owned();
        let done = key.clone();
        let since = super::logs::clears(cx);
        let task = cx.spawn(async move |this, cx| {
            let (reader, read_key) = (cache.clone(), cache_key.clone());
            let cached = cx
                .background_spawn(async move { read_cached(&reader, &read_key) })
                .await;
            let (etag, shown) = match cached {
                Some((etag, rules)) => (etag, Some(Arc::new(rules))),
                None => (None, None),
            };
            if let Some(shown) = &shown {
                let shown = shown.clone();
                let alive = this.update(cx, |this, cx| {
                    if let Some(Entry::Loading { shown: slot, .. }) = this.entries.get_mut(&done) {
                        *slot = Some(shown);
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    return;
                }
            }
            let answer = cx
                .background_spawn(async move {
                    client.branch_rules(&asked, &branch, etag.as_deref()).await
                })
                .await;
            // Not after signing out, which cleared the cache of what the account could see.
            let keep = cx.update(|cx| super::logs::clears(cx) == since);
            let read = cx
                .background_spawn(async move {
                    match answer {
                        Ok(Fetched::Fresh { value, etag, body }) => {
                            if keep {
                                put_response(&cache, &cache_key, etag, body.to_vec());
                            }
                            Read::Fresh(value)
                        }
                        Ok(Fetched::NotModified) => Read::NotModified,
                        Err(error) if is_hidden(&error) => {
                            if keep {
                                forget(&cache, &cache_key);
                            }
                            Read::Hidden
                        }
                        Err(error) => {
                            tracing::debug!(%error, "branch rules not read");
                            Read::Failed
                        }
                    }
                })
                .await;
            this.update(cx, |this, cx| {
                if this.session.read(cx).account(&account).is_none() {
                    // The account that asked is gone: its answer is not shown either.
                    this.entries.remove(&done);
                    cx.notify();
                    return;
                }
                this.clock += 1;
                let used = this.clock;
                let known = match (read, shown) {
                    (Read::Fresh(rules), _) => Some(Arc::new(rules)),
                    (Read::NotModified | Read::Failed, Some(shown)) => Some(shown),
                    (Read::NotModified, None) => None,
                    (Read::Failed, None) => {
                        this.entries.insert(done.clone(), Entry::Failed { used });
                        this.evict_entries();
                        cx.notify();
                        return;
                    }
                    (Read::Hidden, _) => {
                        this.hidden.insert(done.0.clone());
                        None
                    }
                };
                match known {
                    Some(rules) => {
                        this.entries.insert(done, Entry::Known { rules, used });
                        this.evict_entries();
                    }
                    None => {
                        this.entries.remove(&done);
                    }
                }
                cx.notify();
            })
            .ok();
        });
        self.entries.insert(
            key,
            Entry::Loading {
                shown: None,
                _task: task,
            },
        );
    }

    /// Records that `repo` is read with `account` from now on; when another account read it
    /// before, forgets what that one learnt (its rules, a 404 or 403, failures) and drops its
    /// reads in flight.
    fn read_with(&mut self, repo: &RepoKey, account: &AccountKey) {
        self.clock += 1;
        let used = self.clock;
        if let Some((reader, stamp)) = self.readers.get_mut(repo)
            && reader == account
        {
            *stamp = used;
            return;
        }
        self.readers.insert(repo.clone(), (account.clone(), used));
        self.hidden.remove(repo);
        self.entries.retain(|(known, _), _| known != repo);
        self.evict_repos(repo);
    }

    /// Drops the least recently used settled entries past [`BRANCH_RULES_CAPACITY`].
    fn evict_entries(&mut self) {
        while self.entries.len() > BRANCH_RULES_CAPACITY {
            let Some(oldest) = self
                .entries
                .iter()
                .filter_map(|(key, entry)| Some((entry.settled_used()?, key)))
                .min_by_key(|(used, _)| *used)
                .map(|(_, key)| key.clone())
            else {
                break;
            };
            self.entries.remove(&oldest);
        }
    }

    /// Drops the least recently used repository markers past [`BRANCH_RULES_REPOS`], keeping
    /// `keep` and any repository with an active `Loading` read.
    fn evict_repos(&mut self, keep: &RepoKey) {
        while self.readers.len() > BRANCH_RULES_REPOS {
            let Some(oldest) = self
                .readers
                .iter()
                .filter(|(repo, _)| {
                    *repo != keep
                        && !self.entries.iter().any(|((known, _), entry)| {
                            known == *repo && entry.settled_used().is_none()
                        })
                })
                .min_by_key(|(_, (_, used))| *used)
                .map(|(repo, _)| repo.clone())
            else {
                break;
            };
            self.readers.remove(&oldest);
            self.hidden.remove(&oldest);
            self.entries.retain(|(known, _), _| known != &oldest);
        }
    }
}

/// Whether `error` says the rules are not this account's to read.
fn is_hidden(error: &ApiError) -> bool {
    match error {
        ApiError::NotFound => true,
        ApiError::Http { status, .. } => status.as_u16() == 403,
        _ => false,
    }
}

/// The cache key of a branch's rules as `account` read them: the URL asked, with the
/// account's login as a fragment (no request carries one), so accounts never share an answer
/// or its ETag.
fn rules_key(host: &str, repo: &RepoRef, branch: &str, account: &AccountKey) -> String {
    format!(
        "{}repos/{}/{}/rules/branches/{branch}#{}",
        api_root(host),
        repo.owner,
        repo.name,
        account.login
    )
}

/// The cached rules and their ETag, if a readable answer is cached. Blocking.
fn read_cached(cache: &CacheDb, key: &str) -> Option<(Option<String>, BranchRules)> {
    let cached = match cache.get_response(key) {
        Ok(cached) => cached?,
        Err(error) => {
            tracing::warn!(%error, "could not read the cached branch rules");
            return None;
        }
    };
    let rules = BranchRules::from_body(&cached.body?).ok()?;
    Some((cached.etag, rules))
}

/// Replaces a cached answer by a record without a body, so the next run starts from nothing.
/// Blocking.
fn forget(cache: &CacheDb, key: &str) {
    let gone = CachedResponse {
        etag: None,
        last_modified: None,
        fetched_at: chrono::Utc::now(),
        status: 404,
        body: None,
    };
    if let Err(error) = cache.put_response(key, &gone) {
        tracing::warn!(%error, "could not clear the cached branch rules");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn branch_rules_cache_keys_isolate_accounts() {
        let repo = RepoRef::new("acme", "secret");
        let a = AccountKey {
            host: "github.com".into(),
            login: "alice".into(),
        };
        let b = AccountKey {
            host: "github.com".into(),
            login: "bob".into(),
        };
        assert_ne!(
            rules_key("github.com", &repo, "main", &a),
            rules_key("github.com", &repo, "main", &b)
        );
    }

    #[gpui::test]
    fn branch_rules_eviction_caps_settled_entries_and_repos(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let paths = lycoris_store::Paths::under(dir.path());
        let cache = Arc::new(CacheDb::open(&paths).unwrap());
        let notices = cx.new(|_| crate::NoticeCenter::new());
        let transport =
            Arc::new(lycoris_github::ReplayTransport::from_json(r#"{"exchanges":[]}"#).unwrap());
        let session = cx.new(|cx| {
            Session::new(
                crate::SessionServices {
                    secrets: Arc::new(lycoris_store::MemoryStore::new()),
                    transport,
                    gh: Arc::new(crate::GhCliCommand),
                },
                notices,
                cx,
            )
        });
        let activity = cx.new(|_| WindowActivity::new());
        let rules = cx.new(|_| BranchRulesCache::new(session, cache, activity));
        rules.update(cx, |this, _| {
            let repo = ("github.com".to_owned(), RepoRef::new("o", "r"));
            for idx in 0..(BRANCH_RULES_CAPACITY + 30) {
                this.clock += 1;
                let used = this.clock;
                this.entries.insert(
                    (repo.clone(), format!("branch-{idx}")),
                    Entry::Failed { used },
                );
            }
            this.evict_entries();
            assert_eq!(this.entries.len(), BRANCH_RULES_CAPACITY);
            assert!(!this.entries.contains_key(&(repo, "branch-0".to_owned())));

            let acct = AccountKey {
                host: "github.com".into(),
                login: "alice".into(),
            };
            for idx in 0..(BRANCH_RULES_REPOS + 20) {
                let rk = (
                    "github.com".to_owned(),
                    RepoRef::new("o", format!("repo-{idx}")),
                );
                this.read_with(&rk, &acct);
            }
            assert_eq!(this.readers.len(), BRANCH_RULES_REPOS);
        });
    }
}
