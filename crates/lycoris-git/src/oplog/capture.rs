//! Taking the "before" and "after" pictures of an operation.
//!
//! [`Repository::capture`] and [`Repository::finish_capture`] serve every kind but a stage
//! action, whose picture is the whole index kept in memory
//! ([`Repository::capture_index`], [`Repository::finish_index_capture`]; the oplog module's
//! docs say why).

use std::cmp::Ordering;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt as _;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use bstr::{BStr, BString, ByteSlice as _};

use super::paths::{MODE_GITLINK, Store, changed_paths, expand_paths, index_entry};
use super::{
    IndexEntry, OpKind, OpRecord, PathSnapshot, PathState, RefMove, Snapshot, StashEntry,
    WorktreeState,
};
use crate::branch::branch_ref;
use crate::many_paths::DistinctPaths;
use crate::{
    CarryChanges, CheckoutTarget, Discard, GitError, Interrupt, Oid, Repository, ResetMode, Status,
};

/// What [`Repository::capture`] records besides `HEAD` and the current branch's ref, which it
/// always records. Build one with the constructor for the operation (see the table in the
/// module docs) and add to it with the `with_*` methods.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CaptureScope {
    refs: Vec<BString>,
    branch_configs: Vec<BString>,
    stashes: bool,
    paths: PathScope,
    undoes: Option<OpKind>,
}

/// Which paths [`Repository::capture`] snapshots (index entries and working-tree content).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum PathScope {
    /// None.
    #[default]
    None,
    /// These paths. A directory stands for every changed path below it; the source of a
    /// staged rename is added to its destination.
    Paths(Vec<BString>),
    /// Every path with a staged, unstaged or untracked change.
    AllChanges,
    /// Every changed path plus every path that differs between `HEAD` and the commit, which
    /// is what a mixed or hard reset to it can change.
    ResetTo(Oid),
    /// Every path the stash commit changes, its untracked files included, which is what
    /// applying or popping it can change.
    Stash(Oid),
    /// The index entries of exactly these paths and nothing of the working tree
    /// ([`WorktreeState::Unrecorded`]): what the undo or redo of a stage action
    /// ([`OpKind::Stage`]) writes. Read from the index file alone, without `git status`.
    Index(Vec<BString>),
}

/// The picture [`Repository::capture_index`] takes before a stage action ([`OpKind::Stage`]):
/// `HEAD`, the current branch and every entry of the index. It lives in memory only and is
/// never stored; [`Repository::finish_index_capture`] turns it into the action's record.
pub struct IndexCapture {
    /// `HEAD` and the current branch before the action; no snapshots yet.
    record: OpRecord,
    /// The index before the action.
    index: gix::index::File,
}

impl std::fmt::Debug for IndexCapture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IndexCapture")
            .field("head_before", &self.record.head_before)
            .field("entries", &self.index.entries().len())
            .finish_non_exhaustive()
    }
}

/// How many paths [`Repository::stage_needs_keep_alive`] looks up in `HEAD` before it
/// answers "yes" unasked: an action on more paths than this is slow enough by itself that
/// the refs cost nothing beside it.
const KEEP_ALIVE_LOOKUPS: usize = 32;

impl CaptureScope {
    /// `HEAD` and the current branch only: commit, amend, merge, rebase, history edits,
    /// cherry-pick and revert.
    pub fn new() -> CaptureScope {
        CaptureScope::default()
    }

    /// Also records the ref `full_name` (`refs/heads/topic`), e.g. other branches a rebase
    /// with `--update-refs` moves.
    #[must_use]
    pub fn with_ref(mut self, full_name: impl Into<BString>) -> CaptureScope {
        let name = full_name.into();
        if !self.refs.contains(&name) {
            self.refs.push(name);
        }
        self
    }

    /// Also records the local branch `name` and its `branch.<name>.*` settings: branch
    /// create, rename (both names) and delete.
    #[must_use]
    pub fn with_branch(mut self, name: impl Into<BString>) -> CaptureScope {
        let name = name.into();
        self = self.with_ref(branch_ref(name.as_bstr()));
        if !self.branch_configs.contains(&name) {
            self.branch_configs.push(name);
        }
        self
    }

