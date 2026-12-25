//! [`ReleaseUploads`]: saving a release together with its files, so that it never goes public
//! while one of them is missing.
//!
//! One [`ReleaseJob`] does, in this order:
//!
//! 1. **Save** the form ([`NewReleaseJob::save`]) through [`GitHubWrites`](crate::GitHubWrites).
//!    A release that is to be published is saved as a draft here.
//! 2. **Remove** the files marked for it, so a file can be replaced by one of the same name.
//! 3. **Upload** the files one after another. A file that fails or is cancelled does not stop
//!    the ones after it.
//! 4. **Publish**, when asked to and only if every file is uploaded: the release's files are
//!    read back from GitHub first, and the draft is published when each one is there whole.
//!
//! A job that cannot go on stops ([`ReleaseJob::is_stopped`]) and keeps what it knows, so
//! [`ReleaseUploads::retry_file`] sends only the file that failed and then carries on to the
//! end, and [`ReleaseUploads::resume`] takes a changed form and more files. Until then the
//! draft stays a draft.
//!
//! The job belongs to the app, not to the dialog that began it: closing the dialog leaves it
//! running, with its progress and cancel button in the task centre.
//!
//! # Files
//!
//! A file is read while it is sent, one piece at a time, off the UI thread. It must be the
//! file that was added: one that changed since, or that changes while it is being sent, fails
//! that upload. The last piece is held back until the file has been checked, so GitHub never
//! receives a changed file whole. Retrying takes the file as it is then.
//!
//! An attempt that broke off may have left an unfinished entry on the release, or may have
//! arrived without its answer: a retry settles that first
//! ([`Client::settle_asset`](lycoris_github::Client::settle_asset)). A file found there counts
//! as this one only if the last attempt ended without an answer; after a refusal it is
//! somebody else's. A cancelled file that arrived all the same is back in the list as
//! uploaded, and the job stops once so that it is not published unseen.
//!
//! # Threading and progress
//!
//! A GPUI entity on the UI thread. Bytes sent are counted by the transport's thread and read
//! every [`DOWNLOAD_PROGRESS_TICK`](crate::DOWNLOAD_PROGRESS_TICK), so a fast upload redraws at
//! most four times a second and nothing is reported once the job ended.

use std::fs::File;
use std::io::{self, Read as _};
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use gpui::{AppContext as _, Context, Entity, EventEmitter, SharedString, Task};
use lycoris_git::{Interrupt, Progress, RemoteRepo};
use lycoris_github::{
    ApiError, AssetError, AssetFile, Client, ReleaseId, RepoRef, SavedRelease, Settled,
    StoredAsset, UploadSource, WriteRequest,
};
use lycoris_store::AccountKey;
use parking_lot::Mutex;

use super::downloads::DOWNLOAD_PROGRESS_TICK;
use super::scope::GitHubContext;
use super::writes::{NewWrite, WriteError};
use crate::JobKind;
use crate::tasks::{Retry, TaskCenter, TaskId, TaskState};

/// How much of a file is read and handed to the transport at once.
const CHUNK_BYTES: usize = 128 * 1024;

/// What tells one version of a file from another.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp {
    inode: (u64, u64),
    size: u64,
    modified: (i64, i64),
}

impl Stamp {
    fn of(metadata: &std::fs::Metadata) -> Stamp {
        Stamp {
            inode: (metadata.dev(), metadata.ino()),
            size: metadata.len(),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
        }
    }
}

/// A file on disk that GitHub would take, as it was when it was looked at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalFile {
    path: PathBuf,
    file: AssetFile,
    stamp: Stamp,
}

impl LocalFile {
    /// Looks at the file at `path`, or says in one sentence why it cannot be uploaded: it
    /// cannot be read, is no plain file, is empty or is too large. Blocking.
    pub fn inspect(path: &Path) -> Result<LocalFile, String> {
        let name = path
            .file_name()
            .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
        let metadata =
            std::fs::metadata(path).map_err(|error| format!("Couldn't read {name}: {error}."))?;
        if metadata.is_dir() {
            return Err(format!("{name} is a folder. Add an archive of it instead."));
        }
        if !metadata.is_file() {
            return Err(format!("{name} isn't a plain file."));
        }
        let file = AssetFile::new(&name, metadata.len()).map_err(|error| error.to_string())?;
        Ok(LocalFile {
            path: path.to_owned(),
            file,
            stamp: Stamp::of(&metadata),
        })
    }

    /// The name it is uploaded under.
    pub fn name(&self) -> &str {
        self.file.name()
    }

    /// Its size in bytes.
    pub fn size(&self) -> u64 {
        self.file.size()
    }

    /// Opens the file to send it, if it is still the one looked at.
    fn open(&self) -> Result<FileSource, String> {
        let name = self.name();
        let file =
            File::open(&self.path).map_err(|error| format!("Couldn't read {name}: {error}."))?;
        let stamp = file
            .metadata()
            .map(|metadata| Stamp::of(&metadata))
            .map_err(|error| format!("Couldn't read {name}: {error}."))?;
        if stamp != self.stamp {
            return Err(format!(
                "{name} changed after it was added. Retry to upload it as it is now."
            ));
        }
        Ok(FileSource {
            file,
            name: name.to_owned(),
            stamp,
            left: stamp.size,
        })
    }
}

/// A file being sent (module docs, "Files").
struct FileSource {
    file: File,
    name: String,
    stamp: Stamp,
    /// Bytes still to read.
    left: u64,
}

