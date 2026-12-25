//! `classify`: which part of the repository state a changed file invalidates.
//!
//! The watcher (in `lycoris-state`) feeds every event path through this pure function and
//! refreshes only what it names; the debounce and the full-refresh fallback live there.

use std::path::Path;

use crate::RepoLayout;

/// What a changed path invalidates.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Invalidation {
    /// The working tree or the index changed, or a submodule's `HEAD`, refs or index moved
    /// (`<common dir>/modules/…`): refresh the status.
    Status,
    /// `HEAD` moved or switched branches: refresh head, status and branches.
    Head,
    /// A ref changed: refresh branches, ahead/behind and history.
    Refs,
    /// The stash list changed.
    Stash,
    /// An operation started, advanced or ended (merge, rebase, cherry-pick, revert, bisect).
    Operation,
    /// Repository configuration changed (remotes, upstreams, settings).
    Config,
    /// Ignore rules changed: refresh the status and recompute the watched directories.
    Ignore,
    /// Nothing the UI shows depends on it (objects, lock files, logs of other refs).
    None,
}

/// Classifies one changed path. Paths outside the repository yield `None`.
///
/// A linked worktree's per-worktree git dir lives inside the common dir
/// (`.git/worktrees/<name>`); its files are classified as that worktree's own, and other
/// worktrees' directories are ignored.
pub fn classify(path: &Path, layout: &RepoLayout) -> Invalidation {
    let p = path.as_os_str().as_encoded_bytes();
    let git = layout.git_dir.as_os_str().as_encoded_bytes();
    let common = layout.common_dir.as_os_str().as_encoded_bytes();
    let work = layout.work_dir.as_os_str().as_encoded_bytes();
    if is_canonical_bytes(p)
        && is_canonical_bytes(git)
        && is_canonical_bytes(common)
        && is_canonical_bytes(work)
    {
        return classify_bytes(p, git, common, work);
    }
    classify_path(path, layout)
}

/// Single-pass check that `bytes` has no `//`, `.`, or `..` segments (dotfiles like `.git`
/// and `.gitignore` are canonical).
fn is_canonical_bytes(bytes: &[u8]) -> bool {
    if bytes == b"." || bytes == b".." || bytes.starts_with(b"./") || bytes.starts_with(b"../") {
        return false;
    }
    let mut rest = bytes;
    while let Some(slash) = bstr::ByteSlice::find_byte(rest, b'/') {
        let after = rest.get(slash + 1..).unwrap_or_default();
        match after.first() {
            Some(b'/') => return false,
            Some(b'.') => match after.get(1) {
                None | Some(b'/') => return false,
                Some(b'.') if matches!(after.get(2), None | Some(b'/')) => return false,
                _ => {}
            },
            _ => {}
        }
        rest = after;
    }
    true
}

/// Strips `base` from `path` on canonical `/`-separated path bytes.
#[inline]
fn strip_bytes_prefix<'a>(path: &'a [u8], base: &[u8]) -> Option<&'a [u8]> {
    let base = if base.len() > 1 && base.last() == Some(&b'/') {
        base.get(..base.len() - 1).unwrap_or(base)
    } else {
        base
    };
    if path == base {
        return Some(b"");
    }
    if base == b"/" {
        return path.strip_prefix(b"/");
    }
    let rest = path.strip_prefix(base)?;
    rest.strip_prefix(b"/")
}

/// Fast zero-allocation classification over canonical path bytes (no UTF-8 re-validation).
fn classify_bytes(path: &[u8], git_dir: &[u8], common_dir: &[u8], work_dir: &[u8]) -> Invalidation {
    if let Some(relative) = strip_bytes_prefix(path, git_dir) {
        let own = git_dir_file_bytes(relative);
        if own != Invalidation::None {
            return own;
        }
        if git_dir == common_dir {
            return common_dir_file_bytes(relative);
        }
    }
    if git_dir != common_dir
        && let Some(relative) = strip_bytes_prefix(path, common_dir)
    {
        return common_dir_file_bytes(relative);
    }
    if let Some(relative) = strip_bytes_prefix(path, work_dir) {
        return work_dir_file_bytes(relative);
    }
    Invalidation::None
}