    /// Also records the tag `name`: tag create and delete.
    #[must_use]
    pub fn with_tag(self, name: impl AsRef<[u8]>) -> CaptureScope {
        let mut full = BString::from("refs/tags/");
        full.extend_from_slice(name.as_ref());
        self.with_ref(full)
    }

    /// Also records the stash list.
    #[must_use]
    pub fn with_stashes(mut self) -> CaptureScope {
        self.stashes = true;
        self
    }

    /// Snapshots these paths.
    #[must_use]
    pub fn with_paths(mut self, paths: PathScope) -> CaptureScope {
        self.paths = paths;
        self
    }

    /// The scope of [`Repository::discard`] with `what`.
    pub fn discard(what: &Discard) -> CaptureScope {
        let paths = match what {
            Discard::Paths(paths) | Discard::Unstaged(paths) => PathScope::Paths(paths.clone()),
            Discard::Patch { path, .. } => PathScope::Paths(vec![path.clone()]),
            Discard::All => PathScope::AllChanges,
        };
        CaptureScope::new().with_paths(paths)
    }

    /// The scope of [`Repository::reset`] to `target` with `mode`. A soft reset touches no
    /// file, so only the branch is recorded.
    pub fn reset(target: Oid, mode: ResetMode) -> CaptureScope {
        match mode {
            ResetMode::Soft => CaptureScope::new(),
            ResetMode::Mixed | ResetMode::Hard => {
                CaptureScope::new().with_paths(PathScope::ResetTo(target))
            }
        }
    }

    /// The scope of [`Repository::checkout`]: a remote branch creates a local tracking
    /// branch, and stashing changes first adds a stash entry.
    pub fn checkout(target: &CheckoutTarget, carry: CarryChanges) -> CaptureScope {
        let mut scope = CaptureScope::new();
        if let CheckoutTarget::RemoteBranch { branch, .. } = target {
            scope = scope.with_branch(branch.clone());
        }
        if carry == CarryChanges::Stash {
            scope = scope.with_stashes();
        }
        scope
    }

    /// The scope of popping the stash entry whose commit is `stash`: the stash list and
    /// every path the entry changes.
    pub fn stash_pop(stash: Oid) -> CaptureScope {
        CaptureScope::new()
            .with_stashes()
            .with_paths(PathScope::Stash(stash))
    }

    /// The scope of applying the stash entry whose commit is `stash`: every path the entry
    /// changes. The list is not recorded, since an apply leaves it alone and an undo should
    /// not depend on it.
    pub fn stash_apply(stash: Oid) -> CaptureScope {
        CaptureScope::new().with_paths(PathScope::Stash(stash))
    }

    /// The scope of restoring `path` from a commit ([`OpKind::RestoreFile`]): that path's
    /// index entries and working-tree content, as for a discard of it.
    pub fn restore_file(path: impl Into<BString>) -> CaptureScope {
        CaptureScope::new().with_paths(PathScope::Paths(vec![path.into()]))
    }

    /// The scope of applying a plain diff to the index and working tree
    /// ([`OpKind::ApplyPatch`] without commits): `paths`, every file the patch names (both
    /// sides of a rename). `HEAD` does not move, so undo writes those paths back. Applying a
    /// mailbox makes commits instead and takes [`CaptureScope::new`].
    pub fn apply_patch(paths: Vec<BString>) -> CaptureScope {
        CaptureScope::new().with_paths(PathScope::Paths(paths))
    }

    /// The scope of [`Repository::ignore`]: the working tree's `.gitignore`.
    pub fn ignore() -> CaptureScope {
        CaptureScope::new().with_paths(PathScope::Paths(vec![BString::from(".gitignore")]))
    }

    /// The scope of dropping a stash entry.
    pub fn stash_drop() -> CaptureScope {
        CaptureScope::new().with_stashes()
    }

