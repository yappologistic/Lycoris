//! Warm caches: reading a scope's cached value ahead of the screen that shows it, so its first
//! visit draws from the first frame instead of waiting for the cache read.
//!
//! The app calls [`warm_list_scopes`] (or [`warm_scope`] per scope) once start-up is done and
//! the first frame is idle. Each call reads the cache on the background executor and keeps the
//! value in a small global table, keyed by the scope's sync key. The next
//! [`ScopeSync::new`](crate::ScopeSync::new) of the same scope takes the value out of the table
//! and starts with it, already loaded; it still revalidates when shown.
//!
//! The table stays small and never stale: it holds at most [`WARM_SCOPES`] values (the oldest
//! goes first), a value is taken by the first scope that uses it, and a scope that caches a
//! newer answer for the same key drops the table's copy, including one still being read (a
//! read that started before the newer answer is thrown away when it lands). Each value is read
//! together with the sync state that vouches for it, in the order that keeps them consistent
//! (state first; see the `scope` module docs). Signing out and "Clear cache" empty the table
//! ([`crate::clear_github_memory`]). Nothing here sends a request.
//!
//! ```no_run
//! # use gpui::App;
//! # use lycoris_git::RemoteRepo;
//! # use lycoris_github::RunFilter;
//! # use lycoris_state::{GitHubContext, warm_list_scopes};
//! # fn example(repo: RemoteRepo, github: GitHubContext, cx: &mut App) {
//! // Once the first frame is idle:
//! warm_list_scopes(&repo, RunFilter::default(), &github, cx).detach();
//! # }
//! ```

use std::any::Any;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use gpui::{App, AppContext as _, Global, Task};
use lycoris_git::RemoteRepo;
use lycoris_github::{RepoRef, RunFilter};
use lycoris_store::SyncState;

use crate::github::issues::{IssueListScope, IssueTab};
use crate::github::pull_list::{PullListScope, PullTab};
use crate::github::runs::RunListScope;
use crate::github::scope::{GitHubContext, GitHubScope, read_cached, sync_key_of};
use crate::sync::api_root;

/// The most values the table keeps; the oldest goes first.
pub const WARM_SCOPES: usize = 16;

/// A value read ahead, with the sync state that vouches for it.
struct Warmed<V> {
    value: Arc<V>,
    state: Option<SyncState>,
}

/// The values read ahead, oldest first, by sync key, and the reads still running. A GPUI
/// global.
#[derive(Default)]
struct WarmScopes {
    entries: VecDeque<(String, Box<dyn Any + Send>)>,
    /// The ticket of the latest read started for each key, until it lands or a newer answer
    /// for the key makes it stale ([`WarmScopes::forget`]). Holds only reads in flight.
    reading: HashMap<String, u64>,
    /// The next ticket.
    tickets: u64,
}

impl Global for WarmScopes {}

impl WarmScopes {
    /// A read of `key` starts: its ticket, which [`WarmScopes::finish`] needs.
    fn start(&mut self, key: &str) -> u64 {
        self.tickets = self.tickets.wrapping_add(1);
        self.reading.insert(key.to_owned(), self.tickets);
        self.tickets
    }

    /// The read of `key` with `ticket` landed with `value` (`None`: nothing cached). It is
    /// kept only if it is still the latest read of `key` and no newer answer was cached
    /// since it started; returns whether it was kept.
    fn finish(&mut self, key: String, ticket: u64, value: Option<Box<dyn Any + Send>>) -> bool {
        if self.reading.get(&key) != Some(&ticket) {
            return false;
        }
        self.reading.remove(&key);
        let Some(value) = value else {
            return false;
        };
        self.entries.retain(|(known, _)| *known != key);
        self.entries.push_back((key, value));
        while self.entries.len() > WARM_SCOPES {
            self.entries.pop_front();
        }
        true
    }

    fn take(&mut self, key: &str) -> Option<Box<dyn Any + Send>> {
        let index = self.entries.iter().position(|(known, _)| known == key)?;
        self.entries.remove(index).map(|(_, value)| value)
    }

    /// A newer answer for `key` was cached: its value and any read still running go.
    fn forget(&mut self, key: &str) {
        self.take(key);
        self.reading.remove(key);
    }

    /// Drops every value and running read of `host` (every host when `None`).
    fn clear(&mut self, host: Option<&str>) {
        match host {
            None => {
                self.entries.clear();
                self.reading.clear();
            }
            Some(host) => {
                let root = api_root(host);
                self.entries.retain(|(key, _)| !key.starts_with(&root));
                self.reading.retain(|key, _| !key.starts_with(&root));
            }
        }
    }
}

