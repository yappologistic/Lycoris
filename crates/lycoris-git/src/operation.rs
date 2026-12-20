//! In-progress operations (merge, rebase, cherry-pick, revert, bisect, am) read from the git
//! directory, so the banner survives restarts and operations started outside Lycoris.

use std::path::Path;

use bstr::{BString, ByteSlice as _};

use crate::{GitError, Oid, Repository};

/// The operation the repository is in the middle of.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Operation {
    /// Nothing in progress.
    None,
    /// A merge stopped before committing (conflicts, or `--no-commit`).
    Merge {
        /// The commits being merged (`MERGE_HEAD`).
        heads: Vec<Oid>,
        /// The first line of the prepared message (`MERGE_MSG`), e.g. "Merge branch 'main'".
        message: Option<BString>,
    },
    /// A rebase stopped at a step.
    Rebase {
        /// The step being applied, from 1.
        step: usize,
        /// The number of steps.
        total: usize,
        /// The branch being rebased (`feature`), unless the rebase started detached.
        head_name: Option<BString>,
        /// The commit being rebased onto.
        onto: Option<Oid>,
        /// The commit the rebase stopped at (a conflict or an `edit`), when git records it.
        ///
        /// There is deliberately no "interactive" flag: since git 2.26 the merge backend
        /// writes `rebase-merge/interactive` for every rebase, so git itself cannot tell a
        /// plain rebase from `rebase -i` once it has stopped.
        stopped_at: Option<Oid>,
        /// Whether the step it stopped at still has its commit to make: a pick stopped on
        /// conflicts, resolved or not, until the resolution is committed (by continuing, or
        /// by hand). `false` at an `edit`, `break` or failed `exec` stop, where `HEAD` is a
        /// commit of the rebase itself.
        ///
        /// While it is `true`, `HEAD` is still the commit the step is applied onto, so
        /// `git commit --amend` would fold the step into that commit (the previous pick, or
        /// the commit rebased onto) without a word from git. It is git's own test for "you
        /// are currently rebasing" against "editing a commit": the prepared message
        /// (`MERGE_MSG`) exists. The apply backend (`git rebase --apply`) has no `edit` stop,
        /// so it is always `true` there.
        awaits_commit: bool,
    },
    /// A cherry-pick stopped on a conflict.
    CherryPick {
        /// The commit being picked (`CHERRY_PICK_HEAD`).
        oid: Option<Oid>,
        /// Whether more commits are queued after it.
        sequence: bool,
    },
    /// A revert stopped on a conflict.
    Revert {
        /// The commit being reverted (`REVERT_HEAD`).
        oid: Option<Oid>,
        /// Whether more commits are queued after it.
        sequence: bool,
    },
    /// A bisect session is open.
    Bisect,
    /// `git am` is applying a mailbox.
    ApplyMailbox,
}

/// Which operation (and which step of it) is in progress, without the details that may change
/// while it stays the same operation: [`Operation::identity`].
///
/// Two readings of one stopped operation have the same identity even after the prepared
/// message (`MERGE_MSG`) was reworded or a rebase's todo list was edited; a rebase's next step,
/// the next commit of a cherry-pick or revert sequence, and the end of the operation each give
/// another one. A resolution recorded mid-operation stores it ([`OpRecord::made_in`]) and can
/// be undone only while it still matches.
///
/// [`OpRecord::made_in`]: crate::OpRecord::made_in
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum OperationId {
    /// Nothing in progress.
    None,
    /// A merge of these commits (`MERGE_HEAD`).
    Merge {
        /// The commits being merged.
        heads: Vec<Oid>,
    },
    /// A rebase onto `onto`, stopped at `step`.
    Rebase {
        /// The commit being rebased onto.
        onto: Option<Oid>,
        /// The step being applied, from 1.
        step: usize,
    },
    /// A cherry-pick of this commit.
    CherryPick {
        /// The commit being picked.
        oid: Option<Oid>,
    },
    /// A revert of this commit.
    Revert {
        /// The commit being reverted.
        oid: Option<Oid>,
    },
    /// A bisect session.
    Bisect,
    /// `git am`.
    ApplyMailbox,
}

impl Operation {
    /// What tells this operation (and its step) apart from another, without its display
    /// details ([`OperationId`]).
    pub fn identity(&self) -> OperationId {
        match self {
            Operation::None => OperationId::None,
            Operation::Merge { heads, .. } => OperationId::Merge {
                heads: heads.clone(),
            },
            Operation::Rebase { onto, step, .. } => OperationId::Rebase {
                onto: *onto,
                step: *step,
            },
            Operation::CherryPick { oid, .. } => OperationId::CherryPick { oid: *oid },
            Operation::Revert { oid, .. } => OperationId::Revert { oid: *oid },
            Operation::Bisect => OperationId::Bisect,
            Operation::ApplyMailbox => OperationId::ApplyMailbox,
        }
    }
}