    /// The scope of an [`OpKind::Undo`] entry that undoes `record`: everything `record`
    /// recorded, so that undoing the undo (redo) can restore it.
    pub fn undo_of(record: &OpRecord) -> CaptureScope {
        let mut scope = CaptureScope {
            undoes: Some(record.recipe_kind()),
            ..CaptureScope::default()
        };
        for moved in &record.refs {
            scope = scope.with_ref(moved.name.clone());
        }
        let mut paths = Vec::new();
        for snapshot in &record.snapshots {
            match snapshot {
                Snapshot::Path(path) => paths.push(path.path.clone()),
                Snapshot::Stashes { .. } => scope.stashes = true,
                Snapshot::BranchConfig { branch, .. } => {
                    if !scope.branch_configs.contains(branch) {
                        scope.branch_configs.push(branch.clone());
                    }
                }
            }
        }
        if !paths.is_empty() {
            // The reversal of a stage action is about the index alone, as the action was.
            scope.paths = if record.recipe_kind() == OpKind::Stage {
                PathScope::Index(paths)
            } else {
                PathScope::Paths(paths)
            };
        }
        scope
    }
}

impl Repository {
    /// Records the state an operation of `kind` may change, before it runs.
    ///
    /// Working-tree content in scope is written as blob objects, so a failed or interrupted
    /// operation loses nothing. Store the [`encode`](OpRecord::encode)d record (the data
    /// database's `record_op`) and call [`keep_alive`](Repository::keep_alive) with its id
    /// before running the operation, then [`finish_capture`](Repository::finish_capture)
    /// after it.
    #[tracing::instrument(skip_all, fields(kind = kind.name()))]
    pub fn capture(&self, kind: OpKind, scope: &CaptureScope) -> Result<OpRecord, GitError> {
        debug_assert!(
            (kind == OpKind::Undo) == scope.undoes.is_some(),
            "an undo entry is captured with CaptureScope::undo_of, and only an undo entry"
        );
        let head_before = self.head()?;
        let mut names: Vec<BString> = Vec::new();
        if let Some(branch) = head_before.branch_name() {
            names.push(branch_ref(branch));
        }
        for name in &scope.refs {
            if !names.contains(name) {
                names.push(name.clone());
            }
        }
        let refs = names
            .into_iter()
            .map(|name| {
                Ok(RefMove {
                    before: self.ref_value(name.as_bstr())?,
                    name,
                    after: None,
                })
            })
            .collect::<Result<Vec<_>, GitError>>()?;

        let mut snapshots = Vec::new();
        if scope.stashes {
            snapshots.push(Snapshot::Stashes {
                before: self.stash_entries()?,
                after: None,
            });
        }
        for branch in &scope.branch_configs {
            snapshots.push(Snapshot::BranchConfig {
                branch: branch.clone(),
                entries: self.branch_config(branch.as_bstr())?,
            });
        }
        let before = match &scope.paths {
            PathScope::None => Vec::new(),
            PathScope::Index(paths) => {
                let states = self.index_states(paths)?;
                paths.iter().cloned().zip(states).collect()
            }
            PathScope::Paths(_)
            | PathScope::AllChanges
            | PathScope::ResetTo(_)
            | PathScope::Stash(_) => {
                let status = self.status(&Interrupt::new())?;
                let paths = self.scope_paths(&scope.paths, &status)?;
                let states = self.path_states(&paths, &status, Store::Write)?;
                paths.into_iter().zip(states).collect()
            }
        };
        snapshots.extend(before.into_iter().map(|(path, before)| {
            Snapshot::Path(PathSnapshot {
                path,
                before,
                after: None,
            })
        }));
        // A resolution belongs to the operation in progress (`OpRecord::made_in`); so does the
        // undo of one, which a redo reverses.
        let resolution = kind == OpKind::Resolve || scope.undoes == Some(OpKind::Resolve);
        let made_in = if resolution {
            Some(self.operation()?.identity())
        } else {
            None
        };
        Ok(OpRecord {
            kind,
            undoes: scope.undoes,
            started_at: unix_now(),
            head_before,
            head_after: None,
            refs,
            snapshots,
            made_in,
        })
    }

