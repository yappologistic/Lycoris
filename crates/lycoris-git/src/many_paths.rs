//! Index and working-tree writes for many files at once.
//!
//! git compares every path it is given with every entry it goes through, so `git add`,
//! `git restore`, `git rm` and `git reset` take time that grows with the square of the number
//! of files: 10 seconds to stage 20,000. `git update-index` and `git checkout-index` look each
//! name of a list up instead, which takes a fraction of a second.
//!
//! They know nothing of directories, submodules, sparse checkouts, hooks or names that differ
//! only in case, and with Git LFS they would fetch one file after the other. So they are used from
//! [`MANY`] files on, and only when each of them is a plain file ([`Repository::may_list`] and
//! the checks of the callers). Everything else goes the usual way, all of the paths together.

use std::collections::{HashMap, HashSet};

use bstr::{BStr, BString, ByteSlice as _};

use crate::index::nul_joined;
use crate::oplog::paths::MODE_GITLINK;
use crate::process::GitEnv;
use crate::stash::ScratchIndex;
use crate::{Change, GitError, Interrupt, Oid, Repository, Status, StatusEntry};

/// From how many files on a list is used. Below, git's own way costs a few milliseconds.
pub(crate) const MANY: usize = 500;

/// Paths in order of first appearance, each once.
#[derive(Debug, Default)]
pub(crate) struct DistinctPaths {
    seen: HashSet<BString>,
    paths: Vec<BString>,
}

impl DistinctPaths {
    pub(crate) fn push(&mut self, path: &BStr) {
        if !self.seen.contains(path) {
            self.seen.insert(path.to_owned());
            self.paths.push(path.to_owned());
        }
    }

    pub(crate) fn into_vec(self) -> Vec<BString> {
        self.paths
    }
}

impl FromIterator<BString> for DistinctPaths {
    fn from_iter<T: IntoIterator<Item = BString>>(paths: T) -> DistinctPaths {
        let mut distinct = DistinctPaths::default();
        for path in paths {
            distinct.push(path.as_bstr());
        }
        distinct
    }
}

/// What a tree holds at some paths. Each directory on the way is read once.
pub(crate) struct TreeEntries<'repo> {
    repo: &'repo gix::Repository,
    root: gix::ObjectId,
    directories: HashMap<BString, Option<Directory>>,
}

type Directory = HashMap<BString, TreeEntry>;

/// The mode and object of one entry of a tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TreeEntry {
    pub(crate) mode: u32,
    pub(crate) oid: Oid,
}

/// The mode the index has for an entry of a tree with `mode`: old trees have others that mean
/// the same (100664).
pub(crate) fn index_mode(mode: gix::objs::tree::EntryMode) -> u32 {
    gix::objs::tree::EntryMode::from(mode.kind()).value().into()
}

/// Git's mode for a directory in a tree.
const MODE_TREE: u32 = 0o040_000;

impl TreeEntry {
    pub(crate) fn is_directory(self) -> bool {
        self.mode == MODE_TREE
    }

    pub(crate) fn is_submodule(self) -> bool {
        self.mode == MODE_GITLINK
    }
}

impl<'repo> TreeEntries<'repo> {
    pub(crate) fn new(repo: &'repo gix::Repository, root: gix::ObjectId) -> Self {
        TreeEntries {
            repo,
            root,
            directories: HashMap::new(),
        }
    }

    /// The entry at `path`, a file or a directory; `None` when the tree has nothing there.
    pub(crate) fn get(&mut self, path: &BStr) -> Result<Option<TreeEntry>, GitError> {
        let (parent, name) = match path.rfind_byte(b'/') {
            Some(at) => (
                path.get(..at).unwrap_or_default().as_bstr(),
                path.get(at + 1..).unwrap_or_default().as_bstr(),
            ),
            None => (BStr::new(""), path),
        };
        if !self.directories.contains_key(parent) {
            let tree = if parent.is_empty() {
                Some(self.root)
            } else {
                self.get(parent)?
                    .filter(|entry| entry.is_directory())
                    .map(|entry| gix::ObjectId::from(entry.oid))
            };
            let directory = tree.map(|tree| self.read(tree)).transpose()?;
            self.directories.insert(parent.to_owned(), directory);
        }
        Ok(self
            .directories
            .get(parent)
            .and_then(Option::as_ref)
            .and_then(|directory| directory.get(name))
            .copied())
    }

