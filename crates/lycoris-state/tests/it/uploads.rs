//! The attachment upload queue: refused with zero requests while `[uploads] enabled`
//! is off or for an Enterprise Server; with it on, the repository id is read once and each
//! file is posted unchanged (the very bytes handed in), a failure is final and reads "Open on
//! GitHub to attach", cancel stops a file, and progress asks for at most four frames a second
//! and none after the queue ends. GitHub answers come from `lycoris-github`'s `repo` fixture
//! (recorded) and `uploads_*` fixtures (from gh's source at a2e5290).

use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use futures::channel::oneshot;
use futures::future::BoxFuture;
use gpui::{AppContext as _, Entity, TestAppContext};
use lycoris_git::RemoteRepo;
use lycoris_github::{
    Host, ReplayTransport, Request, Response, Secret, Transport, TransportError, UploadError,
};
use lycoris_state::{
    NoticeCenter, PROGRESS_INTERVAL, Session, SettingsModel, UploadRefused, UploadState, Uploads,
    UploadsEvent,
};
use lycoris_store::MemoryStore;
use parking_lot::Mutex;
use serde_json::{Value, json};

use crate::support::{FakeGh, session, viewer_exchange};

const TOKEN: &str = "ghp_FAKEuploadstoken";

/// A PNG's first bytes: the signature, then the start of an IHDR chunk.
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR";

fn cli() -> RemoteRepo {
    RemoteRepo {
        host: "github.com".to_owned(),
        owner: "cli".to_owned(),
        name: "cli".to_owned(),
    }
}

