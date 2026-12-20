//! Following an asynchronous merge: the status is asked every `MERGE_POLL` only while
//! the merge box is shown and the window visible, and never again once the merge ended.
//! Exchanges follow docs.github.com "Get the status of an asynchronous merge request"
//! (`GET /repos/{owner}/{repo}/pulls/{pull_number}/merge-async/{uuid}`, API 2026-03-10,
//! read 2026-12-05). Repositories and people are fictional.

use std::sync::Arc;

use gpui::{AppContext as _, Entity, TestAppContext};
use lycoris_git::RemoteRepo;
use lycoris_github::{Host, MergeAsync, MergeProgress, ReplayTransport, Secret};
use lycoris_state::{
    Capabilities, GitHubContext, GitHubWrites, MAX_MERGE_POLL, MERGE_POLL, MergeJob, MergeJobEvent,
    WindowActivity,
};
use lycoris_store::{CacheDb, DataDb, MemoryStore};
use serde_json::{Value, json};

use crate::support::{
    FakeGh, advance, record_events, replay, session, temp_paths, viewer_exchange,
};

const TOKEN: &str = "ghp_FAKEmergetoken";
const UUID: &str = "0d3f6c1e-6f43-4a5b-9a52-2f3c9d8e1a01";

fn status(body: &Value) -> Value {
    json!({
        "request": {
            "method": "GET",
            "url": format!(
                "https://api.github.com/repos/octocat/Hello-World/pulls/1347/merge-async/{UUID}"
            )
        },
        "response": { "status": 200, "body": body }
    })
}

fn pending() -> Value {
    json!({ "status": "pending", "details": {
        "message": "The merge request was accepted and will run in the background.",
        "uuid": UUID, "merge_method": "squash", "merge_action": "direct_merge",
        "expected_head_sha": "6dcb09b5b57875f334f61aebed695e2e4193db5e", "bypass_rules": false
    } })
}

struct Fixture {
    job: Entity<MergeJob>,
    activity: Entity<WindowActivity>,
    transport: Arc<ReplayTransport>,
    _root: tempfile::TempDir,
}

impl Fixture {
    /// Status reads sent so far.
    fn reads(&self) -> usize {
        self.transport
            .requests()
            .iter()
            .filter(|request| request.url().path().contains("merge-async"))
            .count()
    }
}

fn open(cx: &mut TestAppContext, statuses: Vec<Value>) -> Fixture {
    let mut exchanges = vec![viewer_exchange(TOKEN, "octocat")];
    exchanges.extend(statuses);
    let transport = replay(Value::Array(exchanges));
    let (_, session) = session(
        cx,
        Arc::new(MemoryStore::new()),
        transport.clone(),
        Arc::new(FakeGh::default()),
    );
    let host = Host::new("github.com").unwrap();
    let task = session.update(cx, |session, cx| {
        session.sign_in_with_token(host, Secret::new(TOKEN.to_owned()), cx)
    });
    cx.run_until_parked();
    cx.foreground_executor().block_test(task).unwrap();
    let (root, paths) = temp_paths();
    let data = Arc::new(DataDb::open(&paths).unwrap());
    let activity = cx.new(|_| WindowActivity::new());
    let context = GitHubContext {
        session: session.clone(),
        cache: Arc::new(CacheDb::open(&paths).unwrap()),
        writes: cx.new(|_| GitHubWrites::new(session.clone(), data)),
        activity: activity.clone(),
        capabilities: cx.new(|_| Capabilities::new()),
    };
    let repo = RemoteRepo {
        host: "github.com".to_owned(),
        owner: "octocat".to_owned(),
        name: "Hello-World".to_owned(),
    };
    let accepted = MergeAsync {
        progress: MergeProgress::Pending,
        uuid: Some(UUID.to_owned()),
        message: None,
        sha: None,
    };
    let job = cx.new(|cx| MergeJob::new(repo, 1347, accepted, context, cx));
    Fixture {
        job,
        activity,
        transport,
        _root: root,
    }
}

fn poll_ms() -> u64 {
    u64::try_from(MERGE_POLL.as_millis()).unwrap()
}

#[gpui::test]
fn a_shown_merge_is_polled_until_it_ends_and_never_after(cx: &mut TestAppContext) {
    let merged = json!({ "status": "merged", "details": {
        "message": "Pull Request successfully merged",
        "sha": "e5bd3914e2e596debea16f433f57875b5b90bcd6"
    } });
    let fixture = open(cx, vec![status(&pending()), status(&merged)]);
    let events = record_events::<_, MergeJobEvent>(&fixture.job, cx);

    // Hidden: nothing is asked, however long it waits.
    advance(cx, poll_ms() * 10);
    assert_eq!(fixture.reads(), 0, "a hidden merge box asks nothing");

    fixture.job.update(cx, |job, cx| job.set_shown(true, cx));
    advance(cx, poll_ms() - 1);
    assert_eq!(fixture.reads(), 0, "the first read waits one interval");
    advance(cx, 1);
    assert_eq!(fixture.reads(), 1);
    assert!(events.lock().is_empty(), "still pending");
    advance(cx, poll_ms());
    assert_eq!(fixture.reads(), 2);
    let finished = events.lock().clone();
    assert!(
        matches!(
            finished.as_slice(),
            [MergeJobEvent::Finished(status)] if status.progress == MergeProgress::Merged
        ),
        "{finished:?}"
    );
    assert!(!fixture.job.read_with(cx, |job, _| job.is_polling()));

    // Terminal: the poll stopped.
    advance(cx, poll_ms() * 10);
    assert_eq!(fixture.reads(), 2, "no read after the merge ended");
    assert_eq!(fixture.transport.unused(), Vec::<String>::new());
}

