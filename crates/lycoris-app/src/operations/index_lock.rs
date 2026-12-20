//! "Remove lock and retry": a job that failed because git found
//! `.git/index.lock` already there gets this button on its failure notice
//! ([`REMOVE_LOCK_AND_RETRY`], added by the write queue).
//!
//! A lock is left behind when git crashed or was killed while it held the index. Removing a
//! lock that is still in use corrupts the index of whatever holds it, so when in doubt the
//! button refuses: anything it cannot check (the lock's metadata, `/proc`, a
//! repository that is no longer loaded) counts as "in use", never as "gone" or "nobody". It:
//!
//! 1. refuses, with a notice saying why ([`check_lock`]), while
//!    - a job of the repository is queued or running,
//!    - a git process works in the repository: its name starts with `git` and its working
//!      directory is inside the worktree or the git directory, or any process whose
//!      `GIT_DIR`, `GIT_WORK_TREE` or `GIT_INDEX_FILE` points inside them (a hook, a
//!      `GIT_DIR=… git` run from elsewhere; a relative value is read from that process's
//!      working directory),
//!    - any process has the lock file open (an editor or a tool that writes the index without
//!      starting git),
//!    - the lock is not a plain file (a symbolic link, a directory),
//!    - or the lock changed in the last [`LOCK_QUIET`] (a writer between two writes);
//! 2. runs the failed job again at once when the lock is already gone, or else asks first,
//!    naming the file and what was checked;
//! 3. removes it as a job of the repository's queue, so no job of Lycoris's runs beside it
//!    and none starts while it does: checks again, and only when the lock is still the file
//!    the first check found (device, inode, modification time and size) moves it aside in
//!    one step ([`remove_if_unchanged`]), checks the moved file once more and deletes it, or
//!    puts it back when it is another. Then it runs the failed job again (the task centre's
//!    Retry).
//!
//! What it cannot see: processes of other users and of other PID namespaces (containers),
//! whose `/proc` entries cannot be read. The quiet time covers a writer there while it
//! writes; the dialog says which processes were looked at.

use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use gpui::{App, AppContext as _, Window};
use lycoris_state::{
    Job, NewNotice, Notice, NoticeAction, REMOVE_LOCK_AND_RETRY, RefreshScope, RepositoryModel,
    TaskId, TaskState, failed_output, is_index_lock_of, stale_index_lock,
};
use lycoris_store::RepoId;

use crate::AppState;
use crate::notices;
use crate::operations::dialog::ConfirmDialog;

/// The notice shown instead of removing the lock while git still works in the repository.
pub const GIT_STILL_RUNNING: &str =
    "Git is still running in this repository; the lock is in use. Try again when it finishes";

/// The notice shown instead of removing the lock while a process has it open.
pub const LOCK_HELD_OPEN: &str =
    "Another program has the index lock open. Try again when it finishes";

/// The notice shown instead of removing a lock that changed lately, or that is not the file
/// the dialog asked about.
pub const LOCK_CHANGED_RECENTLY: &str =
    "The index lock changed in the last few seconds and may be in use. Try again shortly";

/// The notice shown instead of removing the lock when something it depends on could not be
/// read: the lock's metadata, the process list, or the repository itself.
pub const LOCK_NOT_CHECKED: &str =
    "Lycoris couldn't check whether the index lock is in use, so it left it in place";

/// The notice shown instead of removing an index lock that is not a plain file.
pub const LOCK_NOT_A_FILE: &str =
    "The index lock isn't a plain file (it may be a link), so Lycoris left it in place";

/// How long the lock must have stayed unchanged before it may be removed: a writer that
/// cannot be seen (another user's, a container's) is caught while it writes.
pub const LOCK_QUIET: Duration = Duration::from_secs(10);

/// Where the process list is read.
const PROC: &str = "/proc";

/// The environment variables through which a process works on a repository it was not
/// started in.
const GIT_PATH_VARIABLES: [&[u8]; 3] = [b"GIT_DIR=", b"GIT_WORK_TREE=", b"GIT_INDEX_FILE="];