#[inline]
fn trim_trailing_slash(bytes: &[u8]) -> &[u8] {
    bytes.strip_suffix(b"/").unwrap_or(bytes)
}

fn git_dir_file_bytes(relative: &[u8]) -> Invalidation {
    let relative = trim_trailing_slash(relative);
    if relative.is_empty() {
        return Invalidation::None;
    }
    let first = match bstr::ByteSlice::find_byte(relative, b'/') {
        Some(pos) => relative.get(..pos).unwrap_or_default(),
        None => relative,
    };
    let last = match bstr::ByteSlice::rfind_byte(relative, b'/') {
        Some(pos) => relative.get(pos + 1..).unwrap_or(first),
        None => first,
    };
    if first.ends_with(b".lock") || has_lock_extension(last) {
        return Invalidation::None;
    }
    match first {
        b"HEAD" => Invalidation::Head,
        b"index" => Invalidation::Status,
        b"MERGE_HEAD" | b"CHERRY_PICK_HEAD" | b"REVERT_HEAD" | b"BISECT_LOG" | b"MERGE_MSG"
        | b"rebase-merge" | b"rebase-apply" | b"sequencer" => Invalidation::Operation,
        b"ORIG_HEAD" | b"FETCH_HEAD" => Invalidation::Refs,
        b"config.worktree" => Invalidation::Config,
        _ => Invalidation::None,
    }
}

fn common_dir_file_bytes(relative: &[u8]) -> Invalidation {
    let relative = trim_trailing_slash(relative);
    if relative.is_empty() {
        return Invalidation::None;
    }
    let mut parts = relative.split(|&b| b == b'/');
    let Some(first) = parts.next() else {
        return Invalidation::None;
    };
    let last = match bstr::ByteSlice::rfind_byte(relative, b'/') {
        Some(pos) => relative.get(pos + 1..).unwrap_or(first),
        None => first,
    };
    if has_lock_extension(last) {
        return Invalidation::None;
    }
    let second = parts.next();
    let third = parts.next();
    let has_fourth = parts.next().is_some();
    match first {
        b"refs" if second == Some(b"stash".as_slice()) => Invalidation::Stash,
        b"refs" | b"packed-refs" => Invalidation::Refs,
        b"logs"
            if second == Some(b"refs".as_slice())
                && third == Some(b"stash".as_slice())
                && !has_fourth =>
        {
            Invalidation::Stash
        }
        b"config" if second.is_none() => Invalidation::Config,
        b"info" if second == Some(b"exclude".as_slice()) => Invalidation::Ignore,
        b"shallow" if second.is_none() => Invalidation::Refs,
        b"info" if second == Some(b"grafts".as_slice()) => Invalidation::Refs,
        b"modules" => {
            submodule_git_dir_bytes(relative.strip_prefix(b"modules/").unwrap_or_default())
        }
        b"worktrees" if third.is_none() => Invalidation::Refs,
        _ => Invalidation::None,
    }
}

/// Whether `name` ends with `.lock` as `Path::extension() == Some("lock")` defines it (a
/// non-empty stem before `.lock`, matching `foo.lock` and `.foo.lock` while excluding `.lock`).
#[inline]
fn has_lock_extension(name: &[u8]) -> bool {
    name.strip_suffix(b".lock")
        .is_some_and(|stem| !stem.is_empty())
}

