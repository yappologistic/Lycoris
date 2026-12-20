//! [`TreeModel`]: the Code screen's file tree as data.
//!
//! The tree is lazy: it holds the entries of the directories that were opened and nothing
//! else. Opening a folder marks it open and, when its entries are not held yet, names it as
//! the one directory to read ([`TreeModel::expand`] returns `true`); the screen reads that
//! one level in the background (`Repository::tree_entries`) and hands it to
//! [`TreeModel::loaded`]. No call here ever asks for more than the directory named, so the
//! root of a repository with tens of thousands of files costs one read.
//!
//! [`TreeModel::rows`] is the flattened, visible tree in display order: inside every
//! directory the folders (and submodules) come first, then the files, each group in git's
//! own order, the way github.com lists a directory.
//!
//! Pure data: no git, no GPUI. The screen owns the reads and the drawing.

use std::collections::{HashMap, HashSet};

use bstr::{BStr, BString, ByteSlice as _};
use lycoris_git::{TreeEntry, TreeEntryKind};

/// One visible row of the tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TreeRow {
    /// The entry's path from the repository's root.
    pub(crate) path: BString,
    /// Its name inside its directory.
    pub(crate) name: BString,
    /// What it is.
    pub(crate) kind: TreeEntryKind,
    /// How deep it sits: 0 for the root's entries.
    pub(crate) depth: usize,
    /// For a directory: whether it is open.
    pub(crate) open: bool,
    /// For an open directory: whether its entries are still being read.
    pub(crate) loading: bool,
}

/// The lazily read tree of one commit.
#[derive(Debug, Default)]
pub(crate) struct TreeModel {
    /// The entries of every directory read so far, in display order, by directory path
    /// (the root is the empty path).
    children: HashMap<BString, Vec<TreeEntry>>,
    /// The directories shown open.
    open: HashSet<BString>,
    /// The directories that could not be read, with why.
    failed: HashMap<BString, String>,
    rows: Vec<TreeRow>,
}

impl TreeModel {
    /// An empty tree: nothing read, nothing open.
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// The visible rows, top to bottom.
    pub(crate) fn rows(&self) -> &[TreeRow] {
        &self.rows
    }

    /// Whether `dir` is shown open.
    pub(crate) fn is_open(&self, dir: &BStr) -> bool {
        self.open.contains(dir)
    }

    /// Why the root could not be read, when it could not.
    pub(crate) fn root_failure(&self) -> Option<&str> {
        self.failed.get(b"".as_bstr()).map(String::as_str)
    }

    /// Takes the entries of `dir` as git lists them and shows them when `dir` is visible.
    pub(crate) fn loaded(&mut self, dir: &BStr, mut entries: Vec<TreeEntry>) {
        // Stable: inside each group git's order stays.
        entries.sort_by_key(|entry| !is_folder(entry.kind));
        self.failed.remove(dir);
        self.children.insert(dir.to_owned(), entries);
        self.rebuild();
    }

    /// Notes that `dir` could not be read; it closes again so it can be retried.
    pub(crate) fn failed(&mut self, dir: &BStr, reason: String) {
        self.open.remove(dir);
        self.failed.insert(dir.to_owned(), reason);
        self.rebuild();
    }

    /// Opens `dir`. Returns `true` when its entries must be read first (that one level).
    pub(crate) fn expand(&mut self, dir: &BStr) -> bool {
        self.open.insert(dir.to_owned());
        self.rebuild();
        !self.children.contains_key(dir)
    }

    /// Closes `dir`; what was read below it is kept for the next time it opens.
    pub(crate) fn collapse(&mut self, dir: &BStr) {
        self.open.remove(dir);
        self.rebuild();
    }

    /// The row of `path`, when it is visible.
    pub(crate) fn position(&self, path: &BStr) -> Option<usize> {
        self.rows.iter().position(|row| row.path == path)
    }

    /// The directories above `path`, outermost first (`a`, `a/b` for `a/b/c.rs`): what must
    /// be open for `path` to be visible.
    pub(crate) fn ancestors(path: &BStr) -> Vec<BString> {
        path.find_iter("/")
            .map(|slash| path.get(..slash).unwrap_or_default().into())
            .collect()
    }

    /// The directory `path` lies in; the root (empty) for a top-level entry.
    pub(crate) fn parent(path: &BStr) -> &BStr {
        match path.rfind_byte(b'/') {
            Some(slash) => path.get(..slash).unwrap_or_default().as_bstr(),
            None => b"".as_bstr(),
        }
    }

