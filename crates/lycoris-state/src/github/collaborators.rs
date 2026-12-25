//! [`Collaborators`]: the people who can be asked to review a repository's pull requests,
//! cached on disk and refreshed from GitHub once per run per repository.
//!
//! Two features read them: the reviewer picker of the create-pull-request dialog and
//! the co-author suggestions of the commit composer. Both want an answer at once,
//! so [`Collaborators::load`] answers with the cached list when there is one and refreshes it
//! behind; with nothing cached it answers when GitHub does. GraphQL has no ETags, so a
//! repository's list is fetched at most once per run; [`Collaborators::search`] asks GitHub
//! for names beyond the first page as the user types and caches nothing.

use std::collections::HashMap;
use std::sync::Arc;

use futures::channel::oneshot;
use gpui::{App, AppContext as _, Context, Entity, Task};
use lycoris_github::{RepoRef, UserSummary};
use lycoris_store::{AccountKey, CacheDb, CachedResponse};
use serde::{Deserialize, Serialize};

use crate::session::Session;
use crate::sync::{api_root, put_response};

/// Maximum settled repository collaborator lists kept in memory.
const COLLABORATORS_CAPACITY: usize = 64;

/// One repository on one host (case-folded).
type RepoKey = (String, RepoRef);

fn repo_key(host: &str, repo: &RepoRef) -> RepoKey {
    (
        host.to_owned(),
        RepoRef::new(
            repo.owner.to_ascii_lowercase(),
            repo.name.to_ascii_lowercase(),
        ),
    )
}

/// What is known about one repository's collaborators for its current account.
#[derive(Default)]
struct Entry {
    users: Vec<UserSummary>,
    /// GitHub answered this run (or the refresh failed; it is not retried until the next run).
    refreshed: bool,
    /// Callers waiting for the first answer while nothing was cached.
    waiters: Vec<oneshot::Sender<Vec<UserSummary>>>,
    /// The cache read and refresh in flight.
    task: Option<Task<()>>,
    /// The account that read `users`; a different account drops this entry so cached lists
    /// never leak across accounts.
    reader: Option<AccountKey>,
    /// Last-use stamp for LRU eviction.
    used: u64,
}

impl Entry {
    fn is_settled(&self) -> bool {
        self.task.is_none() && self.waiters.is_empty()
    }
}

/// The collaborator lists of every repository asked for this run. One per app, bounded to
/// `COLLABORATORS_CAPACITY` settled repositories and isolated per account.
pub struct Collaborators {
    session: Entity<Session>,
    cache: Arc<CacheDb>,
    entries: HashMap<RepoKey, Entry>,
    clock: u64,
}

impl std::fmt::Debug for Collaborators {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Collaborators")
            .field("repositories", &self.entries.len())
            .finish_non_exhaustive()
    }
}

impl Collaborators {
    /// An empty cache over `cache`, asking GitHub through `session`'s accounts.
    pub fn new(session: Entity<Session>, cache: Arc<CacheDb>) -> Collaborators {
        Collaborators {
            session,
            cache,
            entries: HashMap::new(),
            clock: 0,
        }
    }

