//! Artifact downloads: a run's artifact saved as a zip where the user chose.
//!
//! [`Downloads`] is one GPUI entity per app. [`Downloads::start`] saves an artifact to a
//! part file beside the target and renames it to `<target>` once every byte is written, so
//! the chosen name never holds half a file. The part file is `.<name>.<random>.part`, made
//! new (never an existing file or a symlink someone left there), readable by the user only,
//! so two downloads to one name never share it. A download that is cancelled, fails or is
//! dropped (the app quitting) removes its part file. Each download is a task in the task centre (progress, cancel, retry), and the
//! screen that shows the artifact reads [`Downloads::state`].
//!
//! # Threading and memory
//!
//! Artifacts reach gigabytes, so the body is never held whole and never touches the UI
//! thread: the transport hands each chunk to a sink that writes it to the part file, on the
//! transport's own thread, and the file is created, renamed and removed on the background
//! executor. See `Transport::download` in `lycoris-github`.
//!
//! # Progress
//!
//! The transport reports every chunk, which for a fast download is hundreds of reports a
//! second. They only store two numbers. A timer on the UI thread reads those numbers every
//! [`DOWNLOAD_PROGRESS_TICK`] and notifies when they moved, so views and the task centre
//! hear of progress at most four times a second, and the timer goes away with the download,
//! so nothing is reported after its end.
//!
//! # Cancelling
//!
//! [`Downloads::cancel`] and the task centre's cancel set the same flag; the sink refuses
//! the next chunk, which ends the download. Until then the state says it is cancelling.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use gpui::{AppContext as _, Context, Entity, SharedString, Task, WeakEntity};
use lycoris_git::{Interrupt, Progress, RemoteRepo};
use lycoris_github::{ApiError, Client, DownloadProgress, DownloadSink, RepoRef};

use crate::JobKind;
use crate::github::scope::GitHubContext;
use crate::tasks::{Retry, TaskCenter, TaskId, TaskState};

/// How often a running download's progress is read and reported: four times a second.
pub const DOWNLOAD_PROGRESS_TICK: Duration = Duration::from_millis(250);

/// One artifact and where to save it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactRequest {
    /// The repository the artifact belongs to.
    pub repo: RemoteRepo,
    /// The artifact.
    pub artifact_id: u64,
    /// Its name, for the task centre ("Downloading coverage").
    pub name: String,
    /// The zip's size as GitHub lists it, shown as the total until the download says its own.
    pub size: u64,
    /// The file to save, as the user chose it.
    pub target: PathBuf,
}

/// Where a download stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadState {
    /// Running.
    Running {
        /// Bytes written so far.
        received: u64,
        /// The zip's size.
        total: u64,
        /// Whether it was asked to stop and has not ended yet.
        cancelling: bool,
    },
    /// Saved whole at `path`.
    Saved {
        /// The file.
        path: PathBuf,
        /// Its size in bytes.
        bytes: u64,
    },
    /// Stopped by the user; nothing was left on disk.
    Cancelled,
    /// GitHub no longer has the artifact (retention removed it).
    Expired,
    /// Failed, in plain words; nothing was left on disk.
    Failed(SharedString),
}

impl DownloadState {
    /// Whether the download still runs.
    pub fn is_running(&self) -> bool {
        matches!(self, DownloadState::Running { .. })
    }
}

/// The numbers a running download's transport updates and the UI thread reads on its timer.
#[derive(Debug, Default)]
struct Counters {
    received: AtomicU64,
    /// 0 until the download reports its size.
    total: AtomicU64,
}

/// Writes chunks to the part file until asked to stop.
struct PartFile {
    file: File,
    interrupt: Interrupt,
}

impl DownloadSink for PartFile {
    fn write(&mut self, chunk: &[u8]) -> io::Result<()> {
        if self.interrupt.is_interrupted() {
            return Err(io::Error::other("the download was cancelled"));
        }
        self.file.write_all(chunk)
    }
}

