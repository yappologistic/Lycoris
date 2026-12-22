//! Local branch writes: create, rename, delete, upstream,
//! fast-forwarding a branch that is not checked out, and cleaning up branches whose
//! work is merged: the default branch, the branches merged into it, and deleting
//! several branches in one transaction.
//!
//! Every write runs `git branch` (`git update-ref` for the fast-forward and for deleting
//! several branches at once) in the repository's environment. Names are validated with
//! `git check-ref-format` before anything changes, and an existing or missing branch is a
//! [`RefError`] variant the UI explains inline rather than a git failure.

use std::ffi::OsString;

use bstr::{BStr, BString, ByteSlice as _};

use crate::{GitError, Head, Interrupt, Oid, Repository};

/// What a new branch asked for before the first commit is refused with.
const NO_COMMIT_TO_BRANCH_FROM: &str = "This repository has no commits yet, so a branch has nothing to start from. Make the first \
     commit, then create the branch.";

/// Why a branch or tag write was refused. Everything except [`RefError::Git`] is an expected
/// state the UI explains next to the field or in a toast.
#[derive(Debug, thiserror::Error)]
pub enum RefError {
    /// git does not accept the name (`git check-ref-format`), or it would be read as an
    /// option.
    #[error("{name:?} is not a valid name")]
    InvalidName {
        /// The name as given.
        name: String,
    },
    /// A branch or tag with this name already exists.
    #[error("{name:?} already exists")]
    Exists {
        /// The name.
        name: String,
    },
    /// No branch, tag or stash entry with this name or position exists.
    #[error("{name:?} does not exist")]
    NotFound {
        /// The name, or `stash@{n}`.
        name: String,
    },
    /// The branch is checked out here or in another worktree, so git will not delete it.
    #[error("{name:?} is checked out")]
    CheckedOut {
        /// The branch name.
        name: String,
    },
    /// git failed for another reason.
    #[error(transparent)]
    Git(#[from] GitError),
}

/// What [`Repository::delete_branch`] does with a branch whose commits are not merged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unmerged {
    /// Keep it: the deletion ends as [`DeleteOutcome::NotMerged`] (`git branch -d`).
    Refuse,
    /// Delete it anyway, its commits reachable only through the oplog (`git branch -D`).
    Delete,
}

/// What [`Repository::delete_branch`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeleteOutcome {
    /// The branch is gone; `oid` is the commit it pointed at, for the undo toast.
    Deleted {
        /// The deleted branch's tip.
        oid: Oid,
    },
    /// The branch has commits that are not merged into its upstream or `HEAD`, and `force`
    /// was not set; nothing changed.
    NotMerged,
}

/// What [`Repository::fast_forward_branch`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FastForwardOutcome {
    /// The branch moved forward from `from` to the target.
    Moved {
        /// Where it pointed before.
        from: Oid,
    },
    /// The branch already contains the target; nothing changed.
    UpToDate,
    /// The branch has commits the target lacks; nothing changed.
    Diverged,
    /// The branch is checked out here or in another worktree, so moving it would leave that
    /// worktree's files behind; nothing changed. Pull there instead.
    CheckedOut,
}

/// The repository's default branch, as [`Repository::default_branch`] finds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DefaultBranch {
    /// Its short name (`main`).
    pub name: BString,
    /// The ref that stands for it here: the local branch (`refs/heads/main`) when there is
    /// one, else the remote-tracking branch (`refs/remotes/origin/main`).
    pub full_name: BString,
}

/// A local branch whose tip is reachable from another ref
/// ([`Repository::merged_branches`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergedBranch {
    /// The short name (`topic`).
    pub name: BString,
    /// Its tip when the list was read: the value [`Repository::delete_branches`] expects.
    pub oid: Oid,
}

