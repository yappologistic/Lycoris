//! Switching `HEAD`: to a branch, a remote branch, a tag or a commit.
//!
//! `git switch` does the work and refuses, before changing anything, when local changes
//! would be overwritten; that refusal is [`CheckoutOutcome::WouldOverwrite`] with exactly
//! the files git names.
//!
//! git takes an ignored file for one that can be made again: by itself it writes the target's
//! file over it, and deletes a whole ignored folder that stands where the target has a file,
//! with no copy left. A local settings file is often ignored on one branch and tracked on
//! another, so the switch runs with [`KEEP_IGNORED`] and such files refuse it as untracked
//! ones do. Stashing first takes the files in the way along, in an entry of their own.

use bstr::{BString, ByteSlice as _};

use crate::{GitError, Interrupt, Oid, Repository};

/// How git begins its refusal to switch while a merge, rebase, cherry-pick or revert is in
/// progress ("cannot switch branch while merging", "... while rebasing", and so on).
const MID_OPERATION: &str = "fatal: cannot switch branch ";

/// What [`Repository::checkout`] says then, in place of git's advice to run `git merge --quit`
/// (which would leave the conflict markers behind without the merge).
const FINISH_FIRST: &str = "A merge, rebase, cherry-pick or revert is in progress. Finish or abort it, then switch branches.";

/// Makes `git switch` and a fast-forwarding `git merge` refuse to write over ignored files
/// (module docs).
pub(crate) const KEEP_IGNORED: &str = "--no-overwrite-ignore";

/// Where [`Repository::checkout`] moves `HEAD`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckoutTarget {
    /// A local branch, by short name.
    Branch(BString),
    /// A remote-tracking branch: creates the local branch `branch` tracking
    /// `<remote>/<branch>` and switches to it.
    RemoteBranch {
        /// The remote's name (`origin`).
        remote: BString,
        /// The branch name on the remote, which the local branch takes (`feature/x`).
        branch: BString,
    },
    /// A tag, detaching `HEAD` at its commit.
    Tag(BString),
    /// A commit, detaching `HEAD`.
    Detached(Oid),
}

/// What happens to uncommitted changes when switching.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CarryChanges {
    /// Bring them along, as git does; refused with [`CheckoutOutcome::WouldOverwrite`] when
    /// the target changes the same files.
    Carry,
    /// Stash them on the current branch first (untracked files included), as
    /// `lycoris: auto-stash on <branch>`, then switch. Ignored files stay where they are,
    /// unless the target has files of their names: those are stashed too, as `lycoris:
    /// ignored files on <branch>`. An ignored folder in the way is an error, and nothing changes.
    Stash,
}

/// What [`Repository::checkout`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckoutOutcome {
    /// `HEAD` is at the target.
    Switched,
    /// Nothing changed: these files have local changes (or are untracked or ignored) and the
    /// target would overwrite or remove them.
    WouldOverwrite {
        /// The files, as git lists them.
        paths: Vec<BString>,
    },
}

impl Repository {
    /// Switches `HEAD` to `target`, carrying or stashing local changes as `changes` says.
    ///
    /// Not destructive (git refuses to overwrite anything); the write queue records
    /// [`OpKind::Checkout`](crate::OpKind::Checkout) with
    /// [`CaptureScope::checkout`](crate::CaptureScope::checkout) so it can be undone.
    ///
    /// While a merge, rebase, cherry-pick or revert is in progress git does not switch: the
    /// error is a [`GitError::Refused`] that says to finish or abort it first.
    #[tracing::instrument(skip_all)]
    pub fn checkout(
        &self,
        target: &CheckoutTarget,
        changes: CarryChanges,
    ) -> Result<CheckoutOutcome, GitError> {
        if changes == CarryChanges::Carry {
            return self.switch(target);
        }
        let label = match self.head()?.branch_name() {
            Some(branch) => branch.to_str_lossy().into_owned(),
            None => "detached HEAD".to_owned(),
        };
        let stashed = self.stash_push(Some(&format!("lycoris: auto-stash on {label}")), true)?;
        let mut outcome = self.switch(target);
        let mut ignored = None;
        if let Ok(CheckoutOutcome::WouldOverwrite { paths }) = &outcome {
            match self.stash_ignored(&format!("lycoris: ignored files on {label}"), paths) {
                Ok(None) => {}
                Ok(stash) => {
                    ignored = stash;
                    outcome = self.switch(target);
                }
                Err(error) => outcome = Err(error),
            }
        }
        if !matches!(outcome, Ok(CheckoutOutcome::Switched)) {
            // The switch was refused or failed before changing anything: put the changes
            // back, the last stashed first, so the checkout as a whole changes nothing.
            for _ in [ignored, stashed].into_iter().flatten() {
                self.git()
                    .args(["stash", "pop", "--quiet", "--index", "stash@{0}"])
                    .run(&Interrupt::new())?
                    .ensure_success()?;
            }
        }
        outcome
    }

    fn switch(&self, target: &CheckoutTarget) -> Result<CheckoutOutcome, GitError> {
        let command = match target {
            CheckoutTarget::Branch(name) => self
                .git()
                .args(["switch", KEEP_IGNORED, "--no-guess", "--end-of-options"])
                .arg(name.to_os_str_lossy()),
            CheckoutTarget::RemoteBranch { remote, branch } => {
                let mut tracking = BString::from("refs/remotes/");
                tracking.extend_from_slice(remote);
                tracking.push(b'/');
                tracking.extend_from_slice(branch);
                self.git()
                    .args(["switch", KEEP_IGNORED, "--track=direct", "--create"])
                    .arg(branch.to_os_str_lossy())
                    .arg("--end-of-options")
                    .arg(tracking.to_os_str_lossy())
            }
            CheckoutTarget::Tag(name) => {
                let mut full = BString::from("refs/tags/");
                full.extend_from_slice(name);
                full.extend_from_slice(b"^{commit}");
                self.git()
                    .args(["switch", KEEP_IGNORED, "--detach", "--end-of-options"])
                    .arg(full.to_os_str_lossy())
            }
            CheckoutTarget::Detached(oid) => self
                .git()
                .args(["switch", KEEP_IGNORED, "--detach", "--end-of-options"])
                .arg(oid.to_string()),
        };
        let output = command.run(&Interrupt::new())?;
        if output.success() {
            return Ok(CheckoutOutcome::Switched);
        }
        if let Some(paths) = self.paths_in_the_way(&output.stderr, &Interrupt::new())? {
            return Ok(CheckoutOutcome::WouldOverwrite { paths });
        }
        if output.stderr.contains_str(MID_OPERATION) {
            return Err(GitError::Refused {
                reason: FINISH_FIRST.to_owned(),
            });
        }
        // The local branch a remote branch would get cannot exist beside the branches there
        // are (`fix` beside `fix/login`): say which one is in the way, not "cannot lock ref".
        if let CheckoutTarget::RemoteBranch { branch, .. } = target
            && let Ok(name) = branch.to_str()
            && let Some(reason) = self.name_clash("refs/heads/", name, "branch", None)?
        {
            return Err(GitError::Refused { reason });
        }
        Err(output.into_failure())
    }
}