/// A new part file beside `target` (module docs): `.<name>.<random>.part`, created
/// exclusively with mode 0600 and removed when dropped unless it was persisted.
fn part_file(target: &Path) -> io::Result<tempfile::NamedTempFile> {
    let parent = match target.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let mut prefix = std::ffi::OsString::from(".");
    prefix.push(target.file_name().unwrap_or_default());
    prefix.push(".");
    tempfile::Builder::new()
        .prefix(&prefix)
        .suffix(".part")
        .tempfile_in(parent)
}

/// Why a download saved nothing.
#[derive(Debug)]
enum SaveError {
    Cancelled,
    Expired,
    Failed(String),
}

/// Saves the artifact of `request` to its target through a part file and returns its size.
/// Whatever ends it early, the part file is removed (also when this future is dropped: the
/// part file is removed with it). Runs off the UI thread.
async fn save(
    client: Client,
    request: ArtifactRequest,
    counters: Arc<Counters>,
    interrupt: Interrupt,
) -> Result<u64, SaveError> {
    let file_name = request
        .target
        .file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
    let cannot_write =
        |error: &io::Error| SaveError::Failed(format!("Couldn't write {file_name}: {error}"));
    let part = part_file(&request.target).map_err(|error| cannot_write(&error))?;
    let file = part.reopen().map_err(|error| cannot_write(&error))?;
    let sink = PartFile {
        file,
        interrupt: interrupt.clone(),
    };
    let progress = move |progress: DownloadProgress| {
        counters
            .received
            .store(progress.received, Ordering::Relaxed);
        counters
            .total
            .store(progress.total.unwrap_or(0), Ordering::Relaxed);
    };
    let repo = RepoRef::new(&request.repo.owner, &request.repo.name);
    let downloaded = client
        .download_artifact(
            &repo,
            request.artifact_id,
            Box::new(sink),
            Box::new(progress),
        )
        .await;
    let saved = match downloaded {
        Ok(bytes) => {
            return part
                .persist(&request.target)
                .map(|_| bytes)
                .map_err(|error| cannot_write(&error.error));
        }
        Err(_) if interrupt.is_interrupted() => Err(SaveError::Cancelled),
        Err(ApiError::Http { status, .. }) if status.as_u16() == 410 => Err(SaveError::Expired),
        Err(ApiError::Transport(error)) if error.sink_failure().is_some() => Err(error
            .sink_failure()
            .map_or(SaveError::Cancelled, cannot_write)),
        Err(error) => Err(SaveError::Failed(format!(
            "Couldn't download {}: {error}",
            request.name
        ))),
    };
    if let Err(error) = part.close()
        && error.kind() != io::ErrorKind::NotFound
    {
        tracing::warn!(%error, "could not remove a download's part file");
    }
    saved
}

/// Maximum finished (saved/failed/cancelled/expired) download entries kept in memory.
/// Running downloads are never evicted.
const DOWNLOADS_HISTORY_CAPACITY: usize = 128;

/// One artifact: a repository and the artifact's id.
type ArtifactKey = (RemoteRepo, u64);

/// A download and what keeps it going.
struct Entry {
    request: ArtifactRequest,
    state: DownloadState,
    counters: Arc<Counters>,
    interrupt: Interrupt,
    task_id: TaskId,
    /// The download itself; `None` once it ended.
    work: Option<Task<()>>,
    /// The progress timer; `None` once the download ended, so nothing is reported after.
    tick: Option<Task<()>>,
    /// Sequence number when this download finished (`None` while running), for eviction.
    finished_seq: Option<u64>,
}

/// The app's artifact downloads, running and ended: a GPUI entity, one per app. Notifies
/// when a download starts, moves (at most every [`DOWNLOAD_PROGRESS_TICK`]) and ends.
pub struct Downloads {
    github: GitHubContext,
    tasks: Entity<TaskCenter>,
    entries: HashMap<ArtifactKey, Entry>,
    finish_seq: u64,
}