/// What [`Repository::delete_branches`] did. Either every branch is gone or none is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeleteBranchesOutcome {
    /// Every branch was deleted, with its `branch.<name>.*` settings.
    Deleted,
    /// These branches no longer point at the commit the caller expected (they moved, or are
    /// gone); nothing was deleted.
    Moved {
        /// The short names, in the order given.
        names: Vec<String>,
    },
    /// These branches are checked out here or in another worktree; nothing was deleted.
    CheckedOut {
        /// The short names, in the order given.
        names: Vec<String>,
    },
}

impl Repository {
    /// Moves local branch `name` forward to `target` when its tip is an ancestor of `target`:
    /// `git update-ref -m <message> refs/heads/<name> <target> <tip>`, which also refuses if
    /// the branch moved in between. A branch checked out in any worktree (`for-each-ref
    /// %(worktreepath)`) is never moved, and neither is one that diverged.
    ///
    /// Destructive: the write queue records it as [`OpKind::FastForward`](crate::OpKind) with
    /// [`CaptureScope::with_branch`](crate::CaptureScope::with_branch) so undo moves the
    /// branch back.
    pub fn fast_forward_branch(
        &self,
        name: &str,
        target: Oid,
    ) -> Result<FastForwardOutcome, RefError> {
        let full = branch_ref(name.as_bytes().as_bstr());
        let Some(tip) = self.ref_value(full.as_bstr())? else {
            return Err(RefError::NotFound {
                name: name.to_owned(),
            });
        };
        let base = self.merge_base(tip, target)?;
        if base == Some(target) {
            return Ok(FastForwardOutcome::UpToDate);
        }
        if base != Some(tip) {
            return Ok(FastForwardOutcome::Diverged);
        }
        if self.checked_out_anywhere(full.as_bstr())? {
            return Ok(FastForwardOutcome::CheckedOut);
        }
        self.git()
            .args(["update-ref", "-m", "fast-forward", "--end-of-options"])
            .arg(full.to_os_str_lossy())
            .arg(target.to_string())
            .arg(tip.to_string())
            .run(&Interrupt::new())?
            .ensure_success()?;
        Ok(FastForwardOutcome::Moved { from: tip })
    }

    /// Points local branch `name` at `to`, wherever that is (forward, back or sideways), if it
    /// still points at `expected_old`: `git update-ref -m "reset: moving to <to>"
    /// refs/heads/<name> <to> <expected_old>`. Unlike deleting and recreating it, the branch
    /// keeps its reflog (the old tip stays reachable there) and its `branch.<name>.*` settings.
    ///
    /// Refused, with nothing changed: [`RefError::NotFound`] without such a branch,
    /// [`RefError::CheckedOut`] when it is checked out in any worktree (its files would be
    /// left behind), and [`RefError::Git`] when it moved since `expected_old` was read.
    ///
    /// Destructive: the write queue records it as [`OpKind::Reset`](crate::OpKind) with
    /// [`CaptureScope::with_branch`](crate::CaptureScope::with_branch) so undo moves it back.
    pub fn reset_branch(&self, name: &str, to: Oid, expected_old: Oid) -> Result<(), RefError> {
        let full = branch_ref(name.as_bytes().as_bstr());
        if self.ref_value(full.as_bstr())?.is_none() {
            return Err(RefError::NotFound {
                name: name.to_owned(),
            });
        }
        if self.checked_out_anywhere(full.as_bstr())? {
            return Err(RefError::CheckedOut {
                name: name.to_owned(),
            });
        }
        self.git()
            .args(["update-ref", "-m", &format!("reset: moving to {to}")])
            .arg("--end-of-options")
            .arg(full.to_os_str_lossy())
            .arg(to.to_string())
            .arg(expected_old.to_string())
            .run(&Interrupt::new())?
            .ensure_success()?;
        Ok(())
    }

    /// Whether the branch ref `full` is checked out in any worktree of the repository.
    fn checked_out_anywhere(&self, full: &BStr) -> Result<bool, GitError> {
        let worktree = self
            .git()
            .args([
                "for-each-ref",
                "--format=%(worktreepath)",
                "--end-of-options",
            ])
            .arg(full.to_os_str_lossy())
            .background_read()
            .run(&Interrupt::new())?
            .ensure_success()?;
        Ok(!worktree.stdout.trim_ascii().is_empty())
    }

