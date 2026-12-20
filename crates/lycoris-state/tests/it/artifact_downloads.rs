//! Artifact downloads: an artifact is saved through `<target>.part` and renamed once
//! whole; a cancelled, failed or expired download leaves no file; a link that expired before
//! it was used is asked for again once; progress is reported at most four times a second and
//! never after the end; and the task centre shows each download with cancel and retry.
//!
//! The exchanges are `lycoris-github`'s `actions_artifact_*` fixtures (the API's 302, then
//! the signed blob without the token). The paced tests serve a hand-written blob of the same
//! shape one chunk at a time on the test clock, as a network would; repositories are
//! fictional.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use gpui::{AppContext as _, BackgroundExecutor, Entity, TestAppContext};
use lycoris_git::RemoteRepo;
use lycoris_github::{
    DOWNLOAD_CHUNK, DownloadProgress, DownloadProgressFn, DownloadSink, Host, ReplayTransport,
    Request, Response, Secret, SinkFailed, Transport, TransportError,
};
use lycoris_state::{
    ArtifactRequest, Capabilities, DownloadState, Downloads, GitHubContext, GitHubWrites,
    TaskCenter, TaskState, WindowActivity,
};
use lycoris_store::{CacheDb, DataDb, MemoryStore};
use serde_json::{Value, json};

use crate::support::{FakeGh, advance, replay, session, temp_paths, viewer_exchange};

const TOKEN: &str = "ghp_FAKEartifacttoken";

/// A replay whose downloads arrive one chunk per `pause` of the test clock.
struct Paced {
    replay: Arc<ReplayTransport>,
    executor: BackgroundExecutor,
    pause: Duration,
}

impl Transport for Paced {
    fn send(&self, request: Request) -> BoxFuture<'static, Result<Response, TransportError>> {
        self.replay.send(request)
    }

    fn download(
        &self,
        request: Request,
        mut sink: Box<dyn DownloadSink>,
        mut progress: DownloadProgressFn,
    ) -> BoxFuture<'static, Result<Response, TransportError>> {
        let answered = self.replay.send(request.max_bytes(u64::MAX));
        let (executor, pause) = (self.executor.clone(), self.pause);
        async move {
            let mut response = answered.await?;
            if !response.status.is_success() {
                return Ok(response);
            }
            let body = std::mem::take(&mut response.body);
            let total = Some(body.len() as u64);
            let mut received = 0;
            for chunk in body.chunks(DOWNLOAD_CHUNK) {
                executor.timer(pause).await;
                sink.write(chunk)
                    .map_err(|error| TransportError::Other(Box::new(SinkFailed(error))))?;
                received += chunk.len() as u64;
                progress(DownloadProgress { received, total });
            }
            Ok(response)
        }
        .boxed()
    }
}

/// What a test holds: the downloads, the task centre they report to, the replay, and the
/// folder files are saved in.
struct Fixture {
    downloads: Entity<Downloads>,
    tasks: Entity<TaskCenter>,
    replay: Arc<ReplayTransport>,
    folder: tempfile::TempDir,
    _root: tempfile::TempDir,
}

impl Fixture {
    /// Signed in over `exchanges`; downloads arrive at once, or one chunk per `pause`.
    fn new(exchanges: Vec<Value>, pause: Option<Duration>, cx: &mut TestAppContext) -> Fixture {
        let mut all = vec![viewer_exchange(TOKEN, "octocat")];
        all.extend(exchanges);
        let replay = replay(Value::Array(all));
        let transport: Arc<dyn Transport> = match pause {
            Some(pause) => Arc::new(Paced {
                replay: replay.clone(),
                executor: cx.executor(),
                pause,
            }),
            None => replay.clone(),
        };
        let (_, session) = session(
            cx,
            Arc::new(MemoryStore::new()),
            transport,
            Arc::new(FakeGh::default()),
        );
        let task = session.update(cx, |session, cx| {
            session.sign_in_with_token(
                Host::new("github.com").unwrap(),
                Secret::new(TOKEN.to_owned()),
                cx,
            )
        });
        cx.run_until_parked();
        cx.foreground_executor().block_test(task).unwrap();
        let (root, paths) = temp_paths();
        let data = Arc::new(DataDb::open(&paths).unwrap());
        let context = GitHubContext {
            session: session.clone(),
            cache: Arc::new(CacheDb::open(&paths).unwrap()),
            writes: cx.new(|_| GitHubWrites::new(session.clone(), data)),
            activity: cx.new(|_| WindowActivity::new()),
            capabilities: cx.new(|_| Capabilities::new()),
        };
        let tasks = cx.new(|_| TaskCenter::new());
        let downloads = cx.new(|_| Downloads::new(context, tasks.clone()));
        Fixture {
            downloads,
            tasks,
            replay,
            folder: tempfile::tempdir().unwrap(),
            _root: root,
        }
    }

