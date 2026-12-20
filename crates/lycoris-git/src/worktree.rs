//! Linked worktrees: listing them and adding, moving, removing and pruning them.
//!
//! `git worktree` does every write and its `list --porcelain -z` is the only listing read, so
//! what is shown is what git itself reports (locked and prunable markers included). Expected
//! states are outcome values decided before git runs wherever the list can tell (a branch
//! checked out elsewhere, a locked worktree, a path that exists), so a refusal never depends
//! on the wording of a message; the one verdict only git can give, "this worktree has
//! changes", is read from its refusal.
//!
//! # Removing with changes
//!
//! git refuses to remove a worktree with modified or untracked files. A forced removal here
//! never throws them away: it first stashes them in that worktree, untracked files included
//! (`git stash push --include-untracked`; the stash list is shared by all worktrees, so the
//! entry shows up everywhere), and only then removes it. If the stash cannot be made (an
//! unfinished merge, for one) nothing is removed. The branch the worktree had checked out is
//! always kept.
//!
//! Ignored files (an `.env`, build output) cannot be stashed, and git deletes them with the
//! worktree even without `--force`: it calls a worktree that holds only ignored files clean.
//! So an unforced removal looks for them first and refuses with
//! [`RemoveWorktreeOutcome::HasIgnoredFiles`], naming them; only a forced removal deletes
//! them.
//!
//! When git removed the folder only in part after the stash was made (a file it may not
//! delete), the outcome is [`RemoveWorktreeOutcome::StashedNotRemoved`], which names the
//! stash: the caller must tell the user where the changes went.
//!
//! # Removing a worktree with submodules
//!
//! git refuses to remove a worktree that contains submodules unless it is forced
//! ([`RemoveWorktreeOutcome::HasSubmodules`]), with reason: a linked worktree keeps the
//! repositories of its submodules inside its own git directory
//! (`<common dir>/worktrees/<name>/modules/`), so removing it deletes them, and with them
//! every commit, branch and stash made in a submodule that was never pushed. No stash of the
//! worktree keeps those. A forced removal therefore looks at every submodule first, nested
//! ones included, and removes nothing ([`RemoveWorktreeOutcome::SubmoduleHasWork`]) while
//! one of them has uncommitted or untracked files, or a commit that none of its
//! remote-tracking branches holds. A deinitialized submodule has no checkout but keeps its
//! repository there, so its module directory is asked for such commits. Only when
//! every submodule could be cloned again as it is does the removal go on: stash, then
//! `git worktree remove --force`.
//!
//! # Oplog
//!
//! None of these is recorded (no `OpKind`, no `CaptureScope`): adding and moving lose
//! nothing, pruning only forgets worktrees whose directory is already gone, and a forced
//! removal leaves its record as a stash.
//!
//! # Threading
//!
//! Everything blocks on a subprocess: call from a background task or a job.

use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};

use bstr::{BStr, BString, ByteSlice as _};

use crate::{
    GitCommand, GitEnv, GitError, Head, Interrupt, Oid, Repository, RepositoryOptions,
    SubmoduleState,
};

/// How many ignored files [`RemoveWorktreeOutcome::HasIgnoredFiles`] names.
const IGNORED_FILES_NAMED: usize = 5;

/// One worktree of a repository, as `git worktree list` reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Worktree {
    /// Its working directory.
    pub path: PathBuf,
    /// The repository's first worktree, the one that holds the git directory.
    pub is_main: bool,
    /// The commit checked out; `None` on a branch without commits.
    pub head: Option<Oid>,
    /// The branch checked out, as a full ref name (`refs/heads/topic`); `None` when `HEAD`
    /// is detached.
    pub branch: Option<BString>,
    /// Locked against moving, removing and pruning, with the reason given (which may be
    /// empty).
    pub locked: Option<BString>,
    /// Its directory is gone, so `git worktree prune` would forget it; git's reason.
    pub prunable: Option<BString>,
}

impl Worktree {
    /// The branch checked out, by short name (`topic`).
    pub fn branch_name(&self) -> Option<&BStr> {
        let branch = self.branch.as_ref()?;
        Some(
            branch
                .strip_prefix(b"refs/heads/")
                .unwrap_or(branch)
                .as_bstr(),
        )
    }
}

