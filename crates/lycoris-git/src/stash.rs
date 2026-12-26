//! Stash writes: push (everything, chosen paths, or what is staged), apply or pop, drop, and
//! branch from a stash.
//! The list itself is read by `Repository::stashes`.
//!
//! Callers name an entry by its commit, never by its position: positions shift whenever a
//! stash is pushed or dropped, so a position read from an older list can name another entry.
//! Each write finds the entry's current position right before git runs and changes nothing
//! when the entry is gone.

use std::collections::HashSet;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use bstr::{BStr, BString, ByteSlice as _};

use crate::oplog::paths::{changed_paths, self_and_parents};
use crate::{Change, GitError, Interrupt, Oid, RefError, Repository};

/// What a stash asked for before the first commit is refused with.
const NO_COMMIT_TO_STASH_ON: &str = "This repository has no commits yet, so there is nothing to stash onto. Make the first \
     commit, then stash.";

/// What a stash asked for while files have unresolved conflicts is refused with.
const CONFLICTS_BEFORE_STASH: &str = "Files with unresolved conflicts cannot be stashed. Resolve the conflicts or abort the \
     operation, then stash.";

/// What a stash asked for while `paths` are only marked to be added (`git add -N`) is refused
/// with: the first path by name, the others counted. `None` when there is no such path.
fn marked_to_add(paths: &[&BStr]) -> Option<String> {
    let (first, others) = paths.split_first()?;
    Some(match others.len() {
        0 => format!(
            "Can't stash while {first} is only marked to be added (git add -N). Stage it or \
             discard it, then stash."
        ),
        1 => format!(
            "Can't stash while {first} and 1 more file are only marked to be added (git add \
             -N). Stage or discard them, then stash."
        ),
        more => format!(
            "Can't stash while {first} and {more} more files are only marked to be added (git \
             add -N). Stage or discard them, then stash."
        ),
    })
}

/// Whether [`Repository::stash_apply`] keeps the entry it applied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StashUse {
    /// Apply it and keep it in the list (`git stash apply`).
    Apply,
    /// Apply it, then drop it when it applied cleanly (`git stash pop`).
    Pop,
}

/// What [`Repository::stash_apply`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StashOutcome {
    /// The changes are back in the working tree (and the index, where git could restore it);
    /// for a pop, the entry is gone.
    Applied,
    /// The changes were applied with conflicts in these files; the entry is kept, even for a
    /// pop ("Stash applied with conflicts; the stash was kept").
    Conflicts {
        /// The conflicted files.
        paths: Vec<BString>,
    },
    /// Nothing changed: local changes (or untracked files) are in the way of these files.
    WouldOverwrite {
        /// The files, as git lists them.
        paths: Vec<BString>,
    },
    /// Nothing changed: these files still have unresolved conflicts (git cannot apply a stash
    /// over an index with unmerged entries).
    Unresolved {
        /// The conflicted files.
        paths: Vec<BString>,
    },
    /// Nothing changed: the entry is no longer in the stash list (dropped or popped since it
    /// was listed).
    Missing,
}

/// A temporary index in the git directory, removed on drop.
#[derive(Debug)]
pub(crate) struct ScratchIndex {
    path: PathBuf,
}

