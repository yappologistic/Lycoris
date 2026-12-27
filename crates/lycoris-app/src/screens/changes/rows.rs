//! The file list's view-model: the rows the Changes list draws, derived from the status.
//!
//! Both presentations read the same index, so there is no state of their own:
//!
//! - **Simple**: one row per changed file; its checkbox is the index (checked = fully staged,
//!   mixed = partially staged, empty = nothing staged). Tracked files first, then untracked
//!   ones, each by path.
//! - **Split**: a "Staged" section with each file's staged change and an "Unstaged" section
//!   with its unstaged change (untracked files included); a partially staged file is in both.
//!
//! Untracked directories that hold no tracked file collapse to one row with their file count;
//! which directories qualify comes from git (`ls-files --directory`) because the
//! status alone cannot tell a new directory from a known one with a new file. Conflicted
//! paths are not rows: the conflicts panel lists them above the list. A text filter (fuzzy
//! over the path) and a status filter narrow the rows, and the tree presentation
//! groups them under their folders, with single-child chains joined ("crates/sync/src").
//!
//! Everything here is pure; the screen derives it off the UI thread when the status is large.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use bstr::{BStr, BString, ByteSlice as _};
use gpui::SharedString;
use lycoris_git::{Change, Status, StatusEntry};
use lycoris_store::StagingMode;
use lycoris_ui::{CheckState, FileChange};

use crate::fuzzy;

/// Which list a row belongs to: the single simple list, or a section of the split one. Part
/// of a row's identity, because a partially staged file has a row in each section.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Section {
    /// The simple list.
    All,
    /// Split mode's "Staged" section.
    Staged,
    /// Split mode's "Unstaged" section.
    Unstaged,
}

/// Identifies a file row across refreshes: selection and the keyboard cursor hold these.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct RowKey {
    /// The list the row is in.
    pub(crate) section: Section,
    /// The file's path; for a collapsed untracked directory, the directory without a
    /// trailing `/` (git stages and cleans a directory path as everything below it).
    pub(crate) path: BString,
}

/// The status filter chips.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum StatusFilter {
    /// Files with a staged change.
    Staged,
    /// Tracked files with an unstaged change.
    Unstaged,
    /// Untracked files.
    Untracked,
}

impl StatusFilter {
    /// Every chip, in display order.
    pub(crate) const ALL: [StatusFilter; 3] = [Self::Staged, Self::Unstaged, Self::Untracked];

    /// The chip's label.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Staged => "Staged",
            Self::Unstaged => "Unstaged",
            Self::Untracked => "Untracked",
        }
    }
}

/// How the list is presented and narrowed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ListOptions {
    /// Simple or split (`behaviour.staging_mode`).
    pub(crate) mode: StagingMode,
    /// Folders with their files under them instead of a flat list.
    pub(crate) tree: bool,
    /// Fuzzy text over the path; empty shows everything.
    pub(crate) text: String,
    /// Only files of this kind, when set.
    pub(crate) status: Option<StatusFilter>,
}

impl ListOptions {
    /// Whether a filter hides anything.
    pub(crate) fn is_filtering(&self) -> bool {
        !self.text.trim().is_empty() || self.status.is_some()
    }
}

/// One changed file (or collapsed untracked directory) in the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FileRow {
    /// Identity across refreshes.
    pub(crate) key: RowKey,
    /// The old path of a staged rename or copy.
    pub(crate) old_path: Option<BString>,
    /// The label: the file name ("old.rs → new.rs" for a rename, "build/" for a directory).
    pub(crate) name: SharedString,
    /// The directory, shown muted after the label; empty at the root and in tree mode.
    pub(crate) dir: SharedString,
    /// The status letter.
    pub(crate) change: FileChange,
    /// The checkbox: the index state of what the row stands for.
    pub(crate) check: CheckState,
    /// Whether the index holds a change of this file.
    pub(crate) staged: bool,
    /// Whether the working tree holds a change the index lacks (untracked included).
    pub(crate) unstaged: bool,
    /// The file is untracked (or the row is a collapsed untracked directory).
    pub(crate) untracked: bool,
    /// For a collapsed untracked directory, the number of files in it.
    pub(crate) directory_files: Option<usize>,
    /// Folder depth in tree mode (0 at the root), for the indent.
    pub(crate) depth: usize,
}

impl FileRow {
    /// The paths a stage, unstage or discard of this row names: the file, plus the source
    /// of a staged rename so both sides move together.
    pub(crate) fn paths(&self) -> Vec<BString> {
        self.old_path
            .iter()
            .cloned()
            .chain([self.key.path.clone()])
            .collect()
    }
}