/// What a new worktree checks out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorktreeBranch {
    /// An existing local branch, by short name.
    Existing(BString),
    /// A new local branch `name` starting at the revision `start` (a branch, a tag, a
    /// remote-tracking branch or a commit id).
    New {
        /// The new branch's short name.
        name: BString,
        /// Where it starts.
        start: BString,
    },
}

/// How [`Repository::add_worktree`] ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AddWorktreeOutcome {
    /// The worktree exists at this (canonical) path with the branch checked out.
    Added {
        /// Where it is.
        path: PathBuf,
    },
    /// Nothing changed: the branch is already checked out in the worktree at `path`, and a
    /// branch can be checked out in one place only.
    CheckedOutElsewhere {
        /// The worktree that has it.
        path: PathBuf,
    },
    /// Nothing changed: something already exists at the chosen path.
    PathExists,
    /// Nothing changed: no local branch has this name.
    NoSuchBranch,
    /// Nothing changed: a branch with the new name already exists.
    BranchExists,
    /// Nothing changed: git does not accept the new branch's name.
    InvalidBranchName,
    /// Nothing changed: the start revision does not name a commit.
    InvalidStart,
}

/// How [`Repository::move_worktree`] ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MoveWorktreeOutcome {
    /// The worktree is at this (canonical) path now.
    Moved {
        /// Where it is.
        path: PathBuf,
    },
    /// Nothing changed: `from` is not a linked worktree of this repository.
    NotAWorktree,
    /// Nothing changed: the main worktree cannot be moved this way.
    MainWorktree,
    /// Nothing changed: the worktree is locked; its reason (which may be empty).
    Locked(BString),
    /// Nothing changed: something already exists at the destination.
    DestinationExists,
    /// Nothing changed: git does not move a worktree that has submodules.
    HasSubmodules,
}

/// How far [`Repository::remove_worktree`] may go with a worktree that holds work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorktreeRemoval {
    /// Only a clean worktree goes: changes, ignored files or submodules refuse the removal.
    IfClean,
    /// Stash its changes first, delete its ignored files, and remove it (`--force`).
    Force,
}

/// How [`Repository::remove_worktree`] ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoveWorktreeOutcome {
    /// The worktree is gone and its branch is kept. `stash` is the stash entry that holds
    /// what it had uncommitted, when it was forced with changes.
    Removed {
        /// The stash made before removing, if there was anything to save.
        stash: Option<Oid>,
    },
    /// Nothing changed: the worktree has modified or untracked files and it was not forced
    /// set.
    Dirty,
    /// Nothing changed: `path` is not a linked worktree of this repository.
    NotAWorktree,
    /// Nothing changed: the main worktree cannot be removed.
    MainWorktree,
    /// Nothing changed: `path` is the worktree this repository is opened in, whichever way
    /// the path was spelled. Removing it would delete the folder every later command of
    /// this handle runs in; it is removed from another worktree.
    CurrentWorktree,
    /// Nothing changed: the worktree is locked; its reason (which may be empty).
    Locked(BString),
    /// Nothing changed ([`WorktreeRemoval::IfClean`]): git removes a worktree that has submodules
    /// only when forced. A forced removal checks them first (module docs).
    HasSubmodules,
    /// Nothing changed ([`WorktreeRemoval::Force`]): these submodules of the worktree, by path from its
    /// top, hold uncommitted or untracked files, or commits that are on none of their
    /// remote-tracking branches. Removing the worktree would delete that work and no stash
    /// keeps it.
    SubmoduleHasWork {
        /// The submodules that hold such work, in git's order; a nested one as
        /// `outer/inner`.
        paths: Vec<BString>,
    },
    /// The worktree's changes were stashed, and then git failed to remove it: git forgot
    /// the worktree and may have deleted part of its folder. `stash` holds everything it had
    /// uncommitted.
    StashedNotRemoved {
        /// The stash made before removing.
        stash: Oid,
        /// What git said.
        message: BString,
    },
    /// Nothing changed ([`WorktreeRemoval::IfClean`]): the worktree holds ignored files, which
    /// removing it deletes and no stash keeps.
    HasIgnoredFiles {
        /// The first five of them, as `git ls-files` lists them (a folder whose files are all
        /// ignored is one entry ending in `/`).
        paths: Vec<BString>,
        /// How many entries there are in all.
        count: usize,
    },
}