impl ScratchIndex {
    /// Copies `<git_dir>/index` to a new file beside it. Without one the copy is missing too,
    /// which git takes for an empty index.
    ///
    /// The copy is as old as the index. git compares a file's content only when its entry is
    /// not older than the index file, so in a younger copy a file that was changed in the
    /// instant the index was written, to as many bytes, would pass for unchanged.
    pub(crate) fn copy_of(git_dir: &Path) -> Result<ScratchIndex, GitError> {
        let scratch = ScratchIndex::empty(git_dir);
        let index = git_dir.join("index");
        // Its own mode: the index may be read-only, as git replaces it and never writes to it.
        let copied = std::fs::File::open(&index).and_then(|mut index| {
            let modified = index.metadata()?.modified()?;
            let mut copy = std::fs::File::options()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&scratch.path)?;
            std::io::copy(&mut index, &mut copy)?;
            copy.set_modified(modified)
        });
        match copied {
            Ok(()) => Ok(scratch),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(scratch),
            Err(source) => Err(GitError::WriteFile {
                path: scratch.path.clone(),
                source,
            }),
        }
    }

    /// Names a new index beside `<git_dir>/index`; the first git command that writes it
    /// creates the file.
    pub(crate) fn empty(git_dir: &Path) -> ScratchIndex {
        let sequence = SCRATCH_COUNTER.fetch_add(1, Ordering::Relaxed);
        ScratchIndex {
            path: git_dir.join(format!(
                "lycoris-scratch-index-{}-{sequence}",
                std::process::id()
            )),
        }
    }

    /// The file, for `GIT_INDEX_FILE`.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ScratchIndex {
    fn drop(&mut self) {
        match std::fs::remove_file(&self.path) {
            Ok(()) => {}
            // Never written.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                tracing::warn!(path = %self.path.display(), %error, "cannot remove a scratch index");
            }
        }
    }
}

/// Distinguishes the scratch indexes of this process.
static SCRATCH_COUNTER: AtomicU64 = AtomicU64::new(0);

impl Repository {
    /// Stashes local changes (and untracked files when `include_untracked`), with `message`
    /// or git's `WIP on <branch>` default. Returns the new stash commit, or `None` when there
    /// was nothing to stash.
    ///
    /// Not destructive (the changes are kept in the stash) and not recorded on its own.
    pub fn stash_push(
        &self,
        message: Option<&str>,
        include_untracked: bool,
    ) -> Result<Option<Oid>, GitError> {
        self.stash_is_possible()?;
        let before = self.stashes()?.first().map(|stash| stash.oid);
        let mut command = self.git().args(["stash", "push", "--quiet"]);
        if include_untracked {
            command = command.arg("--include-untracked");
        }
        if let Some(message) = message {
            command = command.args(["-m", message]);
        }
        command.run(&Interrupt::new())?.ensure_success()?;
        let after = self.stashes()?.first().map(|stash| stash.oid);
        Ok(if after == before { None } else { after })
    }

    /// A commit holding the tracked files as they are in the working tree right now, for
    /// comparing something with the working tree as one commit against another
    /// (`git stash create`: the commit is written to the object database and nothing else
    /// changes: no ref, not the stash list, no file). `HEAD`'s commit when there is no local
    /// change. Untracked files are not part of it, as in `git diff <commit>`.
    ///
    /// git refreshes the index's cached file times while it reads, so run this on the write
    /// queue like every index write.
    pub fn worktree_snapshot(&self) -> Result<Oid, GitError> {
        let output = self
            .git()
            .args(["stash", "create"])
            .run(&Interrupt::new())?
            .ensure_success()?;
        let text = output.stdout.trim();
        if text.is_empty() {
            return self.head_commit();
        }
        text.to_str()
            .ok()
            .and_then(|text| text.parse().ok())
            .ok_or_else(|| GitError::Parse {
                command: output.command.clone(),
                detail: format!("expected a commit id, got {:?}", output.stdout.as_bstr()),
            })
    }

