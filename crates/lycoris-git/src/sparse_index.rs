//! Reading an index that holds whole folders as one entry.
//!
//! With `git sparse-checkout set --cone --sparse-index` the index has one entry for a folder
//! outside the chosen ones: its path with a trailing `/`, the mode of a directory and the
//! folder's tree, always as in `HEAD` when git wrote it. git folds and unfolds such folders as
//! it needs, whenever it writes the index.
//!
//! So a path that is not in such an index may still be tracked, and two readings that differ
//! may hold the same files. [`FoldedFolders`] finds a path in the tree of its folder, and
//! [`Repository::unfold_differing`] writes two readings out where one is folded and the other
//! is not. The status and the list of all files are asked of git, which has its own shortcuts.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use bstr::{BStr, BString, ByteSlice as _};
use gix::index::entry::{Flags, Mode, Stat};

use crate::index::nul_joined;
use crate::many_paths::{DistinctPaths, TreeEntries, TreeEntry, index_mode};
use crate::oplog::paths::self_and_parents;
use crate::{GitError, Interrupt, Oid, Repository};

/// Options that have a git command read the index with every folder written out as its files.
/// `git diff` and `git restore` do not find a file inside a folder held as one entry (`restore`
/// since a git between 2.43 and 2.56).
pub(crate) const UNFOLDED: [&str; 2] = ["-c", "index.sparse=false"];

/// The folders an index holds as one entry, and what their trees have at some paths.
pub(crate) struct FoldedFolders<'a> {
    repo: &'a gix::Repository,
    index: &'a gix::index::State,
    trees: HashMap<BString, TreeEntries<'a>>,
}

impl<'a> FoldedFolders<'a> {
    pub(crate) fn new(repo: &'a gix::Repository, index: &'a gix::index::State) -> Self {
        FoldedFolders {
            repo,
            index,
            trees: HashMap::new(),
        }
    }

    /// The file at `path` inside a folded folder; `None` when it is in none, or the folder has
    /// no file there.
    pub(crate) fn get(&mut self, path: &BStr) -> Result<Option<TreeEntry>, GitError> {
        if !self.index.is_sparse() {
            return Ok(None);
        }
        for slash in path.find_iter("/") {
            let (folder, inside) = path.split_at(slash + 1);
            let folder = folder.as_bstr();
            let Some(entry) = self.index.entry_by_path(folder) else {
                continue;
            };
            if entry.mode != Mode::DIR || inside.is_empty() {
                return Ok(None);
            }
            let tree = self
                .trees
                .entry(folder.to_owned())
                .or_insert_with(|| TreeEntries::new(self.repo, entry.id));
            let found = tree.get(inside.as_bstr())?;
            return Ok(found.filter(|found| !found.is_directory()));
        }
        Ok(None)
    }
}

impl Repository {
    /// The object the index has for `path`, also inside a folded folder.
    pub(crate) fn staged_object(
        &self,
        index: &gix::index::State,
        path: &BStr,
    ) -> Result<Option<Oid>, GitError> {
        if let Some(entry) = index.entry_by_path(path) {
            return Ok((entry.mode != Mode::DIR).then(|| entry.id.into()));
        }
        let found = FoldedFolders::new(&self.gix(), index).get(path)?;
        Ok(found.map(|entry| entry.oid))
    }

    /// Whether the working tree is a sparse checkout, as the configuration on disk says now:
    /// `git sparse-checkout` may have run since the repository was opened.
    pub(crate) fn is_sparse_checkout(&self) -> bool {
        is_sparse_checkout(&self.fresh_gix().unwrap_or_else(|_| self.gix()))
    }

