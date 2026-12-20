//! The debounce window that turns a burst of watcher events into one scoped refresh.
//!
//! Pure state with explicit timestamps, so the timing rules are tested without an executor;
//! [`RepositoryModel`](crate::RepositoryModel) drives it with the GPUI executor's clock and
//! timer.

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::{RefreshScope, WatchEvent};

/// Quiet time after the last event before the refresh runs.
pub(crate) const TRAILING: Duration = Duration::from_millis(150);

/// Longest time an event waits, however long the burst lasts.
pub(crate) const MAX_LATENCY: Duration = Duration::from_secs(1);

/// More distinct changed paths than this in one window refresh everything: classifying them
/// one by one would cost more than a full status, and a burst that large is usually a
/// checkout or a build tool rewriting the tree.
pub(crate) const FULL_REFRESH_PATHS: usize = 500;

/// Events collected since the last flush.
#[derive(Debug, Default)]
pub(crate) struct Debounce {
    pending: Option<Window>,
}

#[derive(Debug)]
struct Window {
    scope: RefreshScope,
    /// Distinct changed paths, collected only until there are more than
    /// [`FULL_REFRESH_PATHS`]: then the window refreshes everything and stops counting, so a
    /// build rewriting a million files does not hold a million paths.
    paths: HashSet<PathBuf>,
    /// The window refreshes everything: an overflow, or too many paths.
    full: bool,
    first_at: Instant,
    last_at: Instant,
}

impl Debounce {
    /// Adds one event received at `now`. Returns whether the window now holds anything to
    /// refresh (events that invalidate nothing are dropped).
    pub(crate) fn record(&mut self, event: WatchEvent, now: Instant) -> bool {
        let (scope, paths, overflowed) = match event {
            WatchEvent::Changed(changes) => {
                let scope = changes
                    .iter()
                    .fold(RefreshScope::EMPTY, |scope, (_, invalidation)| {
                        scope | RefreshScope::from(*invalidation)
                    });
                if scope.is_empty() {
                    return self.pending.is_some();
                }
                let paths = changes.into_iter().map(|(path, _)| path).collect();
                (scope, paths, false)
            }
            WatchEvent::Overflow => (RefreshScope::ALL, Vec::new(), true),
            WatchEvent::WatchLimitReached => return self.pending.is_some(),
        };
        let window = self.pending.get_or_insert_with(|| Window {
            scope: RefreshScope::EMPTY,
            paths: HashSet::new(),
            full: false,
            first_at: now,
            last_at: now,
        });
        window.scope = window.scope | scope;
        window.full |= overflowed;
        if !window.full {
            window.paths.extend(paths);
            if window.paths.len() > FULL_REFRESH_PATHS {
                window.full = true;
                window.paths = HashSet::new();
            }
        }
        window.last_at = now;
        true
    }

    /// When the pending window is due: [`TRAILING`] after its last event, but never later
    /// than [`MAX_LATENCY`] after its first.
    pub(crate) fn deadline(&self) -> Option<Instant> {
        self.pending
            .as_ref()
            .map(|window| (window.last_at + TRAILING).min(window.first_at + MAX_LATENCY))
    }

    /// Ends the window and returns what to refresh: everything after an overflow or more
    /// than [`FULL_REFRESH_PATHS`] paths, otherwise the union of the events' scopes.
    pub(crate) fn take(&mut self) -> Option<RefreshScope> {
        self.pending.take().map(|window| {
            if window.full {
                RefreshScope::ALL
            } else {
                window.scope
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use lycoris_git::Invalidation;

    use super::*;

    fn changed(path: &str, invalidation: Invalidation) -> WatchEvent {
        WatchEvent::Changed(vec![(Path::new(path).to_owned(), invalidation)])
    }

    #[test]
    fn the_deadline_trails_the_last_event_up_to_the_maximum_latency() {
        let start = Instant::now();
        let mut debounce = Debounce::default();
        assert_eq!(debounce.deadline(), None);

        debounce.record(changed("/r/a", Invalidation::Status), start);
        assert_eq!(debounce.deadline(), Some(start + TRAILING));

        let later = start + Duration::from_millis(100);
        debounce.record(changed("/r/b", Invalidation::Status), later);
        assert_eq!(debounce.deadline(), Some(later + TRAILING));

        let much_later = start + Duration::from_millis(950);
        debounce.record(changed("/r/c", Invalidation::Status), much_later);
        assert_eq!(debounce.deadline(), Some(start + MAX_LATENCY));
    }

    #[test]
    fn a_window_refreshes_the_union_of_its_scopes() {
        let now = Instant::now();
        let mut debounce = Debounce::default();
        debounce.record(changed("/r/.git/refs/stash", Invalidation::Stash), now);
        debounce.record(changed("/r/.git/config", Invalidation::Config), now);
        assert_eq!(
            debounce.take(),
            Some(
                RefreshScope::from(Invalidation::Stash) | RefreshScope::from(Invalidation::Config)
            )
        );
        assert_eq!(debounce.take(), None);
    }

    #[test]
    fn events_that_invalidate_nothing_open_no_window() {
        let mut debounce = Debounce::default();
        assert!(!debounce.record(
            changed("/r/.git/objects/ab", Invalidation::None),
            Instant::now()
        ));
        assert!(!debounce.record(WatchEvent::WatchLimitReached, Instant::now()));
        assert_eq!(debounce.deadline(), None);
        assert_eq!(debounce.take(), None);
    }

    #[test]
    fn too_many_paths_or_an_overflow_refresh_everything() {
        let now = Instant::now();
        let mut debounce = Debounce::default();
        let paths = (0..FULL_REFRESH_PATHS)
            .map(|i| (PathBuf::from(format!("/r/f{i}")), Invalidation::Status))
            .collect();
        debounce.record(WatchEvent::Changed(paths), now);
        // The same path again does not count twice.
        debounce.record(changed("/r/f0", Invalidation::Status), now);
        assert_eq!(
            debounce.take(),
            Some(RefreshScope::from(Invalidation::Status))
        );

        let paths = (0..=FULL_REFRESH_PATHS)
            .map(|i| (PathBuf::from(format!("/r/f{i}")), Invalidation::Status))
            .collect();
        debounce.record(WatchEvent::Changed(paths), now);
        assert_eq!(debounce.take(), Some(RefreshScope::ALL));

        debounce.record(WatchEvent::Overflow, now);
        assert_eq!(debounce.take(), Some(RefreshScope::ALL));
    }
}