impl FileSource {
    fn changed(&self) -> io::Error {
        io::Error::other(format!(
            "{} changed while it was uploading. Retry once it is finished.",
            self.name
        ))
    }
}

impl UploadSource for FileSource {
    fn next_chunk(&mut self) -> io::Result<Option<bytes::Bytes>> {
        if self.left == 0 {
            return Ok(None);
        }
        let want = usize::try_from(self.left).map_or(CHUNK_BYTES, |left| left.min(CHUNK_BYTES));
        let mut chunk = vec![0; want];
        if let Err(error) = self.file.read_exact(&mut chunk) {
            return Err(if error.kind() == io::ErrorKind::UnexpectedEof {
                self.changed()
            } else {
                io::Error::other(format!("Couldn't read {}: {error}.", self.name))
            });
        }
        self.left -= want as u64;
        // The last piece completes the file on GitHub: it goes only if the file is the same.
        if self.left == 0 && Stamp::of(&self.file.metadata()?) != self.stamp {
            return Err(self.changed());
        }
        Ok(Some(chunk.into()))
    }
}

/// One job in [`ReleaseUploads`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ReleaseJobId(u64);

/// One file of a job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ReleaseFileId(u64);

/// Where a file stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReleaseFileState {
    /// Waiting for the steps before it.
    Waiting,
    /// On its way.
    Sending {
        /// Bytes handed to the connection. All of them does not mean uploaded yet.
        sent: u64,
    },
    /// On the release, whole.
    Uploaded,
    /// Not uploaded, in one sentence.
    Failed(SharedString),
    /// Stopped by the user.
    Cancelled,
}

/// A file of a job.
#[derive(Debug, Clone)]
pub struct ReleaseFile {
    /// Its id.
    pub id: ReleaseFileId,
    /// Its name: GitHub's once uploaded.
    pub name: String,
    /// Where it stands.
    pub state: ReleaseFileState,
    /// Shared with the active upload task so a retry that re-inspects the file on disk updates
    /// the stored stamp/size before sending; a failed or cancelled attempt that loses its
    /// answer still knows the exact version it sent.
    local: Arc<Mutex<LocalFile>>,
    /// Whether an earlier attempt may have left something on the release.
    tried: bool,
    /// Whether the last attempt ended, or was dropped, without GitHub's answer: the file may
    /// have arrived. Set by [`send`].
    unanswered: Arc<AtomicBool>,
}

impl ReleaseFile {
    /// Its size in bytes.
    pub fn size(&self) -> u64 {
        self.local.lock().size()
    }

    /// Whether it is neither uploaded nor going to be without a retry.
    pub fn is_missing(&self) -> bool {
        matches!(
            self.state,
            ReleaseFileState::Failed(_) | ReleaseFileState::Cancelled
        )
    }

    /// Queues it again.
    fn again(&mut self) {
        if self.is_missing() {
            self.state = ReleaseFileState::Waiting;
        }
    }
}

/// A write that saves the form, with its label for lists of pending writes.
#[derive(Debug, Clone)]
pub struct SaveWrite {
    /// "Create release v1.0".
    pub label: String,
    /// The create or edit request.
    pub request: WriteRequest,
}

/// What a job is to do (module docs).
#[derive(Debug, Clone)]
pub struct NewReleaseJob {
    /// The repository.
    pub repo: RemoteRepo,
    /// The account that does all of it.
    pub account: AccountKey,
    /// The Releases scope to refresh after each write.
    pub sync_key: Option<String>,
    /// The release's tag, for labels.
    pub tag: String,
    /// The release, unless `save` creates it.
    pub release: Option<ReleaseId>,
    /// Saves the form. For a release to be published it must save a draft.
    pub save: SaveWrite,
    /// The names of files to delete from the release.
    pub remove: Vec<String>,
    /// The files to upload.
    pub files: Vec<LocalFile>,
    /// Whether to publish the draft once every file is uploaded.
    pub publish: bool,
}

/// What a job does now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Saving,
    Removing,
    Uploading(ReleaseFileId),
    Publishing,
}

/// A release being saved with its files.
pub struct ReleaseJob {
    id: ReleaseJobId,
    /// The repository.
    pub repo: RemoteRepo,
    /// The release's tag.
    pub tag: String,
    account: AccountKey,
    sync_key: Option<String>,
    release: Option<ReleaseId>,
    /// GitHub's answer to the last save.
    saved: Option<SavedRelease>,
    save: Option<SaveWrite>,
    remove: Vec<String>,
    files: Vec<ReleaseFile>,
    publish: bool,
    /// Cancelled uploads, which may have left an unfinished entry or have arrived.
    leftovers: Vec<ReleaseFile>,
    step: Option<(Step, Task<()>)>,
    /// Why it stopped, when that is not a file.
    problem: Option<SharedString>,
    sent: Arc<AtomicU64>,
    interrupt: Interrupt,
    task: TaskId,
    tick: Option<Task<()>>,
}

impl std::fmt::Debug for ReleaseJob {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReleaseJob")
            .field("id", &self.id)
            .field("tag", &self.tag)
            .field("files", &self.files)
            .field("step", &self.step.as_ref().map(|(step, _)| step))
            .finish_non_exhaustive()
    }
}

impl ReleaseJob {
    /// Its files, in the order they are sent.
    pub fn files(&self) -> &[ReleaseFile] {
        &self.files
    }

    /// The release, once GitHub has it.
    pub fn release(&self) -> Option<ReleaseId> {
        self.release
    }

    /// GitHub's answer to the last save: the release's page and whether it is a draft.
    pub fn saved(&self) -> Option<&SavedRelease> {
        self.saved.as_ref()
    }

