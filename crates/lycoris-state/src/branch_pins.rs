//! Pinned branches per repository: the in-memory copy the branch switcher and the
//! Branches screen read while they draw, so a pin shows in the frame of the click.
//!
//! [`Workspace`](crate::Workspace) owns one [`BranchPins`], fills it from the app database
//! when the repository list loads, and saves each change in the background
//! (`DataDb::set_branch_pinned`). A pin names a branch by its full ref name
//! (`refs/heads/main`, `refs/remotes/origin/main`); a pin whose branch is gone stays and
//! matches nothing.
//!
//! # Threading
//!
//! Plain data, read and changed on the UI thread inside the workspace entity.

use std::collections::HashMap;

use chrono::{DateTime, TimeDelta, Utc};
use lycoris_store::RepoId;

/// Every repository's pinned branches, in the order they were pinned.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct BranchPins {
    pins: HashMap<RepoId, Vec<String>>,
    /// The time given to the last pin, so the next one is later even within a millisecond
    /// (the saved order is by time, and background saves may land in any order).
    last_pinned_at: Option<DateTime<Utc>>,
}

impl BranchPins {
    /// Pins loaded from the app database (each repository's names oldest pin first).
    pub fn from_loaded(pins: HashMap<RepoId, Vec<(String, DateTime<Utc>)>>) -> BranchPins {
        let last_pinned_at = pins.values().flatten().map(|(_, at)| *at).max();
        let pins = pins
            .into_iter()
            .map(|(id, names)| (id, names.into_iter().map(|(name, _)| name).collect()))
            .collect();
        BranchPins {
            pins,
            last_pinned_at,
        }
    }

    /// The time to save for a pin made `now`: at least a millisecond after the previous one,
    /// so pins read back in the order they were made.
    pub fn next_pin_time(&mut self, now: DateTime<Utc>) -> DateTime<Utc> {
        // Saved in whole milliseconds, so compare in them.
        let now = DateTime::from_timestamp_millis(now.timestamp_millis()).unwrap_or(now);
        let at = match self.last_pinned_at {
            Some(last) if last >= now => last + TimeDelta::milliseconds(1),
            _ => now,
        };
        self.last_pinned_at = Some(at);
        at
    }

    /// The pinned branches of a repository, oldest pin first (empty when none).
    pub fn of(&self, repo: RepoId) -> &[String] {
        self.pins.get(&repo).map_or(&[], Vec::as_slice)
    }

    /// Whether a branch of a repository is pinned.
    pub fn contains(&self, repo: RepoId, name: &str) -> bool {
        self.of(repo).iter().any(|pinned| pinned == name)
    }

    /// Pins (at the end) or unpins a branch. Returns whether anything changed.
    pub fn set(&mut self, repo: RepoId, name: &str, pinned: bool) -> bool {
        let names = self.pins.entry(repo).or_default();
        let at = names.iter().position(|pinned| pinned == name);
        let changed = match (at, pinned) {
            (None, true) => {
                names.push(name.to_owned());
                true
            }
            (Some(at), false) => {
                names.remove(at);
                true
            }
            _ => false,
        };
        if names.is_empty() {
            self.pins.remove(&repo);
        }
        changed
    }

    /// Moves a pin to a branch's new name, keeping its place. Returns whether `from` was
    /// pinned. A pin already on `to` is kept once.
    pub fn rename(&mut self, repo: RepoId, from: &str, to: &str) -> bool {
        let Some(names) = self.pins.get_mut(&repo) else {
            return false;
        };
        let Some(at) = names.iter().position(|pinned| pinned == from) else {
            return false;
        };
        if names.iter().any(|pinned| pinned == to) {
            names.remove(at);
        } else if let Some(name) = names.get_mut(at) {
            to.clone_into(name);
        }
        true
    }

    /// Forgets a repository's pins (it left the list; the database drops them with it).
    pub fn remove_repository(&mut self, repo: RepoId) {
        self.pins.remove(&repo);
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    fn ids() -> (tempfile::TempDir, RepoId, RepoId) {
        let dir = tempfile::tempdir().unwrap();
        let db = lycoris_store::DataDb::open(&lycoris_store::Paths::under(dir.path())).unwrap();
        let a = db.add_repo(Path::new("/a"), Utc::now()).unwrap();
        let b = db.add_repo(Path::new("/b"), Utc::now()).unwrap();
        (dir, a, b)
    }

    #[test]
    fn pins_keep_their_order_per_repository() {
        let (_dir, a, b) = ids();
        let mut pins = BranchPins::default();

        assert!(pins.set(a, "refs/heads/main", true));
        assert!(pins.set(a, "refs/heads/dev", true));
        assert!(!pins.set(a, "refs/heads/main", true), "already pinned");
        assert!(pins.set(b, "refs/heads/x", true));

        assert_eq!(pins.of(a), ["refs/heads/main", "refs/heads/dev"]);
        assert!(pins.contains(b, "refs/heads/x"));
        assert!(!pins.contains(b, "refs/heads/main"));
        assert!(pins.set(a, "refs/heads/main", false));
        assert!(!pins.set(a, "refs/heads/main", false), "not pinned");
        assert_eq!(pins.of(a), ["refs/heads/dev"]);
    }

    #[test]
    fn a_rename_keeps_the_place_and_never_doubles_a_pin() {
        let (_dir, a, _) = ids();
        let mut pins = BranchPins::default();
        pins.set(a, "refs/heads/one", true);
        pins.set(a, "refs/heads/two", true);

        assert!(pins.rename(a, "refs/heads/one", "refs/heads/uno"));
        assert_eq!(pins.of(a), ["refs/heads/uno", "refs/heads/two"]);
        assert!(pins.rename(a, "refs/heads/uno", "refs/heads/two"));
        assert_eq!(pins.of(a), ["refs/heads/two"]);
        assert!(!pins.rename(a, "refs/heads/gone", "refs/heads/x"));
    }

    #[test]
    fn pin_times_always_increase() {
        let mut pins = BranchPins::default();
        let now = DateTime::from_timestamp_millis(1_764_000_000_123).unwrap();

        let first = pins.next_pin_time(now);
        let second = pins.next_pin_time(now);
        let earlier_clock = pins.next_pin_time(now - TimeDelta::seconds(5));

        assert_eq!(first, now);
        assert!(second > first);
        assert!(earlier_clock > second);
        // Within the same millisecond as the last pin still moves on.
        let same_millisecond = pins.next_pin_time(earlier_clock + TimeDelta::microseconds(300));
        assert_eq!(same_millisecond, earlier_clock + TimeDelta::milliseconds(1));
        let later = now + TimeDelta::seconds(5);
        assert_eq!(pins.next_pin_time(later), later);
    }
}