/// The lock file as one check found it: the same file (device, inode), unchanged (time and
/// size).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LockStamp {
    device: u64,
    inode: u64,
    modified: Option<SystemTime>,
    len: u64,
}

/// What [`remove_if_unchanged`] did.
#[derive(Debug)]
pub enum Removal {
    /// The lock was the file checked, and is gone.
    Removed,
    /// No lock was there any more; nothing was touched.
    Gone,
    /// The lock was not removed, for this reason (a notice title). It is where it was, or,
    /// when it could not be put back, beside it under another name.
    Kept(&'static str),
    /// Removing it failed.
    Failed(std::io::Error),
}

/// The "Remove lock and retry" button of `notice`.
pub(crate) fn remove_lock_and_retry(notice: &Notice, window: &mut Window, cx: &mut App) {
    let Some((model, task, lock)) = what_to_remove(notice, cx) else {
        tracing::warn!("this notice's lock can no longer be removed");
        return;
    };
    let notice_id = notice.id;
    let name = display_name(&model, &lock, cx);
    let check = lock_in_use(&model, lock.clone(), cx);
    let window_handle = window.window_handle();
    cx.spawn(async move |cx| {
        let stamp = match check.await {
            Ok(Some(stamp)) => stamp,
            // Whatever held it let go: nothing to remove, nothing to ask.
            Ok(None) => {
                cx.update(|cx| dismiss_and_retry(notice_id, task, cx));
                return;
            }
            Err(reason) => {
                cx.update(|cx| refuse(model.read(cx).id, reason, cx));
                return;
            }
        };
        let _ = window_handle.update(cx, move |_, window, cx| {
            ConfirmDialog::open(
                format!("Remove {name}?"),
                "Git left this lock behind, usually after it crashed or was stopped. No git \
                 process of yours works in this repository, none has the lock open, and it \
                 hasn't changed for 10 seconds. Lycoris removes the lock and runs the job \
                 again.",
                REMOVE_LOCK_AND_RETRY,
                move |_, cx| {
                    remove_and_retry(&model, task, lock.clone(), stamp, notice_id, cx);
                },
                window,
                cx,
            );
        });
    })
    .detach();
}

/// Removes the lock, if it is still free and still the file found at first (`stamp`), as a
/// job of the repository's queue (time passed while the dialog was open), then retries.
fn remove_and_retry(
    model: &gpui::Entity<RepositoryModel>,
    task: TaskId,
    lock: PathBuf,
    stamp: LockStamp,
    notice: lycoris_state::NoticeId,
    cx: &mut App,
) {
    let repo = model.read(cx).id;
    if job_waiting_or_running(repo, cx) {
        refuse(repo, GIT_STILL_RUNNING, cx);
        return;
    }
    // In the queue no job of Lycoris's runs beside it, nor starts before it ends; the
    // repository's own job counts as "queued" only before it starts.
    let job = Job::local("Removing the index lock", move |job| {
        let layout = job.repository().layout();
        let dirs = [layout.git_dir.clone(), layout.work_dir.clone()];
        let removal = match check_lock(&lock, &dirs, false, SystemTime::now()) {
            Ok(Some(now)) if now == stamp => remove_if_unchanged(&lock, stamp),
            // Another lock in its place: whoever made it may be writing.
            Ok(Some(_)) => Removal::Kept(LOCK_CHANGED_RECENTLY),
            Ok(None) => Removal::Gone,
            Err(reason) => Removal::Kept(reason),
        };
        Ok::<_, lycoris_git::GitError>(removal)
    })
    .quiet()
    .refreshes(RefreshScope::EMPTY);
    let removing = model.update(cx, |model, cx| model.enqueue(job, cx));
    cx.spawn(async move |cx| {
        let removal = match removing.await {
            Ok(outcome) => outcome.value,
            Err(error) => {
                tracing::warn!(%error, "the index lock's removal did not run");
                Removal::Kept(LOCK_NOT_CHECKED)
            }
        };
        cx.update(|cx| match removal {
            Removal::Removed | Removal::Gone => dismiss_and_retry(notice, task, cx),
            Removal::Kept(reason) => refuse(repo, reason, cx),
            Removal::Failed(error) => {
                notices::post(
                    NewNotice::error("Couldn't remove the index lock")
                        .caused_by(&error)
                        .scope(repo),
                    cx,
                );
            }
        });
    })
    .detach();
}

/// Removes `lock` only if it is the file `stamp` describes. The file there is moved aside in
/// one step (a rename takes whichever file is at the path at that instant), the moved file
/// is checked, and deleted only when it matches; otherwise it goes back where it was, unless
/// another lock was made there meanwhile (it then stays aside, never deleted). Blocks.
pub fn remove_if_unchanged(lock: &Path, stamp: LockStamp) -> Removal {
    let aside = lock.with_file_name(format!("index.lock.removing-{}", std::process::id()));
    match std::fs::rename(lock, &aside) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Removal::Gone,
        Err(error) => return Removal::Failed(error),
    }
    match stamp_of(&aside) {
        Ok(Some(moved)) if moved == stamp => match std::fs::remove_file(&aside) {
            Ok(()) => Removal::Removed,
            Err(error) => Removal::Failed(error),
        },
        // Not the file checked (or unreadable): put it back without replacing a lock made
        // since (a hard link fails when the name is taken), then drop the second name.
        moved => {
            let reason = match moved {
                Err(reason) => reason,
                Ok(_) => LOCK_CHANGED_RECENTLY,
            };
            if std::fs::hard_link(&aside, lock).is_ok() {
                if let Err(error) = std::fs::remove_file(&aside) {
                    tracing::warn!(%error, "the index lock is back, its second name stays");
                }
            } else {
                tracing::warn!(aside = %aside.display(), "the moved index lock couldn't go back");
            }
            Removal::Kept(reason)
        }
    }
}