    /// Adds the state after the operation to `record`: `HEAD`, the new value of every
    /// recorded ref, the stash list and each recorded path (identified by hash, not stored).
    /// The paths of a stage action, or of the undo of one, are read from the index alone.
    pub fn finish_capture(&self, record: &mut OpRecord) -> Result<(), GitError> {
        record.head_after = Some(self.head()?);
        for moved in &mut record.refs {
            moved.after = self.ref_value(moved.name.as_bstr())?;
        }
        let paths: Vec<BString> = record
            .snapshots
            .iter()
            .filter_map(|snapshot| match snapshot {
                Snapshot::Path(path) => Some(path.path.clone()),
                Snapshot::Stashes { .. } | Snapshot::BranchConfig { .. } => None,
            })
            .collect();
        let mut states = if paths.is_empty() {
            Vec::new()
        } else if record.recipe_kind() == OpKind::Stage {
            self.index_states(&paths)?
        } else {
            let status = self.status(&Interrupt::new())?;
            self.path_states(&paths, &status, Store::HashOnly)?
        }
        .into_iter();
        for snapshot in &mut record.snapshots {
            match snapshot {
                Snapshot::Path(path) => path.after = states.next(),
                Snapshot::Stashes { after, .. } => *after = Some(self.stash_entries()?),
                Snapshot::BranchConfig { .. } => {}
            }
        }
        Ok(())
    }

    /// Takes the picture a stage action is recorded from, before it runs: `HEAD`,
    /// the current branch and the whole index, in memory.
    ///
    /// One read of the index file, in process: no git process, no `git status`, nothing
    /// written. Blocks on that read, so call it on the thread that runs the action. Run the
    /// action (`stage`, `unstage`, `apply_patch` to the index), then hand the picture to
    /// [`finish_index_capture`](Repository::finish_index_capture).
    #[tracing::instrument(skip_all)]
    pub fn capture_index(&self) -> Result<IndexCapture, GitError> {
        Ok(IndexCapture {
            record: self.capture(OpKind::Stage, &CaptureScope::new())?,
            index: self.read_index()?,
        })
    }

    /// The finished record of the stage action that ran since `capture` was taken, or `None`
    /// when the index holds what it held then (nothing to undo).
    ///
    /// The record has one snapshot for every path whose index entries differ (mode, object or
    /// stage; conflict stages count), in path order, each with its entries before and after
    /// and [`WorktreeState::Unrecorded`] for the file. Store it, and call
    /// [`keep_alive`](Repository::keep_alive) when
    /// [`stage_needs_keep_alive`](Repository::stage_needs_keep_alive) says so. Reads the
    /// index file once more; nothing else.
    pub fn finish_index_capture(
        &self,
        capture: IndexCapture,
    ) -> Result<Option<OpRecord>, GitError> {
        let IndexCapture {
            mut record,
            mut index,
        } = capture;
        let mut now = self.read_index()?;
        self.unfold_differing(&mut index, &mut now)?;
        let changed = changed_entries(&index, &now);
        if changed.is_empty() {
            return Ok(None);
        }
        // No path is recorded yet, so this reads `HEAD` and the branch only.
        self.finish_capture(&mut record)?;
        record.snapshots = changed.into_iter().map(Snapshot::Path).collect();
        Ok(Some(record))
    }