    /// The task centre's entry of its latest run.
    pub fn task(&self) -> TaskId {
        self.task
    }

    /// The names of files it still has to delete.
    pub fn removals(&self) -> &[String] {
        &self.remove
    }

    /// Whether it publishes the release at its end.
    pub fn publishes(&self) -> bool {
        self.publish
    }

    /// Whether it waits for a retry (or for files to be removed) to go on.
    pub fn is_stopped(&self) -> bool {
        self.step.is_none()
    }

    /// Why it stopped and what stays as it is, in words: "v1.0 is still a draft: 1 of 2 files
    /// isn't uploaded. …".
    pub fn problem(&self) -> Option<SharedString> {
        if !self.is_stopped() {
            return None;
        }
        let missing = self.files.iter().filter(|file| file.is_missing()).count();
        let what = match (missing, &self.problem) {
            (_, Some(problem)) => problem.to_string(),
            (0, None) => return None,
            (1, None) => format!(
                "1 of {} files isn't uploaded. Retry it or remove it.",
                self.files.len()
            ),
            _ => format!(
                "{missing} of {} files aren't uploaded. Retry them or remove them.",
                self.files.len()
            ),
        };
        Some(if self.publish {
            format!("{} is still a draft. {what}", self.tag).into()
        } else {
            what.into()
        })
    }

    /// Forgets the cancelled uploads, except those that `assets` shows arrived whole: they
    /// are files of the job again. Gives the name of one.
    fn take_arrived(&mut self, assets: &[StoredAsset]) -> Option<String> {
        let mut arrived = None;
        for mut file in std::mem::take(&mut self.leftovers) {
            let local = file.local.lock().clone();
            let stored = assets.iter().find(|asset| {
                asset.is_whole() && asset.size == local.size() && local.file.is_kept_as(&asset.name)
            });
            let Some(stored) = stored.filter(|_| file.unanswered.load(Ordering::Relaxed)) else {
                continue;
            };
            // Sent again since, or removed and added again.
            if self.files.iter().any(|each| each.name == stored.name) {
                continue;
            }
            file.name.clone_from(&stored.name);
            file.state = ReleaseFileState::Uploaded;
            arrived = Some(file.name.clone());
            self.files.push(file);
        }
        arrived
    }

    fn progress(&self) -> Progress {
        let total: u64 = self.files.iter().map(ReleaseFile::size).sum();
        let done: u64 = self
            .files
            .iter()
            .map(|file| match file.state {
                ReleaseFileState::Uploaded => file.size(),
                ReleaseFileState::Sending { sent } => sent,
                _ => 0,
            })
            .sum();
        Progress {
            phase: "Uploading".to_owned(),
            done,
            total: (total > 0).then_some(total),
            bytes: Some(done),
            finished: false,
        }
    }
}

/// What [`ReleaseUploads`] reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReleaseUploadsEvent {
    /// GitHub saved the form; the release has an id now.
    Saved(ReleaseJobId),
    /// GitHub refused the form. A job that was to create the release is gone.
    SaveRefused(ReleaseJobId, WriteError),
    /// The job stopped before its end ([`ReleaseJob::problem`]).
    Stopped(ReleaseJobId),
    /// Everything is done; the job is gone after this event's subscribers ran.
    Done(ReleaseDone),
}

/// A finished job, for the notice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseDone {
    /// The job.
    pub job: ReleaseJobId,
    /// The repository.
    pub repo: RemoteRepo,
    /// The release as GitHub answered it.
    pub release: SavedRelease,
    /// Whether the job published it.
    pub published: bool,
}

/// The releases being saved with files, one entity per app (module docs).
pub struct ReleaseUploads {
    github: GitHubContext,
    tasks: Entity<TaskCenter>,
    jobs: Vec<ReleaseJob>,
    next_id: u64,
}

impl std::fmt::Debug for ReleaseUploads {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReleaseUploads")
            .field("jobs", &self.jobs)
            .finish_non_exhaustive()
    }
}

impl EventEmitter<ReleaseUploadsEvent> for ReleaseUploads {}

impl ReleaseUploads {
    /// No jobs yet. They report to `tasks`.
    pub fn new(github: GitHubContext, tasks: Entity<TaskCenter>) -> ReleaseUploads {
        ReleaseUploads {
            github,
            tasks,
            jobs: Vec::new(),
            next_id: 0,
        }
    }

    /// The job `id`, while it is unfinished.
    pub fn job(&self, id: ReleaseJobId) -> Option<&ReleaseJob> {
        self.jobs.iter().find(|job| job.id == id)
    }

    /// The unfinished job of `release` in `repo`: running, or stopped before its end.
    pub fn job_of(&self, repo: &RemoteRepo, release: ReleaseId) -> Option<ReleaseJobId> {
        self.jobs
            .iter()
            .find(|job| job.release == Some(release) && job.repo == *repo)
            .map(|job| job.id)
    }

    fn job_mut(&mut self, id: ReleaseJobId) -> Option<&mut ReleaseJob> {
        self.jobs.iter_mut().find(|job| job.id == id)
    }

    fn new_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    fn queued(&mut self, files: Vec<LocalFile>) -> Vec<ReleaseFile> {
        files
            .into_iter()
            .map(|local| ReleaseFile {
                id: ReleaseFileId(self.new_id()),
                name: local.name().to_owned(),
                state: ReleaseFileState::Waiting,
                local: Arc::new(Mutex::new(local)),
                tried: false,
                unanswered: Arc::default(),
            })
            .collect()
    }