/// A folder in tree mode.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FolderRow {
    /// The list the folder is in.
    pub(crate) section: Section,
    /// The folder's path with a trailing `/` (staging it stages everything below).
    pub(crate) path: BString,
    /// What the row shows: the joined chain of single-child folders ("crates/sync/src").
    pub(crate) name: SharedString,
    /// Folder depth (0 at the root).
    pub(crate) depth: usize,
    /// Checked when every file below is fully staged, empty when none has anything staged,
    /// mixed otherwise.
    pub(crate) check: CheckState,
    /// Number of files below.
    pub(crate) files: usize,
}

/// One row of the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Row {
    /// A split-mode section header with its file count.
    Header {
        /// The section.
        section: Section,
        /// Files in it (after filtering).
        count: usize,
    },
    /// A folder (tree mode).
    Folder(FolderRow),
    /// A file.
    File(FileRow),
}

impl Row {
    /// The file row, if this is one.
    pub(crate) fn file(&self) -> Option<&FileRow> {
        match self {
            Self::File(file) => Some(file),
            Self::Header { .. } | Self::Folder(_) => None,
        }
    }
}

/// The derived list and its counts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ChangeList {
    /// The rows in display order.
    pub(crate) rows: Vec<Row>,
    /// Changed files (collapsed directories count their files), conflicts excluded.
    pub(crate) files: usize,
    /// Files with a staged change: what a commit takes.
    pub(crate) staged: usize,
    /// Of those, the ones the filter hides.
    pub(crate) hidden_staged: usize,
    /// Conflicted paths, which the conflicts panel lists.
    pub(crate) conflicts: usize,
    /// Whether a shown row of the simple list is not fully staged.
    pub(crate) unstaged_shown: bool,
    /// The indices among `rows` of the file rows, in display order.
    files_at: Vec<usize>,
    /// The same indices in the order of the rows' keys, to look a key up.
    by_key: Vec<usize>,
}

impl ChangeList {
    /// A list of `rows` with nothing counted yet. Everything a key press or a frame asks is
    /// prepared here, off the UI thread: neither then walks the rows.
    fn new(rows: Vec<Row>) -> Self {
        let files_at: Vec<usize> = (0..rows.len())
            .filter(|&index| rows.get(index).and_then(Row::file).is_some())
            .collect();
        let mut by_key = files_at.clone();
        by_key.sort_by_key(|&index| rows.get(index).and_then(Row::file).map(|file| &file.key));
        let unstaged_shown = rows
            .iter()
            .filter_map(Row::file)
            .any(|row| row.key.section == Section::All && row.check != CheckState::Checked);
        ChangeList {
            rows,
            unstaged_shown,
            files_at,
            by_key,
            ..ChangeList::default()
        }
    }

    /// The file rows in display order.
    pub(crate) fn file_rows(&self) -> impl Iterator<Item = &FileRow> {
        let rows = self.rows.iter().filter_map(Row::file);
        #[cfg(test)]
        let rows = rows.inspect(|_| tests::WALKED.set(tests::WALKED.get() + 1));
        rows
    }

    /// Drops the keys without a row from `selection`. One walk over the rows, however many
    /// keys there are: Ctrl+A selects every file, and every refresh asks this.
    pub(crate) fn retain_listed(&self, selection: &mut BTreeSet<RowKey>) {
        if selection.is_empty() {
            return;
        }
        let listed = self.file_rows().map(|row| &row.key);
        *selection = listed
            .filter(|key| selection.contains(*key))
            .cloned()
            .collect();
    }

    /// The file row the cursor moves to when `gone` leave the list: the one after the last of
    /// them, else the nearest one before it.
    pub(crate) fn beside(&self, gone: &[FileRow]) -> Option<&RowKey> {
        let gone: HashSet<&RowKey> = gone.iter().map(|row| &row.key).collect();
        let keys: Vec<&RowKey> = self.file_rows().map(|row| &row.key).collect();
        let last = keys.iter().rposition(|key| gone.contains(key))?;
        let after = keys.iter().skip(last + 1).find(|key| !gone.contains(*key));
        let before = keys.iter().take(last).rev();
        after
            .or_else(|| before.into_iter().find(|key| !gone.contains(*key)))
            .copied()
    }

    /// The file row at `index` of [`ChangeList::rows`].
    fn file_at(&self, index: usize) -> Option<&FileRow> {
        #[cfg(test)]
        tests::WALKED.set(tests::WALKED.get() + 1);
        self.rows.get(index).and_then(Row::file)
    }

    /// The file row with `key`.
    pub(crate) fn find(&self, key: &RowKey) -> Option<&FileRow> {
        self.position(key).and_then(|index| self.file_at(index))
    }

    /// The index of the file row with `key` among [`ChangeList::rows`]: the first one, as a
    /// deleted file and a new folder of its name have the same key.
    pub(crate) fn position(&self, key: &RowKey) -> Option<usize> {
        let key_at = |index: usize| self.file_at(index).map(|row| &row.key);
        let first = self
            .by_key
            .partition_point(|&index| key_at(index) < Some(key));
        let index = *self.by_key.get(first)?;
        (key_at(index) == Some(key)).then_some(index)
    }