    /// Over one of `lycoris-github`'s fixtures.
    fn over(fixture: &str, cx: &mut TestAppContext) -> Fixture {
        let fixture: Value = serde_json::from_str(fixture).unwrap();
        Fixture::new(fixture["exchanges"].as_array().unwrap().clone(), None, cx)
    }

    fn target(&self, name: &str) -> PathBuf {
        self.folder.path().join(name)
    }

    fn start(&self, artifact_id: u64, name: &str, size: u64, cx: &mut TestAppContext) -> PathBuf {
        let target = self.target(&format!("{name}.zip"));
        let request = ArtifactRequest {
            repo: repo(),
            artifact_id,
            name: name.to_owned(),
            size,
            target: target.clone(),
        };
        self.downloads
            .update(cx, |downloads, cx| downloads.start(request, cx));
        target
    }

    fn state(&self, artifact_id: u64, cx: &mut TestAppContext) -> DownloadState {
        self.downloads.read_with(cx, |downloads, _| {
            downloads.state(&repo(), artifact_id).cloned().unwrap()
        })
    }

    /// The state of the newest task in the task centre, with whether it can be retried.
    fn task(&self, cx: &mut TestAppContext) -> (String, TaskState, bool) {
        self.tasks.read_with(cx, |tasks, _| {
            let task = tasks.tasks().max_by_key(|task| task.id).unwrap();
            (
                task.label.to_string(),
                task.state.clone(),
                tasks.can_retry(task.id),
            )
        })
    }

    /// The files in the save folder, sorted.
    fn files(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.folder.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn assert_finished(&self) {
        assert_eq!(self.replay.unused(), Vec::<String>::new());
        assert_eq!(self.replay.unmatched(), Vec::<String>::new());
    }
}

fn repo() -> RemoteRepo {
    RemoteRepo {
        host: "github.com".to_owned(),
        owner: "octocat".to_owned(),
        name: "Hello-World".to_owned(),
    }
}

/// Artifact 504's download: the API's 302 to a signed blob, then `chunks` transport chunks
/// of zeros from the blob host.
fn paced_artifact(chunks: usize) -> Vec<Value> {
    let blob = "https://productionresultssa3.blob.core.windows.net/actions-results/7c5e/\
                artifacts/site.zip?sig=FAKEsignature&sp=r";
    vec![
        json!({
            "request": {
                "method": "GET",
                "url": "https://api.github.com/repos/octocat/Hello-World/actions/artifacts/504/zip"
            },
            "response": { "status": 302, "headers": { "location": blob } }
        }),
        json!({
            "request": { "method": "GET", "url": blob },
            "response": {
                "status": 200,
                "headers": { "content-type": "application/zip" },
                "body_fill": { "byte": 0, "len": chunks * DOWNLOAD_CHUNK }
            }
        }),
    ]
}

/// Counts how often `entity` notifies.
fn count_notifies<T: 'static>(entity: &Entity<T>, cx: &mut TestAppContext) -> Arc<AtomicUsize> {
    let count = Arc::new(AtomicUsize::new(0));
    let counted = count.clone();
    cx.update(|cx| {
        cx.observe(entity, move |_, _| {
            counted.fetch_add(1, Ordering::Relaxed);
        })
        .detach();
    });
    count
}

/// The part file a download to `target` is writing: `.<name>.<random>.part` beside it.
fn part_of(target: &Path) -> PathBuf {
    let name = target.file_name().unwrap().to_string_lossy().into_owned();
    std::fs::read_dir(target.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            let file = path.file_name().unwrap().to_string_lossy();
            file.starts_with(&format!(".{name}.")) && file.ends_with(".part")
        })
        .expect("a part file is being written")
}