impl std::fmt::Debug for Downloads {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Downloads")
            .field("downloads", &self.entries.len())
            .finish_non_exhaustive()
    }
}

impl Downloads {
    /// No downloads yet. They report to `tasks`.
    pub fn new(github: GitHubContext, tasks: Entity<TaskCenter>) -> Downloads {
        Downloads {
            github,
            tasks,
            entries: HashMap::new(),
            finish_seq: 0,
        }
    }

    /// Where the latest download of the artifact stands; `None` when it was never started.
    pub fn state(&self, repo: &RemoteRepo, artifact_id: u64) -> Option<&DownloadState> {
        self.entries
            .get(&(repo.clone(), artifact_id))
            .map(|entry| &entry.state)
    }

    /// Starts saving the artifact of `request`. Nothing happens while an earlier download of
    /// the same artifact still runs.
    pub fn start(&mut self, request: ArtifactRequest, cx: &mut Context<'_, Self>) {
        let key = (request.repo.clone(), request.artifact_id);
        if self
            .entries
            .get(&key)
            .is_some_and(|entry| entry.state.is_running())
        {
            return;
        }
        let interrupt = Interrupt::new();
        let label = SharedString::from(format!("Downloading {}", request.name));
        let task_id = self.tasks.update(cx, |tasks, cx| {
            tasks.start_external(label, JobKind::Network, Some(interrupt.clone()), cx)
        });
        let counters = Arc::new(Counters::default());
        let mut entry = Entry {
            state: DownloadState::Running {
                received: 0,
                total: request.size,
                cancelling: false,
            },
            request: request.clone(),
            counters: counters.clone(),
            interrupt: interrupt.clone(),
            task_id,
            work: None,
            tick: None,
            finished_seq: None,
        };
        let Some(client) = self.github.session.read(cx).client_for_repo(&request.repo) else {
            entry.state = DownloadState::Failed(SharedString::from(format!(
                "Sign in to {} to download artifacts",
                request.repo.host
            )));
            self.finish_seq += 1;
            entry.finished_seq = Some(self.finish_seq);
            self.report_end(&entry, cx.weak_entity(), cx);
            self.entries.insert(key, entry);
            self.evict_finished();
            cx.notify();
            return;
        };
        entry.work = Some(cx.spawn({
            let key = key.clone();
            async move |this, cx| {
                let saved = cx
                    .background_spawn(save(client, request, counters, interrupt))
                    .await;
                this.update(cx, |this, cx| this.ended(&key, saved, cx)).ok();
            }
        }));
        entry.tick = Some(cx.spawn({
            let key = key.clone();
            async move |this, cx| {
                loop {
                    cx.background_executor().timer(DOWNLOAD_PROGRESS_TICK).await;
                    if this.update(cx, |this, cx| this.tick(&key, cx)).is_err() {
                        break;
                    }
                }
            }
        }));
        self.entries.insert(key, entry);
        cx.notify();
    }

    /// Asks the artifact's running download to stop. It ends as [`DownloadState::Cancelled`]
    /// once the transport noticed, which is at its next chunk.
    pub fn cancel(&mut self, repo: &RemoteRepo, artifact_id: u64, cx: &mut Context<'_, Self>) {
        let Some(entry) = self.entries.get_mut(&(repo.clone(), artifact_id)) else {
            return;
        };
        if let DownloadState::Running { cancelling, .. } = &mut entry.state
            && !*cancelling
        {
            *cancelling = true;
            entry.interrupt.interrupt();
            cx.notify();
        }
    }

