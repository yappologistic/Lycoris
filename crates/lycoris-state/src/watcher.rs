//! File watching: inotify events turned into scoped repository refreshes.
//!
//! - [`FsWatcher`] is the app's one inotify instance and its thread. Each open repository
//!   registers with it and holds a [`RepoWatcher`]; the watcher installs the repository's watch
//!   set (the git dir, `refs/`, submodule git dirs and every non-ignored working-tree
//!   directory) and sends it [`WatchEvent`]s whose paths are already classified by
//!   `lycoris_git::classify`, gathered into one event per repository every 25 ms (a build
//!   burst is a few dozen events, not one per inotify event).
//! - The repository model debounces those events (150 ms trailing, 1 s maximum, more than 500
//!   paths or an overflow means a full refresh), holds them while one of its own jobs runs, and
//!   refreshes only the parts they name.
//! - When the inotify watch limit (`ENOSPC`) is hit, the repository falls back to watching its
//!   git dir only and the model says so once; window focus then refreshes the working tree.
//!
//! Tests inject [`WatchEvent`]s into the model directly
//! ([`RepositoryModel::on_watch_event`](crate::RepositoryModel::on_watch_event)); the watcher
//! thread itself is tested against a real directory.

mod batch;
mod debounce;
mod service;
mod table;
mod watch_set;

use std::path::PathBuf;

use lycoris_git::Invalidation;

pub(crate) use debounce::Debounce;
pub use service::{FsWatcher, RepoWatcher, WatcherError};

/// What the file watcher reports to one repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WatchEvent {
    /// Files changed; each path carries what it invalidates (never [`Invalidation::None`]).
    Changed(Vec<(PathBuf, Invalidation)>),
    /// Anything may have changed: the kernel's event queue overflowed, or more paths changed
    /// at once than are worth listing (the model refreshes everything either way).
    Overflow,
    /// The inotify watch limit was reached: from now on only the git dir is watched.
    WatchLimitReached,
}

/// Identifies one repository's registration inside the watcher thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct WatchKey(u64);
