//! [`CommitPulls`]: the pull requests a commit belongs to, for History's commit page.
//!
//! # Where an answer comes from
//!
//! 1. The commit's message, read by the view: a subject ending in `(#123)` or a
//!    `Merge pull request #123 from …` names its pull request, and nothing is asked.
//! 2. Memory: the answers for the last [`COMMIT_PULLS_CAPACITY`] commits, least recently
//!    used dropped first. A commit's pull requests can change (a branch gets its pull
//!    request later), so an answer lasts for the run, not on disk, and "none" only for
//!    a few minutes. Everything is forgotten when another account answers from now on: a
//!    repository the old one could not see reads as "none".
//! 3. GitHub: one REST read per commit (then only as above) ([`lycoris_github::Client::commit_pulls`]),
//!    started by [`CommitPulls::load`]. A failed request (offline, rate limit) is not kept,
//!    so showing the commit again asks again.
//!
//! The view calls [`CommitPulls::load`] only once a commit has stayed selected for a moment,
//! so arrowing through History asks nothing.
//!
//! # Threading
//!
//! The model lives on the UI thread; requests run on the background executor through the
//! account's `Client`. One per app.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{AppContext as _, Context, Entity, EventEmitter, Subscription, Task};
use lycoris_git::{Oid, RemoteRepo};
use lycoris_github::{CommitPull, RepoRef};
use lycoris_store::AccountKey;

use super::hovercards::Recent;
use crate::session::{Session, SessionEvent};

/// How many commits' answers are remembered.
pub const COMMIT_PULLS_CAPACITY: usize = 256;

/// How long "no pull requests" stands before showing the commit again asks again: it may have
/// been pushed, and its branch got its pull request, meanwhile.
const NONE_FOR: Duration = Duration::from_mins(5);

/// A commit's address: host, repository (lower case), commit.
type Key = (String, RepoRef, Oid);

fn key(repo: &RemoteRepo, oid: Oid) -> Key {
    (
        repo.host.clone(),
        RepoRef::new(
            repo.owner.to_ascii_lowercase(),
            repo.name.to_ascii_lowercase(),
        ),
        oid,
    )
}

/// The answers were forgotten: other accounts are signed in or chosen now. Whoever shows a
/// commit asks again ([`CommitPulls::load`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommitPullsForgotten;

impl EventEmitter<CommitPullsForgotten> for CommitPulls {}

/// What is known this run about which pull requests contain which commits.
pub struct CommitPulls {
    session: Entity<Session>,
    /// The answers and when they came.
    known: Recent<Key, (Arc<[CommitPull]>, Instant)>,
    loading: HashMap<Key, Task<()>>,
    /// The accounts the answers were read with.
    accounts: Vec<AccountKey>,
    _session: Subscription,
}

impl std::fmt::Debug for CommitPulls {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CommitPulls")
            .field("loading", &self.loading.len())
            .finish_non_exhaustive()
    }
}

impl CommitPulls {
    /// Nothing known yet; reads go through `session`'s accounts.
    pub fn new(session: Entity<Session>, cx: &mut Context<'_, Self>) -> CommitPulls {
        let subscription = cx.subscribe(&session, |this, session, event, cx| {
            let accounts = account_keys(session.read(cx));
            if accounts != this.accounts || matches!(event, SessionEvent::BindingsChanged(_)) {
                this.accounts = accounts;
                this.known = Recent::new(COMMIT_PULLS_CAPACITY);
                this.loading.clear();
                cx.emit(CommitPullsForgotten);
                cx.notify();
            }
        });
        CommitPulls {
            accounts: account_keys(session.read(cx)),
            _session: subscription,
            session,
            known: Recent::new(COMMIT_PULLS_CAPACITY),
            loading: HashMap::new(),
        }
    }

    /// The pull requests that contain commit `oid` of `repo`, as far as memory knows:
    /// `None` when GitHub was never asked (or has not answered yet), an empty list when it
    /// said there are none.
    pub fn known(&self, repo: &RemoteRepo, oid: Oid) -> Option<Arc<[CommitPull]>> {
        let (pulls, _) = self.known.peek(&key(repo, oid))?;
        Some(pulls.clone())
    }

    /// Whether a read for commit `oid` of `repo` is in flight.
    pub fn is_loading(&self, repo: &RemoteRepo, oid: Oid) -> bool {
        self.loading.contains_key(&key(repo, oid))
    }

    /// Asks GitHub which pull requests contain commit `oid` of `repo`, unless memory has the
    /// answer, a read for it is in flight, or the host has no account. The entity notifies
    /// when the read ends; [`CommitPulls::known`] then has the answer unless it failed.
    pub fn load(&mut self, repo: &RemoteRepo, oid: Oid, cx: &mut Context<'_, Self>) {
        let key = key(repo, oid);
        if let Some((pulls, read_at)) = self.known.peek(&key) {
            let age = cx.background_executor().now() - *read_at;
            if !pulls.is_empty() || age < NONE_FOR {
                self.known.touch(&key);
                return;
            }
        }
        if self.loading.contains_key(&key) {
            return;
        }
        let Some(client) = self.session.read(cx).client_for_repo(repo) else {
            return;
        };
        let asked = RepoRef::new(repo.owner.clone(), repo.name.clone());
        let sha = oid.to_string();
        let read = cx.background_spawn(async move { client.commit_pulls(&asked, &sha).await });
        let done = key.clone();
        let task = cx.spawn(async move |this, cx| {
            let answer = read.await;
            this.update(cx, |this, cx| {
                this.loading.remove(&done);
                match answer {
                    Ok(pulls) => {
                        let read_at = cx.background_executor().now();
                        this.known.insert(done, (pulls.into(), read_at));
                    }
                    Err(error) => tracing::debug!(%error, "commit pull requests not read"),
                }
                cx.notify();
            })
            .ok();
        });
        self.loading.insert(key, task);
    }
}

fn account_keys(session: &Session) -> Vec<AccountKey> {
    let accounts = session.accounts();
    accounts
        .into_iter()
        .map(|account| account.key.clone())
        .collect()
}
