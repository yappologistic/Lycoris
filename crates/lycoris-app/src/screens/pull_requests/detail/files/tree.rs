//! The Files tab's file tree: the changed files grouped under their folders, as rows for a
//! virtualized list.
//!
//! Folders come before files at each level, each sorted by name. A folder whose only child is
//! one folder is drawn as one row (`crates/sync/src`), as GitHub does, so deep paths do not
//! stair-step. A folder row counts the files under it and their added and removed lines; a
//! collapsed one hides them. A filter keeps the files whose path contains it (ignoring case)
//! and the folders above them, and shows every folder open.
//!
//! Building the rows sorts and groups every path, so it runs off the UI thread (`rows` is a
//! pure function over shared entries).

use std::collections::{BTreeMap, HashSet};

use lycoris_github::FileChange;

/// One changed file, from whichever source the tab reads (GitHub's listing or a local diff).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileEntry {
    /// The path after the change.
    pub path: String,
    /// Where a renamed or copied file came from.
    pub previous_path: Option<String>,
    /// What happened to it.
    pub change: FileChange,
    /// Lines added.
    pub additions: u64,
    /// Lines removed.
    pub deletions: u64,
}

impl FileEntry {
    /// The file's name: its path after the last `/`.
    pub fn name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or(&self.path)
    }
}

/// One row of the tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TreeRow {
    /// A folder (or a chain of single-child folders).
    Folder {
        /// The folder's path from the root, the key a collapse is kept under.
        path: String,
        /// What the row shows: the folder's name, or the chain's names joined by `/`.
        label: String,
        /// How deep it sits (0 at the root).
        depth: usize,
        /// Files under it, at any depth.
        files: usize,
        /// Lines added under it.
        additions: u64,
        /// Lines removed under it.
        deletions: u64,
        /// Whether its files are hidden.
        collapsed: bool,
    },
    /// The file at this index of the entries.
    File {
        /// Its index in the entries.
        index: usize,
        /// How deep it sits.
        depth: usize,
    },
}

#[derive(Default)]
struct Node<'a> {
    folders: BTreeMap<&'a str, Node<'a>>,
    files: Vec<(&'a str, usize)>,
}

#[derive(Clone, Copy, Default)]
struct Totals {
    files: usize,
    additions: u64,
    deletions: u64,
}

impl Node<'_> {
    fn totals(&self, entries: &[FileEntry]) -> Totals {
        let mut totals = self
            .folders
            .values()
            .map(|folder| folder.totals(entries))
            .fold(Totals::default(), |sum, child| Totals {
                files: sum.files + child.files,
                additions: sum.additions + child.additions,
                deletions: sum.deletions + child.deletions,
            });
        for (_, index) in &self.files {
            if let Some(entry) = entries.get(*index) {
                totals.files += 1;
                totals.additions += entry.additions;
                totals.deletions += entry.deletions;
            }
        }
        totals
    }
}

/// The rows of `entries` under `filter` (empty: every file), with the folders in `collapsed`
/// closed unless a filter is set.
pub(crate) fn rows(
    entries: &[FileEntry],
    filter: &str,
    collapsed: &HashSet<String>,
) -> Vec<TreeRow> {
    let needle = filter.trim().to_lowercase();
    let mut root = Node::default();
    for (index, entry) in entries.iter().enumerate() {
        if !needle.is_empty() && !entry.path.to_lowercase().contains(&needle) {
            continue;
        }
        let mut parts: Vec<&str> = entry.path.split('/').collect();
        let name = parts.pop().unwrap_or_default();
        let mut node = &mut root;
        for part in parts {
            node = node.folders.entry(part).or_default();
        }
        node.files.push((name, index));
    }
    let mut out = Vec::new();
    let collapsed = if needle.is_empty() {
        Some(collapsed)
    } else {
        None
    };
    flatten(&root, "", 0, entries, collapsed, &mut out);
    out
}