    /// Creates the local branch `name` at `start`, or at `HEAD` when `start` is `None`,
    /// without switching to it and without setting an upstream.
    ///
    /// Before the first commit `HEAD` names no commit to start from, so a branch without a
    /// `start` is refused with a sentence saying so ([`GitError::Refused`]) instead of git's
    /// "not a valid object name". A name that cannot exist beside the branches there are
    /// (`fix/login` beside `fix`) is refused the same way, naming the branch in the way.
    ///
    /// Not destructive; the write queue records it as [`OpKind::BranchCreate`](crate::OpKind)
    /// so it can be undone.
    pub fn create_branch(&self, name: &str, start: Option<Oid>) -> Result<(), RefError> {
        let full = self.new_branch_ref(name)?;
        if self.ref_value(full.as_bytes().as_bstr())?.is_some() {
            return Err(RefError::Exists {
                name: name.to_owned(),
            });
        }
        if start.is_none() && self.head()?.oid().is_none() {
            return Err(RefError::Git(GitError::Refused {
                reason: NO_COMMIT_TO_BRANCH_FROM.to_owned(),
            }));
        }
        if let Some(reason) = self.name_clash("refs/heads/", name, "branch", None)? {
            return Err(RefError::Git(GitError::Refused { reason }));
        }
        let mut command = self
            .git()
            .args(["branch", "--no-track", "--end-of-options", name]);
        if let Some(start) = start {
            command = command.arg(start.to_string());
        }
        command.run(&Interrupt::new())?.ensure_success()?;
        Ok(())
    }

    /// Renames the local branch `from` to `to`. Its reflog and `branch.<name>.*` settings
    /// move with it, and `HEAD` follows when `from` is checked out.
    ///
    /// A new name that cannot exist beside the other branches (`fix/login` beside `fix`) is
    /// refused with a sentence naming the branch in the way ([`GitError::Refused`]).
    ///
    /// The unborn branch `HEAD` names (a new repository's `master` before its first commit)
    /// can be renamed too, as `git branch --move` allows: only `HEAD` changes.
    ///
    /// Not destructive; recorded as [`OpKind::BranchRename`](crate::OpKind).
    pub fn rename_branch(&self, from: &str, to: &str) -> Result<(), RefError> {
        let target = self.new_branch_ref(to)?;
        let exists = self
            .ref_value(format!("refs/heads/{from}").as_bytes().as_bstr())?
            .is_some();
        let unborn = || -> Result<bool, GitError> {
            Ok(matches!(self.head()?, Head::Unborn { name } if name == from))
        };
        if !exists && !unborn()? {
            return Err(RefError::NotFound {
                name: from.to_owned(),
            });
        }
        if self.ref_value(target.as_bytes().as_bstr())?.is_some() {
            return Err(RefError::Exists {
                name: to.to_owned(),
            });
        }
        let moving = format!("refs/heads/{from}");
        if let Some(reason) = self.name_clash("refs/heads/", to, "branch", Some(&moving))? {
            return Err(RefError::Git(GitError::Refused { reason }));
        }
        self.git()
            .args(["branch", "--move", "--end-of-options", from, to])
            .run(&Interrupt::new())?
            .ensure_success()?;
        Ok(())
    }

