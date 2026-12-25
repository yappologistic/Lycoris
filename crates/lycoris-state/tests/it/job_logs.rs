//! Job logs across sessions: a finished job's log is downloaded once, stored on disk, and a
//! later session (a new cache handle over the same files) shows the stored log with no
//! request; another attempt of the same job is never answered with it. Within a session the
//! logs read last stay in memory within a byte budget: going back to a log
//! costs nothing, the least recently used log leaves memory first and is read from disk again,
//! a log bigger than the budget is never kept, and a finished step's log is asked once.
//!
//! The download is `lycoris-github`'s `actions_job_log` and `actions_step_log_running_job`
//! fixtures (the API's 302, then the signed blob without the token), and hand-written copies
//! of that exchange for other job ids; repositories are fictional.

use std::sync::Arc;

use gpui::{AppContext as _, TestAppContext};
use lycoris_git::RemoteRepo;
use lycoris_github::{Host, ReplayTransport, Secret};
use lycoris_state::{
    Capabilities, GitHubContext, GitHubWrites, JobLogRequest, LOG_MEMORY_BUDGET, LogError,
    WindowActivity, clear_github_memory, load_job_log, load_step_log, recent_job_log,
    set_log_memory_budget,
};
use lycoris_store::{AccountKey, CacheDb, DataDb, MemoryStore, Paths};
use serde_json::{Value, json};

use crate::support::{FakeGh, replay, session, temp_paths, viewer_exchange};

const TOKEN: &str = "ghp_FAKElogtoken";
const JOB: u64 = 399_444_496;