fn submodule_git_dir_bytes(after_modules: &[u8]) -> Invalidation {
    if after_modules.is_empty() {
        return Invalidation::None;
    }
    let Some(last_slash) = bstr::ByteSlice::rfind_byte(after_modules, b'/') else {
        return Invalidation::None;
    };
    let parents = after_modules.get(..last_slash).unwrap_or_default();
    if parents.is_empty() {
        return Invalidation::None;
    }
    let last = after_modules.get(last_slash + 1..).unwrap_or_default();
    let mut has_refs = false;
    if let Some(first_slash) = bstr::ByteSlice::find_byte(parents, b'/') {
        let inside = parents.get(first_slash + 1..).unwrap_or_default();
        for part in inside.split(|&b| b == b'/') {
            if part == b"logs" || part == b"objects" {
                return Invalidation::None;
            }
            if part == b"refs" {
                has_refs = true;
            }
        }
    }
    if matches!(last, b"HEAD" | b"index" | b"packed-refs") || has_refs {
        Invalidation::Status
    } else {
        Invalidation::None
    }
}

fn work_dir_file_bytes(relative: &[u8]) -> Invalidation {
    let relative = trim_trailing_slash(relative);
    if relative.is_empty() {
        return Invalidation::None;
    }
    let mut name: Option<&[u8]> = None;
    for part in relative.split(|&b| b == b'/') {
        if part == b".git" {
            return Invalidation::None;
        }
        name = Some(part);
    }
    match name {
        Some(b".gitignore") => Invalidation::Ignore,
        Some(_) => Invalidation::Status,
        None => Invalidation::None,
    }
}

/// General fallback for non-UTF-8 or non-canonical paths (`.`, `..`, `//`).
fn classify_path(path: &Path, layout: &RepoLayout) -> Invalidation {
    if let Ok(relative) = path.strip_prefix(&layout.git_dir) {
        let own = git_dir_file(relative);
        if own != Invalidation::None {
            return own;
        }
        if layout.git_dir == layout.common_dir {
            return common_dir_file(relative);
        }
    }
    if layout.git_dir != layout.common_dir
        && let Ok(relative) = path.strip_prefix(&layout.common_dir)
    {
        return common_dir_file(relative);
    }
    if let Ok(relative) = path.strip_prefix(&layout.work_dir) {
        return work_dir_file(relative);
    }
    Invalidation::None
}

/// A file in the per-worktree git dir.
fn git_dir_file(relative: &Path) -> Invalidation {
    let mut components = relative
        .components()
        .map(|c| c.as_os_str().to_string_lossy());
    let Some(first) = components.next() else {
        return Invalidation::None;
    };
    if first.ends_with(".lock")
        || relative
            .extension()
            .is_some_and(|ext| ext == std::ffi::OsStr::new("lock"))
    {
        return Invalidation::None;
    }
    match first.as_ref() {
        "HEAD" => Invalidation::Head,
        "index" => Invalidation::Status,
        "MERGE_HEAD" | "CHERRY_PICK_HEAD" | "REVERT_HEAD" | "BISECT_LOG" | "MERGE_MSG"
        | "rebase-merge" | "rebase-apply" | "sequencer" => Invalidation::Operation,
        "ORIG_HEAD" | "FETCH_HEAD" => Invalidation::Refs,
        "config.worktree" => Invalidation::Config,
        _ => Invalidation::None,
    }
}

/// A file in the common dir (refs, config, excludes).
fn common_dir_file(relative: &Path) -> Invalidation {
    use std::ffi::OsStr;

    let mut components = relative.components().map(std::path::Component::as_os_str);
    let Some(first) = components.next() else {
        return Invalidation::None;
    };
    // git writes `<file>.lock` next to every file it updates; the rename that follows is
    // the event that matters.
    if relative
        .extension()
        .is_some_and(|ext| ext == OsStr::new("lock"))
    {
        return Invalidation::None;
    }
    let second = components.next();
    let third = components.next();
    let has_fourth = components.next().is_some();
    if first == OsStr::new("refs") {
        return if second == Some(OsStr::new("stash")) {
            Invalidation::Stash
        } else {
            Invalidation::Refs
        };
    }
    if first == OsStr::new("packed-refs") {
        return Invalidation::Refs;
    }
    if first == OsStr::new("logs") {
        return if second == Some(OsStr::new("refs"))
            && third == Some(OsStr::new("stash"))
            && !has_fourth
        {
            Invalidation::Stash
        } else {
            Invalidation::None
        };
    }
    if first == OsStr::new("config") && second.is_none() {
        return Invalidation::Config;
    }
    if first == OsStr::new("info") {
        if second == Some(OsStr::new("exclude")) {
            return Invalidation::Ignore;
        }
        if second == Some(OsStr::new("grafts")) {
            return Invalidation::Refs;
        }
        return Invalidation::None;
    }
    if first == OsStr::new("shallow") && second.is_none() {
        return Invalidation::Refs;
    }
    if first == OsStr::new("modules") {
        return submodule_git_dir_file(relative);
    }
    if first == OsStr::new("worktrees") && third.is_none() {
        return Invalidation::Refs;
    }
    Invalidation::None
}