    /// Which file row `key` is, counted among the file rows.
    fn file_number(&self, key: &RowKey) -> Option<usize> {
        self.files_at.binary_search(&self.position(key)?).ok()
    }

    /// The first file row's key, or the last one's.
    pub(crate) fn edge(&self, last: bool) -> Option<&RowKey> {
        let index = if last {
            self.files_at.last()
        } else {
            self.files_at.first()
        };
        self.file_at(*index?).map(|row| &row.key)
    }

    /// The key of the file row after `key`, or before it; `None` past either end.
    pub(crate) fn neighbour(&self, key: &RowKey, forward: bool) -> Option<&RowKey> {
        let from = self.file_number(key)?;
        let to = if forward {
            from + 1
        } else {
            from.checked_sub(1)?
        };
        self.file_at(*self.files_at.get(to)?).map(|row| &row.key)
    }

    /// The keys of the file rows from `from` to `to`, both included, whichever comes first.
    pub(crate) fn between(&self, from: &RowKey, to: &RowKey) -> Option<Vec<RowKey>> {
        let (from, to) = (self.file_number(from)?, self.file_number(to)?);
        let between = self.files_at.get(from.min(to)..=from.max(to))?;
        let rows = between.iter().filter_map(|&index| self.file_at(index));
        Some(rows.map(|row| row.key.clone()).collect())
    }
}

/// Builds the list for `status`. `untracked_dirs` are the untracked directories git reports
/// as wholly new (each ending in `/`); untracked files inside one collapse into its row.
pub(crate) fn build(
    status: &Status,
    untracked_dirs: &[BString],
    options: &ListOptions,
) -> ChangeList {
    let entries: Vec<&StatusEntry> = status
        .entries
        .iter()
        .filter(|entry| entry.conflict.is_none())
        .collect();
    let conflicts = status.entries.len() - entries.len();
    let units = collapse(&entries, untracked_dirs);
    let files = units.iter().map(Unit::file_count).sum();
    let staged_units = units.iter().filter(|unit| unit.staged()).count();

    let sections: &[Section] = match options.mode {
        StagingMode::Simple => &[Section::All],
        StagingMode::Split => &[Section::Staged, Section::Unstaged],
    };
    let mut rows = Vec::new();
    let mut visible_staged = 0;
    for &section in sections {
        let mut section_rows: Vec<FileRow> = units
            .iter()
            .filter_map(|unit| unit.row(section))
            .filter(|row| matches(row, options))
            .collect();
        if section != Section::Unstaged {
            visible_staged += section_rows.iter().filter(|row| row.staged).count();
        }
        if section == Section::All && !options.tree {
            // Tracked files first, then untracked ones, each by path.
            section_rows
                .sort_by(|a, b| (a.untracked, &a.key.path).cmp(&(b.untracked, &b.key.path)));
        }
        if section != Section::All {
            rows.push(Row::Header {
                section,
                count: section_rows.len(),
            });
        }
        if options.tree {
            rows.extend(tree(section, section_rows));
        } else {
            rows.extend(section_rows.into_iter().map(Row::File));
        }
    }
    ChangeList {
        files,
        staged: staged_units,
        hidden_staged: staged_units.saturating_sub(visible_staged),
        conflicts,
        ..ChangeList::new(rows)
    }
}

/// A file, or the untracked files of a wholly new directory.
#[derive(Debug)]
enum Unit<'a> {
    File(&'a StatusEntry),
    Directory { path: BString, files: usize },
}

impl Unit<'_> {
    fn file_count(&self) -> usize {
        match self {
            Self::File(_) => 1,
            Self::Directory { files, .. } => *files,
        }
    }

    fn staged(&self) -> bool {
        matches!(self, Self::File(entry) if entry.index.is_some())
    }

    /// The row for this unit in `section`, or `None` when it has nothing to show there.
    fn row(&self, section: Section) -> Option<FileRow> {
        match self {
            Self::Directory { path, files } => (section != Section::Staged).then(|| {
                let (dir, name) = split_path(path.as_bstr());
                FileRow {
                    key: RowKey {
                        section,
                        path: path.clone(),
                    },
                    old_path: None,
                    name: format!("{name}/").into(),
                    dir: dir.into(),
                    change: FileChange::Untracked,
                    check: CheckState::Unchecked,
                    staged: false,
                    unstaged: true,
                    untracked: true,
                    directory_files: Some(*files),
                    depth: 0,
                }
            }),
            Self::File(entry) => file_row(entry, section),
        }
    }
}