impl Repository {
    /// Whether this repository is opened through a linked worktree (its own git directory
    /// lies under the shared one's `worktrees/`). No I/O.
    pub fn is_linked_worktree(&self) -> bool {
        let layout = self.layout();
        layout.git_dir != layout.common_dir
    }

    /// Whether git keeps a record of any linked worktree: an entry under
    /// `<common dir>/worktrees/`. One directory read, no process.
    fn has_linked_worktrees(&self) -> bool {
        std::fs::read_dir(self.layout().common_dir.join("worktrees"))
            .is_ok_and(|mut entries| entries.next().is_some())
    }

    /// Every worktree of the repository, the main one first, then the linked ones in git's
    /// order (`git worktree list --porcelain -z`). The same list from whichever worktree it
    /// is asked. Blocks.
    ///
    /// Each path is the folder's canonical one where the folder exists (git reports the path
    /// it was created under, which may run through a symbolic link), so it compares equal to
    /// [`Repository::work_dir`] of the repository opened there. A bare repository has no
    /// main worktree: its own entry is left out (there is no folder to work in), and none of
    /// its linked worktrees is [`Worktree::is_main`].
    ///
    /// A repository that has no linked worktree (nothing under `<common dir>/worktrees/`)
    /// answers from its own `HEAD` and starts no process: that is every ordinary repository,
    /// and the list is read whenever one opens.
    pub fn worktrees(&self) -> Result<Vec<Worktree>, GitError> {
        if !self.has_linked_worktrees() {
            let head = self.head()?;
            return Ok(vec![Worktree {
                path: self.work_dir().to_owned(),
                is_main: true,
                head: head.oid(),
                branch: match &head {
                    Head::Branch { name, .. } | Head::Unborn { name } => {
                        Some(branch_ref(name.as_ref()))
                    }
                    Head::Detached { .. } => None,
                },
                locked: None,
                prunable: None,
            }]);
        }
        let output = self
            .git()
            .args(["worktree", "list", "--porcelain", "-z"])
            .background_read()
            .run(&Interrupt::new())?
            .ensure_success()?;
        let mut worktrees = parse_worktrees(&output.stdout);
        for worktree in &mut worktrees {
            worktree.path = canonical(&worktree.path);
        }
        Ok(worktrees)
    }