    fn read(&self, tree: gix::ObjectId) -> Result<Directory, GitError> {
        let failed = |error| GitError::gix(format!("cannot read the tree {tree}"), error);
        let tree_object = self
            .repo
            .find_tree(tree)
            .map_err(|error| GitError::gix(format!("cannot read the tree {tree}"), error))?;
        tree_object
            .iter()
            .map(|entry| {
                let entry = entry.map_err(failed)?;
                let mode = index_mode(entry.mode());
                let oid = entry.oid().to_owned().into();
                Ok((entry.filename().to_owned(), TreeEntry { mode, oid }))
            })
            .collect()
    }
}

impl Repository {
    /// The tree of the commit `HEAD` is at; `None` before the first commit.
    pub(crate) fn head_tree(&self) -> Result<Option<gix::ObjectId>, GitError> {
        let Some(oid) = self.head()?.oid() else {
            return Ok(None);
        };
        self.gix()
            .find_commit(gix::ObjectId::from(oid))
            .and_then(|commit| commit.tree_id().map(gix::Id::detach))
            .map(Some)
            .map_err(|error| GitError::gix("cannot read the HEAD tree", error))
    }

    /// Whether `count` paths are enough for a list, in a repository where a list does what the
    /// usual commands do (module docs).
    fn may_list(&self, count: usize) -> Result<bool, GitError> {
        if count < MANY {
            return Ok(false);
        }
        let repo = self.gix();
        let config = repo.config_snapshot();
        let set = |key: &str| config.boolean(key).unwrap_or(false);
        if set("core.sparseCheckout") || set("core.ignoreCase") {
            return Ok(false);
        }
        let outside = gix::index::entry::Flags::SKIP_WORKTREE;
        Ok(!self
            .read_index()?
            .entries()
            .iter()
            .any(|entry| entry.flags.contains(outside)))
    }

    /// Whether [`Repository::stage_list`] stages `paths` as `git add --all` would: each is a
    /// file with a change in the working tree, or one that is gone.
    pub(crate) fn may_stage_list(&self, paths: &[BString]) -> Result<bool, GitError> {
        if !self.may_list(paths.len())? {
            return Ok(false);
        }
        let status = self.status(&Interrupt::new())?;
        let changed = plain_entries(&status);
        Ok(paths.iter().all(|path| {
            changed
                .get(path.as_bstr())
                .is_some_and(|entry| entry.worktree.is_some())
                && !std::fs::symlink_metadata(self.worktree_path(path.as_bstr()))
                    .is_ok_and(|metadata| metadata.is_dir())
        }))
    }

    /// Stages the current content of the files `paths`; one that is gone leaves the index.
    pub(crate) fn stage_list(&self, paths: &[BString]) -> Result<(), GitError> {
        self.git()
            .args(["update-index", "--add", "--remove", "--replace"])
            .args(["-z", "--stdin"])
            .stdin(nul_joined(paths))
            .run(&Interrupt::new())?
            .ensure_success()?;
        Ok(())
    }

    /// What the index holds for `paths` once they are unstaged (`None`: nothing, `HEAD` lacks
    /// the path), for [`Repository::write_index_list`]. `None` when a list cannot do it: a
    /// path is not a plain staged file or the source of a staged rename, or `HEAD` has a
    /// directory there. `head` is the tree of `HEAD`, if it has one.
    pub(crate) fn unstaged_list(
        &self,
        paths: &[BString],
        status: &Status,
        head: Option<gix::ObjectId>,
    ) -> Result<Option<Vec<Option<TreeEntry>>>, GitError> {
        if !self.may_list(paths.len())? {
            return Ok(None);
        }
        let changed = plain_entries(status);
        let listed: HashSet<&BStr> = status
            .entries
            .iter()
            .map(|entry| entry.path.as_bstr())
            .collect();
        let sources: HashSet<&BStr> = status
            .entries
            .iter()
            .filter_map(|entry| entry.renamed_from.as_ref())
            .map(|from| from.as_bstr())
            .collect();
        let staged = |path: &BStr| match changed.get(path) {
            Some(entry) => entry.index.is_some() || sources.contains(path),
            None => !listed.contains(path) && sources.contains(path),
        };
        if !paths.iter().all(|path| staged(path.as_bstr())) {
            return Ok(None);
        }
        let repo = self.gix();
        let mut tree = head.map(|head| TreeEntries::new(&repo, head));
        let mut entries = Vec::with_capacity(paths.len());
        for path in paths {
            let entry = match &mut tree {
                Some(tree) => tree.get(path.as_bstr())?,
                None => None,
            };
            if entry.is_some_and(|entry| entry.is_directory() || entry.is_submodule()) {
                return Ok(None);
            }
            entries.push(entry);
        }
        Ok(Some(entries))
    }

