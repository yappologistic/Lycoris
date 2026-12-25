//! `Repository::edit_history`: carries out a [`TodoList`] with `git rebase -i`, driven without
//! an editor.
//!
//! The todo file git would open is written by Lycoris in the caller's scratch directory, and
//! `GIT_SEQUENCE_EDITOR="cp '<todo>'"` copies it over git's own (git runs the editor command
//! through the shell with the todo path appended). Every line names a full commit id. A
//! reworded commit is picked and then amended by an `exec` line:
//!
//! ```text
//! exec git cat-file blob <message-blob> | git commit --amend --cleanup=whitespace -F -
//! ```
//!
//! The message is stored as a blob object first rather than in a file, so it survives the
//! rebase stopping before the `exec` runs (a conflict, an `edit`) and needs no quoting. For a
//! squash group the `exec` comes after the group's last commit, so the reworded message
//! becomes the combined commit's. `--reschedule-failed-exec` makes git retry a failed amend (a
//! `commit-msg` hook said no) when the rebase is continued.
//!
//! The todo file lives only while `git rebase -i` starts: git copies it into its own state
//! directory, and the file is removed as soon as the command returns, whether the rebase
//! finished or stopped.

use std::ffi::OsString;
use std::fs::OpenOptions;
use std::io::Write as _;
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use bstr::ByteSlice as _;

use super::{PlanError, TodoList, Verb};
use crate::sequencer::IfUnchanged;
use crate::{GitError, IntegrationOutcome, Interrupt, Oid, Repository};

/// Distinguishes the todo files of history edits started by this process.
static TODO_COUNTER: AtomicU64 = AtomicU64::new(0);

impl Repository {
    /// Rewrites `base..HEAD` as `plan` says (pick, reword, edit, squash, fixup, drop, in the
    /// plan's order), with `git rebase -i --autostash`.
    ///
    /// The todo file is written to `scratch` (a directory that must exist; the caller passes
    /// its runtime directory, or the git dir) and removed when git returns.
    ///
    /// Refuses, before changing anything: a plan that fails [`TodoList::validate`]
    /// ([`PlanError::Invalid`]); a plan whose commits are no longer exactly `base..HEAD`
    /// ([`PlanError::Stale`]); a range with merges ([`PlanError::ContainsMerges`]) or with the
    /// commit a shallow clone's history is cut at ([`GitError::NotFound`]); a `scratch` path
    /// containing `'` ([`PlanError::UnsafeScratch`]).
    ///
    /// Then [`IntegrationOutcome::Done`] with the new HEAD, `UpToDate` when the plan changes
    /// nothing, `Stopped` at a conflict or at an [`Verb::Edit`] commit (no conflicts), or
    /// `CommitFailed` when amending a reworded commit failed. Local changes are stashed first
    /// and restored afterwards; if restoring them conflicts, git keeps them in the stash list.
    ///
    /// Destructive: the write queue records an oplog entry (`OpKind::HistoryEdit`) before it
    /// runs.
    pub fn edit_history(
        &self,
        plan: &TodoList,
        scratch: &Path,
    ) -> Result<IntegrationOutcome, PlanError> {
        plan.validate()?;
        if scratch.as_os_str().as_bytes().contains(&b'\'') {
            return Err(PlanError::UnsafeScratch {
                path: scratch.to_owned(),
            });
        }
        let head = self.head_commit()?;
        if head != plan.head {
            return Err(PlanError::Stale);
        }
        let mut planned: Vec<Oid> = plan.items.iter().map(|item| item.commit).collect();
        let mut actual: Vec<Oid> = self
            .edit_range(plan.base, head)?
            .into_iter()
            .map(|commit| commit.oid)
            .collect();
        planned.sort_unstable();
        actual.sort_unstable();
        if planned != actual {
            return Err(PlanError::Stale);
        }

        let todo = TodoFile::create(scratch, &self.todo_text(plan)?)?;
        let mut editor = b"cp '".to_vec();
        editor.extend_from_slice(todo.path.as_os_str().as_bytes());
        editor.push(b'\'');
        let env = self
            .env()
            .clone()
            .with_var("GIT_SEQUENCE_EDITOR", OsString::from_vec(editor));
        let mut command = self.git().env(&env).args([
            "rebase",
            "--interactive",
            "--autostash",
            "--no-update-refs",
            "--no-autosquash",
            "--reschedule-failed-exec",
        ]);
        command = match plan.base {
            Some(base) => command.arg("--end-of-options").arg(base.to_string()),
            None => command.arg("--root"),
        };
        let output = command.run(&Interrupt::new());
        drop(todo);
        Ok(self.settle(Some(head), output?, IfUnchanged::UpToDate)?)
    }

    /// git's todo text for `plan`, storing each new message as a blob.
    fn todo_text(&self, plan: &TodoList) -> Result<String, GitError> {
        let mut text = String::new();
        // The amend that sets a reworded commit's message, written once its group is complete.
        let mut pending: Option<Oid> = None;
        for item in &plan.items {
            let starts_group = !item.verb.melds() && item.verb != Verb::Drop;
            if starts_group && let Some(blob) = pending.take() {
                text.push_str(&amend_line(blob));
            }
            let verb = match &item.verb {
                Verb::Pick => "pick",
                Verb::Reword(message) => {
                    pending = Some(self.write_message(message)?);
                    "pick"
                }
                Verb::Edit => "edit",
                Verb::Squash => "squash",
                Verb::Fixup => "fixup",
                Verb::Drop => "drop",
            };
            text.push_str(verb);
            text.push(' ');
            text.push_str(&item.commit.to_string());
            text.push('\n');
        }
        if let Some(blob) = pending {
            text.push_str(&amend_line(blob));
        }
        Ok(text)
    }

    /// Stores `message` as a blob object and returns its id.
    fn write_message(&self, message: &str) -> Result<Oid, GitError> {
        let output = self
            .git()
            .args(["hash-object", "-w", "--stdin"])
            .stdin(message.as_bytes())
            .run(&Interrupt::new())?
            .ensure_success()?;
        output
            .stdout
            .trim()
            .to_str()
            .ok()
            .and_then(|hex| hex.parse().ok())
            .ok_or_else(|| GitError::Parse {
                command: output.command.clone(),
                detail: format!("expected an object id, got {:?}", output.stdout.as_bstr()),
            })
    }
}

/// The `exec` line that gives HEAD the message stored in `blob`.
fn amend_line(blob: Oid) -> String {
    format!("exec git cat-file blob {blob} | git commit --amend --cleanup=whitespace -F -\n")
}

/// A todo file in the scratch directory, removed on drop.
#[derive(Debug)]
struct TodoFile {
    path: PathBuf,
}

impl TodoFile {
    /// Creates a new file holding `text`; never reuses an existing one.
    fn create(dir: &Path, text: &str) -> Result<TodoFile, PlanError> {
        let sequence = TODO_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("lycoris-todo-{}-{sequence}", std::process::id()));
        let scratch_error = |source| PlanError::Scratch {
            path: path.clone(),
            source,
        };
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(scratch_error)?;
        let todo = TodoFile { path: path.clone() };
        file.write_all(text.as_bytes()).map_err(scratch_error)?;
        Ok(todo)
    }
}

impl Drop for TodoFile {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_file(&self.path) {
            tracing::warn!(path = %self.path.display(), %error, "cannot remove a todo file");
        }
    }
}