/// A file in a submodule's git dir (`<common dir>/modules/<name>/…`, nested for submodules of
/// submodules).
///
/// A commit, checkout or reset inside a submodule moves its `HEAD`, a ref or its index, and
/// the superproject's status reports that as the submodule's new commits or modified content.
/// Submodule names may contain `/`, so the file is recognised by its git name: `HEAD`, `index`
/// and `packed-refs` as the last component, or anything below a `refs` directory. Objects,
/// logs and the rest are noise.
fn submodule_git_dir_file(relative: &Path) -> Invalidation {
    use std::ffi::OsStr;

    let mut iter = relative.components().map(std::path::Component::as_os_str);
    // Skip `"modules"` and the first component of the submodule's name.
    if iter.next().is_none() || iter.next().is_none() {
        return Invalidation::None;
    }
    let Some(mut prev) = iter.next() else {
        return Invalidation::None;
    };
    let mut has_refs = false;
    for next in iter {
        if prev == OsStr::new("logs") || prev == OsStr::new("objects") {
            return Invalidation::None;
        }
        if prev == OsStr::new("refs") {
            has_refs = true;
        }
        prev = next;
    }
    let last = prev;
    if last == OsStr::new("HEAD")
        || last == OsStr::new("index")
        || last == OsStr::new("packed-refs")
        || has_refs
    {
        Invalidation::Status
    } else {
        Invalidation::None
    }
}