#[gpui::test]
fn an_artifact_is_saved_whole_under_the_chosen_name(cx: &mut TestAppContext) {
    let fixture = Fixture::over(
        include_str!("../../../lycoris-github/tests/fixtures/actions_artifact_download.json"),
        cx,
    );
    let target = fixture.start(501, "coverage-report", 22, cx);
    assert_eq!(
        fixture.state(501, cx),
        DownloadState::Running {
            received: 0,
            total: 22,
            cancelling: false
        },
        "drawn as running in the click's frame"
    );
    cx.run_until_parked();

    // The fixture's blob: an empty zip archive.
    let mut zip = vec![80, 75, 5, 6];
    zip.resize(22, 0);
    assert_eq!(std::fs::read(&target).unwrap(), zip);
    assert_eq!(
        fixture.files(),
        ["coverage-report.zip"],
        "no part file stays"
    );
    assert_eq!(
        fixture.state(501, cx),
        DownloadState::Saved {
            path: target,
            bytes: 22
        }
    );
    let (label, state, can_retry) = fixture.task(cx);
    assert_eq!(label, "Downloading coverage-report");
    assert_eq!(state, TaskState::Succeeded);
    assert!(!can_retry);
    fixture.assert_finished();
}

#[gpui::test]
fn a_link_that_expired_is_asked_for_again_once(cx: &mut TestAppContext) {
    let fixture = Fixture::over(
        include_str!("../../../lycoris-github/tests/fixtures/actions_artifact_expired_link.json"),
        cx,
    );
    let target = fixture.start(501, "coverage-report", 22, cx);
    cx.run_until_parked();

    assert!(matches!(
        fixture.state(501, cx),
        DownloadState::Saved { bytes: 22, .. }
    ));
    assert_eq!(std::fs::read(&target).unwrap().len(), 22);
    assert_eq!(fixture.files(), ["coverage-report.zip"]);
    // Two links asked of the API, two blobs asked of the blob host, and no more.
    assert_eq!(fixture.replay.requests().len() - 1, 4);
    fixture.assert_finished();
}

#[gpui::test]
fn an_artifact_github_removed_reads_as_expired_and_leaves_no_file(cx: &mut TestAppContext) {
    let fixture = Fixture::over(
        include_str!("../../../lycoris-github/tests/fixtures/actions_artifact_gone.json"),
        cx,
    );
    fixture.start(502, "old-build", 1_024, cx);
    cx.run_until_parked();

    assert_eq!(fixture.state(502, cx), DownloadState::Expired);
    assert_eq!(fixture.files(), Vec::<String>::new());
    let (_, state, can_retry) = fixture.task(cx);
    assert!(
        matches!(&state, TaskState::Failed { message, .. } if message == "old-build has expired"),
        "{state:?}"
    );
    assert!(!can_retry, "asking again gives the same answer");
    fixture.assert_finished();
}

#[gpui::test]
fn a_64_mb_artifact_is_written_to_disk(cx: &mut TestAppContext) {
    let fixture = Fixture::over(
        include_str!("../../../lycoris-github/tests/fixtures/actions_artifact_large.json"),
        cx,
    );
    let size = 64 * 1024 * 1024;
    let target = fixture.start(503, "release-build", size, cx);
    cx.run_until_parked();

    assert_eq!(
        fixture.state(503, cx),
        DownloadState::Saved {
            path: target.clone(),
            bytes: size
        }
    );
    assert_eq!(std::fs::metadata(&target).unwrap().len(), size);
    assert_eq!(fixture.files(), ["release-build.zip"]);
    fixture.assert_finished();
}

#[gpui::test]
fn cancelling_stops_at_the_next_chunk_and_leaves_no_file(cx: &mut TestAppContext) {
    let pause = Duration::from_millis(100);
    let fixture = Fixture::new(paced_artifact(20), Some(pause), cx);
    let target = fixture.start(504, "site", 20 * DOWNLOAD_CHUNK as u64, cx);
    // Five chunks arrive.
    advance(cx, 550);
    let part = part_of(&target);
    assert_eq!(
        std::fs::metadata(&part).unwrap().len(),
        5 * DOWNLOAD_CHUNK as u64,
        "written as it arrives, under the part name"
    );
    assert!(!target.exists());

    fixture
        .downloads
        .update(cx, |downloads, cx| downloads.cancel(&repo(), 504, cx));
    assert!(
        matches!(
            fixture.state(504, cx),
            DownloadState::Running {
                cancelling: true,
                ..
            }
        ),
        "drawn as cancelling in the click's frame"
    );
    advance(cx, 100);

    assert_eq!(fixture.state(504, cx), DownloadState::Cancelled);
    assert_eq!(fixture.files(), Vec::<String>::new(), "no file is left");
    let (_, state, can_retry) = fixture.task(cx);
    assert_eq!(state, TaskState::Cancelled);
    assert!(can_retry);
    // Nothing more arrives or is written afterwards.
    advance(cx, 5_000);
    assert_eq!(fixture.files(), Vec::<String>::new());
    fixture.assert_finished();
}