    /// Stashes the local changes of `paths` only, untracked files among them
    /// included (`git stash push --include-untracked -- <paths>`); every other change stays
    /// where it is. A directory stands for everything below it. Returns the new stash commit,
    /// or `None` when those paths had nothing to stash (git says so and makes no entry).
    ///
    /// git records the whole index in a stash entry, so with a plain path-limited push the
    /// entry would also hold what is staged in *other* files (and applying it later would
    /// stage that again). When other files have staged changes, the push therefore runs
    /// against a temporary copy of the index in which those files are as in `HEAD`; the real
    /// index then only drops what was staged in `paths`, as an ordinary stash does.
    ///
    /// Not destructive and not recorded on its own, as [`stash_push`](Self::stash_push).
    pub fn stash_paths(
        &self,
        message: Option<&str>,
        paths: &[BString],
    ) -> Result<Option<Oid>, GitError> {
        if paths.is_empty() {
            return Ok(None);
        }
        self.stash_is_possible()?;
        self.refuse_stash_outside(paths)?;
        let mut args = vec!["stash", "push", "--quiet", "--include-untracked"];
        if let Some(message) = message {
            args.extend(["-m", message]);
        }
        let given: HashSet<&BStr> = paths
            .iter()
            .map(|path| path.strip_suffix(b"/").unwrap_or(path).as_bstr())
            .collect();
        let others: Vec<BString> = self
            .staged_paths()?
            .into_iter()
            .filter(|staged| {
                !self_and_parents(staged.as_bstr()).any(|covering| given.contains(covering))
            })
            .collect();
        if others.is_empty() {
            return self.pushed(self.with_pathspecs(args, paths));
        }
        let scratch = ScratchIndex::copy_of(&self.layout().git_dir)?;
        let env = self
            .env()
            .clone()
            .with_var("GIT_INDEX_FILE", scratch.path.as_os_str());
        self.with_pathspecs(["reset", "--quiet"], &others)
            .env(&env)
            .run(&Interrupt::new())?
            .ensure_success()?;
        let stash = self.pushed(self.with_pathspecs(args, paths).env(&env))?;
        drop(scratch);
        if stash.is_some() {
            // The files are back at `HEAD`; so is what the real index had staged for them.
            self.with_pathspecs(["reset", "--quiet"], paths)
                .run(&Interrupt::new())?
                .ensure_success()?;
        }
        Ok(stash)
    }

    /// The paths whose index entry differs from `HEAD`.
    fn staged_paths(&self) -> Result<Vec<BString>, GitError> {
        let output = self
            .git()
            .args(["diff", "--cached", "--name-only", "-z", "--no-renames"])
            .args(["--no-ext-diff"])
            .background_read()
            .run(&Interrupt::new())?
            .ensure_success()?;
        Ok(output
            .stdout
            .split_str("\0")
            .filter(|path| !path.is_empty())
            .map(BString::from)
            .collect())
    }

    /// Stashes what is staged and nothing else (`git stash push --staged`, git 2.35 and
    /// later): the index goes back to `HEAD`, unstaged and untracked changes stay. Returns
    /// the new stash commit, or `None` when nothing was staged.
    ///
    /// Not destructive and not recorded on its own, as [`stash_push`](Self::stash_push).
    pub fn stash_staged(&self, message: Option<&str>) -> Result<Option<Oid>, GitError> {
        if !self.has_staged_changes()? {
            return Ok(None);
        }
        self.stash_is_possible()?;
        self.refuse_stash_of_files_left_out()?;
        let mut command = self.git().args(["stash", "push", "--quiet", "--staged"]);
        if let Some(message) = message {
            command = command.args(["-m", message]);
        }
        self.pushed(command)
    }

    /// Refuses a stash git cannot make ([`GitError::Refused`], with the reason as a
    /// sentence), before it runs:
    ///
    /// - while the branch has no commit yet ([`NO_COMMIT_TO_STASH_ON`]): a stash entry is a
    ///   commit on top of `HEAD`, and under `--quiet` git fails there without a word;
    /// - while files have unresolved conflicts ([`CONFLICTS_BEFORE_STASH`]): git cannot write
    ///   an index with unmerged entries as a tree and only says "could not write index";
    /// - while a file is only marked to be added (`git add -N`, [`marked_to_add`]): git then
    ///   fails with "Entry 'new.txt' not uptodate. Cannot merge.", whichever paths the stash
    ///   was asked for.
    fn stash_is_possible(&self) -> Result<(), GitError> {
        if self.head()?.oid().is_none() {
            return Err(GitError::Refused {
                reason: NO_COMMIT_TO_STASH_ON.to_owned(),
            });
        }
        let status = self.status(&Interrupt::new())?;
        if status.entries.iter().any(|entry| entry.conflict.is_some()) {
            return Err(GitError::Refused {
                reason: CONFLICTS_BEFORE_STASH.to_owned(),
            });
        }
        let marked: Vec<&BStr> = status
            .entries
            .iter()
            .filter(|entry| entry.worktree == Some(Change::Added))
            .map(|entry| entry.path.as_bstr())
            .collect();
        match marked_to_add(&marked) {
            Some(reason) => Err(GitError::Refused { reason }),
            None => Ok(()),
        }
    }

