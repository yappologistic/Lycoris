//! Which directories one repository needs watched.
//!
//! - The git dir, non-recursively: `HEAD`, `index`, `ORIG_HEAD`, `MERGE_HEAD`, the creation of
//!   `rebase-merge/`, `packed-refs` and `config` (and the common dir too, for a linked
//!   worktree), plus `info/` for `info/exclude` and `worktrees/` for linked worktrees added
//!   or removed.
//! - `refs/`, recursively, and the operation directories (`rebase-merge/`, `rebase-apply/`,
//!   `sequencer/`) while they exist, so rebase progress is seen step by step.
//! - Each submodule's git dir under `modules/`, so a commit inside a submodule refreshes the
//!   superproject (`classify` maps those files to a status refresh).
//! - Every working-tree directory git does not ignore, each non-recursively: inotify watches
//!   are per directory anyway, and this skips `target/`, `node_modules/` and other ignored trees
//!   wherever they are. Nested repositories are left out; submodules are walked with their own
//!   ignore rules, because their modified and untracked files show in the superproject's
//!   status.
//!
//! Objects, logs and lock files are never watched: they churn during every fetch, commit and gc.
//! Everything here blocks on the file system and on one `git ls-files` per repository
//! ([`lycoris_git::ignored_dirs`]), so it runs on the watcher's own thread.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};

use lycoris_git::{GitEnv, GitError, Interrupt, RepoLayout, ignored_dirs};

/// Directories that hold an operation's state while it runs.
const OPERATION_DIRS: [&str; 3] = ["rebase-merge", "rebase-apply", "sequencer"];

/// The watches one repository needs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct WatchSet {
    /// Directories watched with everything below them.
    pub(crate) recursive: Vec<PathBuf>,
    /// Directories watched for their direct entries only.
    pub(crate) non_recursive: Vec<PathBuf>,
}

/// The git-dir watches: always installed, even when the working tree cannot be watched.
pub(crate) fn git_dir_watches(layout: &RepoLayout) -> WatchSet {
    let mut set = WatchSet::default();
    set.non_recursive.push(layout.git_dir.clone());
    if layout.common_dir != layout.git_dir {
        set.non_recursive.push(layout.common_dir.clone());
    }
    push_if_dir(&mut set.non_recursive, layout.common_dir.join("info"));
    // Linked worktrees come and go as entries of `worktrees/` (the worktree list follows).
    push_if_dir(&mut set.non_recursive, layout.common_dir.join("worktrees"));
    push_if_dir(&mut set.recursive, layout.common_dir.join("refs"));
    for name in OPERATION_DIRS {
        push_if_dir(&mut set.recursive, layout.git_dir.join(name));
    }
    for submodule in submodule_git_dirs(&layout.common_dir) {
        push_if_dir(&mut set.recursive, submodule.join("refs"));
        set.non_recursive.push(submodule);
    }
    set
}

/// Every working-tree directory to watch: the root, then each directory git does not ignore,
/// excluding `.git`, symbolic links and nested repositories, including submodules.
pub(crate) fn work_tree_dirs(layout: &RepoLayout, env: &GitEnv) -> Result<Vec<PathBuf>, GitError> {
    let modules = layout.common_dir.join("modules");
    let mut ignored = ignored_dirs(&layout.work_dir, env, &Interrupt::new())?;
    let mut dirs = Vec::new();
    let mut stack = vec![layout.work_dir.clone()];
    while let Some(dir) = stack.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) => {
                // Removed while walking, or unreadable: nothing below it can be watched.
                tracing::debug!(dir = %dir.display(), %error, "skipping directory");
                continue;
            }
        };
        dirs.push(dir);
        for entry in entries.flatten() {
            // `file_type` does not follow symbolic links, so linked directories are skipped.
            if !entry.file_type().is_ok_and(|kind| kind.is_dir()) || entry.file_name() == ".git" {
                continue;
            }
            let path = entry.path();
            if ignored.contains(&path) {
                continue;
            }
            match nested_repository(&path, &modules) {
                Nested::No => stack.push(path),
                Nested::Submodule => {
                    ignored.extend(ignored_dirs(&path, env, &Interrupt::new())?);
                    stack.push(path);
                }
                Nested::Repository => {}
            }
        }
    }
    Ok(dirs)
}

/// What a working-tree directory with a `.git` entry is.
enum Nested {
    /// No `.git` entry: an ordinary directory.
    No,
    /// A submodule of this repository: its `.git` file points into our `modules/`.
    Submodule,
    /// Some other repository: not ours to watch.
    Repository,
}

fn nested_repository(dir: &Path, modules: &Path) -> Nested {
    let dot_git = dir.join(".git");
    let Ok(metadata) = std::fs::symlink_metadata(&dot_git) else {
        return Nested::No;
    };
    if !metadata.is_file() {
        return Nested::Repository;
    }
    let points_into_modules = std::fs::read(&dot_git).ok().and_then(|contents| {
        let target = contents.strip_prefix(b"gitdir:")?.trim_ascii();
        let target = Path::new(OsStr::from_bytes(target));
        let target = if target.is_relative() {
            dir.join(target)
        } else {
            target.to_owned()
        };
        Some(std::fs::canonicalize(target).ok()?.starts_with(modules))
    });
    if points_into_modules == Some(true) {
        Nested::Submodule
    } else {
        Nested::Repository
    }
}

/// The git dirs of submodules (and their submodules) under `<common dir>/modules`.
///
/// Submodule names may contain `/`, so a directory there is either a submodule's git dir (it
/// holds `HEAD`) or a level of a name, searched further.
fn submodule_git_dirs(common_dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![common_dir.join("modules")];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            let path = entry.path();
            if path.join("HEAD").is_file() {
                stack.push(path.join("modules"));
                found.push(path);
            } else {
                stack.push(path);
            }
        }
    }
    found.sort();
    found
}

fn push_if_dir(list: &mut Vec<PathBuf>, path: PathBuf) {
    if path.is_dir() {
        list.push(path);
    }
}
