//! Saving a release with its files, and downloading one: a release never goes public while a
//! file is missing, a retry sends only what failed, cancelled and broken uploads leave
//! nothing behind, and a download is saved under a safe name that replaces nothing.

use std::path::PathBuf;
use std::sync::Arc;

use futures::FutureExt as _;
use futures::channel::oneshot;
use futures::future::BoxFuture;
use gpui::{AppContext as _, Entity, TestAppContext};
use lycoris_git::RemoteRepo;
use lycoris_github::{
    Host, ReleaseForm, ReleaseId, ReplayTransport, RepoRef, Request, Response, Secret, Transport,
    TransportError, UploadProgressFn, UploadSource,
};
use lycoris_state::{
    AssetRequest, Capabilities, Destination, DownloadState, Downloads, GitHubContext, GitHubWrites,
    LocalFile, NewReleaseJob, ReleaseFileId, ReleaseFileState, ReleaseJobId, ReleaseUploads,
    ReleaseUploadsEvent, SaveWrite, TaskCenter, TaskId, TaskState, WindowActivity, WriteError,
};
use lycoris_store::{AccountKey, CacheDb, DataDb, MemoryStore};
use parking_lot::Mutex;
use serde_json::{Value, json};

use crate::support::{FakeGh, advance, replay, session, temp_paths, viewer_exchange};

const TOKEN: &str = "ghp_FAKEreleasetoken";
const API: &str = "https://api.github.com/repos/octocat/Hello-World/releases";
const UPLOADS: &str = "https://uploads.github.com/repos/octocat/Hello-World/releases/7/assets";

/// The replay, except that uploads of the files named in `held` hand over three bytes and
/// then never end, and the next read of a release's files waits for `gate` when it is set.
struct Holding {
    replay: Arc<ReplayTransport>,
    held: Arc<Mutex<Vec<&'static str>>>,
    gate: Gate,
}

type Gate = Arc<Mutex<Option<oneshot::Receiver<()>>>>;

impl Transport for Holding {
    fn send(&self, request: Request) -> BoxFuture<'static, Result<Response, TransportError>> {
        let lists = request.method() == "GET" && request.url().path().ends_with("/assets");
        if lists && let Some(gate) = self.gate.lock().take() {
            let replay = self.replay.clone();
            return async move {
                gate.await.ok();
                replay.send(request).await
            }
            .boxed();
        }
        self.replay.send(request)
    }

    fn upload(
        &self,
        request: Request,
        source: Box<dyn UploadSource>,
        length: u64,
        mut progress: UploadProgressFn,
    ) -> BoxFuture<'static, Result<Response, TransportError>> {
        let query = request.url().query().unwrap_or_default().to_owned();
        if self
            .held
            .lock()
            .iter()
            .any(|name| query == format!("name={name}"))
        {
            progress(3);
            return Box::pin(std::future::pending());
        }
        self.replay.upload(request, source, length, progress)
    }
}

struct Fixture {
    uploads: Entity<ReleaseUploads>,
    downloads: Entity<Downloads>,
    tasks: Entity<TaskCenter>,
    replay: Arc<ReplayTransport>,
    held: Arc<Mutex<Vec<&'static str>>>,
    gate: Gate,
    events: Arc<Mutex<Vec<ReleaseUploadsEvent>>>,
    folder: tempfile::TempDir,
    _root: tempfile::TempDir,
}

