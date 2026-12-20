//! Watching a GitHub repository: Participating and @mentions (`UNSUBSCRIBED`), All
//! activity (`SUBSCRIBED`), or Ignore (`IGNORED`).
//!
//! Each repository's subscription state (`viewerSubscription`) and GraphQL node id are read
//! once per run when the Watch dialog first opens and cached in memory ([`cached`]), so subsequent
//! openings draw immediately in the first frame with zero GitHub requests. A change shows
//! in the click's frame and is sent even when the dialog closes first; the cache keeps only
//! what GitHub confirmed, so a refused change goes back to it, with an inline error.
//!
//! # Whose setting
//!
//! A watch setting belongs to an account, not to a repository: two accounts on one host each
//! have their own. The run cache is therefore keyed by the account as well as the repository,
//! and a dialog reads and writes as the account that answered for the repository when it
//! opened. After switching accounts the other account's setting is never shown; the new
//! account's is read once.
//!
//! # How it talks to GitHub
//!
//! The change goes through [`lycoris_state::GitHubWrites`] like every other write: serial per
//! account, counted against the budget, reported to the session, and listed under Settings
//! if it could not be sent and nobody saw why. The read is a single request made when the
//! dialog opens and kept for the run; a [`lycoris_state::ScopeSync`] scope would poll and
//! persist a value this dialog shows for a few seconds, so the read stays a one-off, and
//! tells the session how it went (online, offline, rate limited, signed out).
//!
//! GitHub's "Custom" notification levels (releases, issues, pull requests, discussions) are
//! not available through the public API, so the dialog offers an "Open on GitHub" link
//! instead.

mod dialog;

use std::collections::HashMap;
use std::rc::Rc;

use gpui::{App, Global, Window, actions};
use lycoris_git::RemoteRepo;
use lycoris_github::RepositorySubscription;
use lycoris_state::github_remote;
use lycoris_store::{AccountKey, RepoId};

pub use dialog::{Remedy, WatchDialog};

use crate::commands::{Availability, Category, Command, CommandRegistry};
use crate::navigation::in_main_window;
use crate::{AppState, Shell};

actions!(
    watch,
    [
        /// Opens the Watch dialog for the active repository ("Watch…").
        Open,
    ]
);

/// Each account's repository subscriptions for the current run.
#[derive(Debug, Default)]
struct WatchCache {
    entries: HashMap<CacheKey, RepositorySubscription>,
}

impl Global for WatchCache {}

/// Whose setting for which repository: the key of [`WatchCache`]. The repository's owner and
/// name compare without case, as GitHub's do; the host is the account's.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct CacheKey {
    account: AccountKey,
    owner: String,
    name: String,
}

impl CacheKey {
    fn new(account: &AccountKey, repo: &RemoteRepo) -> Self {
        Self {
            account: account.clone(),
            owner: repo.owner.to_ascii_lowercase(),
            name: repo.name.to_ascii_lowercase(),
        }
    }
}

/// Registers the "Watch…" action and command-palette entry.
pub(crate) fn init(cx: &mut App) {
    cx.on_action(|_: &Open, cx| {
        if let Some(repo) = active_watch_target(cx) {
            open_for_repo(repo, cx);
        }
    });
    let available = Availability::When(Rc::new(|_: &Window, cx: &App| {
        active_watch_target(cx).is_some()
    }));
    CommandRegistry::register(
        Command::new(Open, "Watch…", Category::Repository)
            .synonyms(&[
                "watch repository",
                "notifications",
                "subscribe",
                "unwatch",
                "ignore repository",
            ])
            .available(available),
        cx,
    );
}

/// Opens the Watch dialog for `repo` in the main window.
pub fn open_for_repo(repo: RemoteRepo, cx: &mut App) {
    in_main_window(cx, move |window, cx| {
        Shell::open_dialog(window, cx, |window, cx| WatchDialog::new(repo, window, cx));
    });
}

/// Opens the Watch dialog for the listed workspace repository `id`, when it has a GitHub remote
/// and a signed-in account for its host.
pub fn open_for_workspace_repo(id: RepoId, cx: &mut App) {
    if let Some(repo) = watch_target_for_id(id, cx) {
        open_for_repo(repo, cx);
    }
}

/// Whether repository `id` can be watched (it has a GitHub remote and a signed-in account).
pub fn can_watch_repo(id: RepoId, cx: &App) -> bool {
    watch_target_for_id(id, cx).is_some()
}

/// The account that answers for `repo` now: the one bound to it, or the host's.
pub(crate) fn account_for(repo: &RemoteRepo, cx: &App) -> Option<AccountKey> {
    AppState::global(cx)
        .session
        .read(cx)
        .account_for_repo(repo)
        .map(|account| account.key.clone())
}

/// The subscription to `repo` of the account that answers for it now, if already read this
/// run. `None` when nobody is signed in for it.
pub fn cached(repo: &RemoteRepo, cx: &App) -> Option<RepositorySubscription> {
    cached_for(&account_for(repo, cx)?, repo, cx)
}

/// `account`'s subscription to `repo`, if already read this run.
pub fn cached_for(
    account: &AccountKey,
    repo: &RemoteRepo,
    cx: &App,
) -> Option<RepositorySubscription> {
    cx.try_global::<WatchCache>()
        .and_then(|cache| cache.entries.get(&CacheKey::new(account, repo)).cloned())
}

/// Stores `account`'s `subscription` to `repo` in the run cache.
pub fn cache_put(
    account: &AccountKey,
    repo: &RemoteRepo,
    subscription: RepositorySubscription,
    cx: &mut App,
) {
    cx.default_global::<WatchCache>()
        .entries
        .insert(CacheKey::new(account, repo), subscription);
}

/// Clears the run cache (tests).
pub fn clear_cache(cx: &mut App) {
    if cx.has_global::<WatchCache>() {
        cx.global_mut::<WatchCache>().entries.clear();
    }
}

/// The GitHub repository of the active workspace repository, when a signed-in client exists
/// for it.
fn active_watch_target(cx: &App) -> Option<RemoteRepo> {
    let workspace = AppState::global(cx).workspace.read(cx);
    let active = workspace.active(cx)?;
    let id = active.read(cx).id;
    watch_target_for_id(id, cx)
}

/// The GitHub repository of workspace repository `id`, when a signed-in client exists for it.
fn watch_target_for_id(id: RepoId, cx: &App) -> Option<RemoteRepo> {
    let state = AppState::global(cx);
    let model = state.workspace.read(cx).repository(id, cx)?;
    let remote = model
        .read(cx)
        .snapshot()
        .and_then(|snapshot| github_remote(&snapshot.remotes))?;
    state.session.read(cx).client_for_repo(&remote)?;
    Some(remote)
}