    /// The files of `paths` outside the chosen folders of a sparse checkout; none when it is no
    /// sparse checkout.
    pub(crate) fn outside(&self, paths: Vec<BString>) -> Result<Vec<BString>, GitError> {
        if paths.is_empty()
            || !self.is_sparse_checkout()
            // Without the file nothing is left out, and git refuses to answer.
            || !self.layout().git_dir.join("info/sparse-checkout").exists()
        {
            return Ok(Vec::new());
        }
        let output = self
            .git()
            .args(["sparse-checkout", "check-rules", "-z"])
            .stdin(nul_joined(&paths))
            .background_read()
            .run(&Interrupt::new())?
            .ensure_success()?;
        let chosen: HashSet<&[u8]> = output.stdout.split(|&byte| byte == 0).collect();
        Ok(paths
            .into_iter()
            .filter(|path| !chosen.contains(path.as_slice()))
            .collect())
    }

    /// Stages `paths` in a sparse checkout. `git add` cannot stage that a file outside the
    /// chosen folders is gone: without `--sparse` it refuses the path, and with it it finds no
    /// such file. So what is gone is staged on its own.
    pub(crate) fn stage_sparse(&self, paths: &[BString]) -> Result<(), GitError> {
        let given: HashSet<&BStr> = paths.iter().map(|path| without_slash(path)).collect();
        let index = self.read_index()?;
        let mut gone = DistinctPaths::default();
        let mut within = HashSet::new();
        for entry in index.entries() {
            // A file the checkout leaves out is not gone.
            if entry.mode == Mode::DIR || entry.flags.contains(Flags::SKIP_WORKTREE) {
                continue;
            }
            let path = entry.path(&index);
            let mut covering = self_and_parents(path)
                .filter(|path| given.contains(path))
                .peekable();
            if covering.peek().is_none() {
                continue;
            }
            let replaced = entry.mode != Mode::COMMIT
                && std::fs::symlink_metadata(self.worktree_path(path))
                    .is_ok_and(|metadata| metadata.is_dir());
            if replaced || self.is_gone(path) {
                gone.push(path);
                within.extend(covering);
            }
        }
        let rest: Vec<BString> = paths
            .iter()
            .filter_map(|given| {
                let path = without_slash(given);
                let on_disk = self.worktree_path(path);
                if std::fs::symlink_metadata(&on_disk).is_ok_and(|metadata| metadata.is_dir()) {
                    holds_a_file(&on_disk).then(|| given.clone())
                } else if self.is_gone(path) && within.contains(path) {
                    None
                } else {
                    // One that is neither on disk nor tracked is for git to complain about.
                    Some(path.to_owned())
                }
            })
            .collect();
        self.add_all(&rest)?;
        // A file that took the place of a folder has pushed out the folder's files.
        let index = self.read_index()?;
        let mut left = gone.into_vec();
        left.retain(|path| index.entry_by_path(path.as_bstr()).is_some());
        self.stage_deletions(&left)
    }

    /// Takes the files `paths`, which are not on disk, out of the index.
    pub(crate) fn stage_deletions(&self, paths: &[BString]) -> Result<(), GitError> {
        if paths.is_empty() {
            return Ok(());
        }
        self.write_index_list(paths.iter().map(|path| (path, None)))
    }

    /// Runs `action`, which changes only the index, also when it fails. git forgets there that a sparse checkout
    /// leaves a file out when it writes the file's entry, and then counts the file as deleted;
    /// this marks such files again.
    pub(crate) fn keeping_files_left_out(
        &self,
        action: impl FnOnce() -> Result<(), GitError>,
    ) -> Result<(), GitError> {
        if !self.is_sparse_checkout() {
            return action();
        }
        let before = self.read_index()?;
        let left_out: HashSet<&BStr> = before
            .entries()
            .iter()
            .filter(|entry| entry.flags.contains(Flags::SKIP_WORKTREE) || entry.mode == Mode::DIR)
            .map(|entry| without_slash(entry.path(&before)))
            .collect();
        let outcome = action();
        let after = self.read_index()?;
        let (mut forgotten, new): (Vec<BString>, Vec<BString>) = after
            .entries()
            .iter()
            .filter(|entry| entry.stage_raw() == 0 && !entry.flags.contains(Flags::SKIP_WORKTREE))
            .map(|entry| entry.path(&after))
            .filter(|path| {
                before
                    .entry_by_path(path)
                    .is_none_or(|entry| entry.flags.contains(Flags::SKIP_WORKTREE))
                    && self.is_gone(path)
            })
            .map(ToOwned::to_owned)
            .partition(|path| self_and_parents(path.as_bstr()).any(|path| left_out.contains(path)));
        // The deletion of a file outside, no longer staged. git leaves the file out then too.
        forgotten.extend(self.outside(new)?);
        self.update_entries("--skip-worktree", &forgotten)?;
        outcome
    }