    /// Reads a running download's numbers and reports them when they moved.
    fn tick(&mut self, key: &ArtifactKey, cx: &mut Context<'_, Self>) {
        let Some(entry) = self.entries.get_mut(key) else {
            return;
        };
        let DownloadState::Running {
            received,
            total,
            cancelling,
        } = &mut entry.state
        else {
            return;
        };
        let now = entry.counters.received.load(Ordering::Relaxed);
        let size = match entry.counters.total.load(Ordering::Relaxed) {
            0 => entry.request.size,
            reported => reported,
        };
        let stopping = entry.interrupt.is_interrupted();
        if (now, size, stopping) == (*received, *total, *cancelling) {
            return;
        }
        (*received, *total, *cancelling) = (now, size, stopping);
        let progress = Progress {
            phase: "Downloading".to_owned(),
            done: now,
            total: (size > 0).then_some(size),
            bytes: Some(now),
            finished: false,
        };
        let id = entry.task_id;
        self.tasks
            .update(cx, |tasks, cx| tasks.external_progress(id, progress, cx));
        cx.notify();
    }

    /// The download of `key` ended: its timer goes first, then its state and its task.
    fn ended(
        &mut self,
        key: &ArtifactKey,
        saved: Result<u64, SaveError>,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(mut entry) = self.entries.remove(key) else {
            return;
        };
        entry.tick = None;
        entry.work = None;
        entry.state = match saved {
            Ok(bytes) => DownloadState::Saved {
                path: entry.request.target.clone(),
                bytes,
            },
            Err(SaveError::Cancelled) => DownloadState::Cancelled,
            Err(SaveError::Expired) => DownloadState::Expired,
            Err(SaveError::Failed(message)) => DownloadState::Failed(message.into()),
        };
        self.finish_seq += 1;
        entry.finished_seq = Some(self.finish_seq);
        self.report_end(&entry, cx.weak_entity(), cx);
        self.entries.insert(key.clone(), entry);
        self.evict_finished();
        cx.notify();
    }

    /// Drops the oldest finished download records past [`DOWNLOADS_HISTORY_CAPACITY`].
    fn evict_finished(&mut self) {
        let mut finished = self
            .entries
            .values()
            .filter(|entry| entry.finished_seq.is_some())
            .count();
        while finished > DOWNLOADS_HISTORY_CAPACITY {
            let Some(oldest) = self
                .entries
                .iter()
                .filter_map(|(key, entry)| Some((entry.finished_seq?, key)))
                .min_by_key(|(seq, _)| *seq)
                .map(|(_, key)| key.clone())
            else {
                break;
            };
            self.entries.remove(&oldest);
            finished -= 1;
        }
    }