    /// Deletes the local branch `name`. With [`Unmerged::Refuse`], git refuses a branch whose
    /// commits are not merged ([`DeleteOutcome::NotMerged`]); with [`Unmerged::Delete`], the
    /// branch goes regardless.
    /// git also removes its `branch.<name>.*` settings.
    ///
    /// Destructive: the write queue records [`OpKind::BranchDelete`](crate::OpKind) first
    /// (with the branch's settings, see [`CaptureScope::with_branch`](crate::CaptureScope)).
    pub fn delete_branch(&self, name: &str, unmerged: Unmerged) -> Result<DeleteOutcome, RefError> {
        let full = format!("refs/heads/{name}");
        let Some(oid) = self.ref_value(full.as_bytes().as_bstr())? else {
            return Err(RefError::NotFound {
                name: name.to_owned(),
            });
        };
        let output = self
            .git()
            .args([
                "branch",
                match unmerged {
                    Unmerged::Refuse => "-d",
                    Unmerged::Delete => "-D",
                },
                "--end-of-options",
                name,
            ])
            .run(&Interrupt::new())?;
        if output.success() {
            return Ok(DeleteOutcome::Deleted { oid });
        }
        let stderr = output.stderr.as_bstr();
        if stderr.contains_str("is not fully merged") {
            return Ok(DeleteOutcome::NotMerged);
        }
        if is_checked_out_refusal(stderr) {
            return Err(RefError::CheckedOut {
                name: name.to_owned(),
            });
        }
        Err(RefError::Git(output.into_failure()))
    }

    /// The repository's default branch: the branch `refs/remotes/<remote>/HEAD` names
    /// (`origin` first, then the other remotes by name) while the remote still has it, else
    /// the first local branch among `init.defaultBranch`, `main` and `master`. `None` when
    /// none of these exists.
    ///
    /// A read (gix, no process); the refs and the configuration are read afresh.
    pub fn default_branch(&self) -> Result<Option<DefaultBranch>, GitError> {
        let repo = self
            .fresh_gix()
            .map_err(|error| GitError::gix("cannot read the repository configuration", error))?;
        let exists = |full: &BStr| -> Result<bool, GitError> {
            repo.try_find_reference(full)
                .map(|reference| reference.is_some())
                .map_err(|error| GitError::gix(format!("cannot read {full}"), error))
        };
        let mut remotes: Vec<BString> = repo
            .remote_names()
            .into_iter()
            .map(|name| BString::from(name.to_vec()))
            .collect();
        remotes.sort_by_key(|name| (name != "origin", name.clone()));
        for remote in remotes {
            let mut head = BString::from("refs/remotes/");
            head.extend_from_slice(&remote);
            let prefix = head.clone();
            head.extend_from_slice(b"/HEAD");
            let Some(reference) = repo
                .try_find_reference(head.as_bstr())
                .map_err(|error| GitError::gix(format!("cannot read {head}"), error))?
            else {
                continue;
            };
            let gix::refs::TargetRef::Symbolic(target) = reference.target() else {
                continue;
            };
            let tracking = target.as_bstr();
            let Some(name) = tracking
                .strip_prefix(prefix.as_slice())
                .and_then(|rest| rest.strip_prefix(b"/"))
            else {
                continue;
            };
            // The remote renamed its default branch and a fetch pruned the old name: git
            // leaves the recorded HEAD pointing at a branch that is gone. It says nothing
            // then, even while a local branch of the old name is left.
            if !exists(tracking)? {
                continue;
            }
            let local = branch_ref(name.as_bstr());
            let full_name = if exists(local.as_bstr())? {
                local
            } else {
                tracking.to_owned()
            };
            return Ok(Some(DefaultBranch {
                name: name.into(),
                full_name,
            }));
        }
        let configured = repo
            .config_snapshot()
            .string("init.defaultBranch")
            .map(|name| BString::from(name.to_vec()));
        let fallbacks = [BString::from("main"), BString::from("master")];
        for name in configured.iter().chain(&fallbacks) {
            let local = branch_ref(name.as_bstr());
            if exists(local.as_bstr())? {
                return Ok(Some(DefaultBranch {
                    name: name.clone(),
                    full_name: local,
                }));
            }
        }
        Ok(None)
    }