/// Groups the untracked entries inside `untracked_dirs` into one unit per directory. A
/// directory holding a single file shows that file: one row either way, and the name says
/// more than "1 file".
fn collapse<'a>(entries: &[&'a StatusEntry], untracked_dirs: &[BString]) -> Vec<Unit<'a>> {
    let new_directories: HashSet<&[u8]> = untracked_dirs.iter().map(|dir| dir.as_slice()).collect();
    let mut directories: BTreeMap<&BStr, Vec<&'a StatusEntry>> = BTreeMap::new();
    let mut units = Vec::with_capacity(entries.len());
    for entry in entries {
        let untracked = entry.worktree == Some(Change::Untracked) && entry.index.is_none();
        let directory = untracked
            .then(|| directory_of(entry.path.as_bstr(), &new_directories))
            .flatten();
        match directory {
            Some(dir) => directories.entry(dir).or_default().push(entry),
            None => units.push(Unit::File(entry)),
        }
    }
    for (path, files) in directories {
        match files.as_slice() {
            [only] => units.push(Unit::File(only)),
            _ => units.push(Unit::Directory {
                path: BString::from(path.strip_suffix(b"/").unwrap_or(path)),
                files: files.len(),
            }),
        }
    }
    units
}

/// The outermost of `directories` (each ending in `/`) that `path` is in. Asks for each folder
/// of the path, so a thousand new files in a thousand new folders are not a million compares.
fn directory_of<'a>(path: &'a BStr, directories: &HashSet<&[u8]>) -> Option<&'a BStr> {
    path.find_iter(b"/")
        .filter_map(|slash| path.get(..=slash))
        .inspect(|_| {
            #[cfg(test)]
            tests::WALKED.set(tests::WALKED.get() + 1);
        })
        .find(|folder| folder.len() < path.len() && directories.contains(folder))
        .map(BStr::new)
}

/// The row of a file entry in `section`.
fn file_row(entry: &StatusEntry, section: Section) -> Option<FileRow> {
    let untracked = entry.worktree == Some(Change::Untracked) && entry.index.is_none();
    let (change, check) = match section {
        Section::All => {
            let check = match (entry.index.is_some(), entry.worktree.is_some()) {
                (true, false) => CheckState::Checked,
                (true, true) => CheckState::Mixed,
                (false, _) => CheckState::Unchecked,
            };
            (combined_change(entry), check)
        }
        Section::Staged => (letter(entry.index?), CheckState::Checked),
        Section::Unstaged => (letter(entry.worktree?), CheckState::Unchecked),
    };
    // Split mode's unstaged side of a rename is a plain modification of the new path.
    let old_path = match section {
        Section::All | Section::Staged => entry.renamed_from.clone(),
        Section::Unstaged => None,
    };
    let (dir, name) = split_path(entry.path.as_bstr());
    let name = match &old_path {
        Some(old) => format!("{} \u{2192} {name}", split_path(old.as_bstr()).1),
        None => name,
    };
    Some(FileRow {
        key: RowKey {
            section,
            path: entry.path.clone(),
        },
        old_path,
        name: name.into(),
        dir: dir.into(),
        change,
        check,
        staged: entry.index.is_some() && section != Section::Unstaged,
        unstaged: entry.worktree.is_some() && section != Section::Staged,
        untracked,
        directory_files: None,
        depth: 0,
    })
}

/// The letter a simple-mode row shows for both sides together: what the file is relative to
/// `HEAD` (a staged new file is "A" even after further edits).
fn combined_change(entry: &StatusEntry) -> FileChange {
    match (entry.index, entry.worktree) {
        (None, Some(Change::Untracked)) => FileChange::Untracked,
        (Some(Change::Added), _) | (None, Some(Change::Added)) => FileChange::Added,
        (Some(Change::Renamed), _) => FileChange::Renamed,
        (Some(Change::Copied), _) => FileChange::Copied,
        (Some(Change::Deleted), _) | (_, Some(Change::Deleted)) => FileChange::Deleted,
        _ => FileChange::Modified,
    }
}

/// The letter for one side's change.
fn letter(change: Change) -> FileChange {
    match change {
        Change::Added => FileChange::Added,
        Change::Modified | Change::TypeChanged => FileChange::Modified,
        Change::Deleted => FileChange::Deleted,
        Change::Renamed => FileChange::Renamed,
        Change::Copied => FileChange::Copied,
        Change::Untracked => FileChange::Untracked,
    }
}

/// `path` split into its directory (without the trailing `/`) and file name.
fn split_path(path: &BStr) -> (String, String) {
    let trimmed = path.strip_suffix(b"/").unwrap_or(path);
    match trimmed.rfind_byte(b'/') {
        Some(slash) => {
            let (dir, name) = trimmed.split_at(slash);
            (
                dir.to_str_lossy().into_owned(),
                name.get(1..)
                    .unwrap_or_default()
                    .to_str_lossy()
                    .into_owned(),
            )
        }
        None => (String::new(), trimmed.to_str_lossy().into_owned()),
    }
}

