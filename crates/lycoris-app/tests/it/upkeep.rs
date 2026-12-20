//! Upkeep while the app runs (`maintenance`): the GitHub cache is evicted every day, not only
//! at start.

use chrono::{TimeDelta, Utc};
use gpui::TestAppContext;
use lycoris_app::maintenance::{CACHE_EVICTION_INTERVAL, evict_cache_daily};
use lycoris_store::SyncState;

use crate::support::{TestApp, app_state};

/// A sync state last synced `days` ago, by the wall clock eviction reads.
fn synced_days_ago(days: i64) -> SyncState {
    SyncState {
        cursor: None,
        etag: Some("W/\"old\"".to_owned()),
        last_modified: None,
        synced_at: Utc::now() - TimeDelta::days(days),
    }
}

/// An app left running for days used to evict only at start, so rows past their age stayed
/// until the next launch.
#[gpui::test]
fn the_cache_is_evicted_every_day_while_the_app_runs(cx: &mut TestAppContext) {
    let (_app, cx) = TestApp::new(cx);
    let cache = app_state(cx, |state, _| state.github.cache.clone());
    cx.update(|_, cx| evict_cache_daily(cx));
    cache
        .set_sync_state("pull:first", &synced_days_ago(120))
        .unwrap();
    cache
        .set_sync_state("pull:recent", &synced_days_ago(1))
        .unwrap();
    cx.run_until_parked();
    assert!(
        cache.sync_state("pull:first").unwrap().is_some(),
        "nothing is evicted before a day has passed"
    );

    cx.executor().advance_clock(CACHE_EVICTION_INTERVAL);
    cx.run_until_parked();
    assert_eq!(
        cache.sync_state("pull:first").unwrap(),
        None,
        "evicted after a day"
    );
    assert!(
        cache.sync_state("pull:recent").unwrap().is_some(),
        "recent rows stay"
    );

    cache
        .set_sync_state("pull:second", &synced_days_ago(120))
        .unwrap();
    cx.executor().advance_clock(CACHE_EVICTION_INTERVAL);
    cx.run_until_parked();
    assert_eq!(
        cache.sync_state("pull:second").unwrap(),
        None,
        "and again the next day"
    );
}