impl Fixture {
    fn new(exchanges: Vec<Value>, cx: &mut TestAppContext) -> Fixture {
        let mut all = vec![viewer_exchange(TOKEN, "octocat")];
        all.extend(exchanges);
        let replay = replay(Value::Array(all));
        let held = Arc::new(Mutex::new(Vec::new()));
        let gate = Gate::default();
        let (_, session) = session(
            cx,
            Arc::new(MemoryStore::new()),
            Arc::new(Holding {
                replay: replay.clone(),
                held: held.clone(),
                gate: gate.clone(),
            }),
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
        let uploads = cx.new(|_| ReleaseUploads::new(context.clone(), tasks.clone()));
        let events = Arc::new(Mutex::new(Vec::new()));
        let heard = events.clone();
        cx.update(|cx| {
            cx.subscribe(&uploads, move |_, event: &ReleaseUploadsEvent, _| {
                heard.lock().push(event.clone());
            })
            .detach();
        });
        Fixture {
            uploads,
            downloads: cx.new(|_| Downloads::new(context, tasks.clone())),
            tasks,
            replay,
            held,
            gate,
            events,
            folder: tempfile::tempdir().unwrap(),
            _root: root,
        }
    }

    /// Files of `name` holding "<name>!" in the folder, looked at.
    fn files(&self, names: &[&str]) -> Vec<LocalFile> {
        names
            .iter()
            .map(|name| {
                let path = self.folder.path().join(name);
                std::fs::write(&path, format!("{name}!")).unwrap();
                LocalFile::inspect(&path).unwrap()
            })
            .collect()
    }

    /// Starts creating v1.0 with the files `names`, to be published at the end if `publish`.
    fn start(&self, names: &[&str], publish: bool, cx: &mut TestAppContext) -> ReleaseJobId {
        let new = NewReleaseJob {
            repo: repo(),
            account: account(),
            sync_key: None,
            tag: "v1.0".to_owned(),
            release: None,
            save: SaveWrite {
                label: "Create release v1.0".to_owned(),
                request: form().create(&reference()),
            },
            remove: Vec::new(),
            files: self.files(names),
            publish,
        };
        let job = self
            .uploads
            .update(cx, |uploads, cx| uploads.start(new, cx));
        settle(cx);
        job
    }

    /// Starts saving `form` on release 7, a draft, and publishing it with the files `names`
    /// after deleting `remove`.
    fn edit(
        &self,
        form: &ReleaseForm,
        names: &[&str],
        remove: &[&str],
        cx: &mut TestAppContext,
    ) -> ReleaseJobId {
        let new = NewReleaseJob {
            repo: repo(),
            account: account(),
            sync_key: None,
            tag: "v1.0".to_owned(),
            release: Some(ReleaseId(7)),
            save: edited(form),
            remove: remove.iter().map(|&name| name.to_owned()).collect(),
            files: self.files(names),
            publish: true,
        };
        self.uploads
            .update(cx, |uploads, cx| uploads.start(new, cx))
    }

    /// Cancels the running task in the task centre.
    fn cancel_task(&self, cx: &mut TestAppContext) -> TaskId {
        let task = self
            .tasks
            .read_with(cx, |tasks, _| tasks.running().next().unwrap().id);
        assert!(self.tasks.update(cx, |tasks, _| tasks.cancel(task)));
        task
    }

    fn task_state(&self, task: TaskId, cx: &mut TestAppContext) -> TaskState {
        self.tasks
            .read_with(cx, |tasks, _| tasks.get(task).unwrap().state.clone())
    }

    fn file_id(&self, job: ReleaseJobId, index: usize, cx: &mut TestAppContext) -> ReleaseFileId {
        self.uploads
            .read_with(cx, |uploads, _| uploads.job(job).unwrap().files()[index].id)
    }

    fn states(&self, job: ReleaseJobId, cx: &mut TestAppContext) -> Vec<ReleaseFileState> {
        self.uploads.read_with(cx, |uploads, _| {
            let files = uploads.job(job).expect("the job is unfinished").files();
            files.iter().map(|file| file.state.clone()).collect()
        })
    }

    fn problem(&self, job: ReleaseJobId, cx: &mut TestAppContext) -> Option<String> {
        self.uploads.read_with(cx, |uploads, _| {
            let problem = uploads.job(job).expect("the job is unfinished").problem();
            problem.map(|problem| problem.to_string())
        })
    }

    /// `METHOD path?query` of every request after signing in.
    fn asked(&self) -> Vec<String> {
        self.replay
            .requests()
            .iter()
            .skip(1)
            .map(|request| {
                let url = request.url();
                let query = url.query().map_or_else(String::new, |q| format!("?{q}"));
                let path = url.path().trim_start_matches("/repos/octocat/Hello-World/");
                format!("{} {path}{query}", request.method())
            })
            .collect()
    }

    fn published(&self) -> bool {
        self.events.lock().iter().any(
            |event| matches!(event, ReleaseUploadsEvent::Done(done) if done.published && !done.release.draft),
        )
    }

    fn assert_finished(&self) {
        assert_eq!(self.replay.unused(), Vec::<String>::new());
        assert_eq!(self.replay.unmatched(), Vec::<String>::new());
    }
}

/// Lets queued writes go out and progress ticks pass.
fn settle(cx: &mut TestAppContext) {
    for _ in 0..12 {
        advance(cx, 300);
    }
}

fn repo() -> RemoteRepo {
    RemoteRepo {
        host: "github.com".to_owned(),
        owner: "octocat".to_owned(),
        name: "Hello-World".to_owned(),
    }
}

fn reference() -> RepoRef {
    RepoRef::new("octocat", "Hello-World")
}

fn account() -> AccountKey {
    AccountKey {
        host: "github.com".into(),
        login: "octocat".into(),
    }
}

fn form() -> ReleaseForm {
    ReleaseForm {
        tag_name: "v1.0".to_owned(),
        target_commitish: None,
        name: String::new(),
        body: String::new(),
        draft: true,
        prerelease: false,
    }
}

/// The write that saves `form` on release 7, whose notes were empty.
fn edited(new: &ReleaseForm) -> SaveWrite {
    SaveWrite {
        label: "Edit release v1.0".to_owned(),
        request: new.update(&form(), &reference(), ReleaseId(7)),
    }
}

fn exchange(method: &str, url: &str, status: u16, body: Value) -> Value {
    let mut exchange = json!({ "request": { "method": method, "url": url },
                               "response": { "status": status } });
    exchange["response"]["body"] = body;
    exchange
}

fn saved(draft: bool) -> Value {
    json!({ "id": 7, "tag_name": "v1.0", "draft": draft,
            "html_url": "https://github.com/octocat/Hello-World/releases/tag/v1.0" })
}

fn created() -> Value {
    exchange("POST", API, 201, saved(true))
}

fn asset(id: u64, name: &str, state: &str) -> Value {
    let size = if state == "uploaded" {
        name.len() + 1
    } else {
        0
    };
    json!({ "id": id, "name": name, "size": size, "state": state })
}

fn uploaded(id: u64, name: &str) -> Value {
    let url = format!("{UPLOADS}?name={name}");
    exchange("POST", &url, 201, asset(id, name, "uploaded"))
}

fn listed(assets: Vec<Value>) -> Value {
    let url = format!("{API}/7/assets?per_page=100");
    exchange("GET", &url, 200, Value::Array(assets))
}

fn deleted(id: u64) -> Value {
    json!({ "request": { "method": "DELETE", "url": format!("{API}/assets/{id}") },
            "response": { "status": 204 } })
}

fn publish() -> Value {
    json!({ "request": { "method": "PATCH", "url": format!("{API}/7"), "body": { "draft": false } },
            "response": { "status": 200, "body": saved(false) } })
}

const LIST: &str = "GET releases/7/assets?per_page=100";

#[gpui::test]
fn a_release_goes_public_last(cx: &mut TestAppContext) {
    let whole = vec![asset(1, "a.zip", "uploaded"), asset(2, "b.zip", "uploaded")];
    let fixture = Fixture::new(
        vec![
            created(),
            uploaded(1, "a.zip"),
            uploaded(2, "b.zip"),
            listed(whole),
            publish(),
        ],
        cx,
    );
    let job = fixture.start(&["a.zip", "b.zip"], true, cx);

    assert_eq!(
        fixture.asked(),
        [
            "POST releases",
            "POST releases/7/assets?name=a.zip",
            "POST releases/7/assets?name=b.zip",
            LIST,
            "PATCH releases/7",
        ]
    );
    let requests = fixture.replay.requests();
    assert_eq!(requests[2].body_bytes().as_ref(), b"a.zip!");
    assert!(fixture.published());
    fixture
        .uploads
        .read_with(cx, |uploads, _| assert!(uploads.job(job).is_none()));
    let task = fixture
        .tasks
        .read_with(cx, |tasks, _| tasks.tasks().next().cloned().unwrap());
    assert_eq!(task.label, "Uploading 2 files to v1.0");
    assert_eq!(task.state, TaskState::Succeeded);
    fixture.assert_finished();
}

/// One of three fails: the others are still sent, the draft stays a draft and says why, and
/// the retry clears the broken entry, sends that file alone and then publishes.
#[gpui::test]
fn a_failed_file_keeps_the_draft_and_is_the_only_one_sent_again(cx: &mut TestAppContext) {
    let broken = format!("{UPLOADS}?name=b.zip");
    let all = ["a.zip", "b.zip", "c.zip"];
    let whole = |id| asset(id, all[usize::try_from(id).unwrap() - 1], "uploaded");
    let fixture = Fixture::new(
        vec![
            created(),
            uploaded(1, "a.zip"),
            exchange("POST", &broken, 502, json!({})),
            uploaded(3, "c.zip"),
            listed(vec![whole(1), asset(9, "b.zip", "starter"), whole(3)]),
            deleted(9),
            uploaded(2, "b.zip"),
            listed(vec![whole(1), whole(2), whole(3)]),
            publish(),
        ],
        cx,
    );
    let job = fixture.start(&all, true, cx);
    assert_eq!(
        fixture.states(job, cx),
        [
            ReleaseFileState::Uploaded,
            ReleaseFileState::Failed("GitHub had a problem taking the file. Try again.".into()),
            ReleaseFileState::Uploaded,
        ]
    );
    assert_eq!(
        fixture.problem(job, cx).as_deref(),
        Some("v1.0 is still a draft. 1 of 3 files isn't uploaded. Retry it or remove it.")
    );
    assert!(
        !fixture
            .asked()
            .iter()
            .any(|asked| asked.starts_with("PATCH"))
    );
    assert!(!fixture.published());

    let file = fixture
        .uploads
        .read_with(cx, |uploads, _| uploads.job(job).unwrap().files()[1].id);
    fixture
        .uploads
        .update(cx, |uploads, cx| uploads.retry_file(job, file, cx));
    settle(cx);
    assert_eq!(
        fixture.asked()[4..],
        [
            LIST,
            "DELETE releases/assets/9",
            "POST releases/7/assets?name=b.zip",
            LIST,
            "PATCH releases/7",
        ]
    );
    assert!(fixture.published());
    fixture.assert_finished();
}

/// The connection drops after the whole file went out: the retry finds it on the release and
/// neither sends it again nor calls the name taken.
#[gpui::test]
fn a_file_that_arrived_without_its_answer_is_not_sent_twice(cx: &mut TestAppContext) {
    let whole = asset(1, "a.zip", "uploaded");
    let fixture = Fixture::new(
        vec![
            created(),
            exchange("POST", &format!("{UPLOADS}?name=a.zip"), 504, json!({})),
            listed(vec![whole.clone()]),
            listed(vec![whole]),
            publish(),
        ],
        cx,
    );
    let job = fixture.start(&["a.zip"], true, cx);
    let file = fixture
        .uploads
        .read_with(cx, |uploads, _| uploads.job(job).unwrap().files()[0].id);
    fixture
        .uploads
        .update(cx, |uploads, cx| uploads.retry_file(job, file, cx));
    settle(cx);
    assert!(fixture.published());
    fixture.assert_finished();
}

/// GitHub's own list decides: a file somebody removed meanwhile is missing again.
#[gpui::test]
fn a_file_gone_from_the_release_stops_the_publishing(cx: &mut TestAppContext) {
    let fixture = Fixture::new(
        vec![created(), uploaded(1, "a.zip"), listed(Vec::new())],
        cx,
    );
    let job = fixture.start(&["a.zip"], true, cx);
    assert_eq!(
        fixture.states(job, cx),
        [ReleaseFileState::Failed(
            "The file is no longer on the release.".into()
        )]
    );
    assert!(!fixture.published());
    fixture.assert_finished();
}

#[gpui::test]
fn cancelling_one_file_sends_the_others_and_publishes_nothing(cx: &mut TestAppContext) {
    let fixture = Fixture::new(
        vec![
            created(),
            uploaded(2, "b.zip"),
            // After the cancelled file was removed and the form sent again:
            exchange("PATCH", &format!("{API}/7"), 200, saved(true)),
            listed(vec![
                asset(8, "a.zip", "starter"),
                asset(2, "b.zip", "uploaded"),
            ]),
            deleted(8),
            publish(),
        ],
        cx,
    );
    fixture.held.lock().push("a.zip");
    let job = fixture.start(&["a.zip", "b.zip"], true, cx);
    assert_eq!(
        fixture.states(job, cx),
        [
            ReleaseFileState::Sending { sent: 3 },
            ReleaseFileState::Waiting
        ]
    );
    let file = fixture
        .uploads
        .read_with(cx, |uploads, _| uploads.job(job).unwrap().files()[0].id);
    fixture
        .uploads
        .update(cx, |uploads, cx| uploads.cancel_file(job, file, cx));
    settle(cx);
    assert_eq!(
        fixture.states(job, cx),
        [ReleaseFileState::Cancelled, ReleaseFileState::Uploaded]
    );
    assert!(!fixture.published());

    fixture.uploads.update(cx, |uploads, cx| {
        uploads.remove_file(job, file, cx);
        assert_eq!(
            uploads.job(job).unwrap().problem(),
            None,
            "nothing is missing"
        );
        let save = SaveWrite {
            label: "Edit release v1.0".to_owned(),
            request: form().update(&form(), &reference(), ReleaseId(7)),
        };
        uploads.resume(job, save, Vec::new(), Vec::new(), true, cx);
    });
    settle(cx);
    assert!(
        fixture.published(),
        "what the cancelled upload left is gone"
    );
    fixture.assert_finished();
}

/// The task centre's cancel stops every file, its retry goes on where it stopped.
#[gpui::test]
fn the_task_centre_cancels_and_retries_the_uploads(cx: &mut TestAppContext) {
    let whole = vec![asset(1, "a.zip", "uploaded"), asset(2, "b.zip", "uploaded")];
    let fixture = Fixture::new(
        vec![
            created(),
            listed(Vec::new()),
            uploaded(1, "a.zip"),
            uploaded(2, "b.zip"),
            listed(whole),
            publish(),
        ],
        cx,
    );
    fixture.held.lock().push("a.zip");
    let job = fixture.start(&["a.zip", "b.zip"], true, cx);
    let task = fixture
        .tasks
        .read_with(cx, |tasks, _| tasks.running().next().unwrap().id);
    assert!(fixture.tasks.update(cx, |tasks, _| tasks.cancel(task)));
    settle(cx);
    assert_eq!(
        fixture.states(job, cx),
        [ReleaseFileState::Cancelled, ReleaseFileState::Cancelled]
    );
    let state = |cx: &mut TestAppContext| {
        fixture
            .tasks
            .read_with(cx, |tasks, _| tasks.get(task).unwrap().state.clone())
    };
    assert_eq!(state(cx), TaskState::Cancelled);

    fixture.held.lock().clear();
    assert!(fixture.tasks.update(cx, |tasks, cx| tasks.retry(task, cx)));
    settle(cx);
    assert!(fixture.published());
    fixture.assert_finished();
}

/// A file built again after it was added is not sent unasked; the retry takes the new one.
#[gpui::test]
fn a_file_changed_since_it_was_added_waits_for_a_retry(cx: &mut TestAppContext) {
    let newer = json!({ "id": 1, "name": "a.zip", "size": 5, "state": "uploaded" });
    let fixture = Fixture::new(
        vec![
            created(),
            listed(Vec::new()),
            exchange("POST", &format!("{UPLOADS}?name=a.zip"), 201, newer),
        ],
        cx,
    );
    fixture.held.lock().push("first.zip");
    let job = fixture.start(&["first.zip", "a.zip"], false, cx);
    std::fs::write(fixture.folder.path().join("a.zip"), "newer").unwrap();
    let [first, second] = fixture.uploads.read_with(cx, |uploads, _| {
        let files = uploads.job(job).unwrap().files();
        [files[0].id, files[1].id]
    });
    fixture
        .uploads
        .update(cx, |uploads, cx| uploads.remove_file(job, first, cx));
    settle(cx);
    assert_eq!(
        fixture.states(job, cx),
        [ReleaseFileState::Failed(
            "a.zip changed after it was added. Retry to upload it as it is now.".into()
        )]
    );
    // The removed upload's leftovers were looked for when the job came to its end.
    fixture
        .replay
        .allow_unmatched("the check for leftovers after the last upload");
    fixture
        .uploads
        .update(cx, |uploads, cx| uploads.retry_file(job, second, cx));
    settle(cx);
    let sent = fixture.replay.requests();
    let upload = sent.iter().rev().find(|request| request.method() == "POST");
    assert_eq!(upload.unwrap().body_bytes().as_ref(), b"newer");
}

#[gpui::test]
fn a_refused_form_uploads_nothing(cx: &mut TestAppContext) {
    let refusal = json!({ "message": "Validation Failed", "errors": [
        { "resource": "Release", "code": "already_exists", "field": "tag_name" }
    ] });
    let fixture = Fixture::new(vec![exchange("POST", API, 422, refusal)], cx);
    let job = fixture.start(&["a.zip"], true, cx);
    fixture
        .uploads
        .read_with(cx, |uploads, _| assert!(uploads.job(job).is_none()));
    assert!(matches!(
        &fixture.events.lock()[..],
        [ReleaseUploadsEvent::SaveRefused(refused, WriteError::Refused(_))] if *refused == job
    ));
    assert_eq!(fixture.asked(), ["POST releases"]);
    fixture.assert_finished();
}

/// A file is replaced by removing the old one first, on a release that is already public.
#[gpui::test]
fn a_marked_file_is_removed_before_its_replacement_is_sent(cx: &mut TestAppContext) {
    let fixture = Fixture::new(
        vec![
            exchange("PATCH", &format!("{API}/7"), 200, saved(false)),
            listed(vec![
                asset(4, "a.zip", "uploaded"),
                asset(5, "b.zip", "uploaded"),
            ]),
            deleted(4),
            uploaded(6, "a.zip"),
        ],
        cx,
    );
    let mut read = form();
    read.draft = false;
    let new = NewReleaseJob {
        repo: repo(),
        account: account(),
        sync_key: None,
        tag: "v1.0".to_owned(),
        release: Some(ReleaseId(7)),
        save: SaveWrite {
            label: "Edit release v1.0".to_owned(),
            request: read.update(&read, &reference(), ReleaseId(7)),
        },
        remove: vec!["a.zip".to_owned()],
        files: fixture.files(&["a.zip"]),
        publish: false,
    };
    fixture
        .uploads
        .update(cx, |uploads, cx| uploads.start(new, cx));
    settle(cx);
    assert_eq!(
        fixture.asked(),
        [
            "PATCH releases/7",
            LIST,
            "DELETE releases/assets/4",
            "POST releases/7/assets?name=a.zip",
        ]
    );
    fixture.assert_finished();
}

/// The notes GitHub refused are saved by the retry before anything is uploaded: the draft
/// never goes public with its old notes.
#[gpui::test]
fn a_retry_saves_the_refused_form_before_publishing(cx: &mut TestAppContext) {
    let notes = |status, answer| {
        json!({ "request": { "method": "PATCH", "url": format!("{API}/7"),
                             "body": { "body": "Fixed" } },
                "response": { "status": status, "body": answer } })
    };
    let fixture = Fixture::new(
        vec![
            notes(422, json!({ "message": "Validation Failed" })),
            notes(200, saved(true)),
            uploaded(1, "a.zip"),
            listed(vec![asset(1, "a.zip", "uploaded")]),
            publish(),
        ],
        cx,
    );
    let mut new = form();
    new.body = "Fixed".to_owned();
    let job = fixture.edit(&new, &["a.zip"], &[], cx);
    settle(cx);
    let problem = fixture.problem(job, cx).unwrap();
    assert!(!problem.contains("1 of 1 files"), "says why: {problem}");
    let task = fixture
        .uploads
        .read_with(cx, |uploads, _| uploads.job(job).unwrap().task());
    assert!(fixture.tasks.update(cx, |tasks, cx| tasks.retry(task, cx)));
    settle(cx);
    assert_eq!(
        fixture.asked(),
        [
            "PATCH releases/7",
            "PATCH releases/7",
            "POST releases/7/assets?name=a.zip",
            LIST,
            "PATCH releases/7",
        ]
    );
    assert!(fixture.published());
    fixture.assert_finished();
}

/// A cancel that finds no file to stop still keeps the draft, and deletes nothing.
#[gpui::test]
fn a_cancel_before_the_publishing_keeps_the_draft(cx: &mut TestAppContext) {
    let whole = || listed(vec![asset(1, "a.zip", "uploaded")]);
    let fixture = Fixture::new(
        vec![created(), uploaded(1, "a.zip"), whole(), whole(), publish()],
        cx,
    );
    let (open, gate) = oneshot::channel();
    *fixture.gate.lock() = Some(gate);
    let job = fixture.start(&["a.zip"], true, cx);
    assert_eq!(fixture.states(job, cx), [ReleaseFileState::Uploaded]);
    let task = fixture.cancel_task(cx);
    open.send(()).unwrap();
    settle(cx);
    assert!(!fixture.published());
    assert_eq!(
        fixture.problem(job, cx).as_deref(),
        Some("v1.0 is still a draft. Saving it was cancelled.")
    );
    assert_eq!(fixture.task_state(task, cx), TaskState::Cancelled);
    assert!(fixture.tasks.update(cx, |tasks, cx| tasks.retry(task, cx)));
    settle(cx);
    assert!(fixture.published());
    fixture.assert_finished();

    let fixture = Fixture::new(
        vec![exchange("PATCH", &format!("{API}/7"), 200, saved(true))],
        cx,
    );
    let job = fixture.edit(&form(), &[], &["old.zip"], cx);
    fixture.cancel_task(cx);
    settle(cx);
    fixture.uploads.read_with(cx, |uploads, _| {
        assert_eq!(uploads.job(job).unwrap().removals(), ["old.zip"]);
    });
    fixture.assert_finished();
}

/// GitHub refused the upload, and somebody else's file has the name. That file is not taken for
/// this one on a retry, although it is as long.
#[gpui::test]
fn somebody_elses_file_of_the_same_size_is_not_taken_for_ours(cx: &mut TestAppContext) {
    for code in ["already_exists", "invalid"] {
        let refused = json!({ "message": "Validation Failed", "errors": [
            { "resource": "ReleaseAsset", "code": code, "field": "name" }
        ] });
        let fixture = Fixture::new(
            vec![
                created(),
                exchange("POST", &format!("{UPLOADS}?name=a.zip"), 422, refused),
                listed(vec![asset(1, "a.zip", "uploaded")]),
            ],
            cx,
        );
        let job = fixture.start(&["a.zip"], true, cx);
        let file = fixture.file_id(job, 0, cx);
        fixture
            .uploads
            .update(cx, |uploads, cx| uploads.retry_file(job, file, cx));
        settle(cx);
        assert!(
            matches!(&fixture.states(job, cx)[..], [ReleaseFileState::Failed(why)]
                if why.contains("already has a file named a.zip")),
            "{code}"
        );
        assert!(!fixture.published());
        fixture.assert_finished();
    }
}

/// A file cancelled after its last byte may be on the release all the same: the job stops and
/// lists it instead of publishing it unseen, and it can be removed.
#[gpui::test]
fn a_cancelled_file_that_arrived_is_not_published_unseen(cx: &mut TestAppContext) {
    let both = || {
        listed(vec![
            asset(1, "a.zip", "uploaded"),
            asset(2, "b.zip", "uploaded"),
        ])
    };
    let fixture = Fixture::new(
        vec![
            created(),
            uploaded(2, "b.zip"),
            both(),
            // The form is sent again, with the file marked:
            exchange("PATCH", &format!("{API}/7"), 200, saved(true)),
            both(),
            deleted(1),
            listed(vec![asset(2, "b.zip", "uploaded")]),
            publish(),
        ],
        cx,
    );
    fixture.held.lock().push("a.zip");
    let job = fixture.start(&["a.zip", "b.zip"], true, cx);
    let file = fixture.file_id(job, 0, cx);
    fixture
        .uploads
        .update(cx, |uploads, cx| uploads.remove_file(job, file, cx));
    settle(cx);
    assert!(!fixture.published());
    assert_eq!(
        fixture.problem(job, cx).as_deref(),
        Some(
            "v1.0 is still a draft. a.zip had arrived before it was cancelled. Remove it, or go \
             on to keep it."
        )
    );
    assert_eq!(
        fixture.states(job, cx),
        [ReleaseFileState::Uploaded, ReleaseFileState::Uploaded]
    );
    fixture.uploads.update(cx, |uploads, cx| {
        let remove = vec!["a.zip".to_owned()];
        uploads.resume(job, edited(&form()), remove, Vec::new(), true, cx);
    });
    settle(cx);
    assert!(fixture.published());
    fixture.assert_finished();
}

/// GitHub renames a file with spaces, so a retry looks for the name it gives.
#[gpui::test]
fn a_renamed_file_that_arrived_is_found_by_the_retry(cx: &mut TestAppContext) {
    let whole = || listed(vec![asset(1, "My.App.zip", "uploaded")]);
    let fixture = Fixture::new(
        vec![
            created(),
            exchange(
                "POST",
                &format!("{UPLOADS}?name=My+App.zip"),
                504,
                json!({}),
            ),
            whole(),
            whole(),
            publish(),
        ],
        cx,
    );
    let job = fixture.start(&["My App.zip"], true, cx);
    let file = fixture.file_id(job, 0, cx);
    fixture
        .uploads
        .update(cx, |uploads, cx| uploads.retry_file(job, file, cx));
    settle(cx);
    assert!(fixture.published());
    fixture.assert_finished();
}

/// An answer that does not say its length can end early without an error.
#[gpui::test]
fn a_release_file_cut_short_is_not_kept(cx: &mut TestAppContext) {
    let mut exchanges = vec![listed(vec![asset(3, "app.zip", "uploaded")])];
    exchanges.extend(stored(3, "app."));
    let fixture = Fixture::new(exchanges, cx);
    let folder = fixture.folder.path().join("Downloads");
    assert_eq!(
        fixture.download("app.zip", Destination::Folder(folder), cx),
        DownloadState::Failed("app.zip did not arrive whole: 4 of 8 bytes. Try again.".into())
    );
    assert_eq!(fixture.saved_files(), []);
    fixture.assert_finished();
}

/// The API's redirect to storage, then the file.
fn stored(id: u64, contents: &str) -> [Value; 2] {
    let storage = format!("https://release-assets.githubusercontent.com/{id}?sig=x");
    [
        json!({ "request": { "method": "GET", "url": format!("{API}/assets/{id}") },
                "response": { "status": 302, "headers": { "location": storage } } }),
        json!({ "request": { "method": "GET", "url": storage },
                "response": { "status": 200, "body_text": contents } }),
    ]
}

impl Fixture {
    fn download(
        &self,
        name: &str,
        destination: Destination,
        cx: &mut TestAppContext,
    ) -> DownloadState {
        let request = AssetRequest {
            repo: repo(),
            release: ReleaseId(7),
            name: name.to_owned(),
            size: 4,
            destination,
        };
        self.downloads
            .update(cx, |downloads, cx| downloads.start_asset(request, cx));
        settle(cx);
        self.downloads.read_with(cx, |downloads, _| {
            downloads
                .asset_state(&repo(), ReleaseId(7), name)
                .cloned()
                .unwrap()
        })
    }