#[gpui::test]
fn the_task_centre_cancels_and_retries_a_download(cx: &mut TestAppContext) {
    let pause = Duration::from_millis(100);
    let mut exchanges = paced_artifact(4);
    exchanges.extend(paced_artifact(4));
    let fixture = Fixture::new(exchanges, Some(pause), cx);
    let target = fixture.start(504, "site", 4 * DOWNLOAD_CHUNK as u64, cx);
    advance(cx, 150);

    let id = fixture
        .tasks
        .read_with(cx, |tasks, _| tasks.running().next().unwrap().id);
    assert!(fixture.tasks.update(cx, |tasks, _| tasks.cancel(id)));
    advance(cx, 100);
    assert_eq!(fixture.state(504, cx), DownloadState::Cancelled);
    assert_eq!(fixture.files(), Vec::<String>::new());

    assert!(fixture.tasks.update(cx, |tasks, cx| tasks.retry(id, cx)));
    advance(cx, 1_000);
    assert_eq!(
        fixture.state(504, cx),
        DownloadState::Saved {
            path: target,
            bytes: 4 * DOWNLOAD_CHUNK as u64
        }
    );
    assert_eq!(fixture.files(), ["site.zip"]);
    fixture.assert_finished();
}

#[gpui::test]
fn progress_is_reported_at_most_four_times_a_second_and_never_after_the_end(
    cx: &mut TestAppContext,
) {
    // 40 chunks, one every 50 ms: two seconds of download, twenty chunks a second.
    let (chunks, pause) = (40, Duration::from_millis(50));
    let fixture = Fixture::new(paced_artifact(chunks), Some(pause), cx);
    let size = (chunks * DOWNLOAD_CHUNK) as u64;
    let notifies = count_notifies(&fixture.downloads, cx);
    let task_notifies = count_notifies(&fixture.tasks, cx);
    fixture.start(504, "site", size, cx);
    cx.run_until_parked();
    let started = (
        notifies.load(Ordering::Relaxed),
        task_notifies.load(Ordering::Relaxed),
    );

    // Half-way: progress is on screen and in the task centre.
    advance(cx, 1_000);
    let DownloadState::Running {
        received, total, ..
    } = fixture.state(504, cx)
    else {
        panic!("still running after a second");
    };
    assert!(received > 0 && received < size, "{received}");
    assert_eq!(total, size);
    let (_, state, _) = fixture.task(cx);
    let TaskState::Running {
        progress: Some(progress),
    } = state
    else {
        panic!("the task centre shows progress");
    };
    assert_eq!((progress.done, progress.total), (received, Some(size)));

    advance(cx, 1_500);
    assert!(matches!(
        fixture.state(504, cx),
        DownloadState::Saved { .. }
    ));
    // The budget itself, not the constant under test: four a second, for 2.5 seconds.
    let ticks = 4 * 5 / 2;
    let ended = (
        notifies.load(Ordering::Relaxed),
        task_notifies.load(Ordering::Relaxed),
    );
    // Forty chunks arrived; observers heard of at most one change per tick, and the end.
    assert!(
        ended.0 - started.0 <= ticks + 1,
        "the downloads notified {} times for {chunks} chunks",
        ended.0 - started.0
    );
    assert!(
        ended.1 - started.1 <= ticks + 1,
        "the task centre notified {} times for {chunks} chunks",
        ended.1 - started.1
    );
    assert!(ended.0 - started.0 >= 4, "progress was reported on the way");

    // Nothing is reported after the end.
    advance(cx, 10_000);
    assert_eq!(
        (
            notifies.load(Ordering::Relaxed),
            task_notifies.load(Ordering::Relaxed)
        ),
        ended
    );
    fixture.assert_finished();
}
