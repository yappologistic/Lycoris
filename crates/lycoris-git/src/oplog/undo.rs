//! Planning and running an undo: from a record's "after" state back to its "before" state.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt as _;

use bstr::{BStr, BString, ByteSlice as _};

use super::paths::Store;
use super::{OpKind, OpRecord, PathState, Snapshot, StashEntry, WorktreeState};
use crate::branch::branch_ref;
use crate::branch_settings::Settings;
use crate::checkout::KEEP_IGNORED;
use crate::many_paths::DistinctPaths;
use crate::{GitError, Head, Interrupt, Oid, Operation, Repository};

/// Why an entry cannot be undone now. Every variant except [`UndoBlocked::Git`] is a state
/// the undo toast explains; the repository is left untouched.
#[derive(Debug, thiserror::Error)]
pub enum UndoBlocked {
    /// The record has no "after" state: the operation was never finished.
    #[error("the operation did not finish")]
    Unfinished,
    /// The record cannot be undone (an undo entry recorded without the kind it undid).
    #[error("this entry cannot be undone")]
    NotUndoable,
    /// A merge, rebase, cherry-pick, revert, bisect or `am` is in progress; abort it first.
    /// (Never for a record that changed only paths, see [`Repository::plan_undo`].)
    #[error("an operation is in progress")]
    OperationInProgress,
    /// A resolution made during an operation (or one of its steps) that is no longer in
    /// progress ([`OpRecord::made_in`]): its conflict belonged to that operation, so it can
    /// never be put back. The state layer forgets such an entry.
    #[error("the operation it belonged to has ended")]
    OperationEnded,
    /// `HEAD` is not where the operation left it.
    #[error("HEAD changed since")]
    HeadMoved,
    /// A recorded ref is not where the operation left it.
    #[error("{name} changed since")]
    RefMoved {
        /// The full ref name.
        name: BString,
    },
    /// The stash list is not as the operation left it.
    #[error("the stash list changed since")]
    StashesChanged,
    /// Undoing would overwrite changes made since (or changes in files the undo must
    /// rewrite). Commit, stash or discard them first.
    #[error("local changes would be overwritten")]
    LocalChanges {
        /// The paths in the way.
        paths: Vec<BString>,
    },
    /// A path of a stage action ([`OpKind::Stage`]) is not staged as the action left it: it
    /// was staged, unstaged or committed since, outside Lycoris or by something Lycoris does
    /// not record. Writing the recorded entries back would clobber that, and nothing in the
    /// log can bring the index back, so the state layer forgets such an entry.
    #[error("what is staged changed since")]
    StagedSince {
        /// The paths staged differently now.
        paths: Vec<BString>,
    },
    /// Reading the repository's current state failed.
    #[error(transparent)]
    Git(#[from] GitError),
}

/// Whether a finished `record` changed nothing but paths: `HEAD` and every ref where they
/// were, and path snapshots only (at least one; no stash list, no branch settings).
fn changed_only_paths(record: &OpRecord) -> bool {
    record.head_after.as_ref() == Some(&record.head_before)
        && record.refs.iter().all(|moved| moved.before == moved.after)
        && !record.snapshots.is_empty()
        && record
            .snapshots
            .iter()
            .all(|snapshot| matches!(snapshot, Snapshot::Path(_)))
}

/// The steps that undo one record, from [`Repository::plan_undo`]. Run it with
/// [`Repository::run_undo`] soon after planning, from the same write queue, so nothing
/// changes in between.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UndoPlan {
    kind: OpKind,
    steps: Vec<Step>,
}