/// Whether `row` passes the filters.
fn matches(row: &FileRow, options: &ListOptions) -> bool {
    let status = match options.status {
        None => true,
        Some(StatusFilter::Staged) => row.staged,
        Some(StatusFilter::Unstaged) => row.unstaged && !row.untracked,
        Some(StatusFilter::Untracked) => row.untracked,
    };
    let text = options.text.trim();
    status && (text.is_empty() || fuzzy::score(text, &row.key.path.to_str_lossy()).is_some())
}

/// A folder of the tree being built: its subfolders and files, by name.
#[derive(Default)]
struct Node {
    folders: BTreeMap<String, Node>,
    files: Vec<FileRow>,
}

impl Node {
    fn count(&self) -> usize {
        self.files.len() + self.folders.values().map(Node::count).sum::<usize>()
    }

    /// Every file below, for the folder's checkbox.
    fn checks(&self, out: &mut Vec<CheckState>) {
        out.extend(self.files.iter().map(|file| file.check));
        for folder in self.folders.values() {
            folder.checks(out);
        }
    }
}

/// `files` of one section as a tree: folders first (by name), then files (by name).
fn tree(section: Section, files: Vec<FileRow>) -> Vec<Row> {
    let mut root = Node::default();
    for file in files {
        let mut node = &mut root;
        let dir = file.dir.to_string();
        for part in dir.split('/').filter(|part| !part.is_empty()) {
            node = node.folders.entry(part.to_owned()).or_default();
        }
        node.files.push(file);
    }
    let mut rows = Vec::new();
    emit(section, &root, "", 0, &mut rows);
    rows
}

fn emit(section: Section, node: &Node, prefix: &str, depth: usize, rows: &mut Vec<Row>) {
    for (name, child) in &node.folders {
        // Join single-child chains: a folder whose only content is one folder.
        let mut label = name.clone();
        let mut path = format!("{prefix}{name}/");
        let mut child = child;
        while child.files.is_empty() && child.folders.len() == 1 {
            let Some((next_name, next)) = child.folders.iter().next() else {
                break;
            };
            label = format!("{label}/{next_name}");
            path = format!("{path}{next_name}/");
            child = next;
        }
        let mut checks = Vec::new();
        child.checks(&mut checks);
        rows.push(Row::Folder(FolderRow {
            section,
            path: BString::from(path.as_str()),
            name: label.into(),
            depth,
            check: aggregate(&checks),
            files: child.count(),
        }));
        emit(section, child, &path, depth + 1, rows);
    }
    let mut files: Vec<&FileRow> = node.files.iter().collect();
    files.sort_by(|a, b| a.name.cmp(&b.name));
    rows.extend(files.into_iter().map(|file| {
        Row::File(FileRow {
            dir: SharedString::default(),
            depth,
            ..file.clone()
        })
    }));
}

/// A folder's checkbox from its files' checkboxes.
fn aggregate(checks: &[CheckState]) -> CheckState {
    if checks.iter().all(|check| *check == CheckState::Checked) {
        CheckState::Checked
    } else if checks.iter().all(|check| *check == CheckState::Unchecked) {
        CheckState::Unchecked
    } else {
        CheckState::Mixed
    }
}

#[cfg(test)]
mod tests {
    use lycoris_git::ConflictKind;

    use super::*;

