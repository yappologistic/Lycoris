//! The operation log: what an operation changed, and how to put it back.
//!
//! Before a destructive or undoable job runs, the write queue calls [`Repository::capture`]
//! with the operation's [`OpKind`] and a [`CaptureScope`] naming what it may touch. The
//! resulting [`OpRecord`] holds the state *before*: `HEAD`, the value of every ref in scope,
//! and the snapshots (index entries and working-tree content of paths, the stash list, branch
//! settings). Content that only exists in the working tree is written as blob objects first,
//! so nothing the operation discards is lost. After the job, [`Repository::finish_capture`]
//! adds the state *after*. The record is stored as bytes ([`OpRecord::encode`]) in the data
//! database, and [`Repository::keep_alive`] writes refs under `refs/lycoris/oplog/<id>/` so
//! the objects it names survive `git gc`.
//!
//! [`Repository::plan_undo`] turns a finished record into an [`UndoPlan`], or refuses with
//! [`UndoBlocked`] when the repository moved on since: `HEAD`, a recorded ref, the stash list
//! or a recorded path no longer matches the state after the operation, local changes are in
//! the way, or an operation is in progress. It never forces. [`Repository::run_undo`]
//! executes the plan.
//!
//! An undo is itself recorded first, as [`OpKind::Undo`] with
//! [`CaptureScope::undo_of`]: its "before" is the state the undone operation produced. Undoing
//! that entry is therefore a redo, and every restore can itself be undone.
//!
//! # Scopes and recipes per kind
//!
//! | Kind | Scope | Undo |
//! |---|---|---|
//! | `Commit`, `Amend` | [`CaptureScope::new`] | move the branch (or detached `HEAD`) back; index and files stay, so the changes return to the index (`reset --soft`); an initial commit leaves the branch unborn again |
//! | `BranchCreate`, `BranchDelete` | [`CaptureScope::with_branch`] | recreate or delete the ref, restore its `branch.<name>.*` settings |
//! | `FastForward` | [`CaptureScope::with_branch`] | move the branch (never checked out) back |
//! | `BranchRename` | `with_branch(from)` and `with_branch(to)` | the same for both names; `HEAD` follows |
//! | `TagCreate`, `TagDelete` | [`CaptureScope::with_tag`] | recreate (the same tag object) or delete the ref |
//! | `Discard` | [`CaptureScope::discard`] | write back each path's index entries and file content |
//! | `Resolve` | the conflicted path ([`PathScope::Paths`]) | write back its conflict stages and file content; allowed while the operation it was made in ([`OpRecord::made_in`]) is still in progress, refused once it ended |
//! | `Ignore` | [`CaptureScope::ignore`] | write back `.gitignore` (or remove it when the ignore created it) |
//! | `Reset` | [`CaptureScope::reset`] | move the branch back and write back the index and files of every path the reset touched |
//! | `StashPop`, `StashDrop` | [`CaptureScope::stash_pop`], [`CaptureScope::stash_drop`] | put the entry back at its position; for a pop, also write back the paths it changed |
//! | `StashApply` | [`CaptureScope::stash_apply`] | write back the paths it changed; the entry was never removed |
//! | `Checkout` | [`CaptureScope::checkout`] | switch back (local changes carried, as git does), delete a tracking branch it created, pop a stash it made |
//! | `Merge`, `Rebase`, `HistoryEdit`, `CherryPick`, `Revert` | [`CaptureScope::new`], plus [`CaptureScope::with_ref`] for other branches it moves | `git reset --keep` to the old `HEAD` (refuses rather than overwriting local changes; when both commits have the same tree only the ref moves, so staged changes stay), then the other refs |
//! | `Merge` with `--squash` | [`CaptureScope::new`] with [`PathScope::ResetTo`] the merged commit | `HEAD` did not move; write back the index and files of every path the squash staged |
//! | `CherryPick` onto another branch (`pick_onto`) | [`CaptureScope::with_branch`] | move that branch back; `HEAD`, index and files were never touched |
//! | `Amend` of an older commit (`amend_older`) | [`CaptureScope::new`] | move the branch back; the index still holds the amended change, staged again |
//! | `MoveCommits` | `with_branch(current)` and `with_branch(new)`, plus [`PathScope::ResetTo`] the kept commit when `HEAD` stayed | delete the new branch, move the current one forward again, point `HEAD` back; write back the paths a stay-put move rewrote |
//! | `RestoreFile` | [`CaptureScope::restore_file`] | write back the path's index entries and file content, like `Discard` |
//! | `ApplyPatch` of a mailbox (`git am`) | [`CaptureScope::new`] | `git reset --keep` to the old `HEAD`; a series that stopped is held like a rebase and undone whole |
//! | `ApplyPatch` of a plain diff (`git apply --index`) | [`CaptureScope::apply_patch`] with the files the patch names | `HEAD` did not move; write back the index and files of those paths |
//! | `Stage` | none: [`Repository::capture_index`] before the action and [`Repository::finish_index_capture`] after it record the index entries of every path whose entries changed ([`WorktreeState::Unrecorded`]) | write those index entries back; the working tree is neither read nor written. The undo and redo of one are captured with [`PathScope::Index`] |
//! | `Restore` | none: never captured. It names a stored *chain* ([`OpRecord::encode_chain`]) of `Undo` records, one per operation a jump back took back | each step's own recipe, the last step first |
//!
//! Kinds are stored by name, so adding a kind never changes how existing records decode.
//!
//! # Stage actions
//!
//! Staging and unstaging (whole files, directories, hunks, lines, everything) are the most
//! frequent writes there are, and they lose nothing a working tree holds, so their record
//! is made differently from every other kind:
//!
//! - Nothing is stored before the action. [`Repository::capture_index`] reads the index once,
//!   in process, and keeps it in memory; it runs no git process and no `git status`.
//! - [`Repository::finish_index_capture`] reads the index again and records only the paths
//!   whose entries differ, whatever the action was given (a directory, a patch, `.`), the
//!   source of a staged rename included. An action that changed nothing has no record.
//! - The record is about the index alone. Undo refuses when one of its paths is staged
//!   differently now ([`UndoBlocked::StagedSince`]) and otherwise writes the recorded entries
//!   back, conflict stages included; edits made to the files since do not matter and are
//!   never touched.
//! - It needs keep-alive refs only when it replaced content that nothing but the index held
//!   ([`Repository::stage_needs_keep_alive`]): a plain stage of a changed file does not.
//!
//! The recipes are generalised so that each one runs in both directions:
//! a recipe always moves from the recorded "after" state to the recorded "before" state.
//!
//! # Limits
//!
//! - A restored stash entry gets a new reflog timestamp; its commit, message and position are
//!   the originals.
//! - Redoing a checkout that stashed local changes stashes them again with the original
//!   message, which makes a new stash commit.
//! - Undo restores refs, `HEAD`, the index, file content and modes, and branch settings. It
//!   does not restore reflogs, and never touches a remote.
//! - An index entry is recorded as its mode, object and stage. An intent-to-add entry
//!   (`git add -N`) that an operation replaced comes back as an ordinary entry for the empty
//!   blob: `git ls-files -s` prints the same line, `git status` shows the path as added.
//!
//! [`Repository::capture`]: crate::Repository::capture
//! [`Repository::finish_capture`]: crate::Repository::finish_capture
//! [`Repository::run_undo`]: crate::Repository::run_undo
//! [`Repository::capture_index`]: crate::Repository::capture_index
//! [`Repository::finish_index_capture`]: crate::Repository::finish_index_capture
//! [`Repository::stage_needs_keep_alive`]: crate::Repository::stage_needs_keep_alive