impl UndoPlan {
    /// The kind of operation being reversed (for an undo entry: the kind it undid, so this
    /// plan redoes it).
    pub fn kind(&self) -> OpKind {
        self.kind
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Step {
    /// `git reset --keep`: move the current branch and update the files that differ, keeping
    /// unrelated local changes.
    ResetKeep(Oid),
    /// `git switch` to a branch or commit, carrying local changes.
    Switch(Head),
    /// Stash local changes (including untracked files) to clear the way for a switch; the
    /// entry is put in its place by the [`Step::StoreStash`] after the switch.
    PushStash,
    /// Pop the stash entry with this commit, wherever it is in the list.
    PopStash(Oid),
    /// Bring the list back to `before`, whose entry at `position` the operation popped: the
    /// entry the [`Step::PushStash`] made takes that place under the original message. When it
    /// holds exactly what the original held, the original commit goes back instead.
    StoreStash {
        before: Vec<StashEntry>,
        after: Vec<StashEntry>,
        position: usize,
    },
    /// One `update-ref` transaction; `(name, value, expected)`, a `None` value deletes and a
    /// `None` expectation requires the ref to be absent.
    Refs(Vec<(BString, Option<Oid>, Option<Oid>)>),
    /// Point `HEAD` at a branch or detach it, without touching index or files.
    PointHead(Head),
    /// Give these branches the settings beside them.
    BranchSettings(Vec<(BString, Settings)>),
    Paths(Vec<(BString, PathState)>),
    Stashes(Vec<StashEntry>),
    /// Put the merge this merge commit concluded back in progress, once `HEAD` is on its
    /// first parent again ([`Repository::resume_merge`]).
    ResumeMerge(Oid),
    /// End the merge in progress without committing (`git merge --quit`): the merge commit
    /// is about to be `HEAD` again.
    EndMerge,
}

/// What an undo does to git's merge state, besides moving `HEAD` ([`Repository::merge_shift`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MergeShift {
    /// Nothing.
    None,
    /// The undo takes back this merge commit, made by committing a stopped merge: the merge
    /// is put back in progress.
    Resume(Oid),
    /// The undo makes `HEAD` the merge commit that the merge in progress is of: the merge
    /// ends.
    End,
}

/// How a kind's effect on the working tree is reversed.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Recipe {
    /// Refs, `HEAD`, settings, stashes and paths are written back directly; git is never
    /// asked to merge trees.
    Direct,
    /// `HEAD` moved within its branch through a tree change: `git reset --keep`.
    Keep,
    /// `HEAD` switched: `git switch`.
    Switch,
}

fn recipe(kind: OpKind) -> Option<Recipe> {
    match kind {
        OpKind::Commit
        | OpKind::Amend
        | OpKind::Discard
        | OpKind::Ignore
        | OpKind::BranchCreate
        | OpKind::BranchRename
        | OpKind::BranchDelete
        | OpKind::StashPop
        | OpKind::StashDrop
        | OpKind::StashApply
        | OpKind::TagCreate
        | OpKind::TagDelete
        | OpKind::Reset
        | OpKind::FastForward
        | OpKind::MoveCommits
        | OpKind::Resolve
        | OpKind::RestoreFile
        | OpKind::Stage => Some(Recipe::Direct),
        OpKind::Merge
        | OpKind::Rebase
        | OpKind::HistoryEdit
        | OpKind::CherryPick
        | OpKind::Revert
        | OpKind::ApplyPatch => Some(Recipe::Keep),
        OpKind::Checkout => Some(Recipe::Switch),
        OpKind::Undo | OpKind::Restore => None,
    }
}