    /// Refuses to stash single paths outside the chosen folders of a sparse checkout: git makes
    /// the entry and then fails before it takes the changes out of the working tree.
    fn refuse_stash_outside(&self, paths: &[BString]) -> Result<(), GitError> {
        if !self.is_sparse_checkout() {
            return Ok(());
        }
        let given: HashSet<&BStr> = paths
            .iter()
            .map(|path| path.strip_suffix(b"/").unwrap_or(path).as_bstr())
            .collect();
        let status = self.status(&Interrupt::new())?;
        // The old name of a renamed file only when it was asked for as well.
        let changed = changed_paths(&status)
            .into_iter()
            .filter(|path| self_and_parents(path.as_bstr()).any(|path| given.contains(path)))
            .collect();
        match self.outside(changed)?.first() {
            Some(path) => Err(GitError::Refused {
                reason: format!(
                    "Can't stash {path} by itself: it is outside the folders of this sparse \
                     checkout. Stash all changes, or add its folder to the checkout first."
                ),
            }),
            None => Ok(()),
        }
    }

    /// Refuses to stash what is staged while a sparse checkout leaves one of the files out: git
    /// makes the entry and then fails, as it looks for the file on disk.
    fn refuse_stash_of_files_left_out(&self) -> Result<(), GitError> {
        if !self.is_sparse_checkout() {
            return Ok(());
        }
        let status = self.status(&Interrupt::new())?;
        let left_out = status.entries.iter().find(|entry| {
            entry.index.is_some_and(|change| change != Change::Deleted)
                && entry.worktree.is_none()
                && self.is_gone(entry.path.as_bstr())
        });
        match left_out {
            Some(entry) => Err(GitError::Refused {
                reason: format!(
                    "Can't stash only what is staged: {} is staged but not on disk, outside \
                     the folders of this sparse checkout. Stash all changes instead.",
                    entry.path
                ),
            }),
            None => Ok(()),
        }
    }

    /// Runs a `git stash push` and returns the entry it made, if any.
    fn pushed(&self, command: crate::GitCommand<'_>) -> Result<Option<Oid>, GitError> {
        let before = self.stashes()?.first().map(|stash| stash.oid);
        command.run(&Interrupt::new())?.ensure_success()?;
        let after = self.stashes()?.first().map(|stash| stash.oid);
        Ok(if after == before { None } else { after })
    }

    /// Applies the stash entry whose commit is `stash`, restoring staged changes as staged
    /// where git can (`--index`, falling back to applying everything unstaged when the index
    /// part conflicts). With [`StashUse::Pop`], a cleanly applied entry is then dropped.
    ///
    /// The entry is looked up by its commit right before git runs, wherever pushes and drops
    /// have moved it; [`StashOutcome::Missing`] when it is no longer listed. With conflicts
    /// still unresolved git is not run: [`StashOutcome::Unresolved`].
    ///
    /// Both are destructive: the write queue records [`OpKind::StashPop`] with
    /// [`CaptureScope::stash_pop`], or [`OpKind::StashApply`] with
    /// [`CaptureScope::stash_apply`], first.
    ///
    /// [`OpKind::StashPop`]: crate::OpKind::StashPop
    /// [`OpKind::StashApply`]: crate::OpKind::StashApply
    /// [`CaptureScope::stash_pop`]: crate::CaptureScope::stash_pop
    /// [`CaptureScope::stash_apply`]: crate::CaptureScope::stash_apply
    pub fn stash_apply(&self, stash: Oid, kept: StashUse) -> Result<StashOutcome, GitError> {
        let Some(reference) = self.stash_reference(stash)? else {
            return Ok(StashOutcome::Missing);
        };
        // With unmerged paths in the index git refuses with only "could not write index";
        // say why instead, and never report those conflicts as the stash's.
        let unresolved = self.conflicted_paths()?;
        if !unresolved.is_empty() {
            return Ok(StashOutcome::Unresolved { paths: unresolved });
        }
        let verb = match kept {
            StashUse::Apply => "apply",
            StashUse::Pop => "pop",
        };
        let mut output = self
            .git()
            .args(["stash", verb, "--quiet", "--index", &reference])
            .run(&Interrupt::new())?;
        if !output.success() && output.stderr.as_bstr().contains_str("Try without --index") {
            output = self
                .git()
                .args(["stash", verb, "--quiet", &reference])
                .run(&Interrupt::new())?;
        }
        if output.success() {
            return Ok(StashOutcome::Applied);
        }
        if let Some(paths) = self.paths_in_the_way(&output.stderr, &Interrupt::new())? {
            return Ok(StashOutcome::WouldOverwrite { paths });
        }
        let conflicts = self.conflicted_paths()?;
        if !conflicts.is_empty() {
            return Ok(StashOutcome::Conflicts { paths: conflicts });
        }
        Err(output.into_failure())
    }

