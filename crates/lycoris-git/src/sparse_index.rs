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

use bstr::{BStr, BString, ByteSlice as _};
use gix::index::entry::{Flags, Mode, Stat};

use crate::many_paths::{TreeEntries, TreeEntry};
use crate::{GitError, Oid, Repository};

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

    /// Whether the working tree is a sparse checkout.
    pub(crate) fn is_sparse_checkout(&self) -> bool {
        is_sparse_checkout(&self.gix())
    }

    /// The files of `paths` that are tracked and gone from the disk, in a sparse checkout.
    /// `git add` cannot stage that for one outside the chosen folders: without `--sparse` it
    /// refuses the path, and with it it finds no such file. A file the checkout leaves out is
    /// not gone.
    pub(crate) fn deleted_outside(&self, paths: &[BString]) -> Result<Vec<BString>, GitError> {
        if !self.is_sparse_checkout() {
            return Ok(Vec::new());
        }
        let index = self.read_index()?;
        let gone = |path: &BStr| {
            index
                .entry_by_path(path)
                .is_some_and(|entry| !entry.flags.contains(Flags::SKIP_WORKTREE))
                && self.is_gone(path)
        };
        Ok(paths
            .iter()
            .filter(|path| gone(path.as_bstr()))
            .cloned()
            .collect())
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
                    Mode::from_bits_retain(u32::from(file.mode.value())),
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

/// Whether `index` is that of a sparse checkout with files outside the chosen folders.
pub(crate) fn leaves_files_out(repo: &gix::Repository, index: &gix::index::State) -> bool {
    let entries = index.entries();
    index.is_sparse()
        || is_sparse_checkout(repo)
            && entries
                .iter()
                .any(|entry| entry.flags.contains(Flags::SKIP_WORKTREE))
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