/// A file in the working tree.
fn work_dir_file(relative: &Path) -> Invalidation {
    let mut is_git_dir = false;
    let mut name = None;
    for component in relative.components() {
        let part = component.as_os_str();
        if part == ".git" {
            is_git_dir = true;
        }
        name = Some(part);
    }
    if is_git_dir {
        // A nested repository's git dir, or a `.git` file: not our state.
        return Invalidation::None;
    }
    match name {
        Some(name) if name == ".gitignore" => Invalidation::Ignore,
        Some(_) => Invalidation::Status,
        None => Invalidation::None,
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn layout() -> RepoLayout {
        RepoLayout {
            work_dir: PathBuf::from("/r"),
            git_dir: PathBuf::from("/r/.git"),
            common_dir: PathBuf::from("/r/.git"),
        }
    }

    fn worktree_layout() -> RepoLayout {
        RepoLayout {
            work_dir: PathBuf::from("/wt"),
            git_dir: PathBuf::from("/r/.git/worktrees/wt"),
            common_dir: PathBuf::from("/r/.git"),
        }
    }

    #[test]
    fn classifies_the_watched_paths() {
        let cases = [
            ("/r/.git/HEAD", Invalidation::Head),
            ("/r/.git/shallow", Invalidation::Refs),
            ("/r/.git/shallow.lock", Invalidation::None),
            ("/r/.git/info/grafts", Invalidation::Refs),
            ("/r/.git/index", Invalidation::Status),
            ("/r/.git/index.lock", Invalidation::None),
            ("/r/.git/MERGE_HEAD", Invalidation::Operation),
            ("/r/.git/rebase-merge/msgnum", Invalidation::Operation),
            (
                "/r/.git/rebase-merge/git-rebase-todo.lock",
                Invalidation::None,
            ),
            ("/r/.git/sequencer/todo", Invalidation::Operation),
            ("/r/.git/sequencer/todo.lock", Invalidation::None),
            ("/r/.git/BISECT_LOG", Invalidation::Operation),
            ("/r/.git/ORIG_HEAD", Invalidation::Refs),
            ("/r/.git/FETCH_HEAD", Invalidation::Refs),
            ("/r/.git/refs/heads/main", Invalidation::Refs),
            ("/r/.git/refs/heads/main.lock", Invalidation::None),
            ("/r/.git/refs/remotes/origin/main", Invalidation::Refs),
            ("/r/.git/refs/stash", Invalidation::Stash),
            ("/r/.git/logs/refs/stash", Invalidation::Stash),
            ("/r/.git/logs/HEAD", Invalidation::None),
            ("/r/.git/packed-refs", Invalidation::Refs),
            ("/r/.git/config", Invalidation::Config),
            ("/r/.git/config.worktree", Invalidation::Config),
            ("/r/.git/info/exclude", Invalidation::Ignore),
            ("/r/.git/objects/ab/cdef", Invalidation::None),
            ("/r/.git/gc.pid", Invalidation::None),
            ("/r/src/main.rs", Invalidation::Status),
            ("/r/.gitignore", Invalidation::Ignore),
            ("/r/sub/.gitignore", Invalidation::Ignore),
            ("/r/nested/.git/HEAD", Invalidation::None),
            ("/elsewhere/file", Invalidation::None),
        ];
        for (path, expected) in cases {
            assert_eq!(classify(Path::new(path), &layout()), expected, "{path}");
        }
    }

    #[test]
    fn submodule_commits_refresh_the_superproject_status() {
        let cases = [
            ("/r/.git/modules/sub/HEAD", Invalidation::Status),
            ("/r/.git/modules/sub/index", Invalidation::Status),
            ("/r/.git/modules/sub/refs/heads/main", Invalidation::Status),
            ("/r/.git/modules/sub/packed-refs", Invalidation::Status),
            ("/r/.git/modules/libs/a/HEAD", Invalidation::Status),
            (
                "/r/.git/modules/sub/modules/inner/HEAD",
                Invalidation::Status,
            ),
            ("/r/.git/modules/sub/index.lock", Invalidation::None),
            (
                "/r/.git/modules/sub/refs/heads/main.lock",
                Invalidation::None,
            ),
            ("/r/.git/modules/sub/objects/ab/cdef", Invalidation::None),
            ("/r/.git/modules/sub/logs/HEAD", Invalidation::None),
            ("/r/.git/modules/sub/config", Invalidation::None),
            ("/r/.git/modules/HEAD", Invalidation::None),
            ("/r/.git/modules", Invalidation::None),
        ];
        for (path, expected) in cases {
            assert_eq!(classify(Path::new(path), &layout()), expected, "{path}");
        }
    }

    #[test]
    fn linked_worktrees_use_their_own_git_dir_and_the_shared_refs() {
        let cases = [
            ("/r/.git/worktrees/wt/HEAD", Invalidation::Head),
            ("/r/.git/worktrees/wt/index", Invalidation::Status),
            (
                "/r/.git/worktrees/wt/rebase-merge/end",
                Invalidation::Operation,
            ),
            ("/r/.git/worktrees/other/HEAD", Invalidation::None),
            ("/r/.git/worktrees/other", Invalidation::Refs),
            ("/r/.git/worktrees", Invalidation::Refs),
            ("/r/.git/HEAD", Invalidation::None),
            ("/r/.git/index", Invalidation::None),
            ("/r/.git/refs/heads/main", Invalidation::Refs),
            ("/r/.git/config", Invalidation::Config),
            ("/r/.git/config.worktree", Invalidation::None),
            ("/wt/file.txt", Invalidation::Status),
        ];
        for (path, expected) in cases {
            assert_eq!(
                classify(Path::new(path), &worktree_layout()),
                expected,
                "{path}"
            );
        }
    }
}