    /// The collaborators known for `repo` on `host` right now (possibly none). A list read by
    /// another account than the one `repo` is bound to now is not shown: after the binding
    /// changes, nothing is shown until [`Collaborators::load`] has read the new account's.
    pub fn users<'a>(&'a self, host: &str, repo: &RepoRef, cx: &App) -> &'a [UserSummary] {
        let Some(entry) = self.entries.get(&repo_key(host, repo)) else {
            return &[];
        };
        let account = self.session.read(cx).account_for_hosted(host, repo);
        if entry.reader.as_ref() != account.map(|account| &account.key) {
            return &[];
        }
        entry.users.as_slice()
    }

    /// The collaborators of `repo` on `host`: at once when they are known or cached, else
    /// when GitHub answers. The first call of a run also refreshes the list from GitHub (the
    /// entity notifies when it changes). Without an account for `host` the answer is empty
    /// (cached lists are kept per account so one account never reads another's); a failed
    /// request answers what was cached for that account.
    pub fn load(
        &mut self,
        host: &str,
        repo: &RepoRef,
        cx: &mut Context<'_, Self>,
    ) -> Task<Vec<UserSummary>> {
        let key = repo_key(host, repo);
        let account = self
            .session
            .read(cx)
            .account_for_hosted(host, repo)
            .map(|account| account.key.clone());
        let Some(account) = account else {
            self.entries.remove(&key);
            return Task::ready(Vec::new());
        };
        if self
            .entries
            .get(&key)
            .is_some_and(|entry| entry.reader.as_ref() != Some(&account))
        {
            self.entries.remove(&key);
        }
        self.clock += 1;
        let used = self.clock;
        let entry = self.entries.entry(key.clone()).or_insert_with(|| Entry {
            reader: Some(account.clone()),
            used,
            ..Entry::default()
        });
        entry.used = used;
        if entry.refreshed || !entry.users.is_empty() {
            return Task::ready(entry.users.clone());
        }
        let (sender, receiver) = oneshot::channel();
        entry.waiters.push(sender);
        if entry.task.is_none() {
            let task = self.refresh(key.clone(), repo.clone(), account, cx);
            if let Some(entry) = self.entries.get_mut(&key) {
                entry.task = Some(task);
            }
        }
        self.evict_settled(&key);
        cx.background_spawn(async move { receiver.await.unwrap_or_default() })
    }

    /// Up to 20 collaborators of `repo` whose login or name matches `query`, asked of GitHub
    /// (not cached). Empty without an account or when the request fails.
    pub fn search(
        &self,
        host: &str,
        repo: &RepoRef,
        query: &str,
        cx: &mut Context<'_, Self>,
    ) -> Task<Vec<UserSummary>> {
        // The repository's own account: a private repository may be visible only
        // to the account it is bound to.
        let Some(client) = self.session.read(cx).client_for_hosted(host, repo) else {
            return Task::ready(Vec::new());
        };
        let (repo, query) = (repo.clone(), query.to_owned());
        cx.background_spawn(async move {
            client
                .collaborators(&repo, &query)
                .await
                .unwrap_or_else(|error| {
                    tracing::debug!(%error, "searching collaborators failed");
                    Vec::new()
                })
        })
    }

    /// Reads the cached list, answers the waiters with it when it has anyone, then asks
    /// GitHub and stores the answer.
    fn refresh(
        &self,
        key: RepoKey,
        asked: RepoRef,
        account: AccountKey,
        cx: &mut Context<'_, Self>,
    ) -> Task<()> {
        let cache = self.cache.clone();
        let cache_key = collaborators_key(&key.0, &key.1, &account);
        let client = self.session.read(cx).client_for_hosted(&key.0, &asked);
        let since = super::logs::clears(cx);
        cx.spawn(async move |this, cx| {
            let reader = cache.clone();
            let read_key = cache_key.clone();
            let cached = cx
                .background_spawn(async move { read_cached(&reader, &read_key) })
                .await;
            let alive = this.update(cx, |this, cx| {
                if !cached.is_empty() {
                    this.answer(&key, &account, cached, false, cx);
                }
            });
            if alive.is_err() {
                return;
            }
            let fetched = match client {
                Some(client) => match client.collaborators(&asked, "").await {
                    Ok(users) => Some(users),
                    Err(error) => {
                        tracing::warn!(repo = %asked, %error, "listing collaborators failed");
                        None
                    }
                },
                None => None,
            };
            // Not after signing out, which cleared the cache of what the account could see.
            if let Some(users) = &fetched
                && cx.update(|cx| super::logs::clears(cx) == since)
            {
                let stored: Vec<StoredUser> = users.iter().map(StoredUser::from).collect();
                if let Ok(body) = serde_json::to_vec(&stored) {
                    cx.background_spawn(
                        async move { put_response(&cache, &cache_key, None, body) },
                    )
                    .await;
                }
            }
            let _ = this.update(cx, |this, cx| {
                if this
                    .entries
                    .get(&key)
                    .is_some_and(|entry| entry.reader.as_ref() != Some(&account))
                {
                    return;
                }
                // The entry is this account's (checked above): a failed request keeps it.
                let users = fetched.unwrap_or_else(|| {
                    this.entries
                        .get(&key)
                        .map_or_default(|entry| entry.users.clone())
                });
                this.answer(&key, &account, users, true, cx);
                if let Some(entry) = this.entries.get_mut(&key) {
                    entry.task = None;
                }
                this.evict_settled(&key);
            });
        })
    }

    /// Records `users` for `key`, answers every waiting caller and notifies.
    fn answer(
        &mut self,
        key: &RepoKey,
        account: &AccountKey,
        users: Vec<UserSummary>,
        refreshed: bool,
        cx: &mut Context<'_, Self>,
    ) {
        self.clock += 1;
        let used = self.clock;
        let Some(entry) = self.entries.get_mut(key) else {
            return;
        };
        if entry.reader.as_ref() != Some(account) {
            return;
        }
        entry.users = users;
        entry.refreshed |= refreshed;
        entry.used = used;
        for waiter in entry.waiters.drain(..) {
            // A caller that stopped waiting dropped its receiver; nothing to tell it.
            let _ = waiter.send(entry.users.clone());
        }
        cx.notify();
    }

    /// Drops the least recently used settled entries beyond [`COLLABORATORS_CAPACITY`].
    fn evict_settled(&mut self, keep: &RepoKey) {
        while self.entries.len() > COLLABORATORS_CAPACITY {
            let Some(oldest) = self
                .entries
                .iter()
                .filter(|(key, entry)| *key != keep && entry.is_settled())
                .min_by_key(|(_, entry)| entry.used)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            self.entries.remove(&oldest);
        }
    }
}