    /// Replaces each folded folder that is not the same in both readings by its files, so that
    /// the two can be compared path by path.
    pub(crate) fn unfold_differing(
        &self,
        one: &mut gix::index::State,
        other: &mut gix::index::State,
    ) -> Result<(), GitError> {
        if !one.is_sparse() && !other.is_sparse() {
            return Ok(());
        }
        let (in_one, in_other) = (folded(one), folded(other));
        self.unfold(one, in_one.difference(&in_other))?;
        self.unfold(other, in_other.difference(&in_one))
    }

    fn unfold<'a>(
        &self,
        index: &mut gix::index::State,
        folders: impl Iterator<Item = &'a (BString, gix::ObjectId)>,
    ) -> Result<(), GitError> {
        let repo = self.gix();
        let mut unfolded = HashSet::new();
        for (folder, tree) in folders {
            let failed = |error: gix::Error| {
                GitError::gix(format!("cannot read the folder {folder}"), error)
            };
            let files = repo
                .find_tree(*tree)
                .map_err(failed)?
                .traverse()
                .breadthfirst
                .files()
                .map_err(failed)?;
            for file in files {
                if file.mode.is_tree() {
                    continue;
                }
                let mut path = folder.clone();
                path.extend_from_slice(&file.filepath);
                index.dangerously_push_entry(
                    Stat::default(),
                    file.oid,
                    Flags::SKIP_WORKTREE,
                    Mode::from_bits_retain(index_mode(file.mode)),
                    path.as_bstr(),
                );
            }
            unfolded.insert(folder.as_bstr());
        }
        if !unfolded.is_empty() {
            index.remove_entries(|_, path, entry| {
                entry.mode == Mode::DIR && unfolded.contains(path)
            });
            index.sort_entries();
        }
        Ok(())
    }
}

fn is_sparse_checkout(repo: &gix::Repository) -> bool {
    repo.config_snapshot().boolean("core.sparseCheckout") == Some(true)
}

fn without_slash(path: &[u8]) -> &BStr {
    path.strip_suffix(b"/").unwrap_or(path).as_bstr()
}

/// Whether `path` is a file, or a folder with one somewhere in it.
fn holds_a_file(path: &Path) -> bool {
    if !std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir()) {
        return true;
    }
    // A folder that cannot be read is for git to complain about.
    std::fs::read_dir(path).map_or(true, |entries| {
        entries.flatten().any(|entry| holds_a_file(&entry.path()))
    })
}

/// Whether `index` is that of a sparse checkout with files outside the chosen folders.
pub(crate) fn leaves_files_out(repo: &Repository, index: &gix::index::State) -> bool {
    let entries = index.entries();
    index.is_sparse()
        || entries
            .iter()
            .any(|entry| entry.flags.contains(Flags::SKIP_WORKTREE))
            && repo.is_sparse_checkout()
}

/// The folders `index` holds as one entry, each with its tree.
fn folded(index: &gix::index::State) -> HashSet<(BString, gix::ObjectId)> {
    index
        .entries()
        .iter()
        .filter(|entry| entry.mode == Mode::DIR)
        .map(|entry| (entry.path(index).to_owned(), entry.id))
        .collect()
}
