//! Undo and redo over the operation log.
//!
//! # Recording
//!
//! Before a destructive job runs, the write queue calls [`start_record`]: capture the state the
//! job may change, store the record ([`DataDb::record_op`]) and keep its objects alive
//! (`refs/lycoris/oplog/<id>`). If any step fails the job does not run. After the job,
//! whether it succeeded or failed, [`finish_record`] adds the state after it and updates the
//! entry in place ([`DataDb::update_op`], same id), or drops the entry when the job changed nothing
//! (a commit its hook rejected, a failure before any change). A job that failed halfway (a
//! discard that stopped after some files) so keeps an entry that undoes what it did.
//!
//! # Operations that stop
//!
//! A merge, rebase, history edit, cherry-pick, revert or applied mailbox can stop halfway (a conflict, an
//! `edit` step) and leave git's operation in progress. Its entry is then *held*: it stays
//! stored with only the state before, and the write queue finishes it after the job that
//! ends the operation, whatever that job was (Continue, Skip, a terminal command noticed
//! before the next job). Undo then takes the whole operation back in one step, to where the
//! branch was before it started. The finished entry is stored again as the newest entry, so
//! it is what `Ctrl+Z` takes even when other jobs were recorded while the operation was
//! stopped. When the operation ends where it began (Abort), the entry changed nothing and is
//! dropped. Only one entry is held per repository, and only by a job that started with no
//! operation in progress: Continue and Skip do not record an entry of their own while one is
//! held ([`RepositoryModel::holds_operation_entry`]).
//!
//! A resolution recorded while an operation is stopped ([`OpKind::Resolve`]: Use ours, Use
//! theirs, Delete, Mark resolved, a save in the conflict editor) changes only paths, so the
//! engine undoes it mid-operation, putting the conflicted file back. It belongs to the
//! operation, or to its step: once the operation ends (Continue made its result part of the
//! operation's own entry, Abort took the file back) or moves to another step (a rebase's next
//! commit, a cherry-pick's next pick), the resolution could never be undone again and would
//! stand in front of every older entry, so `settle` drops it, with the undo of it waiting on
//! the redo stack. The step is told by the operation's identity ([`OperationId`]: its heads,
//! `onto` and step, or commit; not the reworded message), not by `HEAD`, which stays put when
//! git drops a step that became empty.
//!
//! The record itself names the operation it was made in ([`OpRecord::made_in`]), so this holds
//! across restarts too: the engine refuses to undo a resolution once its operation is no
//! longer in progress ([`UndoBlocked::OperationEnded`]), and Undo and Redo then forget that
//! entry and go on to the next one, so a resolution from an earlier session neither writes
//! conflict stages into a repository whose operation ended nor stands in front of older
//! entries.
//!
//! The held entry needs no extra storage to survive a restart: it is the newest unfinished
//! entry of one of those kinds whose `HEAD` before matches the commit git recorded as the
//! operation's start (`Repository::operation_origin`), or, for "Amend into an older commit",
//! whose `HEAD` before is the parent of the `fixup!` commit git recorded (that operation
//! commits the fixup before the rebase starts). The model looks for it when the repository
//! opens and before its first job.
//!
//! An unfinished entry that no operation holds once none is in progress (an *orphan*: the
//! app crashed or quit while it ran, and the operation was then finished or aborted with no
//! model holding the entry) can never be finished. Undo answers
//! [`UndoBlocked::Unfinished`] for it once and forgets it, so it never stands in front of
//! older entries; the repository's reflog still has the states it moved through.
//!
//! # Stage actions
//!
//! Staging and unstaging are recorded too ([`OpKind::Stage`], a job marked
//! [`Job::staging`](crate::Job::staging)), but never at the price of the destructive kinds:
//! staging is the most frequent write there is, and it loses nothing.
//!
//! - Before the job, [`start_record`] only reads the index into memory (no git process, no
//!   database write). After it, [`finish_record`] compares the index with that picture and
//!   stores the finished entry, or nothing when the index is as it was. A failure on either
//!   side leaves the action without an entry; it never stops the action.
//! - The entry gets keep-alive refs only when the action replaced content that the index
//!   alone held (an unstage, a restage). A plain stage starts no git process for recording.
//! - Stage actions the user made within [`STAGE_FOLD_WINDOW`] of each other on the same paths
//!   *fold* into one entry, which leads from the index before the first to the index after
//!   the last: staging a file line by line is one `Ctrl+Z`. Only the newest entry is folded
//!   into, and only when it left those paths exactly as the next action found them. A fold
//!   that ends where it began (staged, then unstaged again) leaves nothing to undo, and the
//!   entry is dropped.
//! - Undo writes back index entries only, and refuses when one of the entry's paths is
//!   staged differently now ([`UndoBlocked::StagedSince`]): something staged, unstaged or
//!   committed it outside Lycoris, or without a record ("Stage new changes"). Nothing in the
//!   log can bring that back, so the entry is forgotten once it refused, like an orphan, and
//!   the next press reaches the older entries.
//!
//! # Undo and redo
//!
//! Each runs as a job in the repository's write queue, so it waits for the jobs before it.
//!
//! - **Undo** (`Ctrl+Z`) takes the newest entry that is an operation (or a redo made in this
//!   session), asks the engine for a plan (`plan_undo`), records an [`OpKind::Undo`] entry first,
//!   runs the plan and deletes the undone entry: its effect now lives, reversed, in the undo
//!   entry. The undo entry goes on the redo stack.
//! - An undo that would move a branch back past commits its upstream already has (a commit,
//!   amend, merge, rebase, history edit, cherry-pick or revert that was pushed) changes nothing
//!   and answers [`UndoOutcome::Pushed`]: the app asks first, and
//!   [`RepositoryModel::undo_pushed`] undoes locally anyway (the next push must force).
//! - **Redo** (`Ctrl+Shift+Z`) undoes the newest undo entry on the redo stack the same way; the
//!   resulting entry is an ordinary operation again, so `Ctrl+Z` undoes the redo.
//! - A new operation clears the redo stack and deletes its entries. The redo stack lives for the
//!   session: undo entries left from an earlier run are neither undone nor redone.
//! - The engine refuses ([`UndoBlocked`]) when the repository moved on since the entry
//!   (`HEAD`, a recorded ref or path changed outside Lycoris), when local changes are in the way
//!   or an operation is in progress; the refusal is an outcome with its reason, shown as a
//!   notice, and nothing changes. Undo never forces.
//!
//! # Jumps and the undo history
//!
//! [`RepositoryModel::restore_to`] ("Restore to before this" in the undo history) undoes an
//! entry and every operation after it, newest first, in one job. It is all or nothing: when
//! any step is refused, the steps already taken are put back and the outcome names the entry
//! that refused. What it stores is **one** entry of kind [`OpKind::Restore`], a *jump*: the
//! reversal of every step, kept together (`OpRecord::encode_chain`). It is an operation like
//! any other, so it stays undoable after a restart. `Ctrl+Z` takes the whole jump back (the
//! steps' reversals undone in reverse order, again all or nothing), which leaves a jump on
//! the redo stack, so `Ctrl+Shift+Z` jumps again. Any step that would drop pushed commits makes the
//! jump answer [`RestoreOutcome::Pushed`] first, like a single undo.
//!
//! The history itself ([`RepositoryModel::undo_history`]) is kept in memory: read from the
//! data database when the repository opens and again, inside the job, whenever a job
//! changes the log. Showing it reads nothing. A finished entry stays as it is (but for a
//! stage action folding into it), so each record, megabytes for an action on thousands of
//! files, is read and decoded once per session, not again after every job.
//!
//! Its "pushed" marks cost git calls (each branch's upstream and which tips it reaches:
//! about 10 ms on a 56k-commit repository), so they are worked out only while something
//! wants them ([`RepositoryModel::want_undo_marks`]: the history panel, while open). The
//! other jobs read only the database rows and leave the marks stale; the first want after
//! that reads them once, as a quiet job. The undo itself never relies on the marks: it asks
//! git again ([`UndoOutcome::Pushed`]).
//!
//! # Threading
//!
//! The recording helpers block on git and SQLite and run inside jobs on the background
//! executor. The redo stack is shared with those jobs behind a lock that is never held across
//! I/O; jobs of one repository run one at a time, so they never interleave on it.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use gpui::{Context, Task};
use lycoris_git::{
    CaptureScope, Head, IndexCapture, Oid, OpKind, OpRecord, Operation, OperationId, RefMove,
    Repository, Snapshot, UndoBlocked,
};
use lycoris_store::{DataDb, NewOplogEntry, OplogEntry, OplogId, RepoId};
use parking_lot::Mutex;

use crate::jobs::Capture;
use crate::write_queue::Spec;
use crate::{JobError, JobKind, JobOutcome, NewNotice, RecordError, RepositoryModel};

/// How many recent entries undo looks through for its target.
const SEARCH_DEPTH: usize = 64;