/// Reads `scope`'s cached value in the background and keeps it for the next
/// [`ScopeSync::new`](crate::ScopeSync::new) of the same scope. A scope with nothing cached
/// keeps nothing. Never blocks; the task may be detached.
pub fn warm_scope<S: GitHubScope>(scope: S, context: &GitHubContext, cx: &mut App) -> Task<()> {
    let key = sync_key_of(&scope);
    let ticket = cx.default_global::<WarmScopes>().start(&key);
    let cache = context.cache.clone();
    let state_key = key.clone();
    let read = cx.background_spawn(async move {
        let (value, state) = read_cached(&scope, &cache, &state_key, |_| true);
        value.map(|value| Warmed {
            value: Arc::new(value),
            state,
        })
    });
    cx.spawn(async move |cx| {
        let warmed = read.await;
        cx.update(|cx| {
            let value = warmed.map(|warmed| Box::new(warmed) as Box<dyn Any + Send>);
            cx.default_global::<WarmScopes>().finish(key, ticket, value);
        });
    })
}

/// Warms the default scope of each GitHub list screen for `repo`: the open pull requests, the
/// open issues and the runs listed with `runs` (the filter the Actions screen opens with).
/// Three cache reads, in the background; the Inbox needs none, as its scope lives from
/// start-up.
pub fn warm_list_scopes(
    repo: &RemoteRepo,
    runs: RunFilter,
    context: &GitHubContext,
    cx: &mut App,
) -> Task<()> {
    let tasks = [
        warm_scope(
            PullListScope::new(repo.clone(), PullTab::Open, ""),
            context,
            cx,
        ),
        warm_scope(
            IssueListScope::new(
                repo.host.clone(),
                RepoRef::new(&repo.owner, &repo.name),
                IssueTab::Open,
                "",
            ),
            context,
            cx,
        ),
        warm_scope(
            RunListScope {
                repo: repo.clone(),
                filter: runs,
            },
            context,
            cx,
        ),
    ];
    cx.spawn(async move |_| {
        futures::future::join_all(tasks).await;
    })
}

/// The value read ahead for `key`, taken out of the table, with its sync state.
pub(crate) fn take_warm<V: 'static>(
    key: &str,
    cx: &mut App,
) -> Option<(Arc<V>, Option<SyncState>)> {
    if !cx.has_global::<WarmScopes>() {
        return None;
    }
    let value = cx.global_mut::<WarmScopes>().take(key)?;
    if let Ok(warmed) = value.downcast::<Warmed<V>>() {
        Some((warmed.value, warmed.state))
    } else {
        debug_assert!(false, "a warmed value of another type under {key}");
        None
    }
}

/// Drops the value read ahead for `key`, if any, and any read of it still running: the cache
/// holds a newer one now.
pub(crate) fn forget_warm(key: &str, cx: &mut App) {
    if cx.has_global::<WarmScopes>() {
        cx.global_mut::<WarmScopes>().forget(key);
    }
}

/// Drops every value read ahead for `host` (every host when `None`), for signing out and
/// "Clear cache".
pub(crate) fn clear_warm(host: Option<&str>, cx: &mut App) {
    if cx.has_global::<WarmScopes>() {
        cx.global_mut::<WarmScopes>().clear(host);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn boxed(text: &str) -> Box<dyn Any + Send> {
        Box::new(text.to_owned())
    }

    fn taken(table: &mut WarmScopes, key: &str) -> Option<String> {
        table
            .take(key)
            .and_then(|value| value.downcast::<String>().ok())
            .map(|value| *value)
    }

    #[test]
    fn a_read_that_lands_after_a_newer_answer_is_thrown_away() {
        let mut table = WarmScopes::default();
        let ticket = table.start("k");
        // A scope cached a newer answer while the read was running.
        table.forget("k");
        assert!(!table.finish("k".to_owned(), ticket, Some(boxed("old"))));
        assert_eq!(taken(&mut table, "k"), None);
        assert!(table.reading.is_empty(), "nothing is left in flight");
    }

    #[test]
    fn only_the_latest_read_of_a_key_is_kept() {
        let mut table = WarmScopes::default();
        let first = table.start("k");
        let second = table.start("k");
        assert!(!table.finish("k".to_owned(), first, Some(boxed("first"))));
        assert!(table.finish("k".to_owned(), second, Some(boxed("second"))));
        assert_eq!(taken(&mut table, "k").as_deref(), Some("second"));
    }

    #[test]
    fn clearing_a_host_keeps_other_hosts_values() {
        let mut table = WarmScopes::default();
        let ours = format!("{}repos/a/b/pulls", api_root("github.com"));
        let theirs = format!("{}repos/a/b/pulls", api_root("ghe.example.com"));
        for key in [&ours, &theirs] {
            let ticket = table.start(key);
            table.finish(key.clone(), ticket, Some(boxed(key)));
        }
        let running = table.start(&format!("{}repos/a/b/issues", api_root("github.com")));
        table.clear(Some("github.com"));
        assert_eq!(taken(&mut table, &ours), None);
        assert_eq!(taken(&mut table, &theirs).as_deref(), Some(theirs.as_str()));
        let late = format!("{}repos/a/b/issues", api_root("github.com"));
        assert!(
            !table.finish(late, running, Some(boxed("late"))),
            "a read running at sign-out is dropped"
        );
    }
}
