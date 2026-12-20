//! Upkeep the desktop app runs out of the way of the first minute of work, and every day after.
//!
//! A minute after start, every open repository prunes the refs Lycoris keeps in it
//! (`RepositoryModel::prune_kept_refs`): undo entries Undo can no longer reach
//! and pull request heads fetched long ago. The jobs are quiet and queue behind the user's own.
//!
//! While the app runs, the GitHub cache is evicted once a day ([`evict_cache_daily`]); it is
//! also evicted once at start, by `AppState::new`.

use std::time::Duration;

use gpui::{App, AppContext as _};
use lycoris_state::RepoState;

use crate::AppState;

/// How long after start the upkeep waits.
pub const UPKEEP_DELAY: Duration = Duration::from_secs(60);

/// Prunes the kept refs of every open repository [`UPKEEP_DELAY`] from now.
pub fn prune_kept_refs_later(cx: &mut App) {
    let timer = cx.background_executor().timer(UPKEEP_DELAY);
    cx.spawn(async move |cx| {
        timer.await;
        cx.update(|cx| {
            let workspace = AppState::global(cx).workspace.clone();
            let models = workspace.read(cx).repositories().to_vec();
            let now = chrono::Utc::now();
            for model in models {
                if matches!(model.read(cx).state(), RepoState::Open) {
                    model.update(cx, |model, cx| model.prune_kept_refs(now, cx).detach());
                }
            }
        });
    })
    .detach();
}

/// How often the GitHub cache is evicted while the app runs, besides once at start
/// (`AppState::new`): an app left running for days in the background would otherwise keep job
/// logs and avatars past their budgets, and old rows, until the next launch.
pub const CACHE_EVICTION_INTERVAL: Duration = Duration::from_hours(24);

/// Evicts the GitHub cache ([`lycoris_store::CacheDb::evict`]) every
/// [`CACHE_EVICTION_INTERVAL`] for as long as the app runs, on the background executor; a
/// failure is logged and leaves the rows for the next pass.
pub fn evict_cache_daily(cx: &mut App) {
    let cache = AppState::global(cx).github.cache.clone();
    let executor = cx.background_executor().clone();
    cx.background_spawn(async move {
        loop {
            executor.timer(CACHE_EVICTION_INTERVAL).await;
            match cache.evict(chrono::Utc::now()) {
                Ok(evicted) => tracing::debug!(?evicted, "evicted old GitHub cache entries"),
                Err(error) => tracing::warn!(%error, "could not evict old GitHub cache entries"),
            }
        }
    })
    .detach();
}