    /// The local branches whose tips are reachable from `into` (a full ref name or a commit),
    /// the branch `into` names included, sorted by name: one
    /// `git for-each-ref --merged=<into> refs/heads`. A branch at the same commit as `into`
    /// counts as merged, as `git branch --merged` lists it.
    ///
    /// A background read; `interrupt` stops it.
    pub fn merged_branches(
        &self,
        into: &BStr,
        interrupt: &Interrupt,
    ) -> Result<Vec<MergedBranch>, GitError> {
        let mut merged = OsString::from("--merged=");
        merged.push(into.to_os_str_lossy());
        let output = self
            .git()
            .args(["for-each-ref", "--format=%(objectname) %(refname)"])
            .arg(merged)
            .args(["--end-of-options", "refs/heads"])
            .background_read()
            .run(interrupt)?
            .ensure_success()?;
        Ok(output
            .stdout
            .lines()
            .filter_map(|line| {
                let (oid, full) = line.split_once_str(" ")?;
                let name = full.strip_prefix(b"refs/heads/")?;
                Some(MergedBranch {
                    name: name.into(),
                    oid: oid.to_str().ok()?.parse().ok()?,
                })
            })
            .collect())
    }

    /// Deletes several local branches at once, each only if it still points at the commit
    /// given with it: one `git update-ref --stdin` transaction (`delete <ref> <old-oid>` per
    /// branch), so either all of them go or none does. Their `branch.<name>.*` settings are
    /// removed afterwards, as `git branch -d` does. Whether a branch is merged is the
    /// caller's question ([`Repository::merged_branches`]): like `git branch -D`, this
    /// deletes regardless.
    ///
    /// Refused with nothing changed: a branch that moved or vanished since its commit was
    /// read ([`DeleteBranchesOutcome::Moved`], checked before git runs and again by the
    /// transaction itself), and a branch checked out in any worktree
    /// ([`DeleteBranchesOutcome::CheckedOut`]; `update-ref` would delete it under the
    /// worktree). An empty list deletes nothing.
    ///
    /// Destructive: the write queue records one [`OpKind::BranchDelete`](crate::OpKind) with
    /// [`CaptureScope::with_branch`](crate::CaptureScope::with_branch) per branch, so one
    /// undo restores them all with their settings.
    pub fn delete_branches(
        &self,
        branches: &[(String, Oid)],
    ) -> Result<DeleteBranchesOutcome, RefError> {
        if branches.is_empty() {
            return Ok(DeleteBranchesOutcome::Deleted);
        }
        let moved = self.moved_branches(branches)?;
        if !moved.is_empty() {
            return Ok(DeleteBranchesOutcome::Moved { names: moved });
        }
        let checked_out = self.checked_out_among(branches)?;
        if !checked_out.is_empty() {
            return Ok(DeleteBranchesOutcome::CheckedOut { names: checked_out });
        }
        let mut instructions = Vec::new();
        for (name, expected) in branches {
            instructions.extend_from_slice(b"delete ");
            instructions.extend_from_slice(&branch_ref(name.as_bytes().as_bstr()));
            instructions.push(0);
            instructions.extend_from_slice(expected.to_string().as_bytes());
            instructions.push(0);
        }
        let output = self
            .git()
            .args(["update-ref", "-m", "clean up branches", "--stdin", "-z"])
            .stdin(instructions)
            .run(&Interrupt::new())?;
        if !output.success() {
            // The transaction refused: a branch moved between the check above and its lock.
            let moved = self.moved_branches(branches)?;
            if moved.is_empty() {
                return Err(RefError::Git(output.into_failure()));
            }
            return Ok(DeleteBranchesOutcome::Moved { names: moved });
        }
        for (name, _) in branches {
            self.remove_branch_settings(name)?;
        }
        Ok(DeleteBranchesOutcome::Deleted)
    }

    /// The branches of `branches` that do not point at their expected commit now.
    fn moved_branches(&self, branches: &[(String, Oid)]) -> Result<Vec<String>, GitError> {
        let mut moved = Vec::new();
        for (name, expected) in branches {
            let full = branch_ref(name.as_bytes().as_bstr());
            if self.ref_value(full.as_bstr())? != Some(*expected) {
                moved.push(name.clone());
            }
        }
        Ok(moved)
    }