impl Repository {
    /// Plans the undo of a finished `record`, or says why it cannot run now.
    ///
    /// Refuses when an operation is in progress, when `HEAD`, a recorded ref, the stash list
    /// or a recorded path differs from the state the operation left, and when local changes
    /// would be overwritten. Reads only.
    ///
    /// A stage action ([`OpKind::Stage`], or the undo of one) is checked against the index
    /// alone: it refuses with [`UndoBlocked::StagedSince`] when one of its paths holds other
    /// index entries than the action left, and never looks at the working tree, which its
    /// plan does not write either.
    ///
    /// A record that changed only paths (index entries and working-tree files: `HEAD`, refs
    /// and stashes as they were, no branch settings) is undone even while an operation is in
    /// progress: putting back a hand-resolved conflicted file that "Use ours" replaced
    /// mid-merge restores its conflict stages and its content, and touches nothing the
    /// operation owns.
    ///
    /// A resolution ([`OpKind::Resolve`], or the undo of one) is undone only while the
    /// operation it was made in is still the one in progress ([`OpRecord::made_in`] equals the
    /// current [`Operation::identity`]); otherwise [`UndoBlocked::OperationEnded`].
    ///
    /// The commit that concluded a stopped merge is taken back with the merge in progress
    /// again, and returning to that commit ends the merge, even though it is "an operation
    /// in progress" (see `merge_shift`).
    pub fn plan_undo(&self, record: &OpRecord) -> Result<UndoPlan, UndoBlocked> {
        let Some(head_after) = &record.head_after else {
            return Err(UndoBlocked::Unfinished);
        };
        let kind = record.recipe_kind();
        let recipe = recipe(kind).ok_or(UndoBlocked::NotUndoable)?;
        let operation = self.operation()?;
        // A resolution's conflict belongs to the operation it was made in: undoing it after
        // that ended (or moved to another step) would write conflict stages that no operation
        // owns. A resolution that does not name its operation is never undone.
        if kind == OpKind::Resolve && record.made_in.as_ref() != Some(&operation.identity()) {
            return Err(UndoBlocked::OperationEnded);
        }
        let merge_shift = self.merge_shift(record, recipe, &operation)?;
        if operation != Operation::None
            && !changed_only_paths(record)
            && merge_shift != MergeShift::End
        {
            return Err(UndoBlocked::OperationInProgress);
        }
        if self.head()? != *head_after {
            return Err(UndoBlocked::HeadMoved);
        }
        for moved in &record.refs {
            if self.ref_value(moved.name.as_bstr())? != moved.after {
                return Err(UndoBlocked::RefMoved {
                    name: moved.name.clone(),
                });
            }
        }
        let mut stashes = None;
        for snapshot in &record.snapshots {
            if let Snapshot::Stashes { before, after } = snapshot {
                let after = after.as_ref().ok_or(UndoBlocked::Unfinished)?;
                if self.stash_entries()? != *after {
                    return Err(UndoBlocked::StashesChanged);
                }
                stashes = Some((before.clone(), after.clone()));
            }
        }
        let paths = self.check_paths(record)?;

        let head_before = &record.head_before;
        let mut steps = Vec::new();
        let mut ref_changes: Vec<(BString, Option<Oid>, Option<Oid>)> = record
            .refs
            .iter()
            .filter(|moved| moved.before != moved.after)
            .map(|moved| (moved.name.clone(), moved.before, moved.after))
            .collect();
        match recipe {
            Recipe::Direct => {
                if merge_shift == MergeShift::End {
                    steps.push(Step::EndMerge);
                }
                steps.push(Step::Refs(ref_changes));
                if pointer(head_before) != pointer(head_after) {
                    steps.push(Step::PointHead(head_before.clone()));
                }
                if let Some((before, _)) = stashes {
                    steps.push(Step::Stashes(before));
                }
                if let MergeShift::Resume(merge) = merge_shift {
                    steps.push(Step::ResumeMerge(merge));
                }
            }
            Recipe::Keep => {
                let (Some(from), Some(to)) = (head_after.oid(), head_before.oid()) else {
                    return Err(UndoBlocked::NotUndoable);
                };
                // Nothing to reset when `HEAD` is where it was (a pick onto another branch, a
                // squash merge) or its tree is (a reworded or split commit), and `reset
                // --keep` would unstage whatever is staged.
                let same_tree = from == to
                    || self
                        .changed_between(&from.to_string(), &to.to_string())?
                        .is_empty();
                if !same_tree {
                    self.check_tree_move(from, to)?;
                    // `reset --keep` moves the current branch itself.
                    if let Some(branch) = head_after.branch_name() {
                        let current = branch_ref(branch);
                        ref_changes.retain(|(name, ..)| *name != current);
                    }
                    steps.push(Step::ResetKeep(to));
                }
                steps.push(Step::Refs(ref_changes));
                if same_tree && pointer(head_before) != pointer(head_after) {
                    steps.push(Step::PointHead(head_before.clone()));
                }
            }
            Recipe::Switch => {
                let moved = stashes
                    .as_ref()
                    .and_then(|(before, after)| stash_move(before, after));
                // Stashing first leaves nothing in the way.
                let stashing = matches!(moved, Some(StashMove::Store(_)));
                if let (false, Some(from), Some(to)) =
                    (stashing, head_after.oid(), head_before.oid())
                {
                    self.check_tree_move(from, to)?;
                }
                // Refs created by the checkout (a tracking branch) can only be deleted once
                // `HEAD` has left them; refs it deleted must exist before `HEAD` returns.
                let (deletions, others): (Vec<_>, Vec<_>) = ref_changes
                    .into_iter()
                    .partition(|(_, value, _)| value.is_none());
                steps.push(Step::Refs(others));
                if stashing {
                    steps.push(Step::PushStash);
                }
                steps.push(Step::Switch(head_before.clone()));
                match (moved, stashes) {
                    (Some(StashMove::Pop(oid)), _) => steps.push(Step::PopStash(oid)),
                    (Some(StashMove::Store(position)), Some((before, after))) => {
                        steps.push(Step::StoreStash {
                            before,
                            after,
                            position,
                        });
                    }
                    (Some(StashMove::Store(_)) | None, _) => {}
                }
                steps.push(Step::Refs(deletions));
            }
        }
        let settings: Vec<_> = record
            .snapshots
            .iter()
            .filter_map(|snapshot| match snapshot {
                Snapshot::BranchConfig { branch, entries } => {
                    Some((branch.clone(), entries.clone()))
                }
                Snapshot::Path(_) | Snapshot::Stashes { .. } => None,
            })
            .collect();
        if !settings.is_empty() {
            steps.push(Step::BranchSettings(settings));
        }
        if !paths.is_empty() {
            steps.push(Step::Paths(paths));
        }
        Ok(UndoPlan { kind, steps })
    }

