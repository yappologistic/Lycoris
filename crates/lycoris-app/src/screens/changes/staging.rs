//! The writes the Changes screen makes, each a job on the repository's queue:
//! staging and unstaging paths, applying line selections to the index, discarding (recorded
//! for undo, with a toast that offers it), ignoring, and undoing the last commit.
//!
//! Failures are posted by the queue; these functions only report what succeeded.
//!
//! # Undo of staging
//!
//! Every stage action of the user's ([`stage`], [`unstage`], [`apply_lines`]: whole files,
//! folders, hunks, lines, everything) is a job marked `Job::staging`, so `Ctrl+Z` takes it
//! back and `Ctrl+Shift+Z` makes it again; actions on the same paths within two seconds are
//! one entry. Recording is the queue's work, in the job: the functions here read nothing and
//! write nothing on the UI thread, they only note the time of the action. Staging posts no
//! toast; the undo itself does ("Undid the staging change", with Redo).
//!
//! [`stage_new`] is the one unrecorded write to the index: nobody pressed anything for it.

use bstr::{BString, ByteSlice as _};
use gpui::{App, AppContext as _, Entity, SharedString, Task};
use lycoris_diff::{FileDiff, LineSelection, PatchMode, selection_patch};
use lycoris_git::{CaptureScope, Discard, GitError, Head, Oid, OpKind, PatchTarget, ResetMode};
use lycoris_state::{Job, JobError, JobOutcome, NewNotice, RepositoryModel};

use crate::notices;

/// A queued write's result; the queue already posted any failure.
pub(crate) type Pending<T = ()> = Task<Result<JobOutcome<T>, JobError>>;

/// "1 file", "3 files".
pub(crate) fn files(count: usize) -> String {
    if count == 1 {
        "1 file".to_owned()
    } else {
        format!("{count} files")
    }
}

/// Stages `paths` (files, or directories standing for everything below them), undoably.
pub(crate) fn stage(
    model: &Entity<RepositoryModel>,
    paths: Vec<BString>,
    cx: &mut App,
) -> Pending<()> {
    let label = format!("Staging {}", files(paths.len()));
    let job = Job::local(label, move |job| job.repository().stage(&paths))
        .staging(cx.background_executor().now());
    model.update(cx, |model, cx| model.enqueue(job, cx))
}

/// Stages `paths` that started changing by themselves ("Stage new changes" in Settings).
/// Not an action of the user's, so it is not recorded for undo: an entry for every file an
/// editor saves would take the place of what `Ctrl+Z` reaches and empty the redo stack.
pub(crate) fn stage_new(
    model: &Entity<RepositoryModel>,
    paths: Vec<BString>,
    cx: &mut App,
) -> Pending<()> {
    let label = format!("Staging {}", files(paths.len()));
    let job = Job::local(label, move |job| job.repository().stage(&paths));
    model.update(cx, |model, cx| model.enqueue(job, cx))
}

/// Unstages `paths`, keeping their working-tree content, undoably.
pub(crate) fn unstage(
    model: &Entity<RepositoryModel>,
    paths: Vec<BString>,
    cx: &mut App,
) -> Pending<()> {
    let label = format!("Unstaging {}", files(paths.len()));
    let job = Job::local(label, move |job| job.repository().unstage(&paths))
        .staging(cx.background_executor().now());
    model.update(cx, |model, cx| model.enqueue(job, cx))
}

/// What a line selection does, by the diff it was made in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LineAction {
    /// Lines of an index → working tree diff go into the index.
    Stage,
    /// Lines of a `HEAD` → index diff come out of the index.
    Unstage,
}

impl LineAction {
    fn mode(self) -> PatchMode {
        match self {
            Self::Stage => PatchMode::Stage,
            Self::Unstage => PatchMode::Unstage,
        }
    }

    fn target(self) -> PatchTarget {
        match self {
            Self::Stage => PatchTarget::Index,
            Self::Unstage => PatchTarget::IndexReverse,
        }
    }
}

/// Stages or unstages the `selection` of `file` through `git apply --cached`, undoably;
/// `None` when the selection makes no patch (no changed line, or a binary file).
pub(crate) fn apply_lines(
    model: &Entity<RepositoryModel>,
    file: &FileDiff,
    selection: &LineSelection,
    action: LineAction,
    cx: &mut App,
) -> Option<Pending<()>> {
    let patch = selection_patch(file, selection, action.mode())?;
    let lines = selection.len();
    let label = match action {
        LineAction::Stage => format!("Staging {lines} lines"),
        LineAction::Unstage => format!("Unstaging {lines} lines"),
    };
    let target = action.target();
    let job = Job::local(label, move |job| {
        job.repository().apply_patch(&patch, target)
    })
    .staging(cx.background_executor().now());
    Some(model.update(cx, |model, cx| model.enqueue(job, cx)))
}

/// The discard of `selection` in `file` (an index → working tree diff), or `None` when it
/// makes no patch.
pub(crate) fn discard_lines(file: &FileDiff, selection: &LineSelection) -> Option<Discard> {
    let patch = selection_patch(file, selection, PatchMode::Discard)?;
    Some(Discard::Patch {
        path: file.path()?.to_owned(),
        patch,
    })
}