/// The cache key of a repository's collaborator list as `account` read it: the URL with the
/// account's login as a fragment, so accounts never share an answer.
fn collaborators_key(host: &str, repo: &RepoRef, account: &AccountKey) -> String {
    format!(
        "{}repos/{}/{}/assignees#{}",
        api_root(host),
        repo.owner,
        repo.name,
        account.login
    )
}

/// A cached [`UserSummary`]. GraphQL answers carry no validator, so the list is cached in
/// this shape rather than as a raw body.
#[derive(Serialize, Deserialize)]
struct StoredUser {
    login: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    avatar_url: String,
}

impl From<&UserSummary> for StoredUser {
    fn from(user: &UserSummary) -> StoredUser {
        StoredUser {
            login: user.login.clone(),
            id: user.id,
            name: user.name.clone(),
            avatar_url: user.avatar_url.clone(),
        }
    }
}

impl From<StoredUser> for UserSummary {
    fn from(stored: StoredUser) -> UserSummary {
        UserSummary {
            login: stored.login,
            id: stored.id,
            name: stored.name,
            avatar_url: stored.avatar_url,
        }
    }
}

/// The cached list, or nothing. Blocking.
fn read_cached(cache: &CacheDb, key: &str) -> Vec<UserSummary> {
    let body = match cache.get_response(key) {
        Ok(Some(CachedResponse {
            body: Some(body), ..
        })) => body,
        Ok(_) => return Vec::new(),
        Err(error) => {
            tracing::warn!(%error, "could not read the cached collaborators");
            return Vec::new();
        }
    };
    match serde_json::from_slice::<Vec<StoredUser>>(&body) {
        Ok(stored) => stored.into_iter().map(UserSummary::from).collect(),
        Err(error) => {
            tracing::warn!(%error, "the cached collaborators are unreadable");
            Vec::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collaborators_cache_keys_isolate_accounts() {
        let repo = RepoRef::new("acme", "secret");
        let alice = AccountKey {
            host: "github.com".into(),
            login: "alice".into(),
        };
        let bob = AccountKey {
            host: "github.com".into(),
            login: "bob".into(),
        };
        assert_ne!(
            collaborators_key("github.com", &repo, &alice),
            collaborators_key("github.com", &repo, &bob)
        );
    }

    #[gpui::test]
    fn collaborators_eviction_caps_settled_repositories(cx: &mut gpui::TestAppContext) {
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
        let collabs = cx.new(|_| Collaborators::new(session, cache));
        collabs.update(cx, |this, _| {
            let keep = ("github.com".to_owned(), RepoRef::new("o", "keep"));
            for idx in 0..(COLLABORATORS_CAPACITY + 20) {
                this.clock += 1;
                let key = (
                    "github.com".to_owned(),
                    RepoRef::new("o", format!("repo-{idx}")),
                );
                this.entries.insert(
                    key,
                    Entry {
                        refreshed: true,
                        used: this.clock,
                        ..Entry::default()
                    },
                );
            }
            this.evict_settled(&keep);
            assert_eq!(this.entries.len(), COLLABORATORS_CAPACITY);
            assert!(
                !this
                    .entries
                    .contains_key(&("github.com".to_owned(), RepoRef::new("o", "repo-0")))
            );
        });
    }
}