    /// Adds a worktree at `path` with `branch` checked out (`git worktree add`). Missing
    /// parent directories are created by git.
    ///
    /// A branch that another worktree has checked out is refused from the list, before git
    /// runs, with the worktree that has it. A new branch whose name cannot exist beside the
    /// branches there are (`fix/login` beside `fix`) is a [`GitError::Refused`] naming the
    /// branch in the way. Not destructive: no oplog entry. Blocks.
    pub fn add_worktree(
        &self,
        path: &Path,
        branch: &WorktreeBranch,
    ) -> Result<AddWorktreeOutcome, GitError> {
        if std::fs::symlink_metadata(path).is_ok() {
            return Ok(AddWorktreeOutcome::PathExists);
        }
        let mut command = self.git().args(["worktree", "add"]);
        match branch {
            WorktreeBranch::Existing(name) => {
                let full = branch_ref(name.as_bstr());
                if !is_ref_name(full.as_bstr()) || self.ref_value(full.as_bstr())?.is_none() {
                    return Ok(AddWorktreeOutcome::NoSuchBranch);
                }
                if let Some(holder) = self.worktree_holding(full.as_bstr())? {
                    return Ok(AddWorktreeOutcome::CheckedOutElsewhere { path: holder });
                }
                command = command
                    .arg("--end-of-options")
                    .arg(path)
                    .arg(name.to_os_str_lossy());
            }
            WorktreeBranch::New { name, start } => {
                let full = branch_ref(name.as_bstr());
                if name.starts_with(b"-") || name == "HEAD" || !is_ref_name(full.as_bstr()) {
                    return Ok(AddWorktreeOutcome::InvalidBranchName);
                }
                if self.ref_value(full.as_bstr())?.is_some() {
                    return Ok(AddWorktreeOutcome::BranchExists);
                }
                // `fix/login` beside `fix`: the sentence names the branch in the way.
                if let Ok(name) = name.to_str()
                    && let Some(reason) = self.name_clash("refs/heads/", name, "branch", None)?
                {
                    return Err(GitError::Refused { reason });
                }
                if start.starts_with(b"-") {
                    return Ok(AddWorktreeOutcome::InvalidStart);
                }
                command = command
                    .arg("-b")
                    .arg(name.to_os_str_lossy())
                    .arg("--end-of-options")
                    .arg(path)
                    .arg(start.to_os_str_lossy());
            }
        }
        let output = command.run(&Interrupt::new())?;
        if output.success() {
            return Ok(AddWorktreeOutcome::Added {
                path: canonical(path),
            });
        }
        if output.stderr.contains_str("is not a valid branch name") {
            return Ok(AddWorktreeOutcome::InvalidBranchName);
        }
        if output.stderr.contains_str("invalid reference") {
            return Ok(AddWorktreeOutcome::InvalidStart);
        }
        Err(output.into_failure())
    }

    /// Moves the linked worktree at `from` to `to` (`git worktree move`), which must not
    /// exist: git would otherwise move it *into* that directory. Missing folders above `to`
    /// are created.
    ///
    /// Not destructive: no oplog entry. Blocks.
    pub fn move_worktree(&self, from: &Path, to: &Path) -> Result<MoveWorktreeOutcome, GitError> {
        let Some(worktree) = self.worktree_at(from)? else {
            return Ok(MoveWorktreeOutcome::NotAWorktree);
        };
        if worktree.is_main {
            return Ok(MoveWorktreeOutcome::MainWorktree);
        }
        if let Some(reason) = worktree.locked {
            return Ok(MoveWorktreeOutcome::Locked(reason));
        }
        if std::fs::symlink_metadata(to).is_ok() {
            return Ok(MoveWorktreeOutcome::DestinationExists);
        }
        // `git worktree move` renames and so needs the folder above `to`; `git worktree add`
        // makes missing folders itself, and moving should be no stricter. When they cannot
        // be made, git's own error below says why.
        if let Some(parent) = to.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let output = self
            .git()
            .args(["worktree", "move", "--end-of-options"])
            .arg(&worktree.path)
            .arg(to)
            .run(&Interrupt::new())?;
        if output.success() {
            return Ok(MoveWorktreeOutcome::Moved {
                path: canonical(to),
            });
        }
        if has_submodules(&output.stderr) {
            return Ok(MoveWorktreeOutcome::HasSubmodules);
        }
        Err(output.into_failure())
    }