    /// Starts `new` and returns its id.
    pub fn start(&mut self, new: NewReleaseJob, cx: &mut Context<'_, Self>) -> ReleaseJobId {
        let id = ReleaseJobId(self.new_id());
        let files = self.queued(new.files);
        let interrupt = Interrupt::new();
        let task = self.begin_task(&new.tag, files.len(), &interrupt, cx);
        self.jobs.push(ReleaseJob {
            id,
            repo: new.repo,
            tag: new.tag,
            account: new.account,
            sync_key: new.sync_key,
            release: new.release,
            saved: None,
            save: Some(new.save),
            remove: new.remove,
            files,
            publish: new.publish,
            leftovers: Vec::new(),
            step: None,
            problem: None,
            sent: Arc::default(),
            interrupt,
            task,
            tick: None,
        });
        self.advance(id, cx);
        id
    }

    /// Goes on with a stopped job after the form was sent again: `save` first, then the
    /// files that are missing and the ones added. Does nothing while the job runs.
    pub fn resume(
        &mut self,
        id: ReleaseJobId,
        save: SaveWrite,
        remove: Vec<String>,
        files: Vec<LocalFile>,
        publish: bool,
        cx: &mut Context<'_, Self>,
    ) {
        if self.job(id).is_none_or(|job| !job.is_stopped()) {
            return;
        }
        let added = self.queued(files);
        if let Some(job) = self.job_mut(id) {
            job.save = Some(save);
            // A file this job uploaded and the user then removed is no longer one of its own.
            job.files.retain(|file| {
                file.state != ReleaseFileState::Uploaded || !remove.contains(&file.name)
            });
            job.remove = remove;
            job.files.iter_mut().for_each(ReleaseFile::again);
            job.files.extend(added);
            job.publish = publish;
        }
        self.restart(id, cx);
    }

    /// Sends the missing file `file` again, and nothing that is already uploaded; the job
    /// then goes on to its end.
    pub fn retry_file(
        &mut self,
        id: ReleaseJobId,
        file: ReleaseFileId,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(job) = self.job_mut(id) else {
            return;
        };
        if let Some(file) = job.files.iter_mut().find(|each| each.id == file) {
            file.again();
        }
        if job.is_stopped() {
            self.restart(id, cx);
        } else {
            cx.notify();
        }
    }

    /// Goes on with a stopped job as it was: every missing file is sent again.
    fn retry(&mut self, id: ReleaseJobId, cx: &mut Context<'_, Self>) {
        if let Some(job) = self.job_mut(id)
            && job.is_stopped()
        {
            job.files.iter_mut().for_each(ReleaseFile::again);
            self.restart(id, cx);
        }
    }

    /// Takes the file `file` off the job unless it is uploaded: a queued, failed or cancelled
    /// file is forgotten, the one being sent is stopped first.
    pub fn remove_file(
        &mut self,
        id: ReleaseJobId,
        file: ReleaseFileId,
        cx: &mut Context<'_, Self>,
    ) {
        self.cancel_file(id, file, cx);
        if let Some(job) = self.job_mut(id) {
            job.files
                .retain(|each| each.id != file || each.state == ReleaseFileState::Uploaded);
        }
        cx.notify();
    }

    /// Stops one file; the others go on. The release is then not published by itself.
    pub fn cancel_file(
        &mut self,
        id: ReleaseJobId,
        file: ReleaseFileId,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(job) = self.job_mut(id) else {
            return;
        };
        let Some(entry) = job.files.iter_mut().find(|each| each.id == file) else {
            return;
        };
        match entry.state {
            ReleaseFileState::Waiting => entry.state = ReleaseFileState::Cancelled,
            ReleaseFileState::Sending { .. } => {
                entry.state = ReleaseFileState::Cancelled;
                // Snapshot `local` into its own Mutex so a later retry cannot overwrite the
                // version the cancelled attempt actually sent.
                let mut leftover = entry.clone();
                leftover.local = Arc::new(Mutex::new(entry.local.lock().clone()));
                job.leftovers.push(leftover);
                // Dropping the task abandons the request.
                job.step = None;
                self.advance(id, cx);
            }
            _ => return,
        }
        cx.notify();
    }

    /// Stops every file that is not uploaded yet. A write already on its way is not taken
    /// back, so a job whose publishing was sent finishes; before that, a cancel in the task
    /// centre keeps the draft (`ReleaseUploads::advance`).
    pub fn cancel(&mut self, id: ReleaseJobId, cx: &mut Context<'_, Self>) {
        let Some(job) = self.job_mut(id) else {
            return;
        };
        // The waiting ones first, so stopping the one being sent does not start the next.
        let waiting: Vec<ReleaseFileId> = job
            .files
            .iter()
            .filter(|file| file.state == ReleaseFileState::Waiting)
            .chain(
                job.files
                    .iter()
                    .filter(|file| matches!(file.state, ReleaseFileState::Sending { .. })),
            )
            .map(|file| file.id)
            .collect();
        for file in waiting {
            self.cancel_file(id, file, cx);
        }
    }

    /// Drops a stopped job (its release was deleted). A running one is left alone.
    pub fn forget(&mut self, repo: &RemoteRepo, release: ReleaseId) {
        self.jobs
            .retain(|job| !(job.is_stopped() && job.release == Some(release) && job.repo == *repo));
    }