/// A context signed in over `exchanges`, with a cache opened on `paths` (a new handle each
/// time, as a new session opens it).
fn context(
    paths: &Paths,
    exchanges: Vec<Value>,
    cx: &mut TestAppContext,
) -> (GitHubContext, Arc<ReplayTransport>) {
    let mut all = vec![viewer_exchange(TOKEN, "octocat")];
    all.extend(exchanges);
    let transport = replay(Value::Array(all));
    let (_, session) = session(
        cx,
        Arc::new(MemoryStore::new()),
        transport.clone(),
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
    let data = Arc::new(DataDb::open(paths).unwrap());
    let context = GitHubContext {
        session: session.clone(),
        cache: Arc::new(CacheDb::open(paths).unwrap()),
        writes: cx.new(|_| GitHubWrites::new(session.clone(), data)),
        activity: cx.new(|_| WindowActivity::new()),
        capabilities: cx.new(|_| Capabilities::new()),
    };
    (context, transport)
}

fn repo() -> RemoteRepo {
    RemoteRepo {
        host: "github.com".to_owned(),
        owner: "octocat".to_owned(),
        name: "Hello-World".to_owned(),
    }
}

fn job(job_id: u64, attempt: u32) -> JobLogRequest {
    JobLogRequest {
        repo: repo(),
        job_id,
        attempt,
    }
}

fn load(
    context: &GitHubContext,
    attempt: u32,
    cx: &mut TestAppContext,
) -> Result<Arc<[u8]>, LogError> {
    load_job(context, job(JOB, attempt), cx)
}

fn load_job(
    context: &GitHubContext,
    request: JobLogRequest,
    cx: &mut TestAppContext,
) -> Result<Arc<[u8]>, LogError> {
    let task = cx.update(|cx| load_job_log(context, request, cx));
    cx.run_until_parked();
    cx.foreground_executor().block_test(task)
}

/// Job `job_id`'s log download, as the `actions_job_log` fixture: the API's 302 to a signed
/// blob, then `size` bytes of text from the blob host.
fn download(job_id: u64, size: usize) -> Vec<Value> {
    let blob = format!(
        "https://productionresultssa3.blob.core.windows.net/actions-results/7c5e/\
         workflow-job-run-{job_id}/logs/job/job-logs.txt?sig=FAKEsignature&sp=r"
    );
    let line = format!("2026-12-04T06:20:10.1000000Z job {job_id} says hello\n");
    let text: String = line.chars().cycle().take(size).collect();
    vec![
        json!({
            "request": {
                "method": "GET",
                "url": format!(
                    "https://api.github.com/repos/octocat/Hello-World/actions/jobs/{job_id}/logs"
                )
            },
            "response": { "status": 302, "headers": { "location": blob } }
        }),
        json!({
            "request": { "method": "GET", "url": blob },
            "response": {
                "status": 200,
                "headers": { "content-type": "text/plain" },
                "body_text": text
            }
        }),
    ]
}

/// Requests sent for logs (everything but the sign-in).
fn log_requests(transport: &ReplayTransport) -> usize {
    transport.requests().len() - 1
}

fn budget(bytes: usize, cx: &mut TestAppContext) {
    cx.update(|cx| set_log_memory_budget(bytes, cx));
}

fn in_memory(request: &JobLogRequest, cx: &mut TestAppContext) -> Option<Arc<[u8]>> {
    cx.update(|cx| recent_job_log(request, cx))
}

#[gpui::test]
fn a_stored_job_log_is_shown_in_a_later_session_without_a_request(cx: &mut TestAppContext) {
    let (_root, paths) = temp_paths();
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../lycoris-github/tests/fixtures/actions_job_log.json"
    ))
    .unwrap();
    let download = fixture["exchanges"].as_array().unwrap().clone();

    // Nothing stays in memory, as in a new process: the later session must read the file.
    budget(0, cx);

    // First session: downloaded and stored.
    let (first, transport) = context(&paths, download, cx);
    let text = load(&first, 1, cx).unwrap();
    assert!(text.starts_with("\u{feff}2026-12-04T06:20:10".as_bytes()));
    assert_eq!(transport.unused(), Vec::<String>::new());
    drop(first);

    // A later session, with nothing to download: the stored file answers.
    let (later, transport) = context(&paths, Vec::new(), cx);
    // Intentional: empty replay verifies the second attempt misses the disk cache and hits the network.
    transport
        .allow_unmatched("empty replay verifies second attempt misses disk cache and hits network");
    let stored = load(&later, 1, cx).unwrap();
    assert_eq!(stored, text);
    assert_eq!(
        transport.requests().len(),
        1,
        "only the sign-in; the log came from disk"
    );

    // The job's second attempt has its own log: the first one's is not shown for it.
    assert!(load(&later, 2, cx).is_err());
    assert_eq!(
        transport.unmatched().len(),
        1,
        "the second attempt is asked for"
    );
}

#[gpui::test]
fn going_back_to_a_log_shows_the_same_bytes_with_no_read(cx: &mut TestAppContext) {
    let (_root, paths) = temp_paths();
    let (context, transport) = context(&paths, download(40, 1_000), cx);
    assert_eq!(LOG_MEMORY_BUDGET, 32 * 1024 * 1024);
    assert!(in_memory(&job(40, 1), cx).is_none(), "not read yet");

    let first = load_job(&context, job(40, 1), cx).unwrap();
    assert_eq!(first.len(), 1_000);
    let kept = in_memory(&job(40, 1), cx).expect("kept in memory once read");
    assert!(Arc::ptr_eq(&kept, &first), "the viewer's bytes, not a copy");

    // A read from disk would hand over a new allocation.
    let again = load_job(&context, job(40, 1), cx).unwrap();
    assert!(Arc::ptr_eq(&again, &first));
    assert_eq!(log_requests(&transport), 2, "downloaded once (302 + blob)");
    assert!(
        in_memory(&job(40, 2), cx).is_none(),
        "another attempt is another log"
    );
}