    /// Ends the task-centre entry of an ended download. A failed or cancelled one can be
    /// retried from there: it starts the same download again.
    fn report_end(&self, entry: &Entry, this: WeakEntity<Downloads>, cx: &mut Context<'_, Self>) {
        let state = match &entry.state {
            DownloadState::Running { .. } => return,
            DownloadState::Saved { .. } => TaskState::Succeeded,
            DownloadState::Cancelled => TaskState::Cancelled,
            DownloadState::Expired => TaskState::Failed {
                message: SharedString::from(format!("{} has expired", entry.request.name)),
                output: None,
            },
            DownloadState::Failed(message) => TaskState::Failed {
                message: message.clone(),
                output: None,
            },
        };
        let retry: Option<Retry> = matches!(
            entry.state,
            DownloadState::Cancelled | DownloadState::Failed(_)
        )
        .then(|| {
            let request = entry.request.clone();
            let retry: Retry = Box::new(move |cx| {
                this.update(cx, |this, cx| this.start(request, cx)).ok();
            });
            retry
        });
        let id = entry.task_id;
        self.tasks
            .update(cx, |tasks, cx| tasks.finish_external(id, state, retry, cx));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_part_file_is_new_private_and_beside_the_target() {
        use std::os::unix::fs::{PermissionsExt as _, symlink};
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("coverage.zip");
        // A link a stranger left where a predictable part name would be: never followed.
        let victim = dir.path().join("victim");
        std::fs::write(&victim, "keep").unwrap();
        symlink(&victim, dir.path().join("coverage.zip.part")).unwrap();

        let (first, second) = (part_file(&target).unwrap(), part_file(&target).unwrap());
        assert_ne!(first.path(), second.path(), "two downloads never share one");
        for part in [&first, &second] {
            assert_eq!(part.path().parent(), Some(dir.path()));
            let name = part
                .path()
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned();
            assert!(
                name.starts_with(".coverage.zip.")
                    && part
                        .path()
                        .extension()
                        .is_some_and(|extension| extension == "part"),
                "{name}"
            );
            let mode = std::fs::metadata(part.path()).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let path = first.path().to_owned();
        drop(first);
        assert!(!path.exists(), "dropped means removed");
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep");
    }

    #[test]
    fn the_sink_writes_until_asked_to_stop() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("artifact.zip.part");
        let interrupt = Interrupt::new();
        let mut sink = PartFile {
            file: File::create(&path).unwrap(),
            interrupt: interrupt.clone(),
        };
        sink.write(b"first ").unwrap();
        sink.write(b"second").unwrap();
        interrupt.interrupt();
        assert!(sink.write(b" third").is_err());
        drop(sink);
        assert_eq!(std::fs::read(&path).unwrap(), b"first second");
    }

    #[gpui::test]
    fn downloads_eviction_caps_finished_entries_while_keeping_running(
        cx: &mut gpui::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let paths = lycoris_store::Paths::under(dir.path());
        let cache = Arc::new(lycoris_store::CacheDb::open(&paths).unwrap());
        let data = Arc::new(lycoris_store::DataDb::open(&paths).unwrap());
        let notices = cx.new(|_| crate::NoticeCenter::new());
        let transport =
            Arc::new(lycoris_github::ReplayTransport::from_json(r#"{"exchanges":[]}"#).unwrap());
        let session = cx.new(|cx| {
            crate::Session::new(
                crate::SessionServices {
                    secrets: Arc::new(lycoris_store::MemoryStore::new()),
                    transport,
                    gh: Arc::new(crate::GhCliCommand),
                },
                notices,
                cx,
            )
        });
        let github = GitHubContext {
            session: session.clone(),
            cache,
            writes: cx.new(|_| crate::GitHubWrites::new(session, data)),
            activity: cx.new(|_| crate::WindowActivity::new()),
            capabilities: cx.new(|_| crate::Capabilities::new()),
        };
        let tasks = cx.new(|_| TaskCenter::new());
        let downloads = cx.new(|_| Downloads::new(github, tasks));
        downloads.update(cx, |this, _| {
            let repo = RemoteRepo {
                host: "github.com".to_owned(),
                owner: "o".to_owned(),
                name: "r".to_owned(),
            };
            let make = |id: u64, seq: Option<u64>, state: DownloadState| Entry {
                request: ArtifactRequest {
                    repo: repo.clone(),
                    artifact_id: id,
                    name: format!("a-{id}"),
                    size: 10,
                    target: dir.path().join(format!("{id}.zip")),
                },
                state,
                counters: Arc::new(Counters::default()),
                interrupt: Interrupt::new(),
                task_id: TaskId::for_tests(id),
                work: None,
                tick: None,
                finished_seq: seq,
            };
            // Insert one active running download and more finished downloads than the cap.
            this.entries.insert(
                (repo.clone(), 9999),
                make(
                    9999,
                    None,
                    DownloadState::Running {
                        received: 1,
                        total: 10,
                        cancelling: false,
                    },
                ),
            );
            for id in 0..u64::try_from(DOWNLOADS_HISTORY_CAPACITY + 25).unwrap() {
                this.entries.insert(
                    (repo.clone(), id),
                    make(id, Some(id + 1), DownloadState::Cancelled),
                );
            }
            this.evict_finished();
            assert_eq!(this.entries.len(), DOWNLOADS_HISTORY_CAPACITY + 1);
            assert!(this.entries.contains_key(&(repo.clone(), 9999)));
            assert!(!this.entries.contains_key(&(repo, 0)));
        });
    }
}