/// The first `count` exchanges of a `lycoris-github` fixture.
fn fixture_exchanges(name: &str, count: usize) -> Vec<Value> {
    let path = format!(
        "{}/../lycoris-github/tests/fixtures/{name}.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let scenario: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    scenario["exchanges"].as_array().unwrap()[..count].to_vec()
}

/// GitHub as `exchanges` (after the sign-in's `GET /user`).
fn github(exchanges: Vec<Value>) -> Arc<ReplayTransport> {
    let mut all = vec![viewer_exchange(TOKEN, "octocat")];
    all.extend(exchanges);
    let scenario = json!({ "exchanges": all });
    Arc::new(ReplayTransport::from_json(&scenario.to_string()).unwrap())
}

/// A session signed in to github.com over `transport` and an upload queue with uploads
/// `enabled` or not.
fn queue(cx: &mut TestAppContext, transport: Arc<dyn Transport>, enabled: bool) -> Entity<Uploads> {
    let (notices, session) = session(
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
    queue_over(cx, &session, notices, enabled)
}

fn queue_over(
    cx: &mut TestAppContext,
    session: &Entity<Session>,
    notices: Entity<NoticeCenter>,
    enabled: bool,
) -> Entity<Uploads> {
    let settings = cx.new(|cx| SettingsModel::load(None, notices, cx));
    settings.update(cx, |settings, cx| {
        settings.update(|settings| settings.uploads.enabled = enabled, cx);
    });
    let session = session.clone();
    cx.new(|_| Uploads::new(session, settings))
}

fn start(
    cx: &mut TestAppContext,
    uploads: &Entity<Uploads>,
    repo: RemoteRepo,
    bytes: Bytes,
) -> Result<lycoris_state::UploadId, UploadRefused> {
    uploads.update(cx, |uploads, cx| {
        uploads.start(repo, "Screen Shot.png", bytes, cx)
    })
}

#[gpui::test]
fn with_uploads_off_start_refuses_and_nothing_is_sent(cx: &mut TestAppContext) {
    let transport = github(Vec::new());
    let uploads = queue(cx, transport.clone(), false);
    let refused = start(cx, &uploads, cli(), Bytes::from_static(PNG)).unwrap_err();
    assert!(matches!(refused, UploadRefused::Disabled), "{refused:?}");
    cx.run_until_parked();
    // Only the sign-in's `GET /user`: zero upload exchanges.
    assert_eq!(transport.requests().len(), 1);
    assert_eq!(transport.unmatched(), Vec::<String>::new());
    uploads.read_with(cx, |uploads, _| assert!(uploads.uploads().is_empty()));
}

#[gpui::test]
fn an_enterprise_repository_is_refused_without_a_request(cx: &mut TestAppContext) {
    let transport = github(Vec::new());
    let uploads = queue(cx, transport.clone(), true);
    let repo = RemoteRepo {
        host: "ghe.example.com".to_owned(),
        owner: "ada".to_owned(),
        name: "widgets".to_owned(),
    };
    let refused = start(cx, &uploads, repo, Bytes::from_static(PNG)).unwrap_err();
    assert!(
        matches!(refused, UploadRefused::File(UploadError::Unsupported)),
        "{refused:?}"
    );
    cx.run_until_parked();
    assert_eq!(transport.requests().len(), 1);
}

#[gpui::test]
fn uploads_read_the_repository_id_once_and_post_the_very_bytes_handed_in(cx: &mut TestAppContext) {
    let mut exchanges = fixture_exchanges("repo", 1);
    exchanges.extend(fixture_exchanges("uploads_image", 1));
    exchanges.extend(fixture_exchanges("uploads_image", 1));
    let transport = github(exchanges);
    let uploads = queue(cx, transport.clone(), true);
    let finished = Arc::new(Mutex::new(Vec::new()));
    let seen = finished.clone();
    cx.update(|cx| {
        cx.subscribe(&uploads, move |_, event: &UploadsEvent, _| {
            seen.lock().push(event.clone());
        })
        .detach();
    });
    let bytes = Bytes::from(PNG.to_vec());
    let first = start(cx, &uploads, cli(), bytes.clone()).unwrap();
    let second = start(cx, &uploads, cli(), bytes.clone()).unwrap();
    cx.run_until_parked();

    for id in [first, second] {
        uploads.read_with(cx, |uploads, _| {
            let UploadState::Attached(attachment) = &uploads.upload(id).unwrap().state else {
                panic!("{:?}", uploads.upload(id));
            };
            assert_eq!(
                attachment.markdown(),
                "![Screen Shot](https://github.com/user-attachments/assets/2f0c6b3e-8d7a-4c1e-9a51-0d6f2b7c4e11)"
            );
        });
    }
    assert_eq!(finished.lock().len(), 2);
    let requests = transport.requests();
    let lines: Vec<String> = requests
        .iter()
        .map(|request| format!("{} {}", request.method(), request.url().path()))
        .collect();
    assert_eq!(
        lines,
        [
            "GET /user",
            "GET /repos/cli/cli",
            "POST /user-attachments/assets",
            "POST /user-attachments/assets",
        ],
        "the repository id is read once for both"
    );
    for posted in &requests[2..] {
        assert_eq!(
            posted.url().query(),
            Some("name=Screen+Shot.png&content_type=image%2Fpng&repository_id=212613049")
        );
        assert_eq!(posted.body_bytes().as_ref(), PNG);
        // The same buffer: nothing on the way copied the file.
        assert_eq!(posted.body_bytes().as_ptr(), bytes.as_ptr());
    }
    assert_eq!(transport.unused(), Vec::<String>::new());
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

#[gpui::test]
fn a_failed_upload_is_final_and_says_open_on_github(cx: &mut TestAppContext) {
    let mut exchanges = fixture_exchanges("repo", 1);
    exchanges.extend(fixture_exchanges("uploads_failures", 1));
    let transport = github(exchanges);
    let uploads = queue(cx, transport.clone(), true);
    let id = start(cx, &uploads, cli(), Bytes::from_static(PNG)).unwrap();
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_mins(10));
    cx.run_until_parked();
    uploads.read_with(cx, |uploads, _| {
        let UploadState::Failed(error) = &uploads.upload(id).unwrap().state else {
            panic!("{:?}", uploads.upload(id));
        };
        assert!(matches!(**error, UploadError::NoWriteAccess), "{error:?}");
        assert_eq!(
            error.to_string(),
            "Attaching files needs write access to the repository. Open on GitHub to attach."
        );
        assert!(uploads.is_idle());
    });
    // One attempt, never retried.
    assert_eq!(transport.requests().len(), 3);
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// A transport that holds each request until the test releases it, then answers it from a
/// replay: one release, one round trip.
struct Held {
    replay: Arc<ReplayTransport>,
    #[expect(
        clippy::type_complexity,
        reason = "a test transport's queue: each held request with its answer channel"
    )]
    waiting: Mutex<Vec<(Request, oneshot::Sender<Result<Response, TransportError>>)>>,
}

impl Held {
    /// Answers every request waiting now; how many there were.
    fn release(&self) -> usize {
        let waiting: Vec<_> = self.waiting.lock().drain(..).collect();
        let count = waiting.len();
        for (request, answer) in waiting {
            let response = futures::executor::block_on(self.replay.send(request));
            let _ = answer.send(response);
        }
        count
    }
}

impl Transport for Held {
    fn send(&self, request: Request) -> BoxFuture<'static, Result<Response, TransportError>> {
        let (answer, answered) = oneshot::channel();
        self.waiting.lock().push((request, answer));
        Box::pin(async move {
            answered
                .await
                .unwrap_or_else(|_| Err(TransportError::Other("dropped".into())))
        })
    }
}