    fn saved_files(&self) -> Vec<(PathBuf, String)> {
        let mut files: Vec<_> = std::fs::read_dir(self.folder.path().join("Downloads"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .map(|path| {
                let text = std::fs::read_to_string(&path).unwrap();
                (path.file_name().unwrap().into(), text)
            })
            .collect();
        files.sort();
        files
    }
}

/// The name is the uploader's: it stays in the folder, and nothing there is replaced.
#[gpui::test]
fn a_release_file_is_saved_in_the_folder_and_replaces_nothing(cx: &mut TestAppContext) {
    let hostile = "../../.app.tar.gz";
    let list = || {
        listed(vec![
            json!({ "id": 3, "name": hostile, "size": 4, "state": "uploaded" }),
        ])
    };
    let mut exchanges = Vec::new();
    for contents in ["one!", "two!", "six!"] {
        exchanges.push(list());
        exchanges.extend(stored(3, contents));
    }
    let fixture = Fixture::new(exchanges, cx);
    // Made by the first download.
    let folder = fixture.folder.path().join("Downloads");
    for expected in ["app.tar.gz", "app (1).tar.gz"] {
        let state = fixture.download(hostile, Destination::Folder(folder.clone()), cx);
        let path = folder.join(expected);
        assert_eq!(state, DownloadState::Saved { path, bytes: 4 });
    }
    assert_eq!(
        fixture.saved_files(),
        [
            ("app (1).tar.gz".into(), "two!".to_owned()),
            ("app.tar.gz".into(), "one!".to_owned())
        ]
    );
    // A file chosen in the save dialog is replaced: the dialog asked.
    let chosen = folder.join("app.tar.gz");
    fixture.download(hostile, Destination::File(chosen.clone()), cx);
    assert_eq!(std::fs::read_to_string(chosen).unwrap(), "six!");
    assert_eq!(fixture.saved_files().len(), 2, "no part file is left");
    for request in fixture.replay.requests() {
        let storage = request.url().host_str() != Some("api.github.com");
        assert_eq!(request.carries_token(), !storage, "{}", request.url());
    }
    fixture.assert_finished();
}

#[gpui::test]
fn a_release_file_that_is_gone_says_so_and_leaves_nothing(cx: &mut TestAppContext) {
    let fixture = Fixture::new(vec![listed(vec![asset(3, "app.zip", "starter")])], cx);
    let folder = fixture.folder.path().join("Downloads");
    assert_eq!(
        fixture.download("app.zip", Destination::Folder(folder), cx),
        DownloadState::Failed(
            "app.zip is no longer on this release, or your account can't see it.".into()
        )
    );
    assert_eq!(fixture.saved_files(), []);
    fixture.assert_finished();
}

/// An attempt that could not even open the changed file sent nothing: a file of that size and
/// name on the release is someone else's, although an earlier attempt lost its answer.
#[cfg(unix)]
#[gpui::test]
fn a_changed_file_that_was_never_sent_is_not_taken_for_uploaded(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt as _;

    let changed = "changed-bytes";
    let theirs = json!({
        "id": 1, "name": "a.zip", "size": changed.len(), "state": "uploaded",
    });
    let fixture = Fixture::new(
        vec![
            created(),
            exchange("POST", &format!("{UPLOADS}?name=a.zip"), 504, json!({})),
            listed(vec![]),
            listed(vec![theirs]),
        ],
        cx,
    );
    let files = fixture.files(&["a.zip"]);
    let new = NewReleaseJob {
        repo: repo(),
        account: account(),
        sync_key: None,
        tag: "v1.0".to_owned(),
        release: None,
        save: SaveWrite {
            label: "Create release v1.0".to_owned(),
            request: form().create(&reference()),
        },
        remove: Vec::new(),
        files,
        publish: true,
    };
    let job = fixture
        .uploads
        .update(cx, |uploads, cx| uploads.start(new, cx));
    settle(cx);
    let file = fixture.file_id(job, 0, cx);
    let path = fixture.folder.path().join("a.zip");
    std::fs::write(&path, changed).unwrap();
    let allow = |mode| {
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    for mode in [0o000, 0o644] {
        allow(mode);
        fixture
            .uploads
            .update(cx, |uploads, cx| uploads.retry_file(job, file, cx));
        settle(cx);
    }
    assert!(
        matches!(&fixture.states(job, cx)[..], [ReleaseFileState::Failed(why)]
            if why.contains("already has a file named a.zip")),
        "{:?}",
        fixture.states(job, cx)
    );
    assert!(!fixture.published());
}

/// A file that changed before its first attempt, was re-read on retry, and then lost its
/// upload answer must settle as already uploaded on the next retry instead of being rejected
/// as someone else's file of the same name.
#[gpui::test]
fn a_retried_file_that_changed_and_lost_its_answer_settles_on_next_retry(cx: &mut TestAppContext) {
    let updated_bytes = "updated-bytes";
    let arrived = json!({
        "id": 1,
        "name": "a.zip",
        "size": updated_bytes.len(),
        "state": "uploaded",
    });
    let fixture = Fixture::new(
        vec![
            created(),
            // Retry 1: settle sees nothing, then upload loses its answer (504).
            listed(vec![]),
            exchange("POST", &format!("{UPLOADS}?name=a.zip"), 504, json!({})),
            // Retry 2: settle finds the updated file whole, then check_and_publish verifies & publishes.
            listed(vec![arrived.clone()]),
            listed(vec![arrived]),
            publish(),
        ],
        cx,
    );
    let files = fixture.files(&["a.zip"]);
    std::fs::write(fixture.folder.path().join("a.zip"), updated_bytes).unwrap();
    let new = NewReleaseJob {
        repo: repo(),
        account: account(),
        sync_key: None,
        tag: "v1.0".to_owned(),
        release: None,
        save: SaveWrite {
            label: "Create release v1.0".to_owned(),
            request: form().create(&reference()),
        },
        remove: Vec::new(),
        files,
        publish: true,
    };
    let job = fixture
        .uploads
        .update(cx, |uploads, cx| uploads.start(new, cx));
    settle(cx);
    assert!(
        matches!(&fixture.states(job, cx)[..], [ReleaseFileState::Failed(why)]
            if why.contains("changed after it was added")),
        "{:?}",
        fixture.states(job, cx)
    );

    let file = fixture.file_id(job, 0, cx);
    // Retry 1: sends the updated file, loses the answer (504).
    fixture
        .uploads
        .update(cx, |uploads, cx| uploads.retry_file(job, file, cx));
    settle(cx);
    assert!(!fixture.published());

    // Retry 2: the updated file is already whole on GitHub and must settle, then publish.
    fixture
        .uploads
        .update(cx, |uploads, cx| uploads.retry_file(job, file, cx));
    settle(cx);
    assert!(
        fixture.published(),
        "expected settle + publish; states={:?}",
        fixture
            .uploads
            .read_with(cx, |u, _| u.job(job).map(|j| j.files().to_vec()))
    );
    fixture.assert_finished();
}