impl Repository {
    /// Reads the in-progress operation, if any, with the details the banner shows.
    pub fn operation(&self) -> Result<Operation, GitError> {
        use gix::state::InProgress;
        let git_dir = &self.layout().git_dir;
        let Some(state) = self.gix().state() else {
            return Ok(Operation::None);
        };
        Ok(match state {
            InProgress::Merge => Operation::Merge {
                heads: read_oids(&git_dir.join("MERGE_HEAD"))?,
                message: read_optional(&git_dir.join("MERGE_MSG"))?
                    .and_then(|text| text.lines().next().map(BString::from)),
            },
            // gix reports an apply-backend rebase (`rebase-apply/rebasing`) as `Rebase` too,
            // so the state directory that exists decides which files hold the progress.
            InProgress::Rebase | InProgress::RebaseInteractive | InProgress::ApplyMailboxRebase => {
                let apply = git_dir.join("rebase-apply");
                if apply.is_dir() {
                    rebase(&apply, RebaseFiles::APPLY, true)?
                } else {
                    let prepared = git_dir.join("MERGE_MSG");
                    let awaits_commit =
                        prepared.try_exists().map_err(|source| GitError::ReadFile {
                            path: prepared,
                            source,
                        })?;
                    rebase(
                        &git_dir.join("rebase-merge"),
                        RebaseFiles::MERGE,
                        awaits_commit,
                    )?
                }
            }
            InProgress::ApplyMailbox => Operation::ApplyMailbox,
            InProgress::CherryPick | InProgress::CherryPickSequence => Operation::CherryPick {
                oid: read_oids(&git_dir.join("CHERRY_PICK_HEAD"))?
                    .into_iter()
                    .next(),
                sequence: state == InProgress::CherryPickSequence,
            },
            InProgress::Revert | InProgress::RevertSequence => Operation::Revert {
                oid: read_oids(&git_dir.join("REVERT_HEAD"))?.into_iter().next(),
                sequence: state == InProgress::RevertSequence,
            },
            InProgress::Bisect => Operation::Bisect,
        })
    }

    /// The commit `HEAD` was on when the operation in progress started, as git recorded it:
    /// `orig-head` of the rebase state directory, `ORIG_HEAD` for a merge or a mailbox
    /// (`git am` writes it at the start), `sequencer/head` for a cherry-pick or revert of
    /// several commits, and `HEAD` itself for one of a single commit (which has not committed
    /// anything while it is stopped). `None` with nothing in progress, for a bisect, or when
    /// the file is missing.
    ///
    /// The state layer uses it to recognise, after a restart, the oplog entry recorded when
    /// the operation started.
    pub fn operation_origin(&self) -> Result<Option<Oid>, GitError> {
        let git_dir = &self.layout().git_dir;
        let first = |path: &Path| -> Result<Option<Oid>, GitError> {
            Ok(read_oids(path)?.into_iter().next())
        };
        match self.operation()? {
            Operation::Rebase { .. } => {
                let apply = git_dir.join("rebase-apply");
                let dir = if apply.is_dir() {
                    apply
                } else {
                    git_dir.join("rebase-merge")
                };
                first(&dir.join("orig-head"))
            }
            Operation::Merge { .. } | Operation::ApplyMailbox => first(&git_dir.join("ORIG_HEAD")),
            Operation::CherryPick { sequence, .. } | Operation::Revert { sequence, .. } => {
                if sequence {
                    first(&git_dir.join("sequencer/head"))
                } else {
                    Ok(self.head()?.oid())
                }
            }
            Operation::None | Operation::Bisect => Ok(None),
        }
    }
}

/// File names holding a rebase's progress in each backend's state directory.
#[derive(Clone, Copy)]
struct RebaseFiles {
    step: &'static str,
    total: &'static str,
}

impl RebaseFiles {
    /// The merge backend (`rebase-merge/`, the default since git 2.26).
    const MERGE: RebaseFiles = RebaseFiles {
        step: "msgnum",
        total: "end",
    };
    /// The apply backend (`rebase-apply/`, `git rebase --apply`).
    const APPLY: RebaseFiles = RebaseFiles {
        step: "next",
        total: "last",
    };
}

/// Reads a stopped rebase from its state directory `dir`; `awaits_commit` is
/// [`Operation::Rebase::awaits_commit`], which the files of `dir` do not tell.
fn rebase(dir: &Path, files: RebaseFiles, awaits_commit: bool) -> Result<Operation, GitError> {
    let number = |name: &str| -> Result<usize, GitError> {
        Ok(read_optional(&dir.join(name))?
            .and_then(|text| text.trim().to_str().ok()?.parse().ok())
            .unwrap_or(0))
    };
    let head_name = read_optional(&dir.join("head-name"))?
        .map(|text| BString::from(text.trim()))
        .filter(|name| name.as_slice() != b"detached HEAD")
        .map(|name| match name.strip_prefix(b"refs/heads/") {
            Some(short) => BString::from(short),
            None => name,
        });
    Ok(Operation::Rebase {
        step: number(files.step)?,
        total: number(files.total)?,
        head_name,
        onto: read_oids(&dir.join("onto"))?.into_iter().next(),
        stopped_at: read_oids(&dir.join("stopped-sha"))?.into_iter().next(),
        awaits_commit,
    })
}

/// Reads a file of the git directory; `None` if it does not exist.
fn read_optional(path: &Path) -> Result<Option<BString>, GitError> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes.into())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(GitError::ReadFile {
            path: path.to_owned(),
            source,
        }),
    }
}

/// Reads the full object ids listed one per line in `path` (lines that are not ids, such as an
/// abbreviated `stopped-sha` from old git versions, are skipped).
fn read_oids(path: &Path) -> Result<Vec<Oid>, GitError> {
    Ok(read_optional(path)?.map_or_default(|text| {
        text.lines()
            .filter_map(|line| line.trim().to_str().ok()?.parse().ok())
            .collect()
    }))
}
