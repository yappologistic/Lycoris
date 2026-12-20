//! What a history-integrating operation ends in, and the controls for one that stopped:
//! continue, skip and abort.
//!
//! Merge, rebase, history edits, cherry-pick and revert share one shape: git applies a sequence
//! of steps and stops when a step needs the user (a conflict, an `edit` stop, a commit that a
//! hook or signing refused). The repository then stays in the middle of the operation, as
//! [`Repository::operation`] reports, until it is continued, skipped or aborted, from Lycoris or
//! from a terminal. Every entry point reports the state git left as an [`IntegrationOutcome`].
//!
//! [`Repository::settle`] derives that outcome from git's exit status, its messages and the
//! repository afterwards, so the first run of an operation and every continue or skip are
//! classified the same way. Its rules, in order:
//!
//! 1. git succeeded: a still-open operation is an `edit` stop ([`IntegrationOutcome::Stopped`]
//!    with no conflicts); otherwise HEAD moved ([`IntegrationOutcome::Done`]) or did not.
//! 2. git refused because local changes are in the way: [`IntegrationOutcome::WouldOverwrite`]
//!    with the exact paths, from git's own list or, for the refusals that name no files, from
//!    the status (`Repository::paths_in_the_way`).
//! 3. The operation is open with conflicted paths: [`IntegrationOutcome::Stopped`].
//! 4. A cherry-pick or revert step turned out empty (its changes are already in HEAD): the step
//!    is skipped and the sequence goes on, which is what rebase does with such commits.
//! 5. The operation is open without conflicts: creating a commit failed
//!    ([`IntegrationOutcome::CommitFailed`]).
//! 6. Nothing is open and git said "nothing to commit": [`IntegrationOutcome::Empty`].
//! 7. Anything else is a real failure ([`GitError::Failed`]).
//!
//! git's messages are matched in English: the runner sets `LC_MESSAGES=C` for every command.
//! No step ever opens an editor: the runner's environment sets `GIT_EDITOR=true` and
//! `GIT_SEQUENCE_EDITOR=true`, which override `core.editor` and `sequence.editor`, so git keeps
//! the message it prepared.

use bstr::{BString, ByteSlice as _};

use crate::{GitError, Interrupt, Oid, Operation, Output, Repository};

/// How an operation that integrates history (merge, rebase, history edit, cherry-pick, revert),
/// or a continue or skip of one, ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IntegrationOutcome {
    /// Nothing to do: HEAD already contains everything (a merge or rebase that is up to date, a
    /// history edit that changes nothing, a continue or skip with nothing in progress).
    UpToDate,
    /// The operation finished; HEAD is now `head`.
    Done {
        /// The new HEAD commit.
        head: Oid,
    },
    /// git stopped and waits for the user; the repository is in the middle of `operation`.
    ///
    /// With `conflicts`, they are resolved with [`Repository::resolve`] and the operation goes
    /// on with [`Repository::continue_operation`]. Without, the stop was planned (an `edit` in
    /// a history edit): the user amends what they want, then continues.
    Stopped {
        /// The operation in progress, as [`Repository::operation`] reads it now.
        operation: Operation,
        /// Paths with unmerged index entries, in status order; empty for a planned stop.
        conflicts: Vec<BString>,
    },
    /// Local changes are in the way; these exact paths would be overwritten (or, for a rebase,
    /// must be committed or stashed first). Usually nothing changed: git refused before
    /// starting. When the paths are untracked files a later step of a sequence would overwrite,
    /// the sequence stays open at that step (the snapshot's operation shows it), and continuing
    /// after moving the files retries it.
    WouldOverwrite {
        /// Paths relative to the working directory.
        paths: Vec<BString>,
    },
    /// Creating a commit failed although nothing conflicts: a `pre-merge-commit` or
    /// `commit-msg` hook rejected it, signing failed, or the amend that rewords a commit in a
    /// history edit failed. The operation stays open with its changes staged; once the cause is
    /// fixed, [`Repository::continue_operation`] retries the commit.
    CommitFailed {
        /// The operation in progress.
        operation: Operation,
        /// git's stderr, hook and signing output included.
        output: String,
    },
    /// No commit was created because HEAD already has the changes: every commit of a
    /// cherry-pick was already applied, or a revert is already reverted. Nothing is in
    /// progress afterwards.
    Empty,
}

/// What a finished run with HEAD where it started means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IfUnchanged {
    /// Starting an operation that turned out to have nothing to do.
    UpToDate,
    /// Continuing or skipping: the operation finished, its last step added nothing.
    Done,
}

/// git's notice that a cherry-pick or revert step has nothing to commit while the sequence is
/// still open (the step's changes are already in HEAD).
const STEP_NOW_EMPTY: &[u8] = b"The previous cherry-pick is now empty";

/// git's notice that a single revert or cherry-pick had nothing to commit; nothing stays open.
const NOTHING_TO_COMMIT: &[u8] = b"nothing to commit";

/// The command family of an open operation, which names its `--continue`, `--skip` and
/// `--abort` subcommand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sequencer {
    Merge,
    Rebase,
    CherryPick,
    Revert,
    ApplyMailbox,
    Bisect,
}