/// How many entries the undo history keeps in memory and a jump may cross.
pub const HISTORY_DEPTH: usize = 200;

/// Stage actions on the same paths that the user made no further apart than this become one
/// undo entry (module docs, "Stage actions").
pub const STAGE_FOLD_WINDOW: Duration = Duration::from_secs(2);

/// One operation in the undo history, newest first in [`RepositoryModel::undo_history`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UndoHistoryEntry {
    /// The entry; [`RepositoryModel::restore_to`] takes it.
    pub id: OplogId,
    /// What the operation was: [`OpKind::Restore`] for a jump ("Restore to before this"),
    /// [`OpKind::Undo`] for a redo made in this session.
    pub kind: OpKind,
    /// For a redo, the kind that was done again ([`OpKind::Restore`] for a jump).
    pub redid: Option<OpKind>,
    /// How many operations a jump took back; 1 for everything else.
    pub steps: usize,
    /// When the operation started.
    pub recorded_at: DateTime<Utc>,
    /// The branch `HEAD` was on after the operation, for display; `None` when detached.
    pub branch: Option<String>,
    /// `HEAD`'s commit before the operation.
    pub head_before: Option<Oid>,
    /// `HEAD`'s commit after it.
    pub head_after: Option<Oid>,
    /// Whether undoing it would drop commits the branch's upstream already has.
    pub pushed: bool,
}

/// What [`RepositoryModel::restore_to`] did.
#[derive(Debug)]
pub enum RestoreOutcome {
    /// The repository is as it was before the chosen entry.
    Restored {
        /// The jump's entry: `Ctrl+Z` takes the whole jump back.
        entry: OplogId,
        /// How many operations were taken back.
        steps: usize,
    },
    /// An entry on the way refused; nothing changed (steps already taken were put back).
    Blocked {
        /// The entry that refused.
        entry: OplogId,
        /// Its kind.
        kind: OpKind,
        /// Why.
        reason: UndoBlocked,
    },
    /// Nothing changed: the jump would drop commits the branch's upstream already has. Ask,
    /// then call [`RepositoryModel::restore_to_pushed`].
    Pushed,
    /// The entry is not in the history any more; nothing changed.
    Gone,
}

/// What an undo or redo did.
#[derive(Debug)]
pub enum UndoOutcome {
    /// The operation was reversed.
    Undone {
        /// The kind of operation whose effect was reversed (for a redo, the original kind).
        kind: OpKind,
        /// The entry recorded for the reversal: redo undoes it.
        entry: OplogId,
    },
    /// The engine refused, with the reason to show; nothing changed.
    Blocked(UndoBlocked),
    /// Nothing changed: undoing would drop commits the branch's upstream already has, so the
    /// next push would need a force push. Ask, then call
    /// [`RepositoryModel::undo_pushed`] to undo locally anyway.
    Pushed {
        /// The kind of operation that would be undone.
        kind: OpKind,
    },
    /// There was nothing to undo or redo.
    Nothing,
}

/// The session's redo stack and the redo entries `Ctrl+Z` may undo, shared with the jobs that
/// change them.
#[derive(Clone, Debug, Default)]
pub(crate) struct UndoService {
    state: Arc<Mutex<UndoState>>,
}

#[derive(Debug, Default)]
struct UndoState {
    /// The undo history as last read (module docs), newest first.
    history: Arc<Vec<UndoHistoryEntry>>,
    /// What the history shows of each finished entry, so a record is decoded once: a finished
    /// entry never changes, except by a stage action folding into it, which forgets it here.
    summaries: HashMap<OplogId, Arc<Summary>>,
    /// How many times the history was read from the data database.
    history_reads: Arc<AtomicUsize>,
    /// Undo entries made by `Ctrl+Z`, oldest first; redo takes the last.
    redo: Vec<OplogId>,
    /// Entries made by redo in this session: operations again, so `Ctrl+Z` undoes them.
    redone: HashSet<OplogId>,
    /// The entry of the operation in progress, finished once it ends (module docs).
    held: Held,
    /// The resolutions recorded during the operation in progress (and the undos and redos of
    /// them), each with the operation (and step) it was made in: dropped once that is no
    /// longer the operation in progress (module docs).
    resolutions: Vec<(OplogId, OperationId)>,
    /// The entry of the last stage action recorded, and when the user made that action:
    /// the next one made within [`STAGE_FOLD_WINDOW`] may fold into it (module docs).
    last_stage: Option<(OplogId, Instant)>,
    /// How many want the "pushed" marks kept current (module docs).
    marks_wanted: usize,
    /// The marks were left out by the last read.
    marks_stale: bool,
}

/// What the undo history shows of one finished entry, whatever the session's redo stack, the
/// operation in progress and the upstreams say about it ([`refresh_history`] adds those).
#[derive(Debug)]
struct Summary {
    /// The row, not marked pushed, and `redid` set when the entry is an undo.
    row: UndoHistoryEntry,
    /// The entry is a resolution, made in the operation `made_in`.
    resolution: bool,
    /// The operation a resolution was made in, when its record has it.
    made_in: Option<OperationId>,
    /// The branches undoing the entry moves back ([`moved_branches`]), over every step.
    rewinds: Vec<(String, Oid, Option<Oid>)>,
}

impl Summary {
    /// Reads `entry`; `None` when its record cannot be read, or is unfinished: the operation
    /// in progress (held), or one a crash interrupted.
    fn read(entry: &OplogEntry) -> Option<Summary> {
        let steps = OpRecord::decode_chain(&entry.record).ok()?;
        let (first, last) = (steps.first()?, steps.last()?);
        let head_after = last.head_after.as_ref()?;
        let jump = steps.len() > 1;
        Some(Summary {
            row: UndoHistoryEntry {
                id: entry.id,
                kind: OpKind::from_name(&entry.kind).unwrap_or(OpKind::Undo),
                redid: (entry.kind == OpKind::Undo.name()).then(|| {
                    if jump {
                        OpKind::Restore
                    } else {
                        last.recipe_kind()
                    }
                }),
                steps: steps.len(),
                recorded_at: entry.recorded_at,
                branch: head_after.branch_name().map(ToString::to_string),
                head_before: first.head_before.oid(),
                head_after: head_after.oid(),
                pushed: false,
            },
            resolution: !jump && last.recipe_kind() == OpKind::Resolve,
            made_in: last.made_in.clone(),
            // Every step a Ctrl+Z would take back: one, or each step of a jump, which
            // `reverse_jump` checks one by one.
            rewinds: steps
                .iter()
                .filter(|step| REWINDS.contains(&step.recipe_kind()))
                .flat_map(moved_branches)
                .collect(),
        })
    }
}

/// Whether an entry is held for an operation in progress.
#[derive(Clone, Debug, Default)]
enum Held {
    /// Not looked up yet in this session (the entry may be stored from an earlier run).
    #[default]
    Unknown,
    /// No entry is held.
    Nothing,
    /// This entry, stored with only the state before (boxed: the other kinds are empty).
    Entry(Box<Recorded>),
}

/// The kinds whose undo moves the branch back past commits it made, which the upstream may
/// already have: undoing one of those after a push means the next push must force.
const REWINDS: [OpKind; 8] = [
    OpKind::Commit,
    OpKind::Amend,
    OpKind::Merge,
    OpKind::Rebase,
    OpKind::HistoryEdit,
    OpKind::CherryPick,
    OpKind::Revert,
    OpKind::ApplyPatch,
];

/// The kinds whose operation can stop halfway with an operation in progress. An amend is
/// among them since "Amend with staged changes" on an older commit replays the commits
/// above it, which can conflict, and so is applying a patch, since `git am` stops on a patch
/// that does not apply.
const STOPPABLE: [OpKind; 7] = [
    OpKind::Merge,
    OpKind::Rebase,
    OpKind::HistoryEdit,
    OpKind::CherryPick,
    OpKind::Revert,
    OpKind::Amend,
    OpKind::ApplyPatch,
];

impl UndoService {
    /// Whether [`settle`] has anything to do: an entry is held, none was looked up yet, or
    /// resolutions of the operation in progress are tracked.
    pub(crate) fn needs_settle(&self) -> bool {
        let state = self.state.lock();
        !matches!(state.held, Held::Nothing) || !state.resolutions.is_empty()
    }
}

/// What [`start_record`] made for a job, handed to [`finish_record`] after it.
#[derive(Debug)]
pub(crate) enum Started {
    /// An entry stored before the job ran.
    Stored(Recorded),
    /// A stage action (module docs): nothing is stored yet.
    Staging {
        /// The index before the action (boxed: it is far larger than a stored entry);
        /// `None` when it could not be read, and the action runs unrecorded.
        picture: Option<Box<IndexCapture>>,
        /// When the user made the action.
        at: Option<Instant>,
    },
}