    fn begin_task(
        &self,
        tag: &str,
        files: usize,
        interrupt: &Interrupt,
        cx: &mut Context<'_, Self>,
    ) -> TaskId {
        let label = match files {
            0 => format!("Saving {tag}"),
            1 => format!("Uploading 1 file to {tag}"),
            files => format!("Uploading {files} files to {tag}"),
        };
        self.tasks.update(cx, |tasks, cx| {
            let id =
                tasks.start_external(label.into(), JobKind::Network, Some(interrupt.clone()), cx);
            tasks.hold_quit(id);
            id
        })
    }

    /// A stopped job goes on, as a new task.
    fn restart(&mut self, id: ReleaseJobId, cx: &mut Context<'_, Self>) {
        let Some(job) = self.job(id) else {
            return;
        };
        let waiting = job
            .files
            .iter()
            .filter(|file| file.state == ReleaseFileState::Waiting)
            .count();
        let (tag, interrupt) = (job.tag.clone(), Interrupt::new());
        let task = self.begin_task(&tag, waiting, &interrupt, cx);
        if let Some(job) = self.job_mut(id) {
            job.interrupt = interrupt;
            job.task = task;
            job.problem = None;
        }
        self.advance(id, cx);
    }

    /// Starts the job's next step, or ends it.
    fn advance(&mut self, id: ReleaseJobId, cx: &mut Context<'_, Self>) {
        let Some(job) = self.job_mut(id) else {
            return;
        };
        if job.step.is_some() {
            return;
        }
        if job.tick.is_none() {
            job.tick = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(DOWNLOAD_PROGRESS_TICK).await;
                    if this.update(cx, |this, cx| this.tick(id, cx)).is_err() {
                        break;
                    }
                }
            }));
        }
        let waiting = job
            .files
            .iter()
            .find(|file| file.state == ReleaseFileState::Waiting)
            .map(|file| file.id);
        let missing = job.files.iter().any(ReleaseFile::is_missing);
        if job.problem.is_some() {
            self.stopped(id, cx);
        } else if let Some(save) = job.save.take() {
            self.save(id, save, cx);
        } else if job.interrupt.is_interrupted()
            && (job.publish || waiting.is_some() || !job.remove.is_empty())
        {
            self.cancelled(id, cx);
        } else if !job.remove.is_empty() {
            self.remove_marked(id, cx);
        } else if let Some(file) = waiting {
            self.upload(id, file, cx);
        } else if missing {
            self.stopped(id, cx);
        } else if job.publish || !job.leftovers.is_empty() {
            self.check_and_publish(id, cx);
        } else {
            self.done(id, cx);
        }
        cx.notify();
    }

    /// Stops the job before its next step, because the task centre's cancel was pressed.
    fn cancelled(&mut self, id: ReleaseJobId, cx: &mut Context<'_, Self>) {
        if let Some(job) = self.job_mut(id) {
            for file in &mut job.files {
                if file.state == ReleaseFileState::Waiting {
                    file.state = ReleaseFileState::Cancelled;
                }
            }
            if !job.files.iter().any(ReleaseFile::is_missing) {
                job.problem = Some("Saving it was cancelled.".into());
            }
        }
        self.stopped(id, cx);
    }

    /// Ends the current step and goes on.
    fn step_ended(&mut self, id: ReleaseJobId, cx: &mut Context<'_, Self>) {
        if let Some(job) = self.job_mut(id) {
            job.step = None;
        }
        self.advance(id, cx);
    }

    fn begin_step(&mut self, id: ReleaseJobId, step: Step, work: Task<()>) {
        if let Some(job) = self.job_mut(id) {
            job.step = Some((step, work));
        }
    }

    /// Queues `write` for the job's account and waits for GitHub's answer.
    fn submit(
        &self,
        job: &ReleaseJob,
        write: SaveWrite,
        cx: &mut Context<'_, Self>,
    ) -> Task<Result<SavedRelease, WriteError>> {
        let mut new = NewWrite::new(job.account.clone(), write.label, write.request);
        if let Some(key) = &job.sync_key {
            new = new.refreshes(key.clone());
        }
        let answer = self
            .github
            .writes
            .update(cx, |writes, cx| writes.submit(new, cx))
            .result;
        cx.background_spawn(async move {
            SavedRelease::from_response(&answer.await?).map_err(|_| WriteError::Incomplete)
        })
    }

    fn save(&mut self, id: ReleaseJobId, save: SaveWrite, cx: &mut Context<'_, Self>) {
        let Some(job) = self.job(id) else {
            return;
        };
        let answer = self.submit(job, save.clone(), cx);
        let work = cx.spawn(async move |this, cx| {
            let answer = answer.await;
            this.update(cx, |this, cx| {
                match answer {
                    Ok(saved) => {
                        if let Some(job) = this.job_mut(id) {
                            job.release = Some(ReleaseId(saved.id));
                            job.tag.clone_from(&saved.tag_name);
                            // Someone published the draft meanwhile: nothing is left to publish.
                            job.publish &= saved.draft;
                            job.saved = Some(saved);
                        }
                        cx.emit(ReleaseUploadsEvent::Saved(id));
                    }
                    Err(error) => {
                        // A retry saves the form before anything else.
                        if let Some(job) = this.job_mut(id) {
                            job.save = Some(save);
                        }
                        this.save_refused(id, error, cx);
                    }
                }
                this.step_ended(id, cx);
            })
            .ok();
        });
        self.begin_step(id, Step::Saving, work);
    }

    /// The form was refused: a job without a release ends here, another one stops.
    fn save_refused(&mut self, id: ReleaseJobId, error: WriteError, cx: &mut Context<'_, Self>) {
        let Some(job) = self.job_mut(id) else {
            return;
        };
        let words = SharedString::from(error.to_string());
        job.problem = Some(words.clone());
        for file in &mut job.files {
            if file.state == ReleaseFileState::Waiting {
                file.state = ReleaseFileState::Cancelled;
            }
        }
        if job.release.is_none() {
            let task = job.task;
            self.jobs.retain(|job| job.id != id);
            let state = TaskState::Failed {
                message: words,
                output: None,
            };
            self.tasks
                .update(cx, |tasks, cx| tasks.finish_external(task, state, None, cx));
        }
        cx.emit(ReleaseUploadsEvent::SaveRefused(id, error));
        cx.notify();
    }

    /// The job's client, while its account is signed in, with its repository and release.
    fn target(&self, id: ReleaseJobId, cx: &gpui::App) -> Option<(Client, RepoRef, ReleaseId)> {
        let job = self.job(id)?;
        let client = self
            .github
            .session
            .read(cx)
            .client_for_account(&job.account)?;
        let repo = RepoRef::new(job.repo.owner.clone(), job.repo.name.clone());
        Some((client, repo, job.release?))
    }

    /// Tells the session of a failed request, and gives the words for it.
    fn failed(&self, id: ReleaseJobId, error: &ApiError, cx: &mut Context<'_, Self>) -> String {
        if let Some(job) = self.job(id) {
            let account = job.account.clone();
            self.github.session.update(cx, |session, cx| {
                session.report_error(&account, error, cx);
            });
        }
        WriteError::from_api(error).to_string()
    }

    fn signed_out(&self, id: ReleaseJobId) -> String {
        self.job(id).map_or_else(String::new, |job| {
            format!("Sign in to {} to go on.", job.repo.host)
        })
    }

    /// The step failed as a whole: the job stops, saying `problem`.
    fn stop_with(&mut self, id: ReleaseJobId, problem: String, cx: &mut Context<'_, Self>) {
        if let Some(job) = self.job_mut(id) {
            job.problem = Some(problem.into());
        }
        self.step_ended(id, cx);
    }

    /// Deletes the files marked for it.
    fn remove_marked(&mut self, id: ReleaseJobId, cx: &mut Context<'_, Self>) {
        let Some((client, repo, release)) = self.target(id, cx) else {
            let problem = self.signed_out(id);
            self.stop_with(id, problem, cx);
            return;
        };
        let names = self.job(id).map_or_else(Vec::new, |job| job.remove.clone());
        let removing = cx.background_spawn(async move {
            let assets = client.release_assets(&repo, release).await?;
            for asset in assets.iter().filter(|asset| names.contains(&asset.name)) {
                client.delete_release_asset(&repo, asset.id).await?;
            }
            Ok::<(), ApiError>(())
        });
        let work = cx.spawn(async move |this, cx| {
            let removed = removing.await;
            this.update(cx, |this, cx| match removed {
                Ok(()) => {
                    if let Some(job) = this.job_mut(id) {
                        job.remove.clear();
                    }
                    this.step_ended(id, cx);
                }
                Err(error) => {
                    let words = this.failed(id, &error, cx);
                    this.stop_with(id, format!("Couldn't remove a file. {words}"), cx);
                }
            })
            .ok();
        });
        self.begin_step(id, Step::Removing, work);
    }

    /// Sends one file.
    fn upload(&mut self, id: ReleaseJobId, file: ReleaseFileId, cx: &mut Context<'_, Self>) {
        let target = self.target(id, cx);
        let signed_out = self.signed_out(id);
        let Some(job) = self.job_mut(id) else {
            return;
        };
        let Some(entry) = job.files.iter_mut().find(|each| each.id == file) else {
            return;
        };
        let Some((client, repo, release)) = target else {
            entry.state = ReleaseFileState::Failed(signed_out.into());
            self.advance(id, cx);
            return;
        };
        entry.state = ReleaseFileState::Sending { sent: 0 };
        let again = std::mem::replace(&mut entry.tried, true);
        let (local, unanswered) = (entry.local.clone(), entry.unanswered.clone());
        job.sent = Arc::default();
        let sent = job.sent.clone();
        let sending = cx.background_spawn(async move {
            send(&client, &repo, release, &local, again, &unanswered, sent).await
        });
        let work = cx.spawn(async move |this, cx| {
            let outcome = sending.await;
            this.update(cx, |this, cx| {
                if let Err(AssetError::Failed(error)) = &outcome {
                    this.failed(id, error, cx);
                }
                if let Some(job) = this.job_mut(id)
                    && let Some(entry) = job.files.iter_mut().find(|each| each.id == file)
                {
                    match outcome {
                        Ok(stored) => {
                            entry.name = stored.name;
                            entry.state = ReleaseFileState::Uploaded;
                        }
                        Err(error) => {
                            entry.state = ReleaseFileState::Failed(error.to_string().into());
                        }
                    }
                }
                this.step_ended(id, cx);
            })
            .ok();
        });
        self.begin_step(id, Step::Uploading(file), work);
    }

    /// Reads the release's files back, clears what cancelled uploads left, and publishes when
    /// every file of the job is there whole.
    fn check_and_publish(&mut self, id: ReleaseJobId, cx: &mut Context<'_, Self>) {
        let Some((client, repo, release)) = self.target(id, cx) else {
            let problem = self.signed_out(id);
            self.stop_with(id, problem, cx);
            return;
        };
        let Some(job) = self.job(id) else {
            return;
        };
        let publish = job.publish.then(|| SaveWrite {
            label: format!("Publish release {}", job.tag),
            request: release.publish(&repo),
        });
        let leftovers = job.leftovers.clone();
        let checking = cx.background_spawn(async move {
            let assets = client.release_assets(&repo, release).await?;
            for asset in assets.iter().filter(|asset| {
                !asset.is_whole()
                    && leftovers
                        .iter()
                        .any(|file| file.local.lock().file.is_kept_as(&asset.name))
            }) {
                client.delete_release_asset(&repo, asset.id).await?;
            }
            Ok::<Vec<StoredAsset>, ApiError>(assets)
        });
        let work = cx.spawn(async move |this, cx| {
            let checked = checking.await;
            let publishing = this.update(cx, |this, cx| {
                let assets = match checked {
                    Ok(assets) => assets,
                    Err(error) => {
                        let words = this.failed(id, &error, cx);
                        this.stop_with(id, format!("Couldn't check its files. {words}"), cx);
                        return None;
                    }
                };
                let job = this.job_mut(id)?;
                let arrived = job.take_arrived(&assets);
                for file in &mut job.files {
                    let whole = assets.iter().any(|asset| {
                        asset.is_whole() && asset.name == file.name && asset.size == file.size()
                    });
                    if !whole {
                        file.state = ReleaseFileState::Failed(
                            "The file is no longer on the release.".into(),
                        );
                    }
                }
                if let Some(name) = arrived {
                    let problem = format!(
                        "{name} had arrived before it was cancelled. Remove it, or go on to \
                         keep it."
                    );
                    this.stop_with(id, problem, cx);
                    return None;
                }
                let complete = !job.files.iter().any(ReleaseFile::is_missing)
                    && !job.interrupt.is_interrupted();
                let Some(publish) = publish.filter(|_| complete) else {
                    this.step_ended(id, cx);
                    return None;
                };
                let job = this.job(id)?;
                Some(this.submit(job, publish, cx))
            });
            let Ok(Some(publishing)) = publishing else {
                return;
            };
            let published = publishing.await;
            this.update(cx, |this, cx| match published {
                Ok(saved) => {
                    if let Some(job) = this.job_mut(id) {
                        job.saved = Some(saved);
                        job.step = None;
                    }
                    this.done(id, cx);
                }
                Err(error) => {
                    this.stop_with(id, format!("Couldn't publish it. {error}"), cx);
                }
            })
            .ok();
        });
        self.begin_step(id, Step::Publishing, work);
    }

    /// The job cannot go on by itself.
    fn stopped(&mut self, id: ReleaseJobId, cx: &mut Context<'_, Self>) {
        let this = cx.weak_entity();
        let Some(job) = self.job_mut(id) else {
            return;
        };
        job.tick = None;
        let task = job.task;
        let cancelled = (job.problem.is_none() || job.interrupt.is_interrupted())
            && !job
                .files
                .iter()
                .any(|file| matches!(file.state, ReleaseFileState::Failed(_)));
        let state = if cancelled {
            TaskState::Cancelled
        } else {
            TaskState::Failed {
                message: job.problem().unwrap_or_default(),
                output: None,
            }
        };
        let retry: Retry = Box::new(move |cx| {
            this.update(cx, |this, cx| this.retry(id, cx)).ok();
        });
        self.tasks.update(cx, |tasks, cx| {
            tasks.finish_external(task, state, Some(retry), cx);
        });
        cx.emit(ReleaseUploadsEvent::Stopped(id));
        cx.notify();
    }

    fn done(&mut self, id: ReleaseJobId, cx: &mut Context<'_, Self>) {
        let Some(at) = self.jobs.iter().position(|job| job.id == id) else {
            return;
        };
        let job = self.jobs.remove(at);
        self.tasks.update(cx, |tasks, cx| {
            tasks.finish_external(job.task, TaskState::Succeeded, None, cx);
        });
        debug_assert!(job.saved.is_some(), "a job begins by saving the release");
        if let Some(release) = job.saved {
            cx.emit(ReleaseUploadsEvent::Done(ReleaseDone {
                job: id,
                repo: job.repo,
                release,
                published: job.publish,
            }));
        }
        cx.notify();
    }

    /// Reads the bytes sent, and a cancel from the task centre.
    fn tick(&mut self, id: ReleaseJobId, cx: &mut Context<'_, Self>) {
        let Some(job) = self.job_mut(id) else {
            return;
        };
        if job.interrupt.is_interrupted() {
            self.cancel(id, cx);
            return;
        }
        let now = job.sent.load(Ordering::Relaxed);
        let Some(sent) = job.files.iter_mut().find_map(|file| match &mut file.state {
            ReleaseFileState::Sending { sent } => Some(sent),
            _ => None,
        }) else {
            return;
        };
        if *sent == now {
            return;
        }
        *sent = now;
        let (task, progress) = (job.task, job.progress());
        self.tasks.update(cx, |tasks, cx| {
            tasks.external_progress(task, progress, cx);
        });
        cx.notify();
    }
}

