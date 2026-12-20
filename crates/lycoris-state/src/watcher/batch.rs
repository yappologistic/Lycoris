//! Coalescing on the watcher side: inotify events become one [`WatchEvent`] per repository
//! per [`BATCH_WINDOW`], not one per kernel event.
//!
//! A build writing fifty thousand files produces some ninety thousand inotify events.
//! Each used to cross to the UI thread as its own event; now `notify`'s thread only
//! classifies and appends to the repository's [`Pending`] batch, and the batch thread sends
//! what gathered once per window: each path once, and past [`FULL_REFRESH_PATHS`] distinct
//! paths a single [`WatchEvent::Overflow`] (the model refreshes everything at that size
//! anyway). Watch-set rescans the events ask for are sent once per batch too.

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use lycoris_git::Invalidation;
use parking_lot::{Condvar, Mutex};

use super::WatchEvent;
use super::debounce::FULL_REFRESH_PATHS;

/// How long events gather before the batch thread sends them: far below the model's own
/// 150 ms debounce, so the delay it adds is not noticed.
pub(super) const BATCH_WINDOW: Duration = Duration::from_millis(25);

/// What gathered for one repository since its last batch.
#[derive(Debug, Default)]
pub(super) struct Pending {
    changes: Vec<(PathBuf, Invalidation)>,
    seen: HashSet<PathBuf>,
    /// Anything may have changed: the kernel queue overflowed, or too many paths to list.
    overflow: bool,
    /// The repository's watch set must be recomputed.
    rescan: bool,
}

impl Pending {
    /// Adds classified changes; a path already in the batch is not added again.
    pub(super) fn add(&mut self, changes: Vec<(PathBuf, Invalidation)>) {
        if self.overflow {
            return;
        }
        for (path, invalidation) in changes {
            if self.seen.insert(path.clone()) {
                self.changes.push((path, invalidation));
            }
        }
        if self.seen.len() > FULL_REFRESH_PATHS {
            self.mark_overflow();
        }
    }

    /// Anything may have changed.
    pub(super) fn mark_overflow(&mut self) {
        self.overflow = true;
        self.changes = Vec::new();
        self.seen = HashSet::new();
    }

    /// Asks for a rescan with the next batch.
    pub(super) fn mark_rescan(&mut self) {
        self.rescan = true;
    }

    /// Ends the batch: the event to send (if any) and whether to rescan.
    pub(super) fn take(&mut self) -> (Option<WatchEvent>, bool) {
        let taken = std::mem::take(self);
        let event = if taken.overflow {
            Some(WatchEvent::Overflow)
        } else if taken.changes.is_empty() {
            None
        } else {
            Some(WatchEvent::Changed(taken.changes))
        };
        (event, taken.rescan)
    }
}

/// Wakes the batch thread when something is pending, and stops it.
#[derive(Debug, Default)]
pub(super) struct Signal {
    state: Mutex<SignalState>,
    wake: Condvar,
}

#[derive(Debug, Default)]
struct SignalState {
    pending: bool,
    stopped: bool,
}

impl Signal {
    /// Something was added to a batch.
    pub(super) fn notify(&self) {
        let mut state = self.state.lock();
        if !state.pending {
            state.pending = true;
            self.wake.notify_one();
        }
    }

    /// The watcher is shutting down: the batch thread ends.
    pub(super) fn stop(&self) {
        self.state.lock().stopped = true;
        self.wake.notify_one();
    }

    /// Blocks until something is pending, then waits out [`BATCH_WINDOW`] so the burst
    /// gathers, and clears the flag (events added from here on wake the next round). `false`
    /// once stopped.
    pub(super) fn wait_for_batch(&self) -> bool {
        let mut state = self.state.lock();
        while !state.pending && !state.stopped {
            self.wake.wait(&mut state);
        }
        // Nothing signals while `pending` is set, so this waits out the window unless the
        // watcher stops meanwhile.
        let deadline = Instant::now() + BATCH_WINDOW;
        while !state.stopped && Instant::now() < deadline {
            self.wake.wait_until(&mut state, deadline);
        }
        state.pending = false;
        !state.stopped
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    fn change(path: &str) -> (PathBuf, Invalidation) {
        (Path::new(path).to_owned(), Invalidation::Status)
    }

    #[test]
    fn a_batch_lists_each_path_once_and_then_starts_over() {
        let mut pending = Pending::default();
        pending.add(vec![change("/r/a"), change("/r/b")]);
        pending.add(vec![change("/r/a")]);
        pending.mark_rescan();
        let (event, rescan) = pending.take();
        assert_eq!(
            event,
            Some(WatchEvent::Changed(vec![change("/r/a"), change("/r/b")]))
        );
        assert!(rescan);
        assert_eq!(pending.take(), (None, false), "taken: empty again");
        pending.add(vec![change("/r/a")]);
        assert_eq!(
            pending.take().0,
            Some(WatchEvent::Changed(vec![change("/r/a")]))
        );
    }

    #[test]
    fn too_many_paths_or_an_overflow_is_one_overflow() {
        let mut pending = Pending::default();
        let many = (0..=FULL_REFRESH_PATHS)
            .map(|index| change(&format!("/r/f{index}")))
            .collect();
        pending.add(many);
        pending.add(vec![change("/r/later")]);
        assert_eq!(pending.take(), (Some(WatchEvent::Overflow), false));

        pending.add(vec![change("/r/a")]);
        pending.mark_overflow();
        assert_eq!(pending.take().0, Some(WatchEvent::Overflow));
        let exactly = (0..FULL_REFRESH_PATHS)
            .map(|index| change(&format!("/r/f{index}")))
            .collect();
        pending.add(exactly);
        assert!(
            matches!(pending.take().0, Some(WatchEvent::Changed(changes)) if changes.len() == FULL_REFRESH_PATHS),
            "up to the threshold the paths are listed"
        );
    }
}