impl Sequencer {
    fn of(operation: &Operation) -> Option<Sequencer> {
        Some(match operation {
            Operation::None => return None,
            Operation::Merge { .. } => Sequencer::Merge,
            Operation::Rebase { .. } => Sequencer::Rebase,
            Operation::CherryPick { .. } => Sequencer::CherryPick,
            Operation::Revert { .. } => Sequencer::Revert,
            Operation::ApplyMailbox => Sequencer::ApplyMailbox,
            Operation::Bisect => Sequencer::Bisect,
        })
    }

    /// The git subcommand that takes `--continue`, `--skip` and `--abort`.
    fn subcommand(self) -> &'static str {
        match self {
            Sequencer::Merge => "merge",
            Sequencer::Rebase => "rebase",
            Sequencer::CherryPick => "cherry-pick",
            Sequencer::Revert => "revert",
            Sequencer::ApplyMailbox => "am",
            Sequencer::Bisect => "bisect",
        }
    }
}

impl Repository {
    /// Goes on with the operation in progress after its conflicts are resolved, after an `edit`
    /// stop, or after fixing what made a commit fail.
    ///
    /// Runs `git <merge|rebase|cherry-pick|revert|am> --continue`. git keeps the message it
    /// prepared (the merge message, the picked commit's message): no editor opens. With
    /// conflicts still unresolved, git refuses and the result is
    /// [`IntegrationOutcome::Stopped`] again. With nothing in progress (it finished in a
    /// terminal meanwhile) the result is [`IntegrationOutcome::UpToDate`]. A bisect cannot be
    /// continued: [`GitError::NotFound`].
    ///
    /// Not destructive by itself: the operation's oplog entry was recorded when it started.
    pub fn continue_operation(&self) -> Result<IntegrationOutcome, GitError> {
        self.control("--continue", |sequencer| sequencer != Sequencer::Bisect)
    }

    /// Drops the commit the operation stopped at and goes on with the next one.
    ///
    /// Runs `git <rebase|cherry-pick|revert|am> --skip`; the outcome is classified as for
    /// [`continue_operation`](Self::continue_operation). A merge or bisect has no steps to
    /// skip: [`GitError::NotFound`]. With nothing in progress the result is
    /// [`IntegrationOutcome::UpToDate`].
    ///
    /// Not destructive by itself: the operation's oplog entry was recorded when it started.
    pub fn skip_step(&self) -> Result<IntegrationOutcome, GitError> {
        self.control("--skip", |sequencer| {
            !matches!(sequencer, Sequencer::Merge | Sequencer::Bisect)
        })
    }

    /// Abandons the operation in progress and returns the branch, index and working tree to
    /// where they were before it started (`git <op> --abort`; `git bisect reset` for a bisect).
    /// Resolutions made so far are lost. With nothing in progress this does nothing.
    ///
    /// A stopped [amend of an older commit](Self::amend_older) started with a `fixup!` commit
    /// of the staged changes; aborting it also takes that commit back (`reset --soft`), so the
    /// branch is where it was and the change is staged again.
    pub fn abort_operation(&self) -> Result<(), GitError> {
        let Some(sequencer) = Sequencer::of(&self.operation()?) else {
            return Ok(());
        };
        let action = if sequencer == Sequencer::Bisect {
            "reset"
        } else {
            "--abort"
        };
        let amended_on = if sequencer == Sequencer::Rebase {
            self.amend_older_base()
        } else {
            None
        };
        self.git()
            .args([sequencer.subcommand(), action])
            .run(&Interrupt::new())?
            .ensure_success()?;
        if let Some(base) = amended_on
            && self.operation()? == Operation::None
        {
            self.reset_with("--soft", base)?;
        }
        Ok(())
    }

    /// Runs `git <op> <action>` for the operation in progress, if `allowed` accepts its kind.
    fn control(
        &self,
        action: &str,
        allowed: impl Fn(Sequencer) -> bool,
    ) -> Result<IntegrationOutcome, GitError> {
        let operation = self.operation()?;
        let Some(sequencer) = Sequencer::of(&operation) else {
            return Ok(IntegrationOutcome::UpToDate);
        };
        if !allowed(sequencer) {
            return Err(GitError::NotFound {
                what: format!("an operation that accepts {action} ({operation:?} is in progress)"),
            });
        }
        let head_before = self.head()?.oid();
        let output = self
            .git()
            .args([sequencer.subcommand(), action])
            .run(&Interrupt::new())?;
        self.settle(head_before, output, IfUnchanged::Done)
    }