mod capture;
mod encoding;
mod keep_alive;
pub(crate) mod paths;
mod stash_list;
mod undo;

use bstr::BString;

use crate::{Head, Oid, OperationId};

pub use capture::{CaptureScope, IndexCapture, PathScope};
pub use encoding::OplogDecodeError;
pub use undo::{UndoBlocked, UndoPlan};

/// An operation that can be undone, plus [`OpKind::Undo`] for undo itself.
///
/// Each kind has a stable [`name`](OpKind::name), stored in the data database's `kind` column
/// and in encoded records.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OpKind {
    /// A new commit.
    Commit,
    /// The last commit replaced by an amended one.
    Amend,
    /// Working-tree and index changes thrown away.
    Discard,
    /// A pattern appended to the working tree's `.gitignore`.
    Ignore,
    /// A branch created.
    BranchCreate,
    /// A branch renamed.
    BranchRename,
    /// A branch deleted.
    BranchDelete,
    /// `HEAD` switched to another branch or commit.
    Checkout,
    /// A stash entry applied and dropped.
    StashPop,
    /// A stash entry dropped.
    StashDrop,
    /// A stash entry applied; the entry stays in the list.
    StashApply,
    /// A tag created.
    TagCreate,
    /// A tag deleted.
    TagDelete,
    /// The current branch reset to another commit.
    Reset,
    /// A branch that is not checked out moved forward to a descendant of its tip.
    FastForward,
    /// A branch merged into the current one.
    Merge,
    /// The current branch rebased.
    Rebase,
    /// Commits squashed, reordered, reworded, dropped or edited.
    HistoryEdit,
    /// Commits cherry-picked onto the current branch.
    CherryPick,
    /// A commit reverted.
    Revert,
    /// The newest commits of the current branch taken to a new branch: the new branch
    /// created, the current one moved back, and `HEAD` switched unless the user stayed.
    MoveCommits,
    /// A conflicted file resolved by replacing it: a side used, the file deleted, or the
    /// conflict editor's result saved. Recorded during a merge, rebase, cherry-pick or revert
    /// too; it changes only paths, so it can be undone before the operation ends.
    Resolve,
    /// One file's index entry and working-tree content replaced by its version in a commit
    /// ("Restore this version").
    RestoreFile,
    /// A patch applied: a mailbox as commits (`git am`), or a plain diff to the index and
    /// working tree (`git apply --index`).
    ApplyPatch,
    /// Changes staged or unstaged: whole files, hunks, lines or everything. Only
    /// index entries change, and only they are recorded (module docs, "Stage actions").
    Stage,
    /// An earlier entry undone (redo is the undo of this entry).
    Undo,
    /// Several operations taken back at once ("Restore to before this"). Never the kind of
    /// a record: it names a stored chain of [`OpKind::Undo`] records
    /// ([`OpRecord::encode_chain`]), which are undone together.
    Restore,
}