/// Dismisses the failure `notice` and runs its job (`task`) again.
fn dismiss_and_retry(notice: lycoris_state::NoticeId, task: TaskId, cx: &mut App) {
    let state = AppState::global(cx);
    let (notice_center, tasks) = (state.notices.clone(), state.tasks.clone());
    notice_center.update(cx, |notices, cx| notices.dismiss(notice, cx));
    tasks.update(cx, |tasks, cx| tasks.retry(task, cx));
}

/// The repository, the failed task and its lock file, when `notice` still has them: the
/// task's output names the index lock of the repository the notice is about.
fn what_to_remove(
    notice: &Notice,
    cx: &App,
) -> Option<(gpui::Entity<RepositoryModel>, TaskId, PathBuf)> {
    let task = notice.actions.iter().find_map(|action| match action {
        NoticeAction::Retry(task) => Some(*task),
        _ => None,
    })?;
    let state = AppState::global(cx);
    let model = state
        .workspace
        .read(cx)
        .repository(notice.scope?, cx)?
        .clone();
    let lock = stale_index_lock(failed_output(&state.tasks.read(cx).get(task)?.state)?)?;
    let repository = model.read(cx).repository()?.clone();
    is_index_lock_of(&lock, repository.layout()).then_some((model, task, lock))
}

/// The lock as the dialog names it: relative to the worktree when it is inside it.
fn display_name(model: &gpui::Entity<RepositoryModel>, lock: &Path, cx: &App) -> String {
    let workdir = model
        .read(cx)
        .repository()
        .map(|repository| repository.layout().work_dir.clone());
    workdir
        .and_then(|workdir| lock.strip_prefix(workdir).ok().map(Path::to_path_buf))
        .unwrap_or_else(|| lock.to_path_buf())
        .display()
        .to_string()
}

/// Whether a job of `repo` is queued or running.
fn job_waiting_or_running(repo: RepoId, cx: &App) -> bool {
    AppState::global(cx).tasks.read(cx).tasks().any(|task| {
        task.repo == repo && matches!(task.state, TaskState::Queued | TaskState::Running { .. })
    })
}