    /// Classifies the state git left after `output` (the run of a merge, rebase, history edit,
    /// cherry-pick or revert, or a continue or skip of one), following the rules in the module
    /// docs. `head_before` is HEAD before the run.
    ///
    /// Steps that turned out empty are skipped here, so this may run `git <op> --skip` itself.
    pub(crate) fn settle(
        &self,
        head_before: Option<Oid>,
        output: Output,
        if_unchanged: IfUnchanged,
    ) -> Result<IntegrationOutcome, GitError> {
        let mut output = output;
        let mut skipped_empty = false;
        loop {
            let operation = self.operation()?;
            if output.success() {
                if operation != Operation::None {
                    let conflicts = self.conflicted_paths()?;
                    return Ok(IntegrationOutcome::Stopped {
                        operation,
                        conflicts,
                    });
                }
                return self.finished(head_before, skipped_empty, if_unchanged);
            }
            if let Some(paths) = self.paths_in_the_way(&output.stderr, &Interrupt::new())? {
                return Ok(IntegrationOutcome::WouldOverwrite { paths });
            }
            let Some(sequencer) = Sequencer::of(&operation) else {
                if mentions(&output, NOTHING_TO_COMMIT) {
                    return Ok(IntegrationOutcome::Empty);
                }
                return Err(output.into_failure());
            };
            let conflicts = self.conflicted_paths()?;
            if !conflicts.is_empty() {
                return Ok(IntegrationOutcome::Stopped {
                    operation,
                    conflicts,
                });
            }
            let picks = matches!(sequencer, Sequencer::CherryPick | Sequencer::Revert);
            if picks && mentions(&output, STEP_NOW_EMPTY) {
                skipped_empty = true;
                output = self
                    .git()
                    .args([sequencer.subcommand(), "--skip"])
                    .run(&Interrupt::new())?;
                continue;
            }
            return Ok(IntegrationOutcome::CommitFailed {
                operation,
                output: String::from_utf8_lossy(&output.stderr).into_owned(),
            });
        }
    }

    /// The outcome of a run that finished with nothing in progress.
    fn finished(
        &self,
        head_before: Option<Oid>,
        skipped_empty: bool,
        if_unchanged: IfUnchanged,
    ) -> Result<IntegrationOutcome, GitError> {
        let head = self.head()?.oid();
        Ok(match head {
            Some(head) if Some(head) != head_before => IntegrationOutcome::Done { head },
            _ if skipped_empty => IntegrationOutcome::Empty,
            Some(head) if if_unchanged == IfUnchanged::Done => IntegrationOutcome::Done { head },
            _ => IntegrationOutcome::UpToDate,
        })
    }

    /// Paths with unmerged index entries, in status order.
    pub(crate) fn conflicted_paths(&self) -> Result<Vec<BString>, GitError> {
        Ok(self
            .status(&Interrupt::new())?
            .entries
            .into_iter()
            .filter(|entry| entry.conflict.is_some())
            .map(|entry| entry.path)
            .collect())
    }

    /// HEAD's commit, or [`GitError::NotFound`] on an unborn branch.
    pub(crate) fn head_commit(&self) -> Result<Oid, GitError> {
        self.head()?.oid().ok_or_else(|| GitError::NotFound {
            what: "a commit at HEAD".to_owned(),
        })
    }

    /// Whether `ancestor` is reachable from `descendant` (a commit is its own ancestor).
    pub(crate) fn is_ancestor(&self, ancestor: Oid, descendant: Oid) -> Result<bool, GitError> {
        let output = self
            .git()
            .args(["merge-base", "--is-ancestor", "--end-of-options"])
            .arg(ancestor.to_string())
            .arg(descendant.to_string())
            .background_read()
            .run(&Interrupt::new())?;
        match output.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(output.into_failure()),
        }
    }

    /// `git rev-list --count <options> --end-of-options <revisions>`: `revisions` are oids and
    /// `^`-negated oids, `options` the pseudo-revisions that must precede them (`--remotes`).
    pub(crate) fn count_commits(
        &self,
        options: &[&str],
        revisions: &[String],
    ) -> Result<usize, GitError> {
        let output = self
            .git()
            .args(["rev-list", "--count"])
            .args(options)
            .arg("--end-of-options")
            .args(revisions)
            .background_read()
            .run(&Interrupt::new())?
            .ensure_success()?;
        let text = output.stdout.trim().to_str().ok();
        text.and_then(|text| text.parse().ok())
            .ok_or_else(|| GitError::Parse {
                command: output.command.clone(),
                detail: format!("expected a count, got {:?}", output.stdout.as_bstr()),
            })
    }
}

/// Whether git printed `needle` on stdout or stderr (git is not consistent about which).
fn mentions(output: &Output, needle: &[u8]) -> bool {
    output.stdout.contains_str(needle) || output.stderr.contains_str(needle)
}

/// Parses lines of full object ids, each optionally followed by more ids separated by spaces
/// (`git rev-list --parents`): one `Vec` per line, the line's own id first.
pub(crate) fn parse_oid_lines(output: &Output) -> Result<Vec<Vec<Oid>>, GitError> {
    output
        .stdout
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| {
            line.split_str(" ")
                .map(|word| {
                    word.to_str()
                        .ok()
                        .and_then(|word| word.parse().ok())
                        .ok_or_else(|| GitError::Parse {
                            command: output.command.clone(),
                            detail: format!("expected object ids, got {:?}", line.as_bstr()),
                        })
                })
                .collect()
        })
        .collect()
}