    /// Removes the linked worktree at `path` (`git worktree remove`); its branch is kept.
    ///
    /// With [`WorktreeRemoval::IfClean`], a worktree with ignored files is
    /// [`RemoveWorktreeOutcome::HasIgnoredFiles`] and one with modified or untracked files is
    /// [`RemoveWorktreeOutcome::Dirty`]; nothing changes. With [`WorktreeRemoval::Force`], the changes are
    /// stashed first (module docs), untracked files included, as
    /// `Lycoris: before removing worktree <path>`, the outcome names the stash, and ignored
    /// files are deleted with the folder. A worktree with submodules is removed only with
    /// [`WorktreeRemoval::Force`], and only when none of them holds work of its own
    /// ([`RemoveWorktreeOutcome::SubmoduleHasWork`] otherwise, before anything is stashed).
    /// When git fails after the stash was made, the outcome is
    /// [`RemoveWorktreeOutcome::StashedNotRemoved`] rather than an error, so the stash is
    /// never left unnamed.
    ///
    /// Not in the oplog: the stash is the record. Blocks.
    pub fn remove_worktree(
        &self,
        path: &Path,
        removal: WorktreeRemoval,
    ) -> Result<RemoveWorktreeOutcome, GitError> {
        let force = removal == WorktreeRemoval::Force;
        let Some(worktree) = self.worktree_at(path)? else {
            return Ok(RemoveWorktreeOutcome::NotAWorktree);
        };
        if worktree.is_main {
            return Ok(RemoveWorktreeOutcome::MainWorktree);
        }
        if worktree.path == self.work_dir() {
            return Ok(RemoveWorktreeOutcome::CurrentWorktree);
        }
        if let Some(reason) = worktree.locked {
            return Ok(RemoveWorktreeOutcome::Locked(reason));
        }
        if !force && worktree.prunable.is_none() {
            let ignored = self.ignored_files_in(&worktree.path)?;
            if !ignored.is_empty() {
                let count = ignored.len();
                let paths = ignored.into_iter().take(IGNORED_FILES_NAMED).collect();
                return Ok(RemoveWorktreeOutcome::HasIgnoredFiles { paths, count });
            }
        }
        let stash = if force && worktree.prunable.is_none() {
            let paths = self.submodules_with_work(&worktree.path)?;
            if !paths.is_empty() {
                return Ok(RemoveWorktreeOutcome::SubmoduleHasWork { paths });
            }
            self.stash_worktree(&worktree.path)?
        } else {
            None
        };
        let mut command = self.git().args(["worktree", "remove"]);
        if force {
            command = command.arg("--force");
        }
        let output = command
            .arg("--end-of-options")
            .arg(&worktree.path)
            .run(&Interrupt::new())?;
        if output.success() {
            return Ok(RemoveWorktreeOutcome::Removed { stash });
        }
        if let Some(stash) = stash {
            // The changes are out of the worktree and in the stash: an error alone would
            // leave the user without them and without a word about where they went.
            return Ok(RemoveWorktreeOutcome::StashedNotRemoved {
                stash,
                message: output.stderr.trim().into(),
            });
        }
        if has_submodules(&output.stderr) {
            return Ok(RemoveWorktreeOutcome::HasSubmodules);
        }
        if !force
            && output
                .stderr
                .contains_str("contains modified or untracked files")
        {
            return Ok(RemoveWorktreeOutcome::Dirty);
        }
        Err(output.into_failure())
    }

    /// Forgets every worktree whose directory is gone (`git worktree prune`) and returns the
    /// paths they had. Locked worktrees are kept, as git keeps them.
    ///
    /// Not destructive (their files were already gone): no oplog entry. Blocks.
    pub fn prune_worktrees(&self) -> Result<Vec<PathBuf>, GitError> {
        let before = self.worktrees()?;
        self.git()
            .args(["worktree", "prune"])
            .run(&Interrupt::new())?
            .ensure_success()?;
        let after = self.worktrees()?;
        Ok(before
            .into_iter()
            .filter(|old| !after.iter().any(|kept| kept.path == old.path))
            .map(|old| old.path)
            .collect())
    }

    /// The worktree whose directory is `path` (compared as canonical paths, so a symlinked
    /// or relative spelling finds it), from a fresh list.
    fn worktree_at(&self, path: &Path) -> Result<Option<Worktree>, GitError> {
        let wanted = canonical(path);
        Ok(self
            .worktrees()?
            .into_iter()
            .find(|worktree| worktree.path == wanted || canonical(&worktree.path) == wanted))
    }

    /// The worktree that has the branch `full` checked out, if any.
    fn worktree_holding(&self, full: &BStr) -> Result<Option<PathBuf>, GitError> {
        Ok(self
            .worktrees()?
            .into_iter()
            .find(|worktree| {
                worktree
                    .branch
                    .as_ref()
                    .is_some_and(|branch| branch == full)
            })
            .map(|worktree| worktree.path))
    }