    thread_local! {
        /// How many file rows, or folders of new files, this test's thread has looked at.
        pub(super) static WALKED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    fn entry(path: &str, index: Option<Change>, worktree: Option<Change>) -> StatusEntry {
        StatusEntry {
            path: path.into(),
            index,
            index_oid: None,
            worktree,
            renamed_from: None,
            conflict: None,
            submodule: None,
        }
    }

    fn status(entries: Vec<StatusEntry>) -> Status {
        Status {
            entries,
            warnings: Vec::new(),
        }
    }

    fn simple() -> ListOptions {
        ListOptions::default()
    }

    /// Each row as `name dir letter check`, for compact expectations.
    fn describe(list: &ChangeList) -> Vec<String> {
        list.rows
            .iter()
            .map(|row| match row {
                Row::Header { section, count } => format!("# {section:?} {count}"),
                Row::Folder(folder) => format!(
                    "{}{}/ {:?} {}",
                    "  ".repeat(folder.depth),
                    folder.name,
                    folder.check,
                    folder.files
                ),
                Row::File(file) => format!(
                    "{}{} [{}] {:?} {:?}",
                    "  ".repeat(file.depth),
                    file.name,
                    file.dir,
                    file.change,
                    file.check
                ),
            })
            .collect()
    }

    /// `count` modified files.
    fn modified(count: usize) -> ChangeList {
        let entries = (0..count)
            .map(|file| entry(&format!("{file:04}"), None, Some(Change::Modified)))
            .collect();
        build(&status(entries), &[], &simple())
    }

    #[test]
    fn a_refresh_with_every_file_selected_walks_the_list_once() {
        let mut selection: BTreeSet<RowKey> = modified(600)
            .file_rows()
            .map(|row| row.key.clone())
            .collect();
        let now = modified(500);
        WALKED.set(0);
        now.retain_listed(&mut selection);
        assert_eq!(WALKED.get(), 500, "rows walked for 600 selected files");
        assert_eq!(selection.len(), 500, "files that left the list are dropped");
        assert!(selection.iter().all(|key| now.find(key).is_some()));
    }

    /// The next number of a fixed sequence, below `below`.
    fn next(seed: &mut u64, below: usize) -> usize {
        *seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        usize::try_from(*seed >> 33).unwrap() % below
    }

    /// A list of up to 60 files in a few folders, in any state, presented in any way.
    fn any_list(seed: &mut u64) -> ChangeList {
        let changes = [None, Some(Change::Modified), Some(Change::Added)];
        let mut entries = BTreeMap::new();
        for _ in 0..next(seed, 60) {
            let depth = next(seed, 4);
            let folders: String = (0..depth)
                .map(|_| ["a/", "b/", "new/"][next(seed, 3)])
                .collect();
            let path = format!("{folders}f{}", next(seed, 40));
            let untracked = next(seed, 4) == 0;
            let entry = if untracked {
                entry(&path, None, Some(Change::Untracked))
            } else {
                entry(&path, changes[next(seed, 3)], changes[next(seed, 3)])
            };
            entries.insert(path, entry);
        }
        let options = ListOptions {
            mode: [StagingMode::Simple, StagingMode::Split][next(seed, 2)],
            tree: next(seed, 2) == 0,
            text: ["", "", "a", "f1"][next(seed, 4)].to_owned(),
            status: [None, None, Some(StatusFilter::Staged)][next(seed, 3)],
        };
        let entries = entries.into_values().collect();
        build(
            &status(entries),
            &["new/".into(), "a/new/".into()],
            &options,
        )
    }

    #[test]
    fn looking_up_and_stepping_agree_with_a_walk_over_the_rows() {
        let mut seed = 7;
        for _ in 0..400 {
            let list = any_list(&mut seed);
            let files: Vec<(usize, &FileRow)> = list
                .rows
                .iter()
                .enumerate()
                .filter_map(|(index, row)| Some((index, row.file()?)))
                .collect();
            assert_eq!(list.edge(false), files.first().map(|(_, row)| &row.key));
            assert_eq!(list.edge(true), files.last().map(|(_, row)| &row.key));
            for (number, (index, row)) in files.iter().enumerate() {
                assert_eq!(list.position(&row.key), Some(*index));
                assert_eq!(list.find(&row.key), Some(*row));
                let key = |number: usize| files.get(number).map(|(_, row)| &row.key);
                assert_eq!(list.neighbour(&row.key, true), key(number + 1));
                let before = number.checked_sub(1).and_then(key);
                assert_eq!(list.neighbour(&row.key, false), before);
                let other = next(&mut seed, files.len());
                let range = files[number.min(other)..=number.max(other)].iter();
                let between: Vec<RowKey> = range.map(|(_, row)| row.key.clone()).collect();
                assert_eq!(list.between(&row.key, key(other).unwrap()), Some(between));
            }
            for section in [Section::All, Section::Staged, Section::Unstaged] {
                let gone = RowKey {
                    section,
                    path: "gone".into(),
                };
                assert_eq!(list.find(&gone), None);
                assert_eq!(list.neighbour(&gone, true), None);
            }
            let unstaged = files.iter().any(|(_, row)| {
                row.key.section == Section::All && row.check != CheckState::Checked
            });
            assert_eq!(list.unstaged_shown, unstaged);
        }
    }

    #[test]
    fn a_deleted_file_is_found_before_the_new_folder_that_took_its_name() {
        for others in 0..12 {
            let mut entries = vec![
                entry("out", None, Some(Change::Deleted)),
                entry("out/1", None, Some(Change::Untracked)),
                entry("out/2", None, Some(Change::Untracked)),
            ];
            for other in 0..others {
                let path = format!("{}{other}", ["a", "z"][other % 2]);
                entries.push(entry(&path, None, Some(Change::Modified)));
            }
            entries.sort_by(|a, b| a.path.cmp(&b.path));
            let list = build(&status(entries), &["out/".into()], &simple());
            let named: Vec<&FileRow> = list
                .file_rows()
                .filter(|row| row.key.path == "out")
                .collect();
            assert_eq!(named.len(), 2);
            assert_eq!(named[0].change, FileChange::Deleted);
            assert_eq!(list.find(&named[0].key), Some(named[0]), "{others} others");
        }
    }

    #[test]
    fn a_step_in_a_long_list_looks_at_a_few_rows() {
        let list = modified(4_000);
        let key = list.edge(true).unwrap().clone();
        WALKED.set(0);
        let before = list.neighbour(&key, false).unwrap();
        assert_eq!(before.path, "3998");
        assert!(list.find(before).is_some());
        let looked = WALKED.get();
        assert!(looked < 40, "{looked} rows looked at of 4,000");
    }

    /// `files` untracked files, each in one of `dirs` or beside them.
    fn new_files(seed: &mut u64, files: usize, dirs: &[BString]) -> Vec<StatusEntry> {
        (0..files)
            .map(|file| {
                let dir = dirs[next(seed, dirs.len())].to_string();
                let path = match next(seed, 4) {
                    0 => format!("{}{file}", dir.trim_end_matches('/')),
                    1 => format!("{dir}sub/{file}"),
                    // A nested repository is an entry of its own, named like a directory.
                    2 => dir,
                    _ => format!("{dir}{file}"),
                };
                entry(&path, None, Some(Change::Untracked))
            })
            .collect()
    }

    #[test]
    fn new_files_join_the_directory_a_search_of_all_of_them_finds() {
        let mut seed = 11;
        for round in 0..200 {
            // Beside each other, as git reports them: never one inside another.
            let dirs: Vec<BString> = (0..=next(&mut seed, 12))
                .map(|dir| format!("{}/d{dir}/", ["a", "a/b", "c"][dir % 3]).into())
                .collect();
            let entries = new_files(&mut seed, 40, &dirs);
            let known: HashSet<&[u8]> = dirs.iter().map(|dir| dir.as_slice()).collect();
            for entry in &entries {
                let scanned = dirs
                    .iter()
                    .find(|dir| entry.path.starts_with(dir.as_slice()) && entry.path != **dir);
                assert_eq!(
                    directory_of(entry.path.as_bstr(), &known),
                    scanned.map(|dir| dir.as_bstr()),
                    "round {round}: {}",
                    entry.path
                );
            }
        }
    }

    #[test]
    fn a_new_file_asks_only_for_its_own_folders() {
        let dirs: Vec<BString> = (0..1_000).map(|dir| format!("d{dir}/").into()).collect();
        let entries = dirs
            .iter()
            .flat_map(|dir| [format!("{dir}one"), format!("{dir}two")])
            .map(|path| entry(&path, None, Some(Change::Untracked)))
            .collect();
        WALKED.set(0);
        let list = build(&status(entries), &dirs, &simple());
        assert_eq!((list.rows.len(), list.files), (1_000, 2_000));
        let looked = WALKED.get();
        assert!(looked <= 4_000, "{looked} looks for 2,000 new files");
    }

    #[test]
    fn the_cursor_moves_past_the_rows_that_go() {
        let list = modified(5);
        let rows: Vec<FileRow> = list.file_rows().cloned().collect();
        let beside = |gone: &[usize]| {
            let gone: Vec<FileRow> = gone.iter().map(|&row| rows[row].clone()).collect();
            list.beside(&gone).map(|key| key.path.to_string())
        };
        assert_eq!(beside(&[1]).as_deref(), Some("0002"));
        assert_eq!(beside(&[0, 2]).as_deref(), Some("0003"));
        assert_eq!(beside(&[2, 3, 4]).as_deref(), Some("0001"), "none after");
        assert_eq!(beside(&[0, 1, 2, 3, 4]), None, "nothing stays");
        assert_eq!(beside(&[]), None);
    }

    #[test]
    fn simple_checkboxes_follow_the_index() {
        let list = build(
            &status(vec![
                entry(
                    "src/both.rs",
                    Some(Change::Modified),
                    Some(Change::Modified),
                ),
                entry("src/staged.rs", Some(Change::Modified), None),
                entry("src/unstaged.rs", None, Some(Change::Modified)),
                entry("new.rs", None, Some(Change::Untracked)),
                entry("added.rs", Some(Change::Added), Some(Change::Modified)),
            ]),
            &[],
            &simple(),
        );
        assert_eq!(
            describe(&list),
            [
                "added.rs [] Added Mixed",
                "both.rs [src] Modified Mixed",
                "staged.rs [src] Modified Checked",
                "unstaged.rs [src] Modified Unchecked",
                "new.rs [] Untracked Unchecked",
            ]
        );
        assert_eq!((list.files, list.staged, list.hidden_staged), (5, 3, 0));
    }

    #[test]
    fn split_mode_shows_each_side_of_a_partially_staged_file() {
        let options = ListOptions {
            mode: StagingMode::Split,
            ..ListOptions::default()
        };
        let list = build(
            &status(vec![
                entry("a.rs", Some(Change::Modified), Some(Change::Deleted)),
                entry("b.rs", None, Some(Change::Untracked)),
            ]),
            &[],
            &options,
        );
        assert_eq!(
            describe(&list),
            [
                "# Staged 1",
                "a.rs [] Modified Checked",
                "# Unstaged 2",
                "a.rs [] Deleted Unchecked",
                "b.rs [] Untracked Unchecked",
            ]
        );
        let keys: Vec<_> = list.file_rows().map(|row| row.key.section).collect();
        assert_eq!(
            keys,
            [Section::Staged, Section::Unstaged, Section::Unstaged]
        );
    }

    #[test]
    fn untracked_directories_collapse_and_conflicts_are_left_out() {
        let mut conflicted = entry("c.rs", None, None);
        conflicted.conflict = Some(ConflictKind::BothModified);
        let list = build(
            &status(vec![
                entry("build/a.o", None, Some(Change::Untracked)),
                entry("build/sub/b.o", None, Some(Change::Untracked)),
                entry("c.rs", None, None),
                conflicted,
                entry("src/new.rs", None, Some(Change::Untracked)),
                entry("tests/only.rs", None, Some(Change::Untracked)),
            ]),
            &[BString::from("build/"), BString::from("tests/")],
            &simple(),
        );
        assert_eq!(
            describe(&list),
            [
                "c.rs [] Modified Unchecked",
                "build/ [] Untracked Unchecked",
                "new.rs [src] Untracked Unchecked",
                "only.rs [tests] Untracked Unchecked",
            ],
            "a directory with one file shows the file"
        );
        let directory = list.file_rows().nth(1).unwrap();
        assert_eq!(directory.directory_files, Some(2));
        assert_eq!(directory.paths(), [BString::from("build")]);
        assert_eq!((list.files, list.conflicts), (5, 1));
    }

    #[test]
    fn renames_show_both_names_and_stage_both_paths() {
        let mut renamed = entry("src/new.rs", Some(Change::Renamed), None);
        renamed.renamed_from = Some("src/old.rs".into());
        let list = build(&status(vec![renamed]), &[], &simple());
        let row = list.file_rows().next().unwrap();
        assert_eq!(row.name.as_ref(), "old.rs \u{2192} new.rs");
        assert_eq!(row.change, FileChange::Renamed);
        assert_eq!(
            row.paths(),
            [BString::from("src/old.rs"), BString::from("src/new.rs")]
        );
    }

    #[test]
    fn filters_narrow_rows_and_count_hidden_staged_files() {
        let entries = vec![
            entry("src/fetch.rs", Some(Change::Modified), None),
            entry("src/poll.rs", Some(Change::Modified), None),
            entry("docs/notes.md", None, Some(Change::Modified)),
            entry("todo.txt", None, Some(Change::Untracked)),
        ];
        let text = ListOptions {
            text: "fetch".into(),
            ..ListOptions::default()
        };
        let list = build(&status(entries.clone()), &[], &text);
        assert_eq!(describe(&list), ["fetch.rs [src] Modified Checked"]);
        assert_eq!((list.staged, list.hidden_staged), (2, 1));

        let untracked = ListOptions {
            status: Some(StatusFilter::Untracked),
            ..ListOptions::default()
        };
        let list = build(&status(entries.clone()), &[], &untracked);
        assert_eq!(describe(&list), ["todo.txt [] Untracked Unchecked"]);

        let unstaged = ListOptions {
            status: Some(StatusFilter::Unstaged),
            ..ListOptions::default()
        };
        let list = build(&status(entries), &[], &unstaged);
        assert_eq!(describe(&list), ["notes.md [docs] Modified Unchecked"]);
    }

    #[test]
    fn tree_mode_joins_single_child_folders_and_aggregates_checks() {
        let options = ListOptions {
            tree: true,
            ..ListOptions::default()
        };
        let list = build(
            &status(vec![
                entry("crates/sync/src/fetch.rs", Some(Change::Modified), None),
                entry("crates/sync/src/poll.rs", None, Some(Change::Modified)),
                entry("crates/ui/src/bar.rs", Some(Change::Modified), None),
                entry("Cargo.lock", None, Some(Change::Modified)),
            ]),
            &[],
            &options,
        );
        assert_eq!(
            describe(&list),
            [
                "crates/ Mixed 3",
                "  sync/src/ Mixed 2",
                "    fetch.rs [] Modified Checked",
                "    poll.rs [] Modified Unchecked",
                "  ui/src/ Checked 1",
                "    bar.rs [] Modified Checked",
                "Cargo.lock [] Modified Unchecked",
            ]
        );
        let Row::Folder(folder) = &list.rows[1] else {
            panic!("a folder row");
        };
        assert_eq!(folder.path, BString::from("crates/sync/src/"));
    }
}