    /// What undoing `record` (reversed by `recipe`) does to git's merge state while
    /// `operation` is in progress.
    ///
    /// Only an undo that moves `HEAD` between a merge commit and its first parent without
    /// touching the index or the files (a direct recipe on the same branch) is concerned:
    ///
    /// - Taking back the commit that concluded a stopped merge ([`OpKind::Commit`]) leaves
    ///   what the merge brought staged, so the merge goes back in progress; otherwise the
    ///   next commit would have one parent and the merge would silently become a squash.
    /// - Returning to a merge commit while the merge of exactly its other parents is in
    ///   progress (the redo of the above, or the undo of an "Undo last commit" that
    ///   [resumed](Repository::resume_merge) the merge) ends that merge: the commit it waits
    ///   for is `HEAD` again.
    fn merge_shift(
        &self,
        record: &OpRecord,
        recipe: Recipe,
        operation: &Operation,
    ) -> Result<MergeShift, GitError> {
        let (before, Some(after)) = (&record.head_before, &record.head_after) else {
            return Ok(MergeShift::None);
        };
        if recipe != Recipe::Direct || pointer(before) != pointer(after) {
            return Ok(MergeShift::None);
        }
        // The undo moves `HEAD` from `from` to `to`.
        let (Some(from), Some(to)) = (after.oid(), before.oid()) else {
            return Ok(MergeShift::None);
        };
        if from == to {
            return Ok(MergeShift::None);
        }
        Ok(match operation {
            Operation::None if record.recipe_kind() == OpKind::Commit => {
                let parents = self.commit(from)?.parents;
                if parents.len() > 1 && parents.first() == Some(&to) {
                    MergeShift::Resume(from)
                } else {
                    MergeShift::None
                }
            }
            Operation::Merge { heads, .. } => {
                let parents = self.commit(to)?.parents;
                if parents.split_first() == Some((&from, heads.as_slice())) {
                    MergeShift::End
                } else {
                    MergeShift::None
                }
            }
            _ => MergeShift::None,
        })
    }

    /// Which of `tips` are **not** reachable from `from`, in one git process however many
    /// tips there are (`rev-list <tips> --not <from>` and a look for each tip in what it
    /// prints). The undo history marks its entries with it: a tip the upstream reaches is
    /// pushed. A tip whose object is gone counts as reachable (it is not printed). Reads
    /// only.
    pub fn not_reachable_from(&self, tips: &[Oid], from: Oid) -> Result<HashSet<Oid>, GitError> {
        if tips.is_empty() {
            return Ok(HashSet::new());
        }
        let output = self
            .git()
            .args(["rev-list", "--ignore-missing", "--end-of-options"])
            .args(tips.iter().map(Oid::to_string))
            .arg(format!("^{from}"))
            .background_read()
            .run(&Interrupt::new())?
            .ensure_success()?;
        let wanted: HashSet<Oid> = tips.iter().copied().collect();
        Ok(crate::sequencer::parse_oid_lines(&output)?
            .into_iter()
            .filter_map(|line| line.first().copied())
            .filter(|oid| wanted.contains(oid))
            .collect())
    }