/// An oplog entry stored before its job ran.
#[derive(Clone, Debug)]
pub(crate) struct Recorded {
    id: OplogId,
    record: OpRecord,
    /// Whether an operation was already in progress when the job started.
    in_operation: bool,
}

impl RepositoryModel {
    /// Undoes the newest operation (`Ctrl+Z`). Queued behind this repository's jobs. When the
    /// branch's upstream already has the commits the undo would drop, nothing changes and the
    /// outcome is [`UndoOutcome::Pushed`], so the caller can ask first.
    pub fn undo(
        &mut self,
        cx: &mut Context<'_, Self>,
    ) -> Task<Result<JobOutcome<UndoOutcome>, JobError>> {
        self.reverse(Direction::Undo, false, cx)
    }

    /// Undoes the newest operation even when its commits were pushed: the answer to an
    /// [`UndoOutcome::Pushed`] ("Undo locally"). The next push then needs a force push.
    /// Queued behind this repository's jobs.
    pub fn undo_pushed(
        &mut self,
        cx: &mut Context<'_, Self>,
    ) -> Task<Result<JobOutcome<UndoOutcome>, JobError>> {
        self.reverse(Direction::Undo, true, cx)
    }

    /// Redoes the newest undo of this session (`Ctrl+Shift+Z`). Queued behind this
    /// repository's jobs.
    pub fn redo(
        &mut self,
        cx: &mut Context<'_, Self>,
    ) -> Task<Result<JobOutcome<UndoOutcome>, JobError>> {
        self.reverse(Direction::Redo, true, cx)
    }

    /// Whether an undo of this session can be redone.
    pub fn can_redo(&self) -> bool {
        !self.undo.state.lock().redo.is_empty()
    }

    /// The operations `Ctrl+Z` can reach, newest first (at most [`HISTORY_DEPTH`]), from
    /// memory: read when the repository opened and after every job that changed the log.
    pub fn undo_history(&self) -> Arc<Vec<UndoHistoryEntry>> {
        Arc::clone(&self.undo.state.lock().history)
    }

    /// Asks for the undo history's "pushed" marks to be kept current (`true`) or no longer
    /// (`false`; one per earlier `true`). The first want after jobs left them stale reads
    /// them once, as a quiet job queued behind this repository's jobs (module docs).
    pub fn want_undo_marks(&mut self, wanted: bool, cx: &mut Context<'_, Self>) {
        let read = {
            let mut state = self.undo.state.lock();
            if wanted {
                state.marks_wanted += 1;
            } else {
                state.marks_wanted = state.marks_wanted.saturating_sub(1);
            }
            wanted && state.marks_wanted == 1 && state.marks_stale
        };
        if !read {
            return;
        }
        let (db, repo, undo) = (Arc::clone(&self.services.db), self.id, self.undo.clone());
        let spec = Spec {
            kind: JobKind::Local,
            label: "Reading the undo history".into(),
            capture: None,
            quiet: true,
            refresh: crate::jobs::DEFAULT_REFRESH,
            beside: false,
            waits_for_fetch: false,
            cancellable: false,
            retry: None,
        };
        self.push(
            spec,
            move |context| {
                refresh_history(context.repository, &db, repo, &undo);
                Ok::<_, JobError>(())
            },
            cx,
        )
        .detach();
    }

    /// How many times the undo history was read from the data database (a test's counter:
    /// showing the history must not add to it).
    pub fn undo_history_reads(&self) -> usize {
        self.undo.state.lock().history_reads.load(Ordering::Relaxed)
    }

    /// Takes back `entry` and every operation after it, newest first, as one job and one
    /// stored entry (module docs, "Jumps"). All or nothing. Queued behind this repository's
    /// jobs. When a step would drop commits the upstream has, nothing changes and the
    /// outcome is [`RestoreOutcome::Pushed`], so the caller can ask first.
    pub fn restore_to(
        &mut self,
        entry: OplogId,
        cx: &mut Context<'_, Self>,
    ) -> Task<Result<JobOutcome<RestoreOutcome>, JobError>> {
        self.restore(entry, false, cx)
    }

    /// [`restore_to`](Self::restore_to) even when pushed commits are dropped: the answer to
    /// [`RestoreOutcome::Pushed`]. The next push then needs a force push.
    pub fn restore_to_pushed(
        &mut self,
        entry: OplogId,
        cx: &mut Context<'_, Self>,
    ) -> Task<Result<JobOutcome<RestoreOutcome>, JobError>> {
        self.restore(entry, true, cx)
    }

    fn restore(
        &mut self,
        entry: OplogId,
        allow_pushed: bool,
        cx: &mut Context<'_, Self>,
    ) -> Task<Result<JobOutcome<RestoreOutcome>, JobError>> {
        let (db, repo, undo) = (Arc::clone(&self.services.db), self.id, self.undo.clone());
        self.enqueue_internal("Restoring", cx, move |context| {
            let outcome = restore(context.repository, &db, repo, &undo, entry, allow_pushed);
            refresh_history(context.repository, &db, repo, &undo);
            outcome
        })
    }

    /// Whether the operation in progress has its entry held (module docs): the job that
    /// started it was recorded, and finishing the operation completes that entry. Continue
    /// and Skip record an entry of their own only when this is `false` (an operation started
    /// in a terminal). Known once the repository has opened.
    pub fn holds_operation_entry(&self) -> bool {
        matches!(self.undo.state.lock().held, Held::Entry(_))
    }

    /// Deletes this repository's undo history: the entries and their refs ("Clear undo
    /// history" in Settings). Queued behind this repository's jobs.
    pub fn clear_undo_history(
        &mut self,
        cx: &mut Context<'_, Self>,
    ) -> Task<Result<JobOutcome, JobError>> {
        let (db, repo, undo) = (Arc::clone(&self.services.db), self.id, self.undo.clone());
        self.enqueue_internal("Clearing undo history", cx, move |context| {
            db.clear_oplog(repo)
                .map_err(|error| JobError::Record(RecordError::Store(error)))?;
            context
                .repository
                .clear_oplog_refs()
                .map_err(|error| JobError::Record(RecordError::Git(error)))?;
            let (reads, marks_wanted) = {
                let state = undo.state.lock();
                (Arc::clone(&state.history_reads), state.marks_wanted)
            };
            *undo.state.lock() = UndoState {
                held: Held::Nothing,
                history_reads: reads,
                marks_wanted,
                ..UndoState::default()
            };
            Ok(())
        })
    }

    fn reverse(
        &mut self,
        direction: Direction,
        allow_pushed: bool,
        cx: &mut Context<'_, Self>,
    ) -> Task<Result<JobOutcome<UndoOutcome>, JobError>> {
        let (db, repo, undo) = (Arc::clone(&self.services.db), self.id, self.undo.clone());
        let label = match direction {
            Direction::Undo => "Undoing",
            Direction::Redo => "Redoing",
        };
        let task = self.enqueue_internal(label, cx, move |context| {
            let outcome = reverse(
                context.repository,
                &db,
                repo,
                &undo,
                direction,
                allow_pushed,
            );
            refresh_history(context.repository, &db, repo, &undo);
            outcome
        });
        cx.spawn(async move |this, cx| {
            let outcome = task.await;
            if let Ok(JobOutcome {
                value: UndoOutcome::Blocked(blocked),
                ..
            }) = &outcome
            {
                this.update(cx, |model, cx| {
                    model.post(NewNotice::warning(blocked.to_string()), cx);
                })
                .ok();
            }
            outcome
        })
    }