#[gpui::test]
fn the_least_recently_used_log_leaves_memory_first_and_comes_back_from_disk(
    cx: &mut TestAppContext,
) {
    let (_root, paths) = temp_paths();
    let mut exchanges = download(40, 400);
    exchanges.extend(download(41, 400));
    exchanges.extend(download(42, 400));
    let (context, transport) = context(&paths, exchanges, cx);
    budget(1_000, cx);

    let forty = load_job(&context, job(40, 1), cx).unwrap();
    load_job(&context, job(41, 1), cx).unwrap();
    // Job 40 is used again, so job 41 is now the least recently used.
    assert!(in_memory(&job(40, 1), cx).is_some());
    load_job(&context, job(42, 1), cx).unwrap();
    assert!(in_memory(&job(41, 1), cx).is_none(), "1,200 bytes > 1,000");
    assert!(in_memory(&job(40, 1), cx).is_some());
    assert!(in_memory(&job(42, 1), cx).is_some());

    // Job 41 comes back from its file: the same text, no request, and kept again.
    let forty_one = load_job(&context, job(41, 1), cx).unwrap();
    assert_eq!(forty_one.len(), 400);
    assert!(forty_one.starts_with(b"2026-12-04T06:20:10.1000000Z job 41"));
    assert_eq!(log_requests(&transport), 6, "three downloads, no fourth");
    assert!(in_memory(&job(41, 1), cx).is_some());
    assert!(
        in_memory(&job(40, 1), cx).is_none(),
        "40 was the oldest now"
    );
    drop(forty);

    // A smaller budget drops logs at once.
    budget(500, cx);
    assert!(in_memory(&job(42, 1), cx).is_none());
    assert!(in_memory(&job(41, 1), cx).is_some(), "the most recent fits");
    assert_eq!(transport.unused(), Vec::<String>::new());
}

#[gpui::test]
fn a_log_bigger_than_the_budget_is_never_kept(cx: &mut TestAppContext) {
    let (_root, paths) = temp_paths();
    let mut exchanges = download(40, 300);
    exchanges.extend(download(41, 2_000));
    let (context, transport) = context(&paths, exchanges, cx);
    budget(1_000, cx);

    load_job(&context, job(40, 1), cx).unwrap();
    let big = load_job(&context, job(41, 1), cx).unwrap();
    assert_eq!(big.len(), 2_000);
    assert!(
        in_memory(&job(41, 1), cx).is_none(),
        "read from disk next time"
    );
    assert!(
        in_memory(&job(40, 1), cx).is_some(),
        "and it pushed nothing out"
    );
    let again = load_job(&context, job(41, 1), cx).unwrap();
    assert_eq!(again, big);
    assert_eq!(
        log_requests(&transport),
        4,
        "from disk, not downloaded again"
    );
}

#[gpui::test]
fn a_finished_steps_log_is_asked_once(cx: &mut TestAppContext) {
    let (_root, paths) = temp_paths();
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../lycoris-github/tests/fixtures/actions_step_log_running_job.json"
    ))
    .unwrap();
    let step_two = fixture["exchanges"].as_array().unwrap()[..2].to_vec();
    let (context, transport) = context(&paths, step_two, cx);

    let step = |cx: &mut TestAppContext| {
        let task = cx.update(|cx| load_step_log(&context, &repo(), JOB, 2, cx));
        cx.run_until_parked();
        cx.foreground_executor().block_test(task).unwrap()
    };
    let first = step(cx);
    assert!(!first.is_empty());
    let again = step(cx);
    assert!(Arc::ptr_eq(&first, &again));
    assert_eq!(log_requests(&transport), 2, "302 + blob, once");
    assert!(
        in_memory(&job(JOB, 0), cx).is_none(),
        "a step's log is not the job's log"
    );
}