    /// Runs a plan from [`plan_undo`](Repository::plan_undo). Record the undo first
    /// ([`OpKind::Undo`] with [`CaptureScope::undo_of`](crate::CaptureScope::undo_of)) so it
    /// can be redone.
    #[tracing::instrument(skip_all, fields(kind = plan.kind.name()))]
    pub fn run_undo(&self, plan: &UndoPlan) -> Result<(), GitError> {
        for step in &plan.steps {
            match step {
                Step::ResetKeep(oid) => self.reset_with("--keep", *oid)?,
                Step::Switch(head) => self.switch_to(head)?,
                Step::PushStash => {
                    self.git()
                        .args(["stash", "push", "--quiet", "--include-untracked"])
                        .run(&Interrupt::new())?
                        .ensure_success()?;
                }
                Step::PopStash(oid) => {
                    let Some(stash) = self.stashes()?.into_iter().find(|stash| stash.oid == *oid)
                    else {
                        return Err(GitError::NotFound {
                            what: format!("stash {oid}"),
                        });
                    };
                    self.git()
                        .args(["stash", "pop", "--quiet", "--index"])
                        .arg(format!("stash@{{{}}}", stash.index))
                        .run(&Interrupt::new())?
                        .ensure_success()?;
                }
                Step::StoreStash {
                    before,
                    after,
                    position,
                } => self.store_stash_back(before, after, *position)?,
                Step::Refs(changes) => self.update_refs(&ref_transaction(changes))?,
                Step::PointHead(head) => self.point_head(head)?,
                Step::BranchSettings(branches) => self.restore_branch_settings(branches)?,
                Step::Paths(states) => self.restore_paths(states)?,
                Step::Stashes(entries) => self.restore_stash_list(entries)?,
                Step::ResumeMerge(merge) => self.resume_merge(*merge)?,
                Step::EndMerge => self.quit_merge()?,
            }
        }
        Ok(())
    }

    /// The "before" state of every recorded path, or [`UndoBlocked::LocalChanges`] naming the
    /// paths whose current state is not the recorded "after" state. For a stage action only
    /// the index entries are read and compared, and the refusal is
    /// [`UndoBlocked::StagedSince`].
    fn check_paths(&self, record: &OpRecord) -> Result<Vec<(BString, PathState)>, UndoBlocked> {
        let recorded: Vec<_> = record
            .snapshots
            .iter()
            .filter_map(|snapshot| match snapshot {
                Snapshot::Path(path) => Some(path),
                Snapshot::Stashes { .. } | Snapshot::BranchConfig { .. } => None,
            })
            .collect();
        if recorded.is_empty() {
            return Ok(Vec::new());
        }
        let paths: Vec<BString> = recorded.iter().map(|path| path.path.clone()).collect();
        let index_only = record.recipe_kind() == OpKind::Stage;
        let current = if index_only {
            self.index_states(&paths)?
        } else {
            let status = self.status(&Interrupt::new())?;
            self.path_states(&paths, &status, Store::HashOnly)?
        };
        let mut changed = DistinctPaths::default();
        let names: HashSet<&BStr> = paths.iter().map(|path| path.as_bstr()).collect();
        for (path, now) in recorded.iter().zip(&current) {
            let after = path.after.as_ref().ok_or(UndoBlocked::Unfinished)?;
            // The chosen folders of a sparse checkout may have changed since, and older entries
            // do not tell a file left out from one on disk. The index has its content.
            let unchanged = |state: &PathState| {
                matches!(
                    state.worktree,
                    WorktreeState::MatchesIndex | WorktreeState::LeftOut
                )
            };
            let same =
                now == after || now.index == after.index && unchanged(now) && unchanged(after);
            if !same {
                changed.push(path.path.as_bstr());
            } else if !index_only
                && let Some(other) = self.in_the_way(path.path.as_bstr(), &path.before, &names)?
            {
                changed.push(other.as_bstr());
            }
        }
        let changed = changed.into_vec();
        if !changed.is_empty() {
            return Err(if index_only {
                UndoBlocked::StagedSince { paths: changed }
            } else {
                UndoBlocked::LocalChanges { paths: changed }
            });
        }
        Ok(recorded
            .into_iter()
            .map(|path| (path.path.clone(), path.before.clone()))
            .collect())
    }