#[gpui::test]
fn a_hidden_window_or_merge_box_pauses_the_poll(cx: &mut TestAppContext) {
    let failed = json!({ "status": "failed", "details": {
        "message": "Head branch was modified. Review and try the merge again."
    } });
    let fixture = open(cx, vec![status(&pending()), status(&failed)]);
    let events = record_events::<_, MergeJobEvent>(&fixture.job, cx);
    fixture.job.update(cx, |job, cx| job.set_shown(true, cx));
    advance(cx, poll_ms());
    assert_eq!(fixture.reads(), 1);

    // The window is minimized: nothing is asked.
    fixture
        .activity
        .update(cx, |activity, cx| activity.set_visible(false, cx));
    advance(cx, poll_ms() * 5);
    assert_eq!(fixture.reads(), 1, "a hidden window asks nothing");
    fixture
        .activity
        .update(cx, |activity, cx| activity.set_visible(true, cx));

    // The merge box is hidden (another tab, another screen): nothing either.
    fixture.job.update(cx, |job, cx| job.set_shown(false, cx));
    advance(cx, poll_ms() * 5);
    assert_eq!(fixture.reads(), 1, "a hidden merge box asks nothing");

    fixture.job.update(cx, |job, cx| job.set_shown(true, cx));
    advance(cx, poll_ms());
    assert_eq!(fixture.reads(), 2);
    let status = fixture.job.read_with(cx, |job, _| job.status().clone());
    assert_eq!(status.progress, MergeProgress::Failed);
    assert_eq!(
        status.message.as_deref(),
        Some("Head branch was modified. Review and try the merge again.")
    );

    // Failed is an end too: reported once, and the poll stopped.
    let finished = events.lock().clone();
    assert!(
        matches!(
            finished.as_slice(),
            [MergeJobEvent::Finished(status)] if status.progress == MergeProgress::Failed
        ),
        "{finished:?}"
    );
    assert!(!fixture.job.read_with(cx, |job, _| job.is_polling()));
    advance(cx, poll_ms() * 10);
    assert_eq!(fixture.reads(), 2, "no read after the merge failed");
    assert_eq!(fixture.transport.unused(), Vec::<String>::new());
    assert_eq!(fixture.transport.unmatched(), Vec::<String>::new());
}

/// A status read that answers `code` with GitHub's error body.
fn refused(code: u16) -> Value {
    json!({
        "request": {
            "method": "GET",
            "url": format!(
                "https://api.github.com/repos/octocat/Hello-World/pulls/1347/merge-async/{UUID}"
            )
        },
        "response": { "status": code, "body": { "message": "refused" } }
    })
}

/// GitHub refusing the status (401, 403) ends the poll as failed with the
/// reason, instead of asking every two seconds while the box shows.
#[gpui::test]
fn a_refused_status_ends_the_poll_and_says_why(cx: &mut TestAppContext) {
    for code in [401, 403] {
        let fixture = open(cx, vec![refused(code)]);
        let events = record_events::<_, MergeJobEvent>(&fixture.job, cx);
        fixture.job.update(cx, |job, cx| job.set_shown(true, cx));
        advance(cx, poll_ms());
        assert_eq!(fixture.reads(), 1);
        let finished = events.lock().clone();
        assert!(
            matches!(
                finished.as_slice(),
                [MergeJobEvent::Finished(status)]
                    if status.progress == MergeProgress::Failed
                        && status.message.as_deref().is_some_and(|m| m.contains("refused"))
            ),
            "{code}: {finished:?}"
        );
        assert!(!fixture.job.read_with(cx, |job, _| job.is_polling()));
        advance(cx, poll_ms() * 30);
        assert_eq!(fixture.reads(), 1, "{code}: not asked again");
    }
}

/// A status read that fails (a server error) is asked again after twice the
/// wait each time, up to `MAX_MERGE_POLL`; one that answers resets the wait.
#[gpui::test]
fn failed_status_reads_wait_longer_each_time(cx: &mut TestAppContext) {
    let mut statuses: Vec<Value> = (0..7).map(|_| refused(502)).collect();
    statuses.push(status(&pending()));
    statuses.push(status(&pending()));
    let fixture = open(cx, statuses);
    fixture.job.update(cx, |job, cx| job.set_shown(true, cx));
    let mut at = 0;
    // Waits before each read: 2, 4, 8, 16, 32, 60, 60 s (failures), then 60 s (the
    // answer), then 2 s again.
    for (read, wait) in [2, 4, 8, 16, 32, 60, 60, 60, 2].into_iter().enumerate() {
        let wait_ms = wait * 1000;
        advance(cx, wait_ms - 1);
        assert_eq!(fixture.reads(), read, "read {} waits {wait} s", read + 1);
        advance(cx, 1);
        assert_eq!(
            fixture.reads(),
            read + 1,
            "read {} after {wait} s",
            read + 1
        );
        at += wait_ms;
    }
    assert_eq!(
        u128::from(at),
        (MAX_MERGE_POLL * 3).as_millis() + 62_000 + 2_000,
        "the waits add up as described"
    );
}