/// Discards `what`, recorded for undo first, then posts one toast with Undo.
/// `done` is the toast's text ("Discarded 3 files").
pub(crate) fn discard(
    model: &Entity<RepositoryModel>,
    what: Discard,
    done: impl Into<SharedString>,
    cx: &mut App,
) {
    let label = match &what {
        Discard::Paths(paths) | Discard::Unstaged(paths) => {
            format!("Discarding changes in {}", files(paths.len()))
        }
        Discard::Patch { path, .. } => format!("Discarding lines in {}", path.to_str_lossy()),
        Discard::All => "Discarding all changes".to_owned(),
    };
    let scope = CaptureScope::discard(&what);
    let job = Job::local(label, move |job| job.repository().discard(&what).map(drop))
        .destructive(OpKind::Discard, scope);
    let task = model.update(cx, |model, cx| model.enqueue(job, cx));
    post_with_undo(model, task, done, cx);
}

/// Appends `pattern` to the repository's `.gitignore`, then posts "Added to .gitignore" with
/// Undo: undoing puts back its previous content, or removes it when the ignore
/// created it.
pub(crate) fn ignore(model: &Entity<RepositoryModel>, pattern: BString, cx: &mut App) {
    let label = format!("Ignoring {}", pattern.to_str_lossy());
    let job = Job::local(label, move |job| job.repository().ignore(pattern.as_bstr()))
        .destructive(OpKind::Ignore, CaptureScope::ignore());
    let task = model.update(cx, |model, cx| model.enqueue(job, cx));
    post_with_undo(model, task, "Added to .gitignore", cx);
}

/// Appends `pattern` to the repository's own `.git/info/exclude` ("Ignore only for
/// me"): ignored here only, never committed. The file is not part of the undo history, so
/// the toast has no Undo; the rule is one line to delete from that file.
pub(crate) fn exclude_locally(model: &Entity<RepositoryModel>, pattern: BString, cx: &mut App) {
    let label = format!("Ignoring {} here only", pattern.to_str_lossy());
    let job = Job::local(label, move |job| {
        job.repository().exclude_locally(pattern.as_bstr())
    });
    let task = model.update(cx, |model, cx| model.enqueue(job, cx));
    let repo = model.read(cx).id;
    cx.spawn(async move |cx| {
        if task.await.is_ok() {
            let notice = NewNotice::success(EXCLUDED).scope(repo);
            cx.update(|cx| notices::post(notice, cx));
        }
    })
    .detach();
}

/// The toast after "Ignore only for me".
pub(crate) const EXCLUDED: &str = "Added to .git/info/exclude";

/// Posts `done` with Undo (scoped to `model`'s repository) once `task` succeeds; a failure
/// was already posted by the queue.
fn post_with_undo(
    model: &Entity<RepositoryModel>,
    task: Pending<()>,
    done: impl Into<SharedString>,
    cx: &mut App,
) {
    let repo = model.read(cx).id;
    let done = done.into();
    cx.spawn(async move |cx| {
        let Ok(outcome) = task.await else {
            return;
        };
        cx.update(|cx| {
            let mut notice = NewNotice::success(done).scope(repo);
            if let Some(entry) = outcome.oplog {
                notice = notice.undo(entry);
            }
            notices::post(notice, cx);
        });
    })
    .detach();
}

/// The commit `UndoLastCommit` takes back: `HEAD`, its parent and its message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LastCommit {
    /// `HEAD`.
    pub(crate) oid: Oid,
    /// Its first parent, which the branch moves back to; `None` for a root commit, whose
    /// branch becomes unborn again.
    pub(crate) parent: Option<Oid>,
    /// Its full message, which goes back into the composer.
    pub(crate) message: String,
}

/// Reads `HEAD`'s commit in the background. `None` for a root commit on a detached `HEAD`:
/// without a parent or a branch there is nothing to go back to.
pub(crate) fn read_last_commit(
    model: &Entity<RepositoryModel>,
    cx: &mut App,
) -> Task<Option<LastCommit>> {
    let model = model.read(cx);
    let head = model.snapshot().map(|snapshot| &snapshot.head);
    let on_branch = head.is_some_and(|head| matches!(head, Head::Branch { .. }));
    let head = head.and_then(Head::oid);
    let (Some(repository), Some(head)) = (model.repository().cloned(), head) else {
        return Task::ready(None);
    };
    cx.background_spawn(async move {
        let detail = repository.commit(head).ok()?;
        let parent = detail.parents.first().copied();
        (parent.is_some() || on_branch).then(|| LastCommit {
            oid: head,
            parent,
            message: detail.message.to_str_lossy().into_owned(),
        })
    })
}

/// Undoes `last`: a soft reset to its parent, so its changes stay staged
/// (`Repository::uncommit`). A merge commit's merge is in progress again afterwards, so
/// committing once more makes the merge again rather than a one-parent commit of everything
/// it brought; and when `HEAD` is no longer `last` (a commit made since the snapshot was
/// read) the undo is refused instead of taking that commit back as well. A root commit's
/// branch becomes unborn again with the index as it was (`Repository::uncommit_root`).
/// Recorded for undo, so Ctrl+Z makes the commit again.
pub(crate) fn undo_commit(
    model: &Entity<RepositoryModel>,
    last: &LastCommit,
    cx: &mut App,
) -> Pending<()> {
    let job: Job<(), GitError> = if let Some(parent) = last.parent {
        let oid = last.oid;
        Job::local("Undoing the last commit", move |job| {
            job.repository().uncommit(oid)
        })
        .destructive(OpKind::Reset, CaptureScope::reset(parent, ResetMode::Soft))
    } else {
        let root = last.oid;
        Job::local("Undoing the last commit", move |job| {
            job.repository().uncommit_root(root)
        })
        .destructive(OpKind::Reset, CaptureScope::new())
    };
    model.update(cx, |model, cx| model.enqueue(job, cx))
}
