//! [`RecentDetails`]: the pull requests or issues a screen opened lately, kept alive after the
//! user went back, so reopening one draws it complete in its first frame: its conversation,
//! the Markdown of every body, the measured rows and where it was scrolled. Kept details
//! are hidden, so they neither poll nor draw; the screen shows the one it
//! reopens, which asks GitHub for anything new as any opened detail does.
//!
//! The screen owns one per detail kind. It is bounded by [`RECENT_DETAILS`] (the oldest goes
//! first) and outlives repository switches, so a round trip to another repository and back
//! reopens the issue that was open complete.

use gpui::Entity;
use lycoris_git::RemoteRepo;

/// The most details a screen keeps besides the one it shows.
pub(crate) const RECENT_DETAILS: usize = 8;

/// Details opened lately, newest last, by repository and number.
#[derive(Debug)]
pub(crate) struct RecentDetails<V> {
    entries: Vec<(RemoteRepo, u64, Entity<V>)>,
}

impl<V> Default for RecentDetails<V> {
    fn default() -> Self {
        RecentDetails {
            entries: Vec::new(),
        }
    }
}

impl<V> RecentDetails<V> {
    /// Takes the kept detail of `number` in `repo` out, if there is one.
    pub(crate) fn take(&mut self, repo: &RemoteRepo, number: u64) -> Option<Entity<V>> {
        let index = self
            .entries
            .iter()
            .position(|(kept, kept_number, _)| kept == repo && *kept_number == number)?;
        Some(self.entries.remove(index).2)
    }

    /// Keeps `detail` (already hidden by the caller) as the newest, dropping the oldest
    /// beyond [`RECENT_DETAILS`].
    pub(crate) fn keep(&mut self, repo: RemoteRepo, number: u64, detail: Entity<V>) {
        self.entries
            .retain(|(kept, kept_number, _)| !(*kept == repo && *kept_number == number));
        self.entries.push((repo, number, detail));
        if self.entries.len() > RECENT_DETAILS {
            let excess = self.entries.len() - RECENT_DETAILS;
            self.entries.drain(..excess);
        }
    }

    /// How many details are kept.
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }
}
