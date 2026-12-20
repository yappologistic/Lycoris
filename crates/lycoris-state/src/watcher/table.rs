//! Reference counts for watched directories shared between repositories.
//!
//! inotify keeps one watch per directory per instance, and the app has one instance. Two open
//! repositories can need the same directory (linked worktrees share `refs/`), so a directory is
//! unwatched only when the last repository releases it, and watched recursively while any
//! holder wants that.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use notify::RecursiveMode;

use super::WatchKey;

/// What to tell the watcher after a table change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TableOp {
    /// Watch the directory with this mode (replacing any previous watch on it).
    Watch(PathBuf, RecursiveMode),
    /// Stop watching the directory.
    Unwatch(PathBuf),
}

/// Who holds each watched directory, and in which mode.
#[derive(Debug, Default)]
pub(crate) struct WatchTable {
    holders: HashMap<PathBuf, HashMap<WatchKey, RecursiveMode>>,
}

impl WatchTable {
    /// Records that `key` needs `path` watched in `mode`; returns the watch to install when
    /// the effective mode of the directory changed (or it was not watched yet).
    pub(crate) fn acquire(
        &mut self,
        key: WatchKey,
        path: &Path,
        mode: RecursiveMode,
    ) -> Option<TableOp> {
        let holders = self.holders.entry(path.to_owned()).or_default();
        let before = effective(holders);
        holders.insert(key, mode);
        let after = effective(holders);
        (before != after).then(|| TableOp::Watch(path.to_owned(), after.unwrap_or(mode)))
    }

    /// Records that `key` no longer needs `path`; returns how the watch must change.
    pub(crate) fn release(&mut self, key: WatchKey, path: &Path) -> Option<TableOp> {
        let holders = self.holders.get_mut(path)?;
        let before = effective(holders);
        holders.remove(&key)?;
        if holders.is_empty() {
            self.holders.remove(path);
            return Some(TableOp::Unwatch(path.to_owned()));
        }
        let after = effective(holders);
        (before != after)
            .then(|| after.map(|mode| TableOp::Watch(path.to_owned(), mode)))
            .flatten()
    }
}

/// The mode the directory is watched in: recursive if any holder wants it.
fn effective(holders: &HashMap<WatchKey, RecursiveMode>) -> Option<RecursiveMode> {
    if holders.is_empty() {
        None
    } else if holders
        .values()
        .any(|mode| *mode == RecursiveMode::Recursive)
    {
        Some(RecursiveMode::Recursive)
    } else {
        Some(RecursiveMode::NonRecursive)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: WatchKey = WatchKey(1);
    const B: WatchKey = WatchKey(2);

    #[test]
    fn a_shared_directory_is_unwatched_by_its_last_holder() {
        let mut table = WatchTable::default();
        let refs = Path::new("/r/.git/refs");
        assert_eq!(
            table.acquire(A, refs, RecursiveMode::Recursive),
            Some(TableOp::Watch(refs.to_owned(), RecursiveMode::Recursive))
        );
        assert_eq!(table.acquire(B, refs, RecursiveMode::Recursive), None);
        assert_eq!(table.release(A, refs), None);
        assert_eq!(
            table.release(B, refs),
            Some(TableOp::Unwatch(refs.to_owned()))
        );
        assert_eq!(table.release(B, refs), None);
    }

    #[test]
    fn the_mode_is_recursive_while_any_holder_wants_it() {
        let mut table = WatchTable::default();
        let dir = Path::new("/r");
        assert_eq!(
            table.acquire(A, dir, RecursiveMode::NonRecursive),
            Some(TableOp::Watch(dir.to_owned(), RecursiveMode::NonRecursive))
        );
        assert_eq!(
            table.acquire(B, dir, RecursiveMode::Recursive),
            Some(TableOp::Watch(dir.to_owned(), RecursiveMode::Recursive))
        );
        assert_eq!(
            table.release(B, dir),
            Some(TableOp::Watch(dir.to_owned(), RecursiveMode::NonRecursive))
        );
        assert_eq!(
            table.release(A, dir),
            Some(TableOp::Unwatch(dir.to_owned()))
        );
    }

    #[test]
    fn acquiring_twice_changes_nothing() {
        let mut table = WatchTable::default();
        let dir = Path::new("/r/src");
        assert!(table.acquire(A, dir, RecursiveMode::NonRecursive).is_some());
        assert_eq!(table.acquire(A, dir, RecursiveMode::NonRecursive), None);
        assert_eq!(
            table.release(A, dir),
            Some(TableOp::Unwatch(dir.to_owned()))
        );
    }
}