    /// Refuses a move of `HEAD` from commit `from` to `to` that would rewrite a file with
    /// staged, unstaged or untracked changes (git's own rule for `reset --keep` and `switch`).
    fn check_tree_move(&self, from: Oid, to: Oid) -> Result<(), UndoBlocked> {
        if from == to {
            return Ok(());
        }
        let differing: HashSet<BString> = self
            .changed_between(&from.to_string(), &to.to_string())?
            .into_iter()
            .collect();
        let status = self.status(&Interrupt::new())?;
        let in_the_way: Vec<BString> = status
            .entries
            .iter()
            .map(|entry| entry.path.clone())
            .filter(|path| differing.contains(path))
            .collect();
        if in_the_way.is_empty() {
            Ok(())
        } else {
            Err(UndoBlocked::LocalChanges { paths: in_the_way })
        }
    }

    /// `git switch` to `head`: a branch, a detached commit, or an unborn branch (`--orphan`).
    fn switch_to(&self, head: &Head) -> Result<(), GitError> {
        let command = match head {
            Head::Branch { name, .. } => self
                .git()
                .args([
                    "switch",
                    KEEP_IGNORED,
                    "--quiet",
                    "--no-guess",
                    "--end-of-options",
                ])
                .arg(OsStr::from_bytes(name)),
            Head::Detached { oid } => self
                .git()
                .args([
                    "switch",
                    KEEP_IGNORED,
                    "--quiet",
                    "--detach",
                    "--end-of-options",
                ])
                .arg(oid.to_string()),
            Head::Unborn { name } => self
                .git()
                .args(["switch", KEEP_IGNORED, "--quiet", "--orphan"])
                .arg(OsStr::from_bytes(name)),
        };
        command.run(&Interrupt::new())?.ensure_success()?;
        Ok(())
    }

    /// Runs a [`Step::StoreStash`]. The list is `after` with the entry the
    /// [`Step::PushStash`] made on top, or just `after` when there was nothing to stash (the
    /// changes were discarded since; the original entry comes back as it was).
    fn store_stash_back(
        &self,
        before: &[StashEntry],
        after: &[StashEntry],
        position: usize,
    ) -> Result<(), GitError> {
        let changed = || GitError::NotFound {
            what: "the stash list the undo expected".to_owned(),
        };
        let mut target = before.to_vec();
        let original = target.get_mut(position).ok_or_else(changed)?;
        let current = self.stash_entries()?;
        match current.split_first() {
            _ if current == after => {}
            Some((pushed, rest)) if rest == after => {
                if !self.same_stash_content(pushed.oid, original.oid)? {
                    original.oid = pushed.oid;
                }
            }
            _ => return Err(changed()),
        }
        self.restore_stash_list(&target)
    }

    /// Whether two stash commits hold the same changes on the same base: worktree tree, base
    /// commit, index tree and untracked-files tree all equal.
    fn same_stash_content(&self, a: Oid, b: Oid) -> Result<bool, GitError> {
        Ok(a == b || self.stash_content(a)? == self.stash_content(b)?)
    }