    /// The ignored files of the worktree at `path`, a folder whose files are all ignored as
    /// one entry (`git ls-files --others --ignored --exclude-standard --directory`).
    fn ignored_files_in(&self, path: &Path) -> Result<Vec<BString>, GitError> {
        let output = GitCommand::new(path)
            .env(self.env())
            .without_fsmonitor()
            .args([
                "ls-files",
                "-z",
                "--others",
                "--ignored",
                "--exclude-standard",
                "--directory",
            ])
            .background_read()
            .run(&Interrupt::new())?
            .ensure_success()?;
        Ok(output
            .stdout
            .split_str("\0")
            .filter(|entry| !entry.is_empty())
            .map(BString::from)
            .collect())
    }

    /// Opens the worktree at `path` with this repository's environment; a worktree that
    /// cannot be opened refuses the removal `what` was for.
    fn open_worktree(&self, path: &Path, what: &str) -> Result<Repository, GitError> {
        let options = RepositoryOptions {
            env: self.env().clone(),
            hidden_refs: self.hidden_refs().clone(),
        };
        Repository::discover_with(path, options).map_err(|error| GitError::Refused {
            reason: format!(
                "The worktree at {} can't be opened to {what} ({error}), so it was not \
                 removed.",
                path.display()
            ),
        })
    }

    /// The checked-out submodules of the worktree at `path`, nested ones included, that hold
    /// work removing the worktree would destroy (module docs), by path from its top. Empty
    /// for a worktree without submodules, which costs one read of its index.
    fn submodules_with_work(&self, path: &Path) -> Result<Vec<BString>, GitError> {
        let mut found = Vec::new();
        let worktree = self.open_worktree(path, "check its submodules")?;
        worktree.collect_submodules_with_work(BStr::new(""), &mut found)?;
        Ok(found)
    }

    /// Adds to `found` each checked-out submodule of this repository that holds unsaved
    /// work, as `prefix` + its path, then looks inside each one for its own submodules.
    fn collect_submodules_with_work(
        &self,
        prefix: &BStr,
        found: &mut Vec<BString>,
    ) -> Result<(), GitError> {
        for submodule in self.submodules()? {
            let mut shown = prefix.to_owned();
            shown.extend_from_slice(&submodule.path);
            if submodule.state == SubmoduleState::NotInitialized {
                // Nothing is checked out, but `git submodule deinit` keeps the module's git
                // directory, and its commits, inside this worktree's git directory, which the
                // removal deletes: ask that directory.
                let name = if submodule.name.is_empty() {
                    &submodule.path
                } else {
                    &submodule.name
                };
                let module = self
                    .layout()
                    .git_dir
                    .join("modules")
                    .join(name.to_path_lossy());
                collect_modules_with_work(&module, shown.as_ref(), self.env(), found)?;
                continue;
            }
            let directory = self.work_dir().join(submodule.path.to_path_lossy());
            if holds_unsaved_work(&directory, self.env())? {
                found.push(shown.clone());
            }
            let Ok(inner) = self.open_worktree(&directory, "check its submodules") else {
                // Not a repository git can open: whatever is in it was counted above.
                continue;
            };
            shown.push(b'/');
            inner.collect_submodules_with_work(shown.as_bstr(), found)?;
        }
        Ok(())
    }

    /// Stashes everything uncommitted in the worktree at `path`, untracked files included,
    /// and returns the stash entry; `None` when it was clean.
    fn stash_worktree(&self, path: &Path) -> Result<Option<Oid>, GitError> {
        let worktree = self.open_worktree(path, "save its changes")?;
        let message = format!("Lycoris: before removing worktree {}", path.display());
        worktree.stash_push(Some(&message), true)
    }
}

/// The full name of the local branch `name`.
fn branch_ref(name: &BStr) -> BString {
    let mut full = BString::from("refs/heads/");
    full.extend_from_slice(name);
    full
}

/// Whether `full` is a ref name git accepts (its `check-ref-format` rules, in process).
fn is_ref_name(full: &BStr) -> bool {
    gix::refs::FullName::try_from(full).is_ok()
}

/// Whether git refused because the worktree holds submodules.
fn has_submodules(stderr: &[u8]) -> bool {
    stderr.contains_str("containing submodules cannot be moved or removed")
}