/// Uploads `local`, giving GitHub's entry and the file as it was sent. `again` is whether an
/// earlier attempt may have left something: that is settled first, and the file is taken as
/// it is now. Runs off the UI thread.
async fn send(
    client: &Client,
    repo: &RepoRef,
    release: ReleaseId,
    shared_local: &Mutex<LocalFile>,
    again: bool,
    unanswered: &AtomicBool,
    sent: Arc<AtomicU64>,
) -> Result<StoredAsset, AssetError> {
    let mut local = shared_local.lock().clone();
    if again {
        let before = local;
        local = LocalFile::inspect(&before.path).map_err(AssetError::Unreadable)?;
        match client
            .settle_asset(repo, release, &local.file)
            .await
            .map_err(AssetError::Failed)?
        {
            // The upload that lost its answer: the same file, already there.
            Settled::Arrived(stored) if local == before && unanswered.load(Ordering::Relaxed) => {
                *shared_local.lock() = local;
                return Ok(stored);
            }
            Settled::Arrived(_) | Settled::Taken => {
                return Err(AssetError::NameTaken {
                    name: local.name().to_owned(),
                });
            }
            Settled::Free => {}
        }
    }
    let source = local.open().map_err(AssetError::Unreadable)?;
    // Recorded once the attempt is certain, and before it: one that loses its answer still knows
    // the exact file it sent. A file that could not be opened leaves the version of the attempt
    // before, which is the one `unanswered` speaks of.
    *shared_local.lock() = local.clone();
    let progress = Box::new(move |bytes| sent.store(bytes, Ordering::Relaxed));
    unanswered.store(true, Ordering::Relaxed);
    let sent = client
        .upload_release_asset(repo, release, &local.file, Box::new(source), progress)
        .await;
    unanswered.store(
        matches!(&sent, Err(error) if may_have_arrived(error)),
        Ordering::Relaxed,
    );
    sent
}