    /// Drops the stash entry whose commit is `stash`, looked up right before git runs.
    /// Returns `false`, changing nothing, when it is no longer listed. The commit stays in
    /// the object database, kept alive by the oplog for undo.
    ///
    /// Destructive: the write queue records [`OpKind::StashDrop`](crate::OpKind::StashDrop)
    /// first with [`CaptureScope::stash_drop`](crate::CaptureScope::stash_drop).
    pub fn stash_drop(&self, stash: Oid) -> Result<bool, GitError> {
        let Some(reference) = self.stash_reference(stash)? else {
            return Ok(false);
        };
        self.git()
            .args(["stash", "drop", "--quiet", &reference])
            .run(&Interrupt::new())?
            .ensure_success()?;
        Ok(true)
    }

    /// Creates the branch `name` at the commit the stash entry `stash` was made on, switches
    /// to it, applies the entry and drops it if it applied cleanly (`git stash branch`). The
    /// entry is looked up by its commit right before git runs; [`RefError::NotFound`] when it
    /// is no longer listed. A name that cannot exist beside the branches there are
    /// (`fix/login` beside `fix`) is refused with a sentence naming the branch in the way.
    ///
    /// Record it as an [`OpKind::Checkout`](crate::OpKind::Checkout) with the new branch and
    /// the stash list in scope: undoing it stashes the changes again, switches back and puts
    /// the entry back at its position under its original message.
    pub fn stash_branch(&self, stash: Oid, name: &str) -> Result<(), RefError> {
        let full = format!("refs/heads/{name}");
        if name.starts_with('-') || name == "HEAD" || !self.is_valid_ref_name(&full)? {
            return Err(RefError::InvalidName {
                name: name.to_owned(),
            });
        }
        if self.ref_value(full.as_bytes().as_bstr())?.is_some() {
            return Err(RefError::Exists {
                name: name.to_owned(),
            });
        }
        let Some(reference) = self.stash_reference(stash)? else {
            return Err(RefError::NotFound {
                name: format!("stash {stash}"),
            });
        };
        if let Some(reason) = self.name_clash("refs/heads/", name, "branch", None)? {
            return Err(RefError::Git(GitError::Refused { reason }));
        }
        self.git()
            .args(["stash", "branch", name, &reference])
            .run(&Interrupt::new())?
            .ensure_success()?;
        Ok(())
    }

    /// `stash@{n}` for the newest entry whose commit is `stash`, read now; `None` when no
    /// entry holds it. git's stash commands take a position, and positions shift with every
    /// push and drop, so a position is only good right after it was read.
    fn stash_reference(&self, stash: Oid) -> Result<Option<String>, GitError> {
        Ok(self
            .stashes()?
            .iter()
            .find(|entry| entry.oid == stash)
            .map(|entry| format!("stash@{{{}}}", entry.index)))
    }
}