/// Checks the lock in the background ([`check_lock`]), with whether a job of the repository
/// is queued or running. A repository that is no longer loaded has no directories to check
/// against, which [`check_lock`] refuses.
fn lock_in_use(
    model: &gpui::Entity<RepositoryModel>,
    lock: PathBuf,
    cx: &App,
) -> gpui::Task<Result<Option<LockStamp>, &'static str>> {
    let queued = job_waiting_or_running(model.read(cx).id, cx);
    let dirs: Vec<PathBuf> = model.read(cx).repository().map_or_default(|repository| {
        let layout = repository.layout();
        vec![layout.git_dir.clone(), layout.work_dir.clone()]
    });
    cx.background_spawn(async move { check_lock(&lock, &dirs, queued, SystemTime::now()) })
}

/// Whether `lock`, the index lock of the repository at `dirs` (git directory and worktree),
/// may be removed at `now`: the lock as found (`None` when it is not there), or the notice
/// that says why it stays. `queued` is whether a job of the repository is queued or running.
/// Reads `/proc`; blocks, so run it in the background.
///
/// Fails safe: no `dirs`, an unreadable process list or lock metadata that cannot be read
/// refuse ([`LOCK_NOT_CHECKED`]); only "no such file" reads as gone.
pub fn check_lock(
    lock: &Path,
    dirs: &[PathBuf],
    queued: bool,
    now: SystemTime,
) -> Result<Option<LockStamp>, &'static str> {
    check_lock_in(Path::new(PROC), lock, dirs, queued, now)
}

/// [`check_lock`] with the process list read from `proc_dir` instead of `/proc`: a directory
/// that cannot be read, or that does not list this process, cannot vouch for anything.
pub fn check_lock_in(
    proc_dir: &Path,
    lock: &Path,
    dirs: &[PathBuf],
    queued: bool,
    now: SystemTime,
) -> Result<Option<LockStamp>, &'static str> {
    if dirs.is_empty() {
        return Err(LOCK_NOT_CHECKED);
    }
    if queued {
        return Err(GIT_STILL_RUNNING);
    }
    let processes = processes(proc_dir).map_err(|error| {
        tracing::warn!(%error, "couldn't list the processes");
        LOCK_NOT_CHECKED
    })?;
    if git_process_among(&processes, dirs) {
        return Err(GIT_STILL_RUNNING);
    }
    let Some(stamp) = stamp_of(lock)? else {
        return Ok(None);
    };
    if process_has_open(&processes, stamp) {
        return Err(LOCK_HELD_OPEN);
    }
    // A time in the future (a clock that moved back) counts as recent.
    let quiet = stamp.modified.is_some_and(|modified| {
        now.duration_since(modified)
            .is_ok_and(|age| age >= LOCK_QUIET)
    });
    if !quiet {
        return Err(LOCK_CHANGED_RECENTLY);
    }
    Ok(Some(stamp))
}

/// The lock file's identity and state: `None` only when there is no such file. A symbolic
/// link or anything else that is not a plain file refuses ([`LOCK_NOT_A_FILE`]), as does
/// metadata that cannot be read ([`LOCK_NOT_CHECKED`]).
fn stamp_of(lock: &Path) -> Result<Option<LockStamp>, &'static str> {
    use std::os::unix::fs::MetadataExt as _;
    let metadata = match std::fs::symlink_metadata(lock) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            tracing::warn!(%error, "couldn't read the index lock's metadata");
            return Err(LOCK_NOT_CHECKED);
        }
    };
    if !metadata.file_type().is_file() {
        return Err(LOCK_NOT_A_FILE);
    }
    Ok(Some(LockStamp {
        device: metadata.dev(),
        inode: metadata.ino(),
        modified: metadata.modified().ok(),
        len: metadata.len(),
    }))
}