impl OpKind {
    /// Every kind, in declaration order.
    pub const ALL: [OpKind; 27] = [
        OpKind::Commit,
        OpKind::Amend,
        OpKind::Discard,
        OpKind::Ignore,
        OpKind::BranchCreate,
        OpKind::BranchRename,
        OpKind::BranchDelete,
        OpKind::Checkout,
        OpKind::StashPop,
        OpKind::StashDrop,
        OpKind::StashApply,
        OpKind::TagCreate,
        OpKind::TagDelete,
        OpKind::Reset,
        OpKind::FastForward,
        OpKind::Merge,
        OpKind::Rebase,
        OpKind::HistoryEdit,
        OpKind::CherryPick,
        OpKind::Revert,
        OpKind::MoveCommits,
        OpKind::Resolve,
        OpKind::RestoreFile,
        OpKind::ApplyPatch,
        OpKind::Stage,
        OpKind::Undo,
        OpKind::Restore,
    ];

    /// The stable name (`"branch-delete"`): stored in databases, never shown to users.
    pub fn name(self) -> &'static str {
        match self {
            OpKind::Commit => "commit",
            OpKind::Amend => "amend",
            OpKind::Discard => "discard",
            OpKind::Ignore => "ignore",
            OpKind::BranchCreate => "branch-create",
            OpKind::BranchRename => "branch-rename",
            OpKind::BranchDelete => "branch-delete",
            OpKind::Checkout => "checkout",
            OpKind::StashPop => "stash-pop",
            OpKind::StashDrop => "stash-drop",
            OpKind::StashApply => "stash-apply",
            OpKind::TagCreate => "tag-create",
            OpKind::TagDelete => "tag-delete",
            OpKind::Reset => "reset",
            OpKind::FastForward => "fast-forward",
            OpKind::Merge => "merge",
            OpKind::Rebase => "rebase",
            OpKind::HistoryEdit => "history-edit",
            OpKind::CherryPick => "cherry-pick",
            OpKind::Revert => "revert",
            OpKind::MoveCommits => "move-commits",
            OpKind::Resolve => "resolve",
            OpKind::RestoreFile => "restore-file",
            OpKind::ApplyPatch => "apply-patch",
            OpKind::Stage => "stage",
            OpKind::Undo => "undo",
            OpKind::Restore => "restore",
        }
    }

    /// The kind with this stable name.
    pub fn from_name(name: &str) -> Option<OpKind> {
        OpKind::ALL.into_iter().find(|kind| kind.name() == name)
    }
}