fn flatten(
    node: &Node<'_>,
    prefix: &str,
    depth: usize,
    entries: &[FileEntry],
    collapsed: Option<&HashSet<String>>,
    out: &mut Vec<TreeRow>,
) {
    for (name, folder) in &node.folders {
        let mut label = (*name).to_owned();
        let mut folder = folder;
        // A chain of folders each holding just one folder is one row.
        while folder.files.is_empty() && folder.folders.len() == 1 {
            let Some((child_name, child)) = folder.folders.iter().next() else {
                break;
            };
            label.push('/');
            label.push_str(child_name);
            folder = child;
        }
        let path = if prefix.is_empty() {
            label.clone()
        } else {
            format!("{prefix}/{label}")
        };
        let totals = folder.totals(entries);
        let closed = collapsed.is_some_and(|collapsed| collapsed.contains(&path));
        out.push(TreeRow::Folder {
            path: path.clone(),
            label,
            depth,
            files: totals.files,
            additions: totals.additions,
            deletions: totals.deletions,
            collapsed: closed,
        });
        if !closed {
            flatten(folder, &path, depth + 1, entries, collapsed, out);
        }
    }
    let mut files = node.files.clone();
    files.sort_unstable_by(|a, b| a.0.cmp(b.0));
    out.extend(
        files
            .into_iter()
            .map(|(_, index)| TreeRow::File { index, depth }),
    );
}

/// The file indices in the order `rows` shows them, collapsed folders included: what
/// next and previous file move through.
pub(crate) fn file_order(entries: &[FileEntry]) -> Vec<usize> {
    rows(entries, "", &HashSet::new())
        .into_iter()
        .filter_map(|row| match row {
            TreeRow::File { index, .. } => Some(index),
            TreeRow::Folder { .. } => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path: &str, additions: u64, deletions: u64) -> FileEntry {
        FileEntry {
            path: path.to_owned(),
            previous_path: None,
            change: FileChange::Modified,
            additions,
            deletions,
        }
    }

    fn labels(rows: &[TreeRow], entries: &[FileEntry]) -> Vec<String> {
        rows.iter()
            .map(|row| match row {
                TreeRow::Folder {
                    label,
                    depth,
                    files,
                    additions,
                    deletions,
                    ..
                } => format!(
                    "{}{label}/ {files} +{additions} -{deletions}",
                    "  ".repeat(*depth)
                ),
                TreeRow::File { index, depth } => {
                    format!("{}{}", "  ".repeat(*depth), entries[*index].name())
                }
            })
            .collect()
    }

    fn sample() -> Vec<FileEntry> {
        vec![
            entry("README.md", 1, 1),
            entry("crates/sync/src/fetch.rs", 10, 2),
            entry("crates/sync/src/backoff.rs", 3, 0),
            entry("crates/sync/Cargo.toml", 1, 0),
            entry("docs/guide.md", 4, 4),
        ]
    }

    #[test]
    fn folders_come_first_and_count_what_is_under_them() {
        let entries = sample();
        let rows = rows(&entries, "", &HashSet::new());
        assert_eq!(
            labels(&rows, &entries),
            [
                "crates/sync/ 3 +14 -2",
                "  src/ 2 +13 -2",
                "    backoff.rs",
                "    fetch.rs",
                "  Cargo.toml",
                "docs/ 1 +4 -4",
                "  guide.md",
                "README.md",
            ],
            "a chain of single-folder folders is one row"
        );
    }

    #[test]
    fn a_collapsed_folder_hides_its_files_and_a_filter_opens_it_again() {
        let entries = sample();
        let collapsed = HashSet::from(["crates/sync".to_owned()]);
        let closed = rows(&entries, "", &collapsed);
        assert_eq!(
            labels(&closed, &entries),
            [
                "crates/sync/ 3 +14 -2",
                "docs/ 1 +4 -4",
                "  guide.md",
                "README.md"
            ]
        );
        let filtered = rows(&entries, "FETCH", &collapsed);
        assert_eq!(
            labels(&filtered, &entries),
            ["crates/sync/src/ 1 +10 -2", "  fetch.rs"],
            "the filter ignores case and keeps only the folders above a match"
        );
    }

    #[test]
    fn next_file_follows_the_tree_not_the_listing() {
        let entries = sample();
        assert_eq!(file_order(&entries), [2, 1, 3, 4, 0]);
    }
}