/// The numbered entries of `proc_dir` (`/proc`): one per process this user may look at. An
/// error reading the directory, or a list without this process, is an error: an empty list
/// would read as "no process works there".
fn processes(proc_dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut processes = Vec::new();
    for entry in std::fs::read_dir(proc_dir)? {
        let entry = entry?;
        let numbered = entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.bytes().all(|byte| byte.is_ascii_digit()));
        if numbered {
            processes.push(entry.path());
        }
    }
    let this = proc_dir.join(std::process::id().to_string());
    if !processes.contains(&this) {
        return Err(std::io::Error::other(format!(
            "{} does not list this process",
            proc_dir.display()
        )));
    }
    Ok(processes)
}

/// Whether one of `processes` has the file `lock` (as stamped) open, this one included.
/// Processes of other users cannot be read and do not count.
fn process_has_open(processes: &[PathBuf], lock: LockStamp) -> bool {
    // `metadata` follows the `/proc/<pid>/fd/<n>` link to the open file itself (the link's
    // own metadata is a `/proc` entry's, never the lock's).
    let same_file = |fd: &Path| {
        use std::os::unix::fs::MetadataExt as _;
        std::fs::metadata(fd)
            .is_ok_and(|open| (open.dev(), open.ino()) == (lock.device, lock.inode))
    };
    processes.iter().any(|process| {
        std::fs::read_dir(process.join("fd"))
            .into_iter()
            .flatten()
            .flatten()
            .any(|fd| {
                // Only files named like the lock are followed (following any other could
                // wait on a hung mount); following it reads the open file's identity, so a
                // lock reached through another path (a symlinked folder) still matches.
                std::fs::read_link(fd.path()).is_ok_and(|open| {
                    open.file_name()
                        .is_some_and(|name| name.as_bytes().starts_with(b"index.lock"))
                        && same_file(&fd.path())
                })
            })
    })
}

/// Whether a git process works in one of `dirs`: one whose name starts with `git` has its
/// working directory inside, or any process names a path inside in `GIT_DIR`,
/// `GIT_WORK_TREE` or `GIT_INDEX_FILE` (a hook, a tool or a `GIT_DIR=… git` run from
/// elsewhere). Reads `/proc`, and fails when it cannot be read; processes of other users
/// cannot be read and do not count.
pub fn git_process_in(dirs: &[PathBuf]) -> std::io::Result<bool> {
    Ok(git_process_among(&processes(Path::new(PROC))?, dirs))
}

/// [`git_process_in`] over the `/proc` entries `processes`.
fn git_process_among(processes: &[PathBuf], dirs: &[PathBuf]) -> bool {
    let dirs: Vec<PathBuf> = dirs
        .iter()
        .map(|dir| std::fs::canonicalize(dir).unwrap_or_else(|_| dir.clone()))
        .collect();
    let inside = |path: &Path| {
        let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        dirs.iter().any(|dir| path.starts_with(dir))
    };
    processes.iter().any(|process| {
        let cwd = std::fs::read_link(process.join("cwd"));
        let named_git =
            std::fs::read_to_string(process.join("comm")).is_ok_and(|comm| comm.starts_with("git"));
        if named_git && cwd.as_ref().is_ok_and(|cwd| inside(cwd)) {
            return true;
        }
        std::fs::read(process.join("environ")).is_ok_and(|environ| {
            environ.split(|byte| *byte == 0).any(|variable| {
                GIT_PATH_VARIABLES.iter().any(|name| {
                    variable.strip_prefix(*name).is_some_and(|value| {
                        let value = Path::new(std::ffi::OsStr::from_bytes(value));
                        if value.is_absolute() {
                            return inside(value);
                        }
                        // A relative value is relative to that process's own directory; one
                        // that cannot be placed counts.
                        cwd.as_ref().map_or(true, |cwd| inside(&cwd.join(value)))
                    })
                })
            })
        })
    })
}

/// Says why the lock stays.
fn refuse(repo: RepoId, reason: &'static str, cx: &mut App) {
    notices::post(NewNotice::warning(reason).scope(repo), cx);
}