/// Whether the repository checked out at `directory` (a submodule) holds work that exists
/// nowhere else: modified, staged or untracked files, or a commit reachable from `HEAD`, a
/// branch, a tag or its stash that no remote-tracking branch holds. A repository git cannot
/// answer for counts as holding work: the caller is about to delete it.
fn holds_unsaved_work(directory: &Path, env: &GitEnv) -> Result<bool, GitError> {
    let status = GitCommand::new(directory)
        .env(env)
        .without_fsmonitor()
        .args(["status", "--porcelain", "-z"])
        .background_read()
        .run(&Interrupt::new())?;
    if !status.success() || !status.stdout.is_empty() {
        return Ok(true);
    }
    let local_only = GitCommand::new(directory)
        .env(env)
        .args([
            "rev-list",
            "--max-count=1",
            "HEAD",
            "--all",
            "--not",
            "--remotes",
        ])
        .background_read()
        .run(&Interrupt::new())?;
    Ok(!local_only.success() || !local_only.stdout.trim().is_empty())
}

/// Adds `shown` to `found` when the module git directory `module` (one that has no checkout)
/// holds a commit no remote-tracking branch holds, from `HEAD`, a branch, a tag or its stash;
/// then does the same for the module directories nested in it (`<module>/modules/<name>`, a
/// name that may hold slashes), shown as `shown/<name>`. A directory that is not a git
/// directory holds nothing to lose.
fn collect_modules_with_work(
    module: &Path,
    shown: &BStr,
    env: &GitEnv,
    found: &mut Vec<BString>,
) -> Result<(), GitError> {
    if !module.join("HEAD").is_file() {
        return Ok(());
    }
    let mut git_dir = std::ffi::OsString::from("--git-dir=");
    git_dir.push(module);
    let local_only = GitCommand::new(module)
        .env(env)
        .arg(git_dir)
        .args(["rev-list", "--max-count=1", "--all", "--not", "--remotes"])
        .background_read()
        .run(&Interrupt::new())?;
    if !local_only.success() || !local_only.stdout.trim().is_empty() {
        found.push(shown.to_owned());
    }
    let mut pending = vec![(module.join("modules"), BString::from(""))];
    while let Some((directory, name)) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            let mut inner = name.clone();
            if !inner.is_empty() {
                inner.push(b'/');
            }
            inner.extend_from_slice(entry.file_name().as_encoded_bytes());
            if entry.path().join("HEAD").is_file() {
                let mut nested = shown.to_owned();
                nested.push(b'/');
                nested.extend_from_slice(&inner);
                collect_modules_with_work(&entry.path(), nested.as_ref(), env, found)?;
            } else {
                pending.push((entry.path(), inner));
            }
        }
    }
    Ok(())
}

/// The canonical form of `path`, or `path` itself when it cannot be resolved (it does not
/// exist).
fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned())
}

/// The main worktree of the repository that the linked worktree at `work_dir` belongs to;
/// `None` when `work_dir` is not a linked worktree (a main worktree, a submodule, not a
/// repository) or its repository is bare.
///
/// Reads two small files and starts no process: `<work_dir>/.git` names the worktree's git
/// directory (`gitdir: <common dir>/worktrees/<name>`), whose `commondir` file names the
/// shared one; the main worktree is the folder holding a common directory called `.git`.
/// Blocks on the file system.
pub fn main_worktree_of(work_dir: &Path) -> Option<PathBuf> {
    let pointer = std::fs::read(work_dir.join(".git")).ok()?;
    let git_dir = pointer.strip_prefix(b"gitdir:")?.trim();
    let git_dir = work_dir.join(Path::new(std::ffi::OsStr::from_bytes(git_dir)));
    // Only a linked worktree's git directory lies in a `worktrees` folder; a submodule's
    // lies under `modules`.
    if git_dir.parent()?.file_name()? != "worktrees" {
        return None;
    }
    let common_dir = match std::fs::read(git_dir.join("commondir")) {
        Ok(relative) => git_dir.join(Path::new(std::ffi::OsStr::from_bytes(relative.trim()))),
        Err(_) => git_dir.parent()?.parent()?.to_owned(),
    };
    let common_dir = std::fs::canonicalize(common_dir).ok()?;
    if common_dir.file_name()? != ".git" {
        return None;
    }
    Some(common_dir.parent()?.to_owned())
}