    /// Queues a local job whose closure reports its own [`JobError`]s (store failures
    /// included).
    fn enqueue_internal<T: Send + 'static>(
        &mut self,
        label: &'static str,
        cx: &mut Context<'_, Self>,
        run: impl FnOnce(&crate::JobContext<'_>) -> Result<T, JobError> + Send + 'static,
    ) -> Task<Result<JobOutcome<T>, JobError>> {
        let spec = Spec {
            kind: JobKind::Local,
            label: label.into(),
            capture: None,
            quiet: false,
            refresh: crate::jobs::DEFAULT_REFRESH,
            beside: false,
            waits_for_fetch: false,
            cancellable: false,
            retry: None,
        };
        self.push(spec, run, cx)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Direction {
    Undo,
    Redo,
}

/// The undo or redo job; an undo that would drop pushed commits stops first unless
/// `allow_pushed`. Blocks.
fn reverse(
    repository: &Repository,
    db: &DataDb,
    repo: RepoId,
    undo: &UndoService,
    direction: Direction,
    allow_pushed: bool,
) -> Result<UndoOutcome, JobError> {
    let store = |error| JobError::Record(RecordError::Store(error));
    let git = |error| JobError::Record(RecordError::Git(error));
    let (redo, redone) = {
        let state = undo.state.lock();
        (state.redo.clone(), state.redone.clone())
    };
    let entries = db.oplog(repo, SEARCH_DEPTH).map_err(store)?;
    let candidates: Vec<OplogEntry> = match direction {
        Direction::Undo => entries
            .into_iter()
            .filter(|entry| entry.kind != OpKind::Undo.name() || redone.contains(&entry.id))
            .collect(),
        Direction::Redo => redo
            .iter()
            .rev()
            .map_while(|id| entries.iter().find(|entry| entry.id == *id).cloned())
            .collect(),
    };
    let mut found = None;
    for target in candidates {
        if matches!(&undo.state.lock().held, Held::Entry(held) if held.id == target.id) {
            return Ok(UndoOutcome::Blocked(UndoBlocked::OperationInProgress));
        }
        let mut steps = OpRecord::decode_chain(&target.record)
            .map_err(|error| JobError::Record(RecordError::Decode(error)))?;
        let record = match steps.pop() {
            Some(record) if steps.is_empty() => record,
            // A jump: its steps are taken back together, the last one made first.
            Some(last) => {
                steps.push(last);
                return reverse_jump(
                    repository,
                    db,
                    repo,
                    undo,
                    direction,
                    &target,
                    steps,
                    allow_pushed,
                );
            }
            None => continue,
        };
        match repository.plan_undo(&record) {
            Ok(plan) => {
                found = Some((target, record, plan));
                break;
            }
            // A resolution whose operation ended can never be undone (module docs): forget
            // it and take the next entry, so it never stands in front of older ones.
            Err(UndoBlocked::OperationEnded) => {
                forget_resolutions(repository, db, undo, &HashSet::from([target.id]))
                    .map_err(JobError::Record)?;
            }
            // A stage action whose paths are staged differently now (module docs): answer
            // why this press did nothing, once, and forget the entry, since nothing in the
            // log brings the index back and it would stand in front of the older ones.
            Err(blocked @ UndoBlocked::StagedSince { .. }) => {
                forget(repository, db, target.id).map_err(JobError::Record)?;
                let mut state = undo.state.lock();
                state.redo.retain(|id| *id != target.id);
                state.redone.remove(&target.id);
                return Ok(UndoOutcome::Blocked(blocked));
            }
            // An orphan (module docs): answer why this press did nothing, once, and forget
            // the entry so the next press reaches the older ones.
            Err(UndoBlocked::Unfinished)
                if repository
                    .operation()
                    .is_ok_and(|operation| operation == Operation::None) =>
            {
                tracing::warn!(entry = target.id.get(), kind = %target.kind,
                    "forgetting an unfinished undo entry no operation holds");
                forget(repository, db, target.id).map_err(JobError::Record)?;
                return Ok(UndoOutcome::Blocked(UndoBlocked::Unfinished));
            }
            Err(blocked) => return Ok(UndoOutcome::Blocked(blocked)),
        }
    }
    let Some((target, record, plan)) = found else {
        return Ok(UndoOutcome::Nothing);
    };
    if !allow_pushed && direction == Direction::Undo && drops_pushed_commits(repository, &record) {
        return Ok(UndoOutcome::Pushed {
            kind: record.recipe_kind(),
        });
    }

    let reversal = repository
        .capture(OpKind::Undo, &CaptureScope::undo_of(&record))
        .map_err(git)?;
    let recorded = store_record(repository, db, repo, reversal).map_err(JobError::Record)?;
    if let Err(error) = repository.run_undo(&plan) {
        keep_partial_reversal(repository, db, undo, recorded);
        return Err(JobError::from(error));
    }
    let Recorded {
        id,
        record: mut reversal,
        ..
    } = recorded;
    repository.finish_capture(&mut reversal).map_err(git)?;
    replace_record(repository, db, id, &reversal).map_err(JobError::Record)?;
    let entry = id;
    forget(repository, db, target.id).map_err(JobError::Record)?;

    let mut state = undo.state.lock();
    // The undo of a resolution of the operation in progress, or the redo of one, belongs to
    // the operation as the entry it replaces did.
    if let Some(tracked) = state
        .resolutions
        .iter_mut()
        .find(|(id, _)| *id == target.id)
    {
        tracked.0 = entry;
    }
    match direction {
        Direction::Undo => {
            state.redone.remove(&target.id);
            state.redo.push(entry);
        }
        Direction::Redo => {
            state.redo.retain(|id| *id != target.id);
            state.redone.insert(entry);
        }
    }
    Ok(UndoOutcome::Undone {
        kind: record.recipe_kind(),
        entry,
    })
}

/// Undoes the jump stored in `target` (`steps` in the order they were made): each step's
/// reversal is undone, the last one first, all or nothing, and the result is stored as a
/// jump again. Like a single undo, it first asks before dropping pushed commits unless
/// `allow_pushed`. Blocks.
fn reverse_jump(
    repository: &Repository,
    db: &DataDb,
    repo: RepoId,
    undo: &UndoService,
    direction: Direction,
    target: &OplogEntry,
    mut steps: Vec<OpRecord>,
    allow_pushed: bool,
) -> Result<UndoOutcome, JobError> {
    steps.reverse();
    if !allow_pushed
        && direction == Direction::Undo
        && let Some(record) = steps
            .iter()
            .find(|record| drops_pushed_commits(repository, record))
    {
        return Ok(UndoOutcome::Pushed {
            kind: record.recipe_kind(),
        });
    }
    let reversals = match run_chain(repository, &steps)? {
        Chain::Done { reversals, .. } => reversals,
        Chain::Blocked { reason, .. } => return Ok(UndoOutcome::Blocked(reason)),
    };
    if reversals.is_empty() {
        forget(repository, db, target.id).map_err(JobError::Record)?;
        return Ok(UndoOutcome::Nothing);
    }
    let entry = match store_jump(repository, db, repo, OpKind::Undo, &reversals) {
        Ok(entry) => entry,
        Err(error) => {
            // Nothing records the steps just taken: take them back, so the stored jump
            // still matches the repository.
            put_back(repository, &reversals)?;
            return Err(JobError::Record(error));
        }
    };
    forget(repository, db, target.id).map_err(JobError::Record)?;
    let mut state = undo.state.lock();
    match direction {
        Direction::Undo => {
            state.redone.remove(&target.id);
            state.redo.push(entry);
        }
        Direction::Redo => {
            state.redo.retain(|id| *id != target.id);
            state.redone.insert(entry);
        }
    }
    Ok(UndoOutcome::Undone {
        kind: OpKind::Restore,
        entry,
    })
}

/// What [`run_chain`] did.
enum Chain {
    /// Every record was undone (those whose operation had ended, `skipped`, aside): the
    /// finished reversals, in the order they were made.
    Done {
        reversals: Vec<OpRecord>,
        /// Indices into the chain of resolutions that can never be undone again.
        skipped: Vec<usize>,
    },
    /// The record at `index` refused; the steps before it were put back.
    Blocked { index: usize, reason: UndoBlocked },
}

/// Undoes `records` in order, all or nothing: when one refuses, the reversals already made
/// are undone again, newest first, so the repository is as it was. A resolution whose
/// operation ended is skipped (it can never be undone; module docs). Blocks.
///
/// A step whose capture fails (a locked index, an I/O error) stops the chain the same way:
/// the steps before it are put back before the error is returned.
///
/// If putting the steps back fails too, the error is returned and the repository is left
/// part-way; that takes a change from outside Lycoris between two steps of one job.
fn run_chain(repository: &Repository, records: &[OpRecord]) -> Result<Chain, JobError> {
    let git = |error| JobError::Record(RecordError::Git(error));
    let mut reversals: Vec<OpRecord> = Vec::with_capacity(records.len());
    let mut skipped = Vec::new();
    for (index, record) in records.iter().enumerate() {
        let plan = match repository.plan_undo(record) {
            Ok(plan) => plan,
            Err(UndoBlocked::OperationEnded) => {
                skipped.push(index);
                continue;
            }
            Err(reason) => {
                put_back(repository, &reversals)?;
                return Ok(Chain::Blocked { index, reason });
            }
        };
        let mut reversal = match repository.capture(OpKind::Undo, &CaptureScope::undo_of(record)) {
            Ok(reversal) => reversal,
            Err(error) => {
                put_back(repository, &reversals)?;
                return Err(git(error));
            }
        };
        let ran = repository.run_undo(&plan);
        if let Err(error) = repository.finish_capture(&mut reversal) {
            // An unfinished reversal cannot be planned, so this step is left to the error
            // the caller reports; the steps before it are put back.
            put_back(repository, &reversals)?;
            return Err(git(error));
        }
        reversals.push(reversal);
        if let Err(error) = ran {
            put_back(repository, &reversals)?;
            return Err(JobError::from(error));
        }
    }
    Ok(Chain::Done { reversals, skipped })
}

/// Undoes `reversals`, newest first: the way back out of a chain that stopped. Blocks.
fn put_back(repository: &Repository, reversals: &[OpRecord]) -> Result<(), JobError> {
    for reversal in reversals.iter().rev() {
        if changed_nothing(reversal) {
            continue;
        }
        let plan = repository
            .plan_undo(reversal)
            .map_err(|blocked| JobError::Record(RecordError::PutBack(blocked.to_string())))?;
        repository.run_undo(&plan).map_err(JobError::from)?;
    }
    Ok(())
}

/// Stores `reversals` as one jump entry of `kind` ([`OpKind::Restore`] for a jump the user
/// asked for, [`OpKind::Undo`] for the undo or redo of one) and keeps every object they name
/// alive. Blocks.
fn store_jump(
    repository: &Repository,
    db: &DataDb,
    repo: RepoId,
    kind: OpKind,
    reversals: &[OpRecord],
) -> Result<OplogId, RecordError> {
    let id = db
        .record_op(&NewOplogEntry {
            repo,
            kind: kind.name(),
            recorded_at: Utc::now(),
            record: &OpRecord::encode_chain(reversals),
        })
        .map_err(RecordError::Store)?;
    // One record naming everything the steps name: the keep-alive refs only collect ids.
    let Some(first) = reversals.first() else {
        return Ok(id);
    };
    let mut named = first.clone();
    for step in reversals.iter().skip(1) {
        named.refs.extend(step.refs.iter().cloned());
        named.snapshots.extend(step.snapshots.iter().cloned());
        // A detached `HEAD` a later step left or reached is named nowhere else: carry it
        // as a pseudo ref move so its commit is pinned too.
        let heads = std::iter::once(step.head_before.oid())
            .chain(std::iter::once(
                step.head_after.as_ref().and_then(Head::oid),
            ))
            .flatten();
        named.refs.extend(heads.map(|oid| RefMove {
            name: "HEAD".into(),
            before: Some(oid),
            after: None,
        }));
    }
    if let Err(error) = repository.keep_alive(id.get(), &named) {
        db.delete_op(id).ok();
        return Err(RecordError::Git(error));
    }
    Ok(id)
}

/// The restore job (module docs, "Jumps"). Blocks.
fn restore(
    repository: &Repository,
    db: &DataDb,
    repo: RepoId,
    undo: &UndoService,
    target: OplogId,
    allow_pushed: bool,
) -> Result<RestoreOutcome, JobError> {
    let store = |error| JobError::Record(RecordError::Store(error));
    let redone = undo.state.lock().redone.clone();
    let entries = db.oplog(repo, HISTORY_DEPTH).map_err(store)?;
    // The operations from the newest down to the chosen one.
    let mut span: Vec<OplogEntry> = Vec::new();
    let mut found = false;
    for entry in entries {
        if entry.kind == OpKind::Undo.name() && !redone.contains(&entry.id) {
            continue;
        }
        let last = entry.id == target;
        span.push(entry);
        if last {
            found = true;
            break;
        }
    }
    if !found {
        return Ok(RestoreOutcome::Gone);
    }
    // Every step of every entry, in the order to undo them; `owners` names each step's entry.
    let mut records = Vec::new();
    let mut owners = Vec::new();
    for entry in &span {
        if matches!(&undo.state.lock().held, Held::Entry(held) if held.id == entry.id) {
            return Ok(RestoreOutcome::Blocked {
                entry: entry.id,
                kind: OpKind::from_name(&entry.kind).unwrap_or(OpKind::Undo),
                reason: UndoBlocked::OperationInProgress,
            });
        }
        let mut steps = OpRecord::decode_chain(&entry.record)
            .map_err(|error| JobError::Record(RecordError::Decode(error)))?;
        // A jump's steps are undone last one first.
        steps.reverse();
        for step in steps {
            owners.push(entry.id);
            records.push(step);
        }
    }
    if !allow_pushed
        && records
            .iter()
            .any(|record| drops_pushed_commits(repository, record))
    {
        return Ok(RestoreOutcome::Pushed);
    }
    let (reversals, skipped) = match run_chain(repository, &records)? {
        Chain::Done { reversals, skipped } => (reversals, skipped),
        Chain::Blocked { index, reason } => {
            let entry = owners.get(index).copied().unwrap_or(target);
            let kind = span
                .iter()
                .find(|candidate| candidate.id == entry)
                .and_then(|candidate| OpKind::from_name(&candidate.kind))
                .unwrap_or(OpKind::Undo);
            return Ok(RestoreOutcome::Blocked {
                entry,
                kind,
                reason,
            });
        }
    };
    let stale: HashSet<OplogId> = skipped
        .iter()
        .filter_map(|index| owners.get(*index).copied())
        .collect();
    let steps = span.len() - stale.len();
    let jump = if reversals.is_empty() {
        None
    } else {
        match store_jump(repository, db, repo, OpKind::Restore, &reversals) {
            Ok(entry) => Some(entry),
            Err(error) => {
                // No entry undoes the steps just taken: take them back, so the entries
                // still in the history match the repository.
                put_back(repository, &reversals)?;
                return Err(JobError::Record(error));
            }
        }
    };
    for entry in &span {
        forget(repository, db, entry.id).map_err(JobError::Record)?;
    }
    clear_redo(repository, db, undo).map_err(JobError::Record)?;
    let mut state = undo.state.lock();
    for entry in &span {
        state.redone.remove(&entry.id);
        state.resolutions.retain(|(id, _)| *id != entry.id);
    }
    drop(state);
    match jump {
        Some(entry) => Ok(RestoreOutcome::Restored { entry, steps }),
        None => Ok(RestoreOutcome::Gone),
    }
}

/// Reads the undo history into memory (module docs): the operations `Ctrl+Z` can reach,
/// newest first, each marked when undoing it would drop pushed commits. Best effort: a
/// failed read keeps the list as it was. Blocks.
pub(crate) fn refresh_history(
    repository: &Repository,
    db: &DataDb,
    repo: RepoId,
    undo: &UndoService,
) {
    let (redone, reads, marks, mut known) = {
        let mut state = undo.state.lock();
        (
            state.redone.clone(),
            Arc::clone(&state.history_reads),
            state.marks_wanted > 0,
            std::mem::take(&mut state.summaries),
        )
    };
    reads.fetch_add(1, Ordering::Relaxed);
    let entries = match db.oplog_unless(repo, HISTORY_DEPTH, |id| known.contains_key(&id)) {
        Ok(entries) => entries,
        Err(error) => {
            tracing::warn!(%error, "couldn't read the undo history");
            return;
        }
    };
    let mut summaries = HashMap::with_capacity(entries.len());
    let mut history = Vec::new();
    let mut rewinds = Vec::new();
    // A resolution whose operation ended can never be undone (module docs); one left from
    // an earlier session is not tracked to be settled, so it is left out here.
    // Unread, every resolution is listed as before.
    let current = repository
        .operation()
        .ok()
        .map(|operation| operation.identity());
    for (id, entry) in entries {
        let summary = match entry {
            Some(entry) => Summary::read(&entry).map(Arc::new),
            None => known.remove(&id),
        };
        let Some(summary) = summary else {
            continue;
        };
        summaries.insert(id, Arc::clone(&summary));
        if summary.row.redid.is_some() && !redone.contains(&id) {
            continue;
        }
        if summary.resolution && current.is_some() && summary.made_in != current {
            continue;
        }
        for (branch, tip, before) in &summary.rewinds {
            rewinds.push((history.len(), branch.clone(), *tip, *before));
        }
        history.push(summary.row.clone());
    }
    // The marks only while wanted (module docs); otherwise they are left stale.
    if !marks {
        rewinds.clear();
    }
    // One read per branch answers for every entry that moved it: the tips that branch's
    // own upstream does not reach (not the current `HEAD`'s, which a switch changes).
    let mut branches: Vec<&str> = rewinds
        .iter()
        .map(|(_, branch, _, _)| branch.as_str())
        .collect();
    branches.sort_unstable();
    branches.dedup();
    for branch in branches {
        let Ok(Some(upstream)) = repository.resolve_commit(&format!("{branch}@{{upstream}}"))
        else {
            continue;
        };
        let moved: Vec<(usize, Oid, Option<Oid>)> = rewinds
            .iter()
            .filter(|(_, name, _, _)| name == branch)
            .map(|(index, _, tip, before)| (*index, *tip, *before))
            .collect();
        let tips: Vec<Oid> = moved.iter().map(|(_, tip, _)| *tip).collect();
        if let Ok(unpushed) = repository.not_reachable_from(&tips, upstream) {
            for (index, tip, before) in moved {
                // The rule of `drops_pushed_commits`: pushed, and not kept by the tip undo
                // returns the branch to.
                if let Some(entry) = history.get_mut(index)
                    && !unpushed.contains(&tip)
                    && !keeps(repository, tip, before)
                {
                    entry.pushed = true;
                }
            }
        }
    }
    let mut state = undo.state.lock();
    state.history = Arc::new(history);
    state.summaries = summaries;
    state.marks_stale = !marks;
}

/// Whether undoing `record` would move a branch back past commits that branch's own
/// upstream already has. Only for [`REWINDS`]. Every branch the record moved counts: the
/// branch `HEAD` was left on and each `refs/heads/*` it changed (a pick onto another
/// branch), each checked against `<branch>@{upstream}`, never the current `HEAD`'s, so a
/// branch switch since does not hide it. A branch drops pushed commits when its tip after
/// the operation is reachable from its upstream and is not already inside the tip undo
/// returns it to (undoing a step that only moved it forward drops nothing). A detached
/// `HEAD` or a branch without an upstream has nothing pushed. A failed lookup counts as not
/// pushed: the warning is advice, and the undo itself is still checked by the engine. Blocks.
fn drops_pushed_commits(repository: &Repository, record: &OpRecord) -> bool {
    if !REWINDS.contains(&record.recipe_kind()) {
        return false;
    }
    moved_branches(record)
        .into_iter()
        .any(|(branch, after, before)| {
            let Ok(Some(upstream)) = repository.resolve_commit(&format!("{branch}@{{upstream}}"))
            else {
                return false;
            };
            let pushed =
                matches!(repository.merge_base(after, upstream), Ok(Some(base)) if base == after);
            pushed && !keeps(repository, after, before)
        })
}

/// Whether undoing a step that left a branch at `after` keeps that commit: the tip undo
/// returns the branch to (`before`) contains it, so the step only moved the branch forward
/// and undoing it drops nothing. The one rule behind both [`drops_pushed_commits`] and the
/// undo history's marks. A failed lookup counts as not kept. Blocks.
fn keeps(repository: &Repository, after: Oid, before: Option<Oid>) -> bool {
    before.is_some_and(
        |before| matches!(repository.merge_base(after, before), Ok(Some(base)) if base == after),
    )
}

/// The branches `record` moved, as (short name, tip after, tip before): the branch `HEAD`
/// was left on, then every changed `refs/heads/*` not already listed. `before` is `None`
/// when the branch did not exist or its old tip is not recorded.
fn moved_branches(record: &OpRecord) -> Vec<(String, Oid, Option<Oid>)> {
    let mut moved: Vec<(String, Oid, Option<Oid>)> = Vec::new();
    if let Some(Head::Branch { name, oid }) = &record.head_after {
        let before = match &record.head_before {
            Head::Branch {
                name: earlier,
                oid: before,
            } if earlier == name => Some(*before),
            _ => record
                .refs
                .iter()
                .find(|moved| moved.name.strip_prefix(b"refs/heads/") == Some(name.as_slice()))
                .and_then(|moved| moved.before),
        };
        moved.push((name.to_string(), *oid, before));
    }
    for change in &record.refs {
        let (Some(branch), Some(after)) = (change.name.strip_prefix(b"refs/heads/"), change.after)
        else {
            continue;
        };
        if change.before == Some(after) {
            continue;
        }
        let branch = String::from_utf8_lossy(branch).into_owned();
        if moved.iter().any(|(name, ..)| *name == branch) {
            continue;
        }
        moved.push((branch, after, change.before));
    }
    moved
}

/// An undo or redo that failed part-way: its reversal is finished and kept when it changed
/// anything, so the next Ctrl+Z puts back what the failed run already changed (the partial
/// state is never left without a way back); a reversal that changed nothing is dropped.
/// Best effort: the failure itself is what the caller reports. Blocks.
fn keep_partial_reversal(
    repository: &Repository,
    db: &DataDb,
    undo: &UndoService,
    recorded: Recorded,
) {
    let Recorded { id, mut record, .. } = recorded;
    let kept = repository
        .finish_capture(&mut record)
        .map_err(RecordError::Git)
        .and_then(|()| {
            if changed_nothing(&record) {
                forget(repository, db, id)?;
                Ok(false)
            } else {
                replace_record(repository, db, id, &record)?;
                Ok(true)
            }
        });
    match kept {
        // Undoable like a redo: the next Ctrl+Z reverses it.
        Ok(true) => {
            undo.state.lock().redone.insert(id);
        }
        Ok(false) => {}
        Err(error) => {
            tracing::warn!(%error, "could not keep the record of a partial undo");
        }
    }
}

/// Captures and stores the entry for a destructive job before it runs. For a stage action
/// it only reads the index into memory, and never fails (module docs). Blocks.
pub(crate) fn start_record(
    repository: &Repository,
    db: &DataDb,
    repo: RepoId,
    capture: &Capture,
) -> Result<Started, RecordError> {
    if capture.kind == OpKind::Stage {
        let picture = repository
            .capture_index()
            .inspect_err(
                |error| tracing::warn!(%error, "couldn't read the index to record staging"),
            )
            .ok()
            .map(Box::new);
        return Ok(Started::Staging {
            picture,
            at: capture.staged_at,
        });
    }
    let in_operation = repository.operation().map_err(RecordError::Git)? != Operation::None;
    let record = repository
        .capture(capture.kind, &capture.scope)
        .map_err(RecordError::Git)?;
    let mut recorded = store_record(repository, db, repo, record)?;
    recorded.in_operation = in_operation;
    Ok(Started::Stored(recorded))
}

/// Completes the entry after its job ran (succeeded or failed) and updates it in place
/// ([`DataDb::update_op`]); returns its id, or `None` when the job changed nothing and the
/// entry was dropped, or when the job started an operation that stopped and the entry is
/// held until it ends (module docs). A kept or held entry clears the redo stack, and a kept
/// one is read into the in-memory undo history. A stage action is stored only now, or
/// folded into the entry before it (module docs). Blocks.
pub(crate) fn finish_record(
    repository: &Repository,
    db: &DataDb,
    repo: RepoId,
    undo: &UndoService,
    started: Started,
) -> Result<Option<OplogId>, RecordError> {
    let recorded = match started {
        Started::Stored(recorded) => recorded,
        Started::Staging { picture, at } => {
            return finish_staging(repository, db, repo, undo, picture, at);
        }
    };
    let stopped = !recorded.in_operation
        && repository.operation().map_err(RecordError::Git)? != Operation::None;
    if stopped && !matches!(undo.state.lock().held, Held::Entry(_)) {
        // Stored as it is, with only the state before; `settle` finishes it.
        undo.state.lock().held = Held::Entry(Box::new(recorded));
        clear_redo(repository, db, undo)?;
        return Ok(None);
    }
    let Recorded {
        id,
        mut record,
        in_operation,
    } = recorded;
    repository
        .finish_capture(&mut record)
        .map_err(RecordError::Git)?;
    if changed_nothing(&record) {
        forget(repository, db, id)?;
        return Ok(None);
    }
    replace_record(repository, db, id, &record)?;
    clear_redo(repository, db, undo)?;
    if in_operation && record.kind == OpKind::Resolve {
        let made_in = match &record.made_in {
            Some(made_in) => made_in.clone(),
            None => repository.operation().map_err(RecordError::Git)?.identity(),
        };
        undo.state.lock().resolutions.push((id, made_in));
    }
    refresh_history(repository, db, repo, undo);
    Ok(Some(id))
}

/// Stores the entry of the stage action that just ran, from the `picture` of the index taken
/// before it; returns its id, or `None` when the index is as it was, when the picture is
/// missing, or when the action folded into the entry before it and the two together changed
/// nothing (module docs, "Stage actions"). Blocks.
fn finish_staging(
    repository: &Repository,
    db: &DataDb,
    repo: RepoId,
    undo: &UndoService,
    picture: Option<Box<IndexCapture>>,
    at: Option<Instant>,
) -> Result<Option<OplogId>, RecordError> {
    let Some(picture) = picture else {
        return Ok(None);
    };
    let Some(record) = repository
        .finish_index_capture(*picture)
        .map_err(RecordError::Git)?
    else {
        return Ok(None);
    };
    match fold_stage(repository, db, repo, undo, &record, at)? {
        Fold::Apart => {}
        Fold::Into(id) => {
            refresh_history(repository, db, repo, undo);
            return Ok(Some(id));
        }
        Fold::Away => {
            refresh_history(repository, db, repo, undo);
            return Ok(None);
        }
    }
    let id = db
        .record_op(&NewOplogEntry {
            repo,
            kind: record.kind.name(),
            recorded_at: Utc::now(),
            record: &record.encode(),
        })
        .map_err(RecordError::Store)?;
    // Refs only for content the index alone held: a plain stage starts no git process here.
    let kept = repository
        .stage_needs_keep_alive(&record)
        .and_then(|needed| {
            if needed {
                repository.keep_alive(id.get(), &record)
            } else {
                Ok(())
            }
        });
    if let Err(error) = kept {
        db.delete_op(id).ok();
        return Err(RecordError::Git(error));
    }
    clear_redo(repository, db, undo)?;
    undo.state.lock().last_stage = at.map(|at| (id, at));
    refresh_history(repository, db, repo, undo);
    Ok(Some(id))
}

/// What [`fold_stage`] did with a stage action.
enum Fold {
    /// Nothing to fold into: the action gets an entry of its own.
    Apart,
    /// Folded into this entry, which now ends where the action ended.
    Into(OplogId),
    /// Folded, and the entry ended where it began: it was dropped, nothing is left to undo.
    Away,
}

/// Folds the stage action `record`, made at `at`, into the stage entry before it when the
/// two belong together (module docs): made within [`STAGE_FOLD_WINDOW`], that entry still the
/// newest in the log, the same paths, each left by the first as the second found it. The
/// entry then keeps its id and its "before" and takes this action's "after". Its keep-alive
/// refs stay as they are: its "before" is unchanged, and what it holds now is in the index.
/// Blocks.
fn fold_stage(
    repository: &Repository,
    db: &DataDb,
    repo: RepoId,
    undo: &UndoService,
    record: &OpRecord,
    at: Option<Instant>,
) -> Result<Fold, RecordError> {
    let last = undo.state.lock().last_stage;
    let (Some(at), Some((last, last_at))) = (at, last) else {
        return Ok(Fold::Apart);
    };
    if at.saturating_duration_since(last_at) > STAGE_FOLD_WINDOW {
        return Ok(Fold::Apart);
    }
    // Anything recorded, undone or redone since stands between the two actions.
    let newest = db.oplog(repo, 1).map_err(RecordError::Store)?;
    let Some(entry) = newest.first().filter(|entry| entry.id == last) else {
        return Ok(Fold::Apart);
    };
    let Ok(mut folded) = OpRecord::decode(&entry.record) else {
        return Ok(Fold::Apart);
    };
    if folded.kind != OpKind::Stage || !continues(&folded, record) {
        return Ok(Fold::Apart);
    }
    folded.head_after.clone_from(&record.head_after);
    for (earlier, later) in folded.snapshots.iter_mut().zip(&record.snapshots) {
        if let (Snapshot::Path(earlier), Snapshot::Path(later)) = (earlier, later) {
            earlier.after.clone_from(&later.after);
        }
    }
    if changed_nothing(&folded) {
        forget(repository, db, last)?;
        undo.state.lock().last_stage = None;
        return Ok(Fold::Away);
    }
    // The one change a finished entry ever sees.
    undo.state.lock().summaries.remove(&last);
    if !db
        .update_op(last, &folded.encode())
        .map_err(RecordError::Store)?
    {
        return Err(RecordError::Vanished);
    }
    undo.state.lock().last_stage = Some((last, at));
    Ok(Fold::Into(last))
}

/// Whether the stage action `later` took up exactly where `earlier` left off: the same
/// `HEAD`, the same paths in the same order, and every path found as `earlier` left it.
fn continues(earlier: &OpRecord, later: &OpRecord) -> bool {
    earlier.head_after.as_ref() == Some(&later.head_before)
        && earlier.snapshots.len() == later.snapshots.len()
        && earlier
            .snapshots
            .iter()
            .zip(&later.snapshots)
            .all(|pair| match pair {
                (Snapshot::Path(earlier), Snapshot::Path(later)) => {
                    earlier.path == later.path && earlier.after.as_ref() == Some(&later.before)
                }
                _ => false,
            })
}

/// Finishes the held entry once its operation has ended, before and after every job; returns
/// the finished entry's id, or `None` when nothing was held, the operation is still in
/// progress, or it ended where it began (the entry is dropped). Looks the held entry up first
/// when this session has not yet (module docs). Whatever it changes in the log is read into
/// the in-memory undo history. Blocks.
pub(crate) fn settle(
    repository: &Repository,
    db: &DataDb,
    repo: RepoId,
    undo: &UndoService,
) -> Result<Option<OplogId>, RecordError> {
    let tracked = undo.state.lock().resolutions.len();
    let settled = settle_held(repository, db, repo, undo);
    if matches!(settled, Ok(Some(_))) || undo.state.lock().resolutions.len() != tracked {
        refresh_history(repository, db, repo, undo);
    }
    settled
}

/// [`settle`] without the history refresh. Blocks.
fn settle_held(
    repository: &Repository,
    db: &DataDb,
    repo: RepoId,
    undo: &UndoService,
) -> Result<Option<OplogId>, RecordError> {
    drop_resolutions(repository, db, undo)?;
    let held = undo.state.lock().held.clone();
    let held = match held {
        Held::Nothing => return Ok(None),
        Held::Entry(held) => Some(*held),
        Held::Unknown => find_held(repository, db, repo)?,
    };
    let Some(held) = held else {
        undo.state.lock().held = Held::Nothing;
        return Ok(None);
    };
    if repository.operation().map_err(RecordError::Git)? != Operation::None {
        undo.state.lock().held = Held::Entry(Box::new(held));
        return Ok(None);
    }
    undo.state.lock().held = Held::Nothing;
    let Recorded { id, mut record, .. } = held;
    repository
        .finish_capture(&mut record)
        .map_err(RecordError::Git)?;
    if changed_nothing(&record) {
        forget(repository, db, id)?;
        return Ok(None);
    }
    // Stored again so it is the newest entry, then the old one goes (module docs).
    let finished = store_record(repository, db, repo, record)?;
    forget(repository, db, id)?;
    clear_redo(repository, db, undo)?;
    Ok(Some(finished.id))
}

/// Drops the tracked resolutions whose operation (or step) is no longer the one in progress
/// (module docs), with their place on the redo stack. Blocks.
fn drop_resolutions(
    repository: &Repository,
    db: &DataDb,
    undo: &UndoService,
) -> Result<(), RecordError> {
    let tracked = undo.state.lock().resolutions.clone();
    if tracked.is_empty() {
        return Ok(());
    }
    let current = repository.operation().map_err(RecordError::Git)?.identity();
    let stale: HashSet<OplogId> = tracked
        .into_iter()
        .filter(|(_, made_in)| *made_in != current)
        .map(|(id, _)| id)
        .collect();
    forget_resolutions(repository, db, undo, &stale)
}

/// Forgets the resolution entries `stale` (stored, tracked, and on the redo stack). Blocks.
fn forget_resolutions(
    repository: &Repository,
    db: &DataDb,
    undo: &UndoService,
    stale: &HashSet<OplogId>,
) -> Result<(), RecordError> {
    if stale.is_empty() {
        return Ok(());
    }
    {
        let mut state = undo.state.lock();
        state.resolutions.retain(|(id, _)| !stale.contains(id));
        state.redo.retain(|id| !stale.contains(id));
        state.redone.retain(|id| !stale.contains(id));
    }
    for id in stale {
        forget(repository, db, *id)?;
    }
    Ok(())
}

/// Loads the held entry if one is stored and the operation it began is still in progress;
/// sets the session's knowledge either way. Called when the repository opens. Blocks.
pub(crate) fn load_held(
    repository: &Repository,
    db: &DataDb,
    repo: RepoId,
    undo: &UndoService,
) -> Result<(), RecordError> {
    refresh_history(repository, db, repo, undo);
    if !matches!(undo.state.lock().held, Held::Unknown) {
        return Ok(());
    }
    let found = find_held(repository, db, repo)?;
    let mut state = undo.state.lock();
    // A job may have settled it meanwhile; what it learned is newer.
    if matches!(state.held, Held::Unknown) {
        state.held = found.map_or(Held::Nothing, |found| Held::Entry(Box::new(found)));
    }
    Ok(())
}

/// The stored entry of the operation in progress: the newest unfinished entry of a
/// [`STOPPABLE`] kind that started the operation git records ([`starts_operation`]). An entry
/// left unfinished by a crash during another operation does not match. Blocks.
fn find_held(
    repository: &Repository,
    db: &DataDb,
    repo: RepoId,
) -> Result<Option<Recorded>, RecordError> {
    let Some(origin) = repository.operation_origin().map_err(RecordError::Git)? else {
        return Ok(None);
    };
    let entries = db.oplog(repo, SEARCH_DEPTH).map_err(RecordError::Store)?;
    // Read once, and only if an amend entry asks for it.
    let mut fixup_parent: Option<Option<Oid>> = None;
    for entry in entries {
        if !STOPPABLE
            .iter()
            .any(|kind| kind.name() == entry.kind.as_str())
        {
            continue;
        }
        let Ok(record) = OpRecord::decode(&entry.record) else {
            continue;
        };
        if record.is_finished() {
            continue;
        }
        let parent = || *fixup_parent.get_or_insert_with(|| fixup_parent_of(repository, origin));
        if starts_operation(&record, origin, parent) {
            return Ok(Some(Recorded {
                id: entry.id,
                record,
                in_operation: false,
            }));
        }
    }
    Ok(None)
}

/// Whether unfinished `record` is the entry of the operation git says started at `origin`
/// (`Repository::operation_origin`): its `HEAD` before is `origin`; or, for
/// [`OpKind::Amend`], `origin` is a `fixup!` commit made on that `HEAD` (`fixup_parent`).
///
/// "Amend into an older commit" (`Repository::amend_older`) first commits the staged changes
/// as `fixup! <target>` and only then starts the rebase, so git records that commit as the
/// rebase's start, one commit above the entry's `HEAD` before. Without this, the entry would
/// not be found again after a restart, stay unfinished for good, and stand in front of every
/// older entry.
fn starts_operation(
    record: &OpRecord,
    origin: Oid,
    fixup_parent: impl FnOnce() -> Option<Oid>,
) -> bool {
    let before = record.head_before.oid();
    before == Some(origin) || (record.kind == OpKind::Amend && before == fixup_parent())
}

/// The first parent of `commit` when it is a `fixup!` commit (its subject starts with
/// `fixup! `, as `git commit --fixup` writes it), else `None`. Blocks.
fn fixup_parent_of(repository: &Repository, commit: Oid) -> Option<Oid> {
    let detail = repository.commit(commit).ok()?;
    if !detail.summary.starts_with(b"fixup! ") {
        return None;
    }
    detail.parents.first().copied()
}

/// Empties the redo stack and deletes its entries: a new operation makes them stale. Blocks.
fn clear_redo(repository: &Repository, db: &DataDb, undo: &UndoService) -> Result<(), RecordError> {
    let stale = std::mem::take(&mut undo.state.lock().redo);
    for entry in stale {
        forget(repository, db, entry)?;
    }
    Ok(())
}

/// Stores a record and keeps its objects alive. Blocks.
fn store_record(
    repository: &Repository,
    db: &DataDb,
    repo: RepoId,
    record: OpRecord,
) -> Result<Recorded, RecordError> {
    let id = db
        .record_op(&NewOplogEntry {
            repo,
            kind: record.kind.name(),
            recorded_at: Utc::now(),
            record: &record.encode(),
        })
        .map_err(RecordError::Store)?;
    if let Err(error) = repository.keep_alive(id.get(), &record) {
        db.delete_op(id).ok();
        return Err(RecordError::Git(error));
    }
    Ok(Recorded {
        id,
        record,
        in_operation: false,
    })
}

/// Stores the finished `record` in the entry `id` it was recorded as before its job, and keeps
/// the objects it names now alive. Updating in place means a failure leaves one entry, never
/// two. Blocks.
fn replace_record(
    repository: &Repository,
    db: &DataDb,
    id: OplogId,
    record: &OpRecord,
) -> Result<(), RecordError> {
    repository
        .keep_alive(id.get(), record)
        .map_err(RecordError::Git)?;
    if db
        .update_op(id, &record.encode())
        .map_err(RecordError::Store)?
    {
        return Ok(());
    }
    // The entry went away while its job ran (the repository was removed from the list).
    repository.release_oplog_ref(id.get()).ok();
    Err(RecordError::Vanished)
}

/// Deletes an entry and releases its refs. Blocks.
fn forget(repository: &Repository, db: &DataDb, id: OplogId) -> Result<(), RecordError> {
    db.delete_op(id).map_err(RecordError::Store)?;
    repository
        .release_oplog_ref(id.get())
        .map_err(RecordError::Git)
}

/// Whether a finished record shows no change at all: `HEAD`, every ref, every path and the
/// stash list are as before.
fn changed_nothing(record: &OpRecord) -> bool {
    record.head_after.as_ref() == Some(&record.head_before)
        && record.refs.iter().all(|moved| moved.before == moved.after)
        && record.snapshots.iter().all(|snapshot| match snapshot {
            Snapshot::Path(path) => path.after.as_ref() == Some(&path.before),
            Snapshot::Stashes { before, after } => after.as_ref() == Some(before),
            Snapshot::BranchConfig { .. } => true,
        })
}

#[cfg(test)]
mod tests {
    use lycoris_git::{CommitRequest, Discard, GitEnv, RepositoryOptions};
    use lycoris_store::Paths;
    use lycoris_testkit::TestRepo;

    use super::*;

    /// The history kept from what was read before is the history read anew, after every one of
    /// a random run of edits, stage actions (folding or not), commits, discards, undos, redos
    /// and jumps; and an entry that stays is decoded only once, however often the history is
    /// read.
    #[test]
    fn the_kept_history_equals_one_read_anew_and_decodes_an_entry_once() {
        // A fixed generator (xorshift): the same runs every time.
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        let mut below = |limit: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            usize::try_from(state % u64::try_from(limit).unwrap()).unwrap()
        };
        let mut kinds = HashSet::new();
        let mut folds = 0;
        for round in 0..2 {
            let fixture = TestRepo::script("write a.txt 0\nwrite b.txt 0\ncommit first");
            let options = RepositoryOptions {
                env: GitEnv::hermetic(fixture.home()),
                ..RepositoryOptions::default()
            };
            let repository = Repository::discover_with(fixture.path(), options).unwrap();
            let root = tempfile::tempdir().unwrap();
            let db = DataDb::open(&Paths::under(root.path())).unwrap();
            let repo = db.add_repo(fixture.path(), Utc::now()).unwrap();
            let undo = UndoService::default();
            undo.state.lock().held = Held::Nothing;
            let mut now = Instant::now();
            for step in 0..40 {
                let path = ["a.txt", "b.txt"][below(2)];
                let before = undo.state.lock().summaries.clone();
                let mut newest = db.oplog(repo, 1).unwrap().first().map(|entry| entry.id);
                let record = |kind: OpKind, scope, run: &dyn Fn()| {
                    let capture = Capture {
                        kind,
                        scope,
                        staged_at: (kind == OpKind::Stage).then_some(now),
                    };
                    let started = start_record(&repository, &db, repo, &capture).unwrap();
                    run();
                    finish_record(&repository, &db, repo, &undo, started).unwrap()
                };
                // The entry a stage action folded into, if one did.
                let mut folded = None;
                match below(9) {
                    0 | 1 => {
                        std::fs::write(fixture.path().join(path), format!("{round} {step}\n"))
                            .unwrap();
                        continue;
                    }
                    2..=4 => {
                        // Once or twice in a row, the second time often folding into the first.
                        for _ in 0..=below(2) {
                            let unstage = below(3) == 0;
                            let entry = record(OpKind::Stage, CaptureScope::new(), &|| {
                                let paths = [path.into()];
                                if unstage {
                                    repository.unstage(&paths).unwrap();
                                } else {
                                    repository.stage(&paths).unwrap();
                                }
                            });
                            if entry.is_some() && entry == newest {
                                folded = entry;
                            }
                            newest = entry.or(newest);
                        }
                    }
                    5 => {
                        let text = format!("commit {round} {step}\n");
                        std::fs::write(fixture.path().join(path), text).unwrap();
                        repository.stage(&[path.into()]).unwrap();
                        record(OpKind::Commit, CaptureScope::new(), &|| {
                            let request = CommitRequest {
                                message: format!("commit {step}"),
                                ..CommitRequest::default()
                            };
                            repository.create_commit(&request).unwrap();
                        });
                    }
                    6 => {
                        let what = Discard::All;
                        record(OpKind::Discard, CaptureScope::discard(&what), &|| {
                            repository.discard(&what).unwrap();
                        });
                    }
                    7 => {
                        let directions = [Direction::Undo, Direction::Redo];
                        for direction in &directions[..=below(2)] {
                            reverse(&repository, &db, repo, &undo, *direction, false).unwrap();
                        }
                        refresh_history(&repository, &db, repo, &undo);
                    }
                    _ => {
                        let history = undo.state.lock().history.clone();
                        if !history.is_empty() {
                            let target = history[below(history.len().min(4))].id;
                            restore(&repository, &db, repo, &undo, target, false).unwrap();
                            refresh_history(&repository, &db, repo, &undo);
                        }
                    }
                }
                // Some stage actions come too late to fold into the one before.
                now += [STAGE_FOLD_WINDOW / 4, STAGE_FOLD_WINDOW * 2][below(2)];

                let anew = UndoService::default();
                let kept = undo.state.lock();
                anew.state.lock().redone = kept.redone.clone();
                refresh_history(&repository, &db, repo, &anew);
                assert_eq!(
                    kept.history,
                    anew.state.lock().history,
                    "round {round}, step {step}"
                );
                kinds.extend(kept.history.iter().map(|row| (row.kind, row.redid)));
                folds += usize::from(folded.is_some());
                for (id, summary) in &kept.summaries {
                    if let Some(earlier) = before.get(id)
                        && folded != Some(*id)
                    {
                        assert!(Arc::ptr_eq(earlier, summary), "{id:?} was read twice");
                    }
                }
            }
        }
        // The runs did meet every kind of entry.
        for kind in [
            (OpKind::Stage, None),
            (OpKind::Commit, None),
            (OpKind::Discard, None),
            (OpKind::Restore, None),
        ] {
            assert!(kinds.contains(&kind), "{kind:?} in {kinds:?}");
        }
        assert!(kinds.iter().any(|(kind, _)| *kind == OpKind::Undo));
        assert!(folds > 0);
    }
}