/// Whether GitHub may have the whole file although the upload ended with `error`: neither it
/// refused the file nor was the file cut short here.
fn may_have_arrived(error: &AssetError) -> bool {
    match error {
        AssetError::Failed(error) => !matches!(
            error,
            ApiError::Unauthorized
                | ApiError::SsoRequired { .. }
                | ApiError::RateLimited { .. }
                | ApiError::Validation { .. }
                | ApiError::NotFound
        ),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(source: &mut FileSource) -> io::Result<Vec<u8>> {
        let mut all = Vec::new();
        while let Some(chunk) = source.next_chunk()? {
            assert!(chunk.len() <= CHUNK_BYTES, "one piece at a time");
            all.extend_from_slice(&chunk);
        }
        Ok(all)
    }

    #[test]
    fn a_file_is_sent_whole_in_pieces() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("app.bin");
        let bytes: Vec<u8> = (0..CHUNK_BYTES * 2 + 5)
            .map(|n| u8::try_from(n % 251).unwrap())
            .collect();
        std::fs::write(&path, &bytes).unwrap();
        let mut source = LocalFile::inspect(&path).unwrap().open().unwrap();
        assert!(read(&mut source).unwrap() == bytes);
    }

    /// Whatever happens to the file while it is sent, its last piece never goes out, so
    /// GitHub is always left with fewer bytes than it was told to expect.
    #[test]
    fn a_file_that_changes_while_it_is_sent_is_never_sent_whole() {
        type Change = fn(&Path, &[u8]);
        let changes: [(&str, Change); 3] = [
            ("cut short", |path, _| {
                File::options()
                    .write(true)
                    .open(path)
                    .unwrap()
                    .set_len(CHUNK_BYTES as u64 + 1)
                    .unwrap();
            }),
            ("grown", |path, bytes| {
                std::fs::write(path, [bytes, b"more"].concat()).unwrap();
            }),
            ("rewritten at the same size", |path, bytes| {
                let file = File::options().write(true).open(path).unwrap();
                std::os::unix::fs::FileExt::write_all_at(&file, b"x", bytes.len() as u64 - 1)
                    .unwrap();
                // A clock tick may not have passed since the file was made.
                let later = std::time::SystemTime::now() + std::time::Duration::from_secs(1);
                file.set_modified(later).unwrap();
            }),
        ];
        for (what, change) in changes {
            let folder = tempfile::tempdir().unwrap();
            let path = folder.path().join("app.bin");
            let bytes = vec![7; CHUNK_BYTES * 2 + 5];
            std::fs::write(&path, &bytes).unwrap();
            let mut source = LocalFile::inspect(&path).unwrap().open().unwrap();
            let mut sent = source.next_chunk().unwrap().unwrap().len();
            change(&path, &bytes);
            let error = loop {
                match source.next_chunk() {
                    Ok(Some(chunk)) => sent += chunk.len(),
                    Ok(None) => panic!("{what}: sent as if whole"),
                    Err(error) => break error,
                }
            };
            assert!(sent < bytes.len(), "{what}");
            assert_eq!(
                error.to_string(),
                "app.bin changed while it was uploading. Retry once it is finished.",
                "{what}"
            );
        }
    }

    #[test]
    fn what_cannot_be_uploaded_says_why() {
        let folder = tempfile::tempdir().unwrap();
        let at = |name: &str| folder.path().join(name);
        std::fs::write(at("empty.zip"), "").unwrap();
        std::fs::create_dir(at("dist")).unwrap();
        File::create(at("disk.img"))
            .unwrap()
            .set_len(lycoris_github::MAX_ASSET_BYTES)
            .unwrap();
        for (name, expected) in [
            (
                "empty.zip",
                "empty.zip is empty, and GitHub takes no empty files.",
            ),
            ("dist", "dist is a folder. Add an archive of it instead."),
            (
                "disk.img",
                "disk.img is too large: a release file must be smaller than 2 GiB.",
            ),
        ] {
            assert_eq!(LocalFile::inspect(&at(name)).unwrap_err(), expected);
        }
        assert!(
            LocalFile::inspect(&at("gone"))
                .unwrap_err()
                .starts_with("Couldn't read gone: ")
        );
    }
}