/// Signing out drops the host's logs from memory, including one
/// whose download was still running, so `recent_job_log` hands no private log to anyone after.
#[gpui::test]
fn signing_out_drops_the_logs_kept_in_memory(cx: &mut TestAppContext) {
    let (_root, paths) = temp_paths();
    let mut exchanges = download(40, 400);
    exchanges.extend(download(41, 400));
    let (context, _transport) = context(&paths, exchanges, cx);
    load_job(&context, job(40, 1), cx).unwrap();
    assert!(in_memory(&job(40, 1), cx).is_some());
    let running = cx.update(|cx| load_job_log(&context, job(41, 1), cx));

    let signed_out = context.session.update(cx, |session, cx| {
        session.sign_out(&AccountKey::new("github.com", "octocat"), None, cx)
    });
    cx.run_until_parked();
    cx.foreground_executor().block_test(signed_out);
    // The download that was running answers nobody: its caller may show another account now.
    let answer = cx.foreground_executor().block_test(running);
    assert!(matches!(answer, Err(LogError::Cleared)), "{answer:?}");
    assert!(in_memory(&job(40, 1), cx).is_none());
    assert!(in_memory(&job(41, 1), cx).is_none());
}

/// Nor on disk: a log whose download was still running is not stored behind the clearing.
#[gpui::test]
fn a_log_downloaded_across_a_sign_out_is_not_stored(cx: &mut TestAppContext) {
    let (_root, paths) = temp_paths();
    let (context, _transport) = context(&paths, download(41, 400), cx);
    let running = cx.update(|cx| load_job_log(&context, job(41, 1), cx));

    let cache = context.cache.clone();
    let signed_out = context.session.update(cx, |session, cx| {
        session.sign_out(&AccountKey::new("github.com", "octocat"), Some(cache), cx)
    });
    cx.run_until_parked();
    cx.foreground_executor().block_test(signed_out);
    let answer = cx.foreground_executor().block_test(running);
    assert!(matches!(answer, Err(LogError::Cleared)), "{answer:?}");

    let key = lycoris_store::JobLogKey {
        host: "github.com".to_owned(),
        owner: "octocat".to_owned(),
        name: "Hello-World".to_owned(),
        job_id: 41,
        attempt: 1,
    };
    assert_eq!(
        context.cache.job_log(&key, chrono::Utc::now()).unwrap(),
        None
    );
}

/// The same for a log read back from disk, and for the log of a finished step.
#[gpui::test]
fn a_log_read_across_a_sign_out_is_shown_to_nobody(cx: &mut TestAppContext) {
    let (_root, paths) = temp_paths();
    let mut exchanges = download(41, 400);
    exchanges.push(json!({
        "request": {
            "method": "GET",
            "url": "https://api.github.com/repos/octocat/Hello-World/actions/jobs/50/steps/1/logs"
        },
        "response": { "status": 200, "body_text": "a private line\n" }
    }));
    let (context, _transport) = context(&paths, exchanges, cx);
    load_job(&context, job(41, 1), cx).unwrap();
    // Out of memory, so the next read is from disk.
    cx.update(|cx| clear_github_memory(None, cx));
    let stored = cx.update(|cx| load_job_log(&context, job(41, 1), cx));
    let step = cx.update(|cx| load_step_log(&context, &repo(), 50, 1, cx));

    let signed_out = context.session.update(cx, |session, cx| {
        session.sign_out(&AccountKey::new("github.com", "octocat"), None, cx)
    });
    cx.run_until_parked();
    cx.foreground_executor().block_test(signed_out);

    for reading in [stored, step] {
        let answer = cx.foreground_executor().block_test(reading);
        assert!(matches!(answer, Err(LogError::Cleared)), "{answer:?}");
    }
}

/// "Clear cache" (`clear_github_memory(None)`) drops every host's logs from memory.
#[gpui::test]
fn clearing_github_memory_drops_every_log(cx: &mut TestAppContext) {
    let (_root, paths) = temp_paths();
    let (context, _transport) = context(&paths, download(40, 400), cx);
    load_job(&context, job(40, 1), cx).unwrap();
    cx.update(|cx| clear_github_memory(None, cx));
    assert!(in_memory(&job(40, 1), cx).is_none());
}