    /// `(tree, base, index tree, untracked tree)` of a stash commit; the last is `None` for an
    /// entry made without untracked files or with none to save.
    fn stash_content(&self, stash: Oid) -> Result<StashContent, GitError> {
        let repo = self.gix();
        let tree_of = |id: gix::ObjectId| -> Result<gix::ObjectId, GitError> {
            let commit = repo
                .find_commit(id)
                .map_err(|error| GitError::gix(format!("cannot read {id}"), error))?;
            commit
                .tree_id()
                .map(gix::Id::detach)
                .map_err(|error| GitError::gix(format!("cannot read the tree of {id}"), error))
        };
        let commit = repo
            .find_commit(gix::ObjectId::from(stash))
            .map_err(|error| GitError::gix(format!("cannot read {stash}"), error))?;
        let parents: Vec<gix::ObjectId> = commit.parent_ids().map(gix::Id::detach).collect();
        let [base, index, untracked @ ..] = parents.as_slice() else {
            return Err(GitError::NotFound {
                what: format!("a stash commit at {stash}"),
            });
        };
        // `stash push --include-untracked` can record an empty untracked-files commit.
        let empty = gix::ObjectId::empty_tree(repo.object_hash());
        let untracked = untracked.first().copied().map(tree_of).transpose()?;
        Ok((
            tree_of(gix::ObjectId::from(stash))?,
            *base,
            tree_of(*index)?,
            untracked.filter(|tree| *tree != empty),
        ))
    }

    /// Points `HEAD` at `head` without touching the index or files.
    fn point_head(&self, head: &Head) -> Result<(), GitError> {
        let command = match head {
            Head::Branch { name, .. } | Head::Unborn { name } => self
                .git()
                .args(["symbolic-ref", "HEAD"])
                .arg(OsStr::from_bytes(&branch_ref(name.as_bstr()))),
            Head::Detached { oid } => self
                .git()
                .args(["update-ref", "--no-deref", "HEAD"])
                .arg(oid.to_string()),
        };
        command.run(&Interrupt::new())?.ensure_success()?;
        Ok(())
    }
}

/// What `HEAD` points at, ignoring the commit a branch is on.
#[derive(PartialEq, Eq)]
enum Pointer<'a> {
    Branch(&'a BStr),
    Detached(Oid),
}

fn pointer(head: &Head) -> Pointer<'_> {
    match head {
        Head::Branch { name, .. } | Head::Unborn { name } => Pointer::Branch(name.as_bstr()),
        Head::Detached { oid } => Pointer::Detached(*oid),
    }
}

/// What [`Repository::stash_content`] compares.
type StashContent = (
    gix::ObjectId,
    gix::ObjectId,
    gix::ObjectId,
    Option<gix::ObjectId>,
);

/// How a switch changed the stash list, reversed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StashMove {
    /// The operation added this entry (a checkout that stashed local changes): the undo pops
    /// it after switching back.
    Pop(Oid),
    /// The operation popped the entry at this position of the list before it ("Create branch
    /// from stash", or the undo of a checkout that stashed): the undo stashes the changes,
    /// switches back, and puts the entry at its position under its original message.
    Store(usize),
}

fn stash_move(before: &[StashEntry], after: &[StashEntry]) -> Option<StashMove> {
    if let Some(position) = extra_entry(after, before) {
        return after.get(position).map(|entry| StashMove::Pop(entry.oid));
    }
    extra_entry(before, after).map(StashMove::Store)
}

/// The position of the one entry `longer` has beyond `shorter`, when taking it out leaves
/// exactly `shorter`.
fn extra_entry(longer: &[StashEntry], shorter: &[StashEntry]) -> Option<usize> {
    if longer.len() != shorter.len() + 1 {
        return None;
    }
    let position = longer
        .iter()
        .zip(shorter)
        .take_while(|(a, b)| a == b)
        .count();
    (longer.get(position + 1..) == shorter.get(position..)).then_some(position)
}

/// `update-ref --stdin` commands for `(name, value, expected)` changes. Ref names are kept as
/// bytes: git allows non-UTF-8 names, and a lossy conversion would name another ref.
fn ref_transaction(changes: &[(BString, Option<Oid>, Option<Oid>)]) -> Vec<BString> {
    let zero = "0".repeat(40);
    changes
        .iter()
        .map(|(name, value, expected)| {
            let expected = expected.map_or_else(|| zero.clone(), |oid| oid.to_string());
            let mut command = BString::from(match value {
                Some(_) => "update ",
                None => "delete ",
            });
            command.extend_from_slice(name);
            if let Some(value) = value {
                command.extend_from_slice(format!(" {value}").as_bytes());
            }
            command.extend_from_slice(format!(" {expected}").as_bytes());
            command
        })
        .collect()
}
