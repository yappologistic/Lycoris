//! Putting the stash list back to a recorded state, and branch settings back to recorded
//! entries.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt as _;

use bstr::{BStr, BString};

use super::StashEntry;
use crate::{GitError, Interrupt, Repository};

impl Repository {
    /// Makes the stash list equal `target` (newest first).
    ///
    /// The oldest entries both lists share stay untouched; newer entries of the current list
    /// are dropped from the top and the remaining entries of `target` stored back from oldest
    /// to newest with `git stash store`, which keeps each commit and reflog message (the
    /// reflog timestamp becomes the time of the store).
    pub(crate) fn restore_stash_list(&self, target: &[StashEntry]) -> Result<(), GitError> {
        let current = self.stash_entries()?;
        let shared = current
            .iter()
            .rev()
            .zip(target.iter().rev())
            .take_while(|(a, b)| a == b)
            .count();
        for _ in shared..current.len() {
            self.git()
                .args(["stash", "drop", "--quiet", "stash@{0}"])
                .run(&Interrupt::new())?
                .ensure_success()?;
        }
        let missing = target.len().saturating_sub(shared);
        for entry in target.iter().take(missing).rev() {
            self.git()
                .args(["stash", "store", "--quiet", "-m"])
                .arg(OsStr::from_bytes(&entry.message))
                .arg(entry.oid.to_string())
                .run(&Interrupt::new())?
                .ensure_success()?;
        }
        Ok(())
    }

    /// Replaces the `branch.<name>.*` section of the repository's config with `entries`
    /// (`(variable, value)` pairs), removing it when `entries` is empty.
    pub(crate) fn restore_branch_config(
        &self,
        branch: &BStr,
        entries: &[(BString, BString)],
    ) -> Result<(), GitError> {
        let mut section = BString::from("branch.");
        section.extend_from_slice(branch);
        if !self.branch_config(branch)?.is_empty() {
            self.git()
                .args(["config", "--local", "--remove-section", "--end-of-options"])
                .arg(OsStr::from_bytes(&section))
                .run(&Interrupt::new())?
                .ensure_success()?;
        }
        for (variable, value) in entries {
            let mut key = section.clone();
            key.push(b'.');
            key.extend_from_slice(variable);
            self.git()
                .args(["config", "--local", "--add", "--end-of-options"])
                .arg(OsStr::from_bytes(&key))
                .arg(OsStr::from_bytes(value))
                .run(&Interrupt::new())?
                .ensure_success()?;
        }
        Ok(())
    }
}