    /// Whether the finished record of a stage action replaced content that nothing but the
    /// index held, so that its entry needs [`keep_alive`](Repository::keep_alive) refs: a
    /// path's entry before the action was a conflict stage, or a blob other than the path's
    /// blob in `HEAD` (an unstage, a restage of a file staged before).
    ///
    /// `false` for the common stage of changed or new files: what they held before is in
    /// `HEAD`, and what they hold now is in the index, so git keeps both and recording
    /// starts no git process. A record of more than a few paths answers `true` without
    /// looking. Reads `HEAD`'s tree in process.
    pub fn stage_needs_keep_alive(&self, record: &OpRecord) -> Result<bool, GitError> {
        let recorded: Vec<&PathSnapshot> = record
            .snapshots
            .iter()
            .filter_map(|snapshot| match snapshot {
                Snapshot::Path(path) => Some(path),
                Snapshot::Stashes { .. } | Snapshot::BranchConfig { .. } => None,
            })
            .collect();
        if recorded.len() > KEEP_ALIVE_LOOKUPS {
            return Ok(true);
        }
        let repo = self.gix();
        let head_tree = match record.head_before.oid() {
            Some(oid) => Some(
                repo.find_commit(gix::ObjectId::from(oid))
                    .and_then(|commit| commit.tree())
                    .map_err(|error| GitError::gix("cannot read the HEAD tree", error))?,
            ),
            None => None,
        };
        for path in recorded {
            // A submodule's commit lives in the submodule, not here.
            let blobs = path
                .before
                .index
                .iter()
                .filter(|entry| entry.mode != MODE_GITLINK);
            for entry in blobs {
                if entry.stage != 0 {
                    return Ok(true);
                }
                let in_head = match &head_tree {
                    Some(tree) => tree
                        .lookup_entry_by_path(Path::new(OsStr::from_bytes(&path.path)))
                        .map_err(|error| {
                            GitError::gix(format!("cannot look up {} in HEAD", path.path), error)
                        })?
                        .map(|found| Oid::from(found.object_id())),
                    None => None,
                };
                if in_head != Some(entry.oid) {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// The stash list as oplog entries, newest first.
    pub(crate) fn stash_entries(&self) -> Result<Vec<StashEntry>, GitError> {
        Ok(self
            .stashes()?
            .into_iter()
            .map(|stash| StashEntry {
                oid: stash.oid,
                message: stash.message,
            })
            .collect())
    }

    /// The `branch.<name>.*` entries of the repository's own config file, in file order, as
    /// `(variable, value)`.
    pub(crate) fn branch_config(&self, branch: &BStr) -> Result<Vec<(BString, BString)>, GitError> {
        let output = self
            .git()
            .args(["config", "--local", "--list", "-z"])
            .background_read()
            .run(&Interrupt::new())?
            .ensure_success()?;
        let mut prefix = BString::from("branch.");
        prefix.extend_from_slice(branch);
        prefix.push(b'.');
        let mut entries = Vec::new();
        for record in output.stdout.split_str("\0") {
            // `key\nvalue`, or just `key` for a value-less boolean.
            let (key, value) = record.split_once_str("\n").unwrap_or((record, b""));
            let Some(variable) = key.strip_prefix(prefix.as_slice()) else {
                continue;
            };
            // The subsection (branch name) may contain dots; a variable name never does.
            if variable.is_empty() || variable.contains(&b'.') {
                continue;
            }
            entries.push((BString::from(variable), BString::from(value)));
        }
        Ok(entries)
    }

    /// The paths a scope names, expanded against the current status.
    fn scope_paths(&self, scope: &PathScope, status: &Status) -> Result<Vec<BString>, GitError> {
        let mut paths = match scope {
            PathScope::None | PathScope::Stash(_) | PathScope::Index(_) => Vec::new(),
            PathScope::Paths(paths) => expand_paths(paths, status),
            PathScope::AllChanges | PathScope::ResetTo(_) => changed_paths(status),
        };
        let extra = match scope {
            PathScope::ResetTo(target) => match self.head()?.oid() {
                Some(head) => self.changed_between(&head.to_string(), &target.to_string())?,
                None => self.tree_paths(&target.to_string())?,
            },
            PathScope::Stash(stash) => self.stash_changed_paths(*stash)?,
            PathScope::None | PathScope::Paths(_) | PathScope::AllChanges | PathScope::Index(_) => {
                Vec::new()
            }
        };
        if extra.is_empty() {
            return Ok(paths);
        }
        paths.extend(extra);
        Ok(paths.into_iter().collect::<DistinctPaths>().into_vec())
    }

    /// Every path the stash commit `stash` changes: its worktree and index commits against
    /// its base, and its untracked-files commit. Read from the commit itself, so it works
    /// whether or not the entry is still listed.
    fn stash_changed_paths(&self, stash: Oid) -> Result<Vec<BString>, GitError> {
        let repo = self.gix();
        let commit = repo
            .find_commit(gix::ObjectId::from(stash))
            .map_err(|error| GitError::gix(format!("cannot read {stash}"), error))?;
        let parents: Vec<String> = commit.parent_ids().map(|id| id.to_string()).collect();
        let [base, index_commit, untracked @ ..] = parents.as_slice() else {
            return Err(GitError::NotFound {
                what: format!("a stash commit at {stash}"),
            });
        };
        let mut paths = self.changed_between(base, &stash.to_string())?;
        paths.extend(self.changed_between(base, index_commit)?);
        if let Some(untracked) = untracked.first() {
            paths.extend(self.tree_paths(untracked)?);
        }
        Ok(paths.into_iter().collect::<DistinctPaths>().into_vec())
    }

    /// Paths whose content differs between two commits, renames split into both paths.
    pub(crate) fn changed_between(&self, from: &str, to: &str) -> Result<Vec<BString>, GitError> {
        let output = self
            .git()
            .args(["diff", "--name-only", "-z", "--no-renames", "--no-ext-diff"])
            .args(["--end-of-options", from, to])
            .background_read()
            .run(&Interrupt::new())?
            .ensure_success()?;
        Ok(nul_list(&output.stdout))
    }

    /// Every file path in a commit's tree.
    fn tree_paths(&self, commit: &str) -> Result<Vec<BString>, GitError> {
        let output = self
            .git()
            .args([
                "ls-tree",
                "-r",
                "-z",
                "--name-only",
                "--end-of-options",
                commit,
            ])
            .background_read()
            .run(&Interrupt::new())?
            .ensure_success()?;
        Ok(nul_list(&output.stdout))
    }
}

/// The paths whose entries differ between two readings of the index, in path order, each with
/// its entries in both. git keeps an index sorted by path, then stage, which is the order
/// both are walked in.
fn changed_entries(before: &gix::index::File, after: &gix::index::File) -> Vec<PathSnapshot> {
    let mut changed = Vec::new();
    let mut old = path_groups(before).peekable();
    let mut new = path_groups(after).peekable();
    loop {
        let order = match (old.peek(), new.peek()) {
            (None, None) => break,
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (Some((was, _)), Some((now, _))) => was.cmp(now),
        };
        // The path that sorts first is in one reading only; an equal path is in both.
        let was = if order == Ordering::Greater {
            None
        } else {
            old.next()
        };
        let now = if order == Ordering::Less {
            None
        } else {
            new.next()
        };
        let Some((path, _)) = was.or(now) else {
            break;
        };
        let entries = |group: Option<(&BStr, &[gix::index::Entry])>| -> Vec<IndexEntry> {
            group.map_or_else(Vec::new, |(_, entries)| {
                entries.iter().map(index_entry).collect()
            })
        };
        let (was, now) = (entries(was), entries(now));
        if was != now {
            let state = |index| PathState {
                index,
                worktree: WorktreeState::Unrecorded,
            };
            changed.push(PathSnapshot {
                path: path.to_owned(),
                before: state(was),
                after: Some(state(now)),
            });
        }
    }
    changed
}

/// The entries of `index` grouped by path (one entry normally, up to three during a
/// conflict), in index order.
fn path_groups(index: &gix::index::File) -> impl Iterator<Item = (&BStr, &[gix::index::Entry])> {
    index
        .entries()
        .chunk_by(|a, b| a.path(index) == b.path(index))
        .filter_map(|group| Some((group.first()?.path(index), group)))
}

/// The non-empty fields of NUL-separated output.
pub(crate) fn nul_list(bytes: &[u8]) -> Vec<BString> {
    bytes
        .split_str("\0")
        .filter(|path| !path.is_empty())
        .map(BString::from)
        .collect()
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        })
}