    /// Recomputes the visible rows from what is held and what is open.
    fn rebuild(&mut self) {
        let mut rows = Vec::new();
        // The directories still to list, the next one last; each with its depth.
        let mut stack: Vec<(std::slice::Iter<'_, TreeEntry>, BString, usize)> = Vec::new();
        if let Some(root) = self.children.get(b"".as_bstr()) {
            stack.push((root.iter(), BString::default(), 0));
        }
        while let Some((entries, dir, depth)) = stack.last_mut() {
            let Some(entry) = entries.next() else {
                stack.pop();
                continue;
            };
            let mut path = dir.clone();
            if !path.is_empty() {
                path.push(b'/');
            }
            path.extend_from_slice(&entry.name);
            let depth = *depth;
            let directory = entry.kind == TreeEntryKind::Directory;
            let open = directory && self.open.contains(&path);
            let held = self.children.get(&path);
            rows.push(TreeRow {
                path: path.clone(),
                name: entry.name.clone(),
                kind: entry.kind,
                depth,
                open,
                loading: open && held.is_none(),
            });
            if let (true, Some(children)) = (open, held) {
                stack.push((children.iter(), path, depth + 1));
            }
        }
        self.rows = rows;
    }
}

/// Whether an entry is listed with the folders: directories and submodules.
fn is_folder(kind: TreeEntryKind) -> bool {
    matches!(kind, TreeEntryKind::Directory | TreeEntryKind::Submodule)
}

#[cfg(test)]
mod tests {
    use lycoris_git::Oid;

    use super::*;

    fn entry(name: &str, kind: TreeEntryKind) -> TreeEntry {
        let oid: Oid = "ab".repeat(20).parse().unwrap();
        TreeEntry {
            name: name.into(),
            kind,
            mode: 0,
            oid,
        }
    }

    fn names(model: &TreeModel) -> Vec<String> {
        model
            .rows()
            .iter()
            .map(|row| format!("{}{}", "  ".repeat(row.depth), row.path))
            .collect()
    }

    fn root() -> Vec<TreeEntry> {
        vec![
            entry("Cargo.toml", TreeEntryKind::File),
            entry("README.md", TreeEntryKind::File),
            entry("docs", TreeEntryKind::Directory),
            entry("src", TreeEntryKind::Directory),
            entry("vendor", TreeEntryKind::Submodule),
        ]
    }

    #[test]
    fn folders_come_first_and_each_group_keeps_gits_order() {
        let mut model = TreeModel::new();
        assert_eq!(names(&model), Vec::<String>::new());
        model.loaded(b"".as_bstr(), root());
        assert_eq!(
            names(&model),
            ["docs", "src", "vendor", "Cargo.toml", "README.md"]
        );
    }

    #[test]
    fn opening_a_folder_asks_for_that_level_once_and_shows_it_in_place() {
        let mut model = TreeModel::new();
        model.loaded(b"".as_bstr(), root());
        assert!(model.expand(b"src".as_bstr()), "src has not been read");
        let src = model.position(b"src".as_bstr()).unwrap();
        assert!(model.rows()[src].open && model.rows()[src].loading);
        model.loaded(
            b"src".as_bstr(),
            vec![
                entry("lib.rs", TreeEntryKind::File),
                entry("ui", TreeEntryKind::Directory),
            ],
        );
        assert_eq!(
            names(&model),
            [
                "docs",
                "src",
                "  src/ui",
                "  src/lib.rs",
                "vendor",
                "Cargo.toml",
                "README.md"
            ]
        );
        assert!(!model.rows()[src].loading);
        model.collapse(b"src".as_bstr());
        assert_eq!(model.rows().len(), 5);
        assert!(
            !model.expand(b"src".as_bstr()),
            "what was read is kept: no second read"
        );
        assert_eq!(model.rows().len(), 7);
    }

    #[test]
    fn entries_of_a_closed_or_hidden_folder_are_held_but_not_shown() {
        let mut model = TreeModel::new();
        model.loaded(b"".as_bstr(), root());
        // Read before its parent is open (a path opened from elsewhere).
        model.loaded(
            b"src/ui".as_bstr(),
            vec![entry("view.rs", TreeEntryKind::File)],
        );
        model.expand(b"src/ui".as_bstr());
        assert_eq!(
            model.rows().len(),
            5,
            "src is closed, so nothing below it shows"
        );
        model.expand(b"src".as_bstr());
        model.loaded(
            b"src".as_bstr(),
            vec![entry("ui", TreeEntryKind::Directory)],
        );
        assert_eq!(
            names(&model),
            [
                "docs",
                "src",
                "  src/ui",
                "    src/ui/view.rs",
                "vendor",
                "Cargo.toml",
                "README.md"
            ]
        );
    }

    #[test]
    fn a_failed_folder_closes_and_can_be_asked_for_again() {
        let mut model = TreeModel::new();
        model.loaded(b"".as_bstr(), root());
        assert!(model.expand(b"docs".as_bstr()));
        model.failed(b"docs".as_bstr(), "gone".to_owned());
        assert!(!model.is_open(b"docs".as_bstr()));
        assert!(model.expand(b"docs".as_bstr()), "still not read");
        model.failed(b"".as_bstr(), "no commit".to_owned());
        assert_eq!(model.root_failure(), Some("no commit"));
    }

    #[test]
    fn ancestors_and_parents_follow_the_slashes() {
        assert_eq!(
            TreeModel::ancestors(b"a/b/c.rs".as_bstr()),
            [BString::from("a"), BString::from("a/b")]
        );
        assert_eq!(
            TreeModel::ancestors(b"top.rs".as_bstr()),
            Vec::<BString>::new()
        );
        assert_eq!(TreeModel::parent(b"a/b/c.rs".as_bstr()), "a/b");
        assert_eq!(TreeModel::parent(b"top.rs".as_bstr()), "");
    }
}