#[gpui::test]
fn progress_asks_for_at_most_four_frames_a_second_and_none_after_the_end(cx: &mut TestAppContext) {
    const FILES: usize = 10;
    let mut exchanges = vec![viewer_exchange(TOKEN, "octocat")];
    exchanges.extend(fixture_exchanges("repo", 1));
    for _ in 0..FILES {
        exchanges.extend(fixture_exchanges("uploads_image", 1));
    }
    let scenario = json!({ "exchanges": exchanges });
    let held = Arc::new(Held {
        replay: Arc::new(ReplayTransport::from_json(&scenario.to_string()).unwrap()),
        waiting: Mutex::new(Vec::new()),
    });
    let (notices, session) = session(
        cx,
        Arc::new(MemoryStore::new()),
        held.clone(),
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
    held.release();
    cx.run_until_parked();
    cx.foreground_executor().block_test(task).unwrap();
    let uploads = queue_over(cx, &session, notices, true);

    let frames: Arc<Mutex<Vec<Instant>>> = Arc::new(Mutex::new(Vec::new()));
    let seen = frames.clone();
    cx.update(|cx| {
        cx.observe(&uploads, move |_, cx| {
            seen.lock().push(cx.background_executor().now());
        })
        .detach();
    });
    let began = cx.executor().now();
    for _ in 0..FILES {
        start(cx, &uploads, cli(), Bytes::from_static(PNG)).unwrap();
    }
    cx.run_until_parked();
    // Each answer arrives 100 ms after the last: the repository id, then the files.
    let mut rounds = 0;
    while !uploads.read_with(cx, |uploads, _| uploads.is_idle()) {
        cx.executor().advance_clock(Duration::from_millis(100));
        rounds += held.release();
        cx.run_until_parked();
        assert!(rounds <= FILES + 1, "every file finishes");
    }
    let ended = cx.executor().now();
    cx.executor().advance_clock(Duration::from_secs(5));
    cx.run_until_parked();

    let frames = frames.lock().clone();
    assert_ne!(frames.len(), 0);
    for (index, at) in frames.iter().enumerate() {
        let in_second = frames[index..]
            .iter()
            .take_while(|later| later.saturating_duration_since(*at) < Duration::from_secs(1))
            .count();
        assert!(
            in_second <= 4,
            "{in_second} frames in the second from {:?}",
            at.saturating_duration_since(began)
        );
    }
    let last = *frames.last().unwrap();
    assert!(
        last.saturating_duration_since(ended) <= PROGRESS_INTERVAL,
        "no frame after the end: the last came {:?} after it",
        last.saturating_duration_since(ended)
    );
    uploads.read_with(cx, |uploads, _| {
        assert_eq!(uploads.progress(), None);
        assert!(
            uploads
                .uploads()
                .iter()
                .all(|upload| matches!(upload.state, UploadState::Attached(_)))
        );
    });
}

#[gpui::test]
fn cancel_drops_a_queued_file_and_abandons_the_one_sending(cx: &mut TestAppContext) {
    // First asks for the repo id (then is cancelled); second is dropped while queued;
    // third asks for the repo id and posts. Strict replay verifies second never requested it.
    let mut exchanges = vec![viewer_exchange(TOKEN, "octocat")];
    for _ in 0..2 {
        exchanges.extend(fixture_exchanges("repo", 1));
    }
    exchanges.extend(fixture_exchanges("uploads_image", 1));
    let scenario = json!({ "exchanges": exchanges });
    let replay = Arc::new(ReplayTransport::from_json(&scenario.to_string()).unwrap());
    let held = Arc::new(Held {
        replay: replay.clone(),
        waiting: Mutex::new(Vec::new()),
    });
    let (notices, session) = session(
        cx,
        Arc::new(MemoryStore::new()),
        held.clone(),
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
    held.release();
    cx.run_until_parked();
    cx.foreground_executor().block_test(task).unwrap();
    let uploads = queue_over(cx, &session, notices, true);

    let first = start(cx, &uploads, cli(), Bytes::from_static(PNG)).unwrap();
    let second = start(cx, &uploads, cli(), Bytes::from_static(PNG)).unwrap();
    let third = start(cx, &uploads, cli(), Bytes::from_static(PNG)).unwrap();
    cx.run_until_parked();
    // The first is reading the repository id; cancel it and the second.
    uploads.update(cx, |uploads, cx| {
        uploads.cancel(first, cx);
        uploads.cancel(second, cx);
    });
    cx.run_until_parked();
    held.release();
    cx.run_until_parked();
    held.release();
    cx.run_until_parked();
    uploads.read_with(cx, |uploads, _| {
        let state = |id| uploads.upload(id).unwrap().state.clone();
        assert!(matches!(state(first), UploadState::Cancelled));
        assert!(matches!(state(second), UploadState::Cancelled));
        assert!(
            matches!(state(third), UploadState::Attached(_)),
            "{:?}",
            state(third)
        );
        assert!(uploads.is_idle());
    });
    // The cancelled files' requests were abandoned: only the third posted.
    let posts = replay
        .requests()
        .iter()
        .filter(|request| request.method() == "POST")
        .count();
    assert_eq!(posts, 1);
}