    /// Gives each path the index entry beside it, or none.
    pub(crate) fn write_index_list<'a>(
        &self,
        entries: impl IntoIterator<Item = (&'a BString, Option<TreeEntry>)>,
    ) -> Result<(), GitError> {
        self.write_index_list_in(self.env(), entries)
    }

    fn write_index_list_in<'a>(
        &self,
        env: &GitEnv,
        entries: impl IntoIterator<Item = (&'a BString, Option<TreeEntry>)>,
    ) -> Result<(), GitError> {
        let mut list = Vec::new();
        for (path, entry) in entries {
            // Mode 0 removes every stage of the path.
            list.extend_from_slice(b"0 0000000000000000000000000000000000000000\t");
            list.extend_from_slice(path);
            list.push(0);
            if let Some(TreeEntry { mode, oid }) = entry {
                list.extend_from_slice(format!("{mode:o} {oid} 0\t").as_bytes());
                list.extend_from_slice(path);
                list.push(0);
            }
        }
        self.git()
            .env(env)
            .args(["update-index", "--replace", "-z", "--index-info"])
            .stdin(list)
            .run(&Interrupt::new())?
            .ensure_success()?;
        Ok(())
    }

    /// Whether [`Repository::check_out_list`] writes this many files as `git restore` would,
    /// which also runs the `post-checkout` hook.
    pub(crate) fn may_check_out_list(&self, count: usize) -> Result<bool, GitError> {
        if !self.may_list(count)? || self.uses_lfs()? {
            return Ok(false);
        }
        let hooks = self.hooks_dir(&self.gix().config_snapshot());
        Ok(!hooks.join("post-checkout").exists())
    }

    /// Writes the files `paths` to the working tree as the index has them, over what is there.
    pub(crate) fn check_out_list(&self, paths: &[BString]) -> Result<(), GitError> {
        self.check_out_list_in(self.env(), paths)
    }

    /// Gives the files `paths` the entries beside them, in the working tree and then in the
    /// index. As with `git restore --staged --worktree`, the index keeps what was staged when
    /// a file cannot be written, and the files come from `entries` whatever else is staged
    /// meanwhile: they are written from a copy of the index.
    pub(crate) fn restore_list(
        &self,
        paths: &[BString],
        entries: &[TreeEntry],
    ) -> Result<(), GitError> {
        let list = || paths.iter().zip(entries.iter().copied().map(Some));
        let scratch = ScratchIndex::copy_of(&self.layout().git_dir)?;
        let env = self
            .env()
            .clone()
            .with_var("GIT_INDEX_FILE", scratch.path().as_os_str());
        self.write_index_list_in(&env, list())?;
        self.check_out_list_in(&env, paths)?;
        self.write_index_list(list())
    }

    fn check_out_list_in(&self, env: &GitEnv, paths: &[BString]) -> Result<(), GitError> {
        // Each `.gitattributes` first, from the top folder down: the files beside and below it
        // are written as it says. The others in the order of the index, as git does.
        let mut paths = paths.to_vec();
        paths.sort_by_cached_key(|path| {
            let attributes = path.rsplit_str("/").next() == Some(b".gitattributes");
            let depth = path.find_iter("/").count();
            (
                !attributes,
                if attributes { depth } else { 0 },
                path.clone(),
            )
        });
        self.git()
            .env(env)
            .args(["checkout-index", "--force", "-z", "--stdin"])
            .stdin(nul_joined(&paths))
            .run(&Interrupt::new())?
            .ensure_success()?;
        Ok(())
    }

    /// Notes in the index which files are as it has them, which spares the next status from
    /// reading each one written by a list. Exits with an error when some file differs, which
    /// is expected here.
    pub(crate) fn refresh_index(&self) -> Result<(), GitError> {
        self.git()
            .args(["update-index", "-q", "--refresh"])
            .run(&Interrupt::new())?;
        Ok(())
    }
}

/// The entries of `status` by path, without conflicts and submodules.
fn plain_entries(status: &Status) -> HashMap<&BStr, &StatusEntry> {
    status
        .entries
        .iter()
        .filter(|entry| entry.conflict.is_none() && entry.submodule.is_none())
        .filter(|entry| entry.index != Some(Change::TypeChanged))
        .map(|entry| (entry.path.as_bstr(), entry))
        .collect()
}