/// Everything needed to undo one operation: the state before it and, once finished, after.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpRecord {
    /// What the operation was.
    pub kind: OpKind,
    /// For an [`OpKind::Undo`] entry, the kind whose effect it reversed (for an undo of an
    /// undo, the original kind again); `None` otherwise. Redo uses that kind's recipe.
    pub undoes: Option<OpKind>,
    /// When the capture was taken, in seconds since the Unix epoch.
    pub started_at: i64,
    /// `HEAD` before the operation.
    pub head_before: Head,
    /// `HEAD` after it; `None` until [`Repository::finish_capture`](crate::Repository::finish_capture).
    pub head_after: Option<Head>,
    /// The refs the operation could move, with their values before and after.
    pub refs: Vec<RefMove>,
    /// Index, working-tree, stash and settings state the operation could change.
    pub snapshots: Vec<Snapshot>,
    /// For an [`OpKind::Resolve`] record and the undo of one: the operation (and step) in
    /// progress when it was captured ([`OperationId::None`] for a conflict left by a stash
    /// or a checkout). [`Repository::plan_undo`](crate::Repository::plan_undo) refuses such a
    /// record once another operation, or none, is in progress, so a resolution is never undone
    /// outside the merge, rebase step or pick it belonged to. `None` for every other kind,
    /// and for a resolution recorded by a build that did not store it (never undone).
    pub made_in: Option<OperationId>,
}

impl OpRecord {
    /// The kind whose recipe undoes this record: [`OpRecord::undoes`] for an undo entry,
    /// [`OpRecord::kind`] otherwise.
    pub fn recipe_kind(&self) -> OpKind {
        self.undoes
            .filter(|_| self.kind == OpKind::Undo)
            .unwrap_or(self.kind)
    }

    /// Whether [`Repository::finish_capture`](crate::Repository::finish_capture) has run.
    pub fn is_finished(&self) -> bool {
        self.head_after.is_some()
    }
}

/// One ref's value before and after an operation. `None` means the ref did not exist (or,
/// for `after`, that the capture is not finished yet; see [`OpRecord::is_finished`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefMove {
    /// The full ref name (`refs/heads/main`).
    pub name: BString,
    /// The object it pointed at before (unpeeled: an annotated tag's object, not its commit).
    pub before: Option<Oid>,
    /// The object it points at after.
    pub after: Option<Oid>,
}

/// State besides refs that an operation can change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Snapshot {
    /// One path's index entries and working-tree content.
    Path(PathSnapshot),
    /// The whole stash list.
    Stashes {
        /// The list before, newest first.
        before: Vec<StashEntry>,
        /// The list after; `None` until the capture is finished.
        after: Option<Vec<StashEntry>>,
    },
    /// A branch's `branch.<name>.*` settings in the repository's config, before.
    BranchConfig {
        /// The short branch name.
        branch: BString,
        /// `(variable, value)` pairs in file order (`("remote", "origin")`), empty when the
        /// branch had none.
        entries: Vec<(BString, BString)>,
    },
}

/// A path's state before and after an operation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathSnapshot {
    /// The path relative to the working directory.
    pub path: BString,
    /// The state before. Working-tree content is stored as blob objects.
    pub before: PathState,
    /// The state after; `None` until the capture is finished. Content is identified by
    /// hash only (not stored), since it is still in the working tree.
    pub after: Option<PathState>,
}

/// What the index and the working tree hold for one path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathState {
    /// The index entries for the path: none when untracked, one at stage 0 normally, up to
    /// three (stages 1–3) during a conflict.
    pub index: Vec<IndexEntry>,
    /// The file in the working tree.
    pub worktree: WorktreeState,
}

/// One index entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IndexEntry {
    /// The git mode (`0o100644`, `0o100755`, `0o120000`, `0o160000`).
    pub mode: u32,
    /// The blob (or, for a submodule, commit) id.
    pub oid: Oid,
    /// 0 normally; 1, 2 and 3 for the base, ours and theirs of a conflict.
    pub stage: u8,
}

/// A path's working-tree state, as far as undo needs it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorktreeState {
    /// Nothing at the path.
    Missing,
    /// The file is what checking out its stage-0 index entry produces (it has no unstaged
    /// changes). Restored with `git checkout-index`, so filters such as LFS apply and large
    /// unchanged files are never copied into the object database.
    MatchesIndex,
    /// A file or symbolic link whose raw bytes (or link target) are the blob `oid`.
    File {
        /// `0o100644`, `0o100755` or `0o120000`.
        mode: u32,
        /// The blob holding the exact bytes, unfiltered.
        oid: Oid,
    },
    /// A directory: a submodule or a nested repository. Undo never touches its content.
    Directory,
    /// Not looked at: the record is about the index alone ([`OpKind::Stage`]). Undo neither
    /// compares the file with anything nor writes it.
    Unrecorded,
    /// Nothing at the path because a sparse checkout leaves the file out; the index has it,
    /// and git does not count it as deleted. Undo takes the file off the disk again.
    LeftOut,
}

/// One stash entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StashEntry {
    /// The stash commit.
    pub oid: Oid,
    /// Its reflog message ("On main: message"), restored verbatim.
    pub message: BString,
}