/// Parses `git worktree list --porcelain -z`: attributes end with NUL, each worktree's block
/// with one more. The first block is the main worktree, unless it is marked `bare`: a bare
/// repository's own entry is not a worktree and is left out. Unknown attributes are skipped,
/// so a newer git's additions do not break the read.
fn parse_worktrees(stdout: &[u8]) -> Vec<Worktree> {
    let mut worktrees: Vec<Worktree> = Vec::new();
    let mut current: Option<Worktree> = None;
    let mut first = true;
    for field in stdout.split_str("\0") {
        if field.is_empty() {
            worktrees.extend(current.take());
            continue;
        }
        let (key, value) = match field.split_once_str(" ") {
            Some((key, value)) => (key, value),
            None => (field, &b""[..]),
        };
        if key == b"worktree" {
            worktrees.extend(current.take());
            current = Some(Worktree {
                path: PathBuf::from(std::ffi::OsStr::from_bytes(value)),
                is_main: first,
                head: None,
                branch: None,
                locked: None,
                prunable: None,
            });
            first = false;
            continue;
        }
        if key == b"bare" {
            current = None;
            continue;
        }
        let Some(worktree) = current.as_mut() else {
            continue;
        };
        match key {
            b"HEAD" => {
                worktree.head = value
                    .to_str()
                    .ok()
                    .and_then(|hex| hex.parse::<Oid>().ok())
                    .filter(|_| !value.iter().all(|&digit| digit == b'0'));
            }
            b"branch" => worktree.branch = Some(value.into()),
            b"locked" => worktree.locked = Some(value.into()),
            b"prunable" => worktree.prunable = Some(value.into()),
            _ => {}
        }
    }
    worktrees.extend(current);
    worktrees
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn porcelain_blocks_become_worktrees() {
        let hex = "0bd3b077d05d25b9b76f77f783fcb855e8289dc0";
        let zero = "0".repeat(40);
        let text = format!(
            "worktree /src/app\0HEAD {hex}\0branch refs/heads/main\0\0\
             worktree /src/app wt/det\0HEAD {hex}\0detached\0locked on usb\0\0\
             worktree /src/gone\0HEAD {zero}\0branch refs/heads/new\0future thing\0\
             prunable gitdir file points to non-existent location\0\0"
        );
        let worktrees = parse_worktrees(text.as_bytes());
        assert_eq!(worktrees.len(), 3);
        assert!(worktrees[0].is_main);
        assert_eq!(worktrees[0].branch_name(), Some("main".into()));
        assert_eq!(
            worktrees[0].head.map(|oid| oid.to_string()),
            Some(hex.to_owned())
        );
        assert_eq!(worktrees[1].path, Path::new("/src/app wt/det"));
        assert!(!worktrees[1].is_main);
        assert_eq!(worktrees[1].branch, None);
        assert_eq!(worktrees[1].locked, Some("on usb".into()));
        assert_eq!(worktrees[2].head, None, "an unborn branch has no commit");
        assert!(worktrees[2].prunable.is_some());
        assert_eq!(worktrees[2].locked, None);
    }

    #[test]
    fn a_lock_without_a_reason_is_still_a_lock() {
        let worktrees = parse_worktrees(b"worktree /a\0HEAD abc\0\0worktree /b\0locked\0\0");
        assert_eq!(worktrees[1].locked, Some(BString::default()));
    }

    #[test]
    fn a_bare_repository_has_no_main_worktree() {
        let worktrees = parse_worktrees(
            b"worktree /srv/app.git\0bare\0\0worktree /src/app\0branch refs/heads/main\0\0",
        );
        assert_eq!(worktrees.len(), 1, "the bare entry is not a worktree");
        assert_eq!(worktrees[0].path, Path::new("/src/app"));
        assert!(
            !worktrees[0].is_main,
            "a linked worktree is never the main one"
        );
    }
}