    /// The branches of `branches` checked out in any worktree: one `for-each-ref` with
    /// `%(worktreepath)` over exactly these refs.
    fn checked_out_among(&self, branches: &[(String, Oid)]) -> Result<Vec<String>, GitError> {
        let output = self
            .git()
            .args([
                "for-each-ref",
                "--format=%(refname)%00%(worktreepath)",
                "--end-of-options",
            ])
            .args(branches.iter().map(|(name, _)| {
                branch_ref(name.as_bytes().as_bstr())
                    .to_os_str_lossy()
                    .into_owned()
            }))
            .background_read()
            .run(&Interrupt::new())?
            .ensure_success()?;
        let checked_out: Vec<&[u8]> = output
            .stdout
            .lines()
            .filter_map(|line| {
                let (full, worktree) = line.split_once_str(b"\0")?;
                (!worktree.is_empty()).then_some(full)
            })
            .collect();
        Ok(branches
            .iter()
            .filter(|(name, _)| {
                // `for-each-ref` takes patterns: `refs/heads/a` also lists `refs/heads/a/b`,
                // so only exact names count.
                let full = branch_ref(name.as_bytes().as_bstr());
                checked_out.iter().any(|found| *found == full.as_slice())
            })
            .map(|(name, _)| name.clone())
            .collect())
    }

    /// Removes the `branch.<name>.*` settings of a deleted branch; having none is fine.
    fn remove_branch_settings(&self, name: &str) -> Result<(), GitError> {
        let output = self
            .git()
            .args(["config", "--local", "--remove-section"])
            .arg(format!("branch.{name}"))
            .run(&Interrupt::new())?;
        if output.success()
            || output
                .stderr
                .to_ascii_lowercase()
                .as_bstr()
                .contains_str("no such section")
        {
            return Ok(());
        }
        Err(output.into_failure())
    }

    /// Sets the upstream of the local branch `branch` to `upstream` (a remote-tracking branch
    /// such as `origin/main`), or removes it when `upstream` is `None`. git gets the full ref
    /// name, so a tag or a local branch that is also called `origin/main` is not in the way.
    ///
    /// Not destructive and not recorded in the oplog.
    pub fn set_upstream(&self, branch: &str, upstream: Option<&str>) -> Result<(), GitError> {
        let command = match upstream {
            Some(upstream) => self.git().args([
                "branch",
                &format!("--set-upstream-to=refs/remotes/{upstream}"),
                "--end-of-options",
                branch,
            ]),
            None => self
                .git()
                .args(["branch", "--unset-upstream", "--end-of-options", branch]),
        };
        command.run(&Interrupt::new())?.ensure_success()?;
        Ok(())
    }

    /// The full ref name `refs/heads/<name>` for a branch about to be created, or
    /// [`RefError::InvalidName`].
    fn new_branch_ref(&self, name: &str) -> Result<String, RefError> {
        // git refuses these itself, but with `--end-of-options` a leading dash would be taken
        // as a name; and `HEAD` would make `refs/heads/HEAD`, which git rejects later.
        if name.starts_with('-') || name == "HEAD" {
            return Err(RefError::InvalidName {
                name: name.to_owned(),
            });
        }
        let full = format!("refs/heads/{name}");
        if !self.is_valid_ref_name(&full)? {
            return Err(RefError::InvalidName {
                name: name.to_owned(),
            });
        }
        Ok(full)
    }

    /// Why nothing can be created at `<namespace><name>` (`refs/heads/` or `refs/tags/`)
    /// although the name itself is free, as a sentence for the user; `None` when nothing is
    /// in the way.
    ///
    /// git keeps refs as files in folders, so `fix` and `fix/login` cannot both exist: one
    /// would be a file and a folder at once. git says so as "cannot lock ref"; the sentence
    /// names the existing `noun` ("branch", "tag") that is in the way instead.
    ///
    /// `moving` is the full name of a ref that is about to be renamed away, which never
    /// counts (git lets `fix` become `fix/login`).
    pub(crate) fn name_clash(
        &self,
        namespace: &str,
        name: &str,
        noun: &str,
        moving: Option<&str>,
    ) -> Result<Option<String>, GitError> {
        let repo = self.gix();
        // A folder of the new name that is a ref already: `fix` for `fix/login`.
        for (slash, _) in name.match_indices('/') {
            let folder = &name[..slash];
            let full = format!("{namespace}{folder}");
            if moving == Some(full.as_str()) {
                continue;
            }
            let taken = repo
                .try_find_reference(full.as_str())
                .map_err(|error| GitError::gix(format!("cannot read {full}"), error))?
                .is_some_and(|found| found.name().as_bstr() == full.as_str());
            if taken {
                return Ok(Some(format!(
                    "A {noun} named “{folder}” already exists, so no {noun} name can start \
                     with “{folder}/”. Pick another name, or rename “{folder}” first."
                )));
            }
        }
        // A ref that uses the new name as its folder: `topic/a` for `topic`.
        let inside = format!("{namespace}{name}/");
        let platform = repo
            .references()
            .map_err(|error| GitError::gix("cannot list refs", error))?;
        let within = platform
            .prefixed(inside.as_str())
            .map_err(|error| GitError::gix(format!("cannot list refs under {inside}"), error))?
            // A ref that cannot be read still takes the folder; its name is all that is needed
            // and an unreadable entry gives none, so it is left to git to report.
            .filter_map(Result::ok)
            .map(|found| found.name().as_bstr().to_owned())
            .find(|found| moving.is_none_or(|moving| found != moving));
        Ok(within.map(|found| {
            let existing = found
                .strip_prefix(namespace.as_bytes())
                .map_or_else(|| found.to_string(), |short| short.as_bstr().to_string());
            format!(
                "The {noun} “{existing}” already uses “{name}” as a folder, so no {noun} can \
                 be named just “{name}”. Pick another name."
            )
        }))
    }

    /// Whether git accepts `full_name` as a ref name (`git check-ref-format`).
    pub(crate) fn is_valid_ref_name(&self, full_name: &str) -> Result<bool, GitError> {
        let output = self
            .git()
            .args(["check-ref-format", full_name])
            .run(&Interrupt::new())?;
        Ok(output.success())
    }

    /// The object a ref points at directly (not peeled: an annotated tag's ref yields the tag
    /// object), or `None` when the ref does not exist or is symbolic.
    pub(crate) fn ref_value(&self, full_name: &BStr) -> Result<Option<Oid>, GitError> {
        let repo = self.gix();
        let reference = repo
            .try_find_reference(full_name)
            .map_err(|error| GitError::gix(format!("cannot read {full_name}"), error))?;
        Ok(reference
            .and_then(|reference| reference.target().try_id().map(|id| id.to_owned().into())))
    }
}

/// The full name of the local branch `name`.
pub(crate) fn branch_ref(name: &BStr) -> BString {
    let mut full = BString::from("refs/heads/");
    full.extend_from_slice(name);
    full
}

/// Whether `git branch -d` refused because the branch is checked out in some worktree. git
/// 2.43 and later say "cannot delete branch 'x' used by worktree at '<path>'"; 2.41 and 2.42
/// said "Cannot delete branch 'x' checked out at '<path>'".
fn is_checked_out_refusal(stderr: &BStr) -> bool {
    let lowercase = stderr.to_ascii_lowercase();
    let lowercase = lowercase.as_bstr();
    lowercase.contains_str("cannot delete branch")
        && (lowercase.contains_str("used by worktree") || lowercase.contains_str("checked out at"))
}

#[cfg(test)]
mod tests {
    use bstr::ByteSlice as _;

    use super::is_checked_out_refusal;

    #[test]
    fn checked_out_refusals_are_recognised_in_every_supported_wording() {
        let current = b"error: cannot delete branch 'topic' used by worktree at '/tmp/wt'\n";
        let before_2_43 = b"error: Cannot delete branch 'topic' checked out at '/tmp/wt'\n";
        assert!(is_checked_out_refusal(current.as_bstr()));
        assert!(is_checked_out_refusal(before_2_43.as_bstr()));
        let not_merged = b"error: the branch 'topic' is not fully merged\n";
        assert!(!is_checked_out_refusal(not_merged.as_bstr()));
    }
}
