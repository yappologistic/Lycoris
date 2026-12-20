//! Regression tests for prompts that leave the queue when their operation ends, bursts of
//! file-watcher events, and a second instance leaving the first one's held writes alone.

use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

use futures::StreamExt as _;
use gpui::{AppContext as _, Entity, TestAppContext};
use lycoris_git::credential::{IpcEndpoint, run_askpass};
use lycoris_git::{GitEnv, Invalidation, Repository, RepositoryOptions};
use lycoris_github::{Host, Secret, ThreadId};
use lycoris_state::{
    FsWatcher, GitHubContext, Inbox, RepositoryEvent, Session, ThreadKey, WatchEvent,
    WindowActivity,
};
use lycoris_store::{CacheDb, DataDb, MemoryStore};
use lycoris_testkit::TestRepo;
use serde_json::{Value, json};

use crate::support::{FakeGh, RepoServices, advance, replay, session, temp_paths};

fn waiting(cx: &mut TestAppContext, session: &Entity<Session>) -> usize {
    session.read_with(cx, |session, _| session.prompts().len())
}

/// Git asks through the real listener (the askpass helper on its own
/// thread, as git's child would), then the operation ends: the job returns and drops its
/// `NetworkEnv`, as it does when git exits or the task centre cancels it. Nobody can use an
/// answer any more, so the question must leave the queue (and the sheet).
#[gpui::test]
fn a_prompt_leaves_the_queue_when_its_network_operation_ends(cx: &mut TestAppContext) {
    // Real listener and helper threads wake the session's prompt task, which the test
    // scheduler only accepts in its non-deterministic mode.
    cx.executor().allow_parking();
    let (_, session) = session(
        cx,
        Arc::new(MemoryStore::new()),
        replay(serde_json::json!([])),
        Arc::new(FakeGh::default()),
    );
    let access = session.read_with(cx, |session, _| session.git_access());
    let runtime = tempfile::tempdir().unwrap();
    let network = access.network_env(runtime.path(), &GitEnv::user()).unwrap();
    let endpoint = IpcEndpoint {
        socket: network.env.var("LYCORIS_IPC").unwrap().unwrap().into(),
        nonce: network
            .env
            .var("LYCORIS_IPC_NONCE")
            .unwrap()
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned(),
    };
    let (sent, helper_done) = mpsc::channel();
    std::thread::spawn(move || {
        let answer = run_askpass(
            "Enter passphrase for key '/home/user/.ssh/id_ed25519': ",
            Some(&endpoint),
        );
        let _ = sent.send(answer.map(|answer| answer.is_some()).ok());
    });
    // The helper and the listener are real threads: wait (bounded) for the question. The
    // helper only finishes early when it failed to ask.
    for _ in 0..500 {
        cx.run_until_parked();
        if waiting(cx, &session) == 1 {
            break;
        }
        if let Ok(early) = helper_done.recv_timeout(Duration::from_millis(10)) {
            panic!("the helper ended before asking: {early:?}");
        }
    }
    assert_eq!(waiting(cx, &session), 1, "git's question is queued");

    // git exits (or is cancelled): the job ends and drops its environment.
    drop(network);
    cx.run_until_parked();
    let left = waiting(cx, &session);

    // Let the helper thread go before asserting, so the test leaves no thread behind.
    if left > 0 {
        let id = session.read_with(cx, |session, _| session.prompts()[0].id);
        session.update(cx, |session, cx| session.answer_prompt(id, None, cx));
        cx.run_until_parked();
    }
    let _ = helper_done.recv_timeout(Duration::from_secs(5));
    assert_eq!(
        left, 0,
        "the question of an operation that ended still waits for the user"
    );
}

/// Measured on real inotify: 1,000 one-byte files written into each of 50 untracked
/// (not ignored) build folders that are already watched, then a sentinel. Counts what the
/// watcher hands the model: every `WatchEvent` is one `on_watch_event` call on the UI thread,
/// and each call that records a change spawns (and replaces) the flush task.
///
/// Plain test (inotify delivers on its own thread). The bound asserted is the fix's: a burst
/// reaches the UI thread as a bounded number of events, not one per inotify event.
#[test]
fn a_build_burst_in_an_untracked_folder_reaches_the_model_as_a_bounded_number_of_events() {
    const FOLDERS: usize = 50;
    const FILES: usize = 1_000;
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let options = RepositoryOptions {
        env: GitEnv::hermetic(repo.home()),
        ..RepositoryOptions::default()
    };
    let repository = Repository::discover_with(repo.path(), options).unwrap();
    let watcher = FsWatcher::start().unwrap();
    let (_registration, mut stream) =
        watcher.watch(repository.layout().clone(), repository.env().clone());
    let (sender, events) = mpsc::channel();
    std::thread::spawn(move || {
        futures::executor::block_on(async move {
            while let Some(event) = stream.next().await {
                if sender.send(event).is_err() {
                    break;
                }
            }
        });
    });
    // The build folders exist already (an earlier build left them, untracked) and are
    // watched: wait until a file in the last one is reported.
    let build = repo.path().join("build");
    for folder in 0..FOLDERS {
        std::fs::create_dir_all(build.join(format!("out-{folder}"))).unwrap();
    }
    let probe = build.join(format!("out-{}/probe.txt", FOLDERS - 1));
    let mut ready = false;
    for attempt in 0..100 {
        std::fs::write(&probe, format!("{attempt}\n")).unwrap();
        if let Ok(WatchEvent::Changed(changes)) = events.recv_timeout(Duration::from_millis(100))
            && changes.iter().any(|(path, _)| path == &probe)
        {
            ready = true;
            break;
        }
    }
    assert!(ready, "the build folders are watched");
    while events.try_recv().is_ok() {}

    let started = std::time::Instant::now();
    for folder in 0..FOLDERS {
        let dir = build.join(format!("out-{folder}"));
        for file in 0..FILES {
            std::fs::write(dir.join(format!("f{file}.o")), b"o").unwrap();
        }
    }
    let written = started.elapsed();
    let sentinel = repo.path().join("sentinel.txt");
    std::fs::write(&sentinel, "after\n").unwrap();

    let (mut delivered, mut paths, mut overflows, mut status_paths) =
        (0usize, 0usize, 0usize, 0usize);
    // Until the sentinel, or 2 s of quiet: when the kernel queue overflows, the sentinel's
    // own event can be among those dropped.
    while let Ok(event) = events.recv_timeout(Duration::from_secs(2)) {
        delivered += 1;
        match event {
            WatchEvent::Changed(changes) => {
                paths += changes.len();
                status_paths += changes
                    .iter()
                    .filter(|(_, invalidation)| *invalidation == Invalidation::Status)
                    .count();
                if changes.iter().any(|(path, _)| path == &sentinel) {
                    break;
                }
            }
            WatchEvent::Overflow => overflows += 1,
            WatchEvent::WatchLimitReached => {}
        }
    }
    let total = started.elapsed();
    // Leave tmp small at once.
    std::fs::remove_dir_all(&build).unwrap();
    eprintln!(
        "watcher burst: {} files in {written:?}; until the sentinel ({total:?}): {delivered} events, \
         {paths} paths ({status_paths} status), {overflows} overflows",
        FOLDERS * FILES
    );
    assert!(
        delivered <= 1_000,
        "{delivered} events reached the model for one build burst ({paths} paths, {overflows} overflows)"
    );
}

/// On the UI side: 150,000 one-path events (the shape the watcher delivers, about
/// three per created file) fed to the model in drain-loop batches of 256. Measures the UI
/// thread's time in `on_watch_event` and counts notifications and refreshes. A guard, not
/// ignored: the refreshes must stay one per debounce window however many events arrive.
#[gpui::test]
fn a_flood_of_watcher_events_refreshes_once_per_window(cx: &mut TestAppContext) {
    const EVENTS: usize = 150_000;
    const BATCH: usize = 256;
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let services = RepoServices::new(repo.home(), cx);
    let model = services.open(repo.path(), cx);
    let refreshes = Arc::new(parking_lot::Mutex::new(0usize));
    let notifies = Arc::new(parking_lot::Mutex::new(0usize));
    let (counted, noticed) = (refreshes.clone(), notifies.clone());
    let _events = cx.update(|cx| {
        cx.subscribe(&model, move |_, event, _| {
            if matches!(event, RepositoryEvent::SnapshotChanged(_)) {
                *counted.lock() += 1;
            }
        })
    });
    let _observe = cx.update(|cx| cx.observe(&model, move |_, _| *noticed.lock() += 1));
    let build = repo.path().join("build");
    let mut ui_time = Duration::ZERO;
    let mut sent = 0;
    while sent < EVENTS {
        let batch: Vec<WatchEvent> = (sent..(sent + BATCH).min(EVENTS))
            .map(|n| {
                WatchEvent::Changed(vec![(
                    build.join(format!("out-{}/f{}.o", n / 3_000, (n / 3) % 1_000)),
                    Invalidation::Status,
                )])
            })
            .collect();
        sent += batch.len();
        let started = std::time::Instant::now();
        model.update(cx, |model, cx| {
            for event in batch {
                model.on_watch_event(event, cx);
            }
        });
        ui_time += started.elapsed();
        // 3 ms of clock per batch: the burst lasts about 1.8 s, past `MAX_LATENCY`.
        cx.executor().advance_clock(Duration::from_millis(3));
    }
    advance(cx, 2_000);
    let (refreshes, notifies) = (*refreshes.lock(), *notifies.lock());
    eprintln!(
        "watcher burst: {EVENTS} events in batches of {BATCH}: UI thread {ui_time:?} \
         ({:?} per event, debug build), {refreshes} refreshes, {notifies} notifies",
        ui_time / u32::try_from(EVENTS).unwrap()
    );
    assert!(refreshes <= 4, "{refreshes} refreshes for one burst");
}

/// Two instances on one data directory. The first holds a "done" for its 8 s
/// Undo (a `pending_writes` row); a second instance starting meanwhile reads that row as
/// "held when Lycoris last quit" and marks the thread done on GitHub. The first instance's
/// Undo then cannot take it back.
#[gpui::test]
fn a_second_instance_leaves_a_done_held_by_the_first_alone(cx: &mut TestAppContext) {
    const TOKEN: &str = "ghp_FAKEinboxtoken";
    const LISTING: &str = "https://api.github.com/notifications?all=true&is_done=false&per_page=50";
    let thread = |id: &str| {
        json!({
            "id": id,
            "repository": { "name": "scheduler", "full_name": "octo-org/scheduler" },
            "subject": {
                "title": format!("Thread {id}"),
                "url": format!("https://api.github.com/repos/octo-org/scheduler/issues/{id}"),
                "latest_comment_url": null,
                "type": "Issue"
            },
            "reason": "comment",
            "unread": true,
            "updated_at": "2026-12-04T15:00:00Z",
            "last_read_at": null,
            "url": format!("https://api.github.com/notifications/threads/{id}")
        })
    };
    let listing = json!({
        "request": { "method": "GET", "url": LISTING },
        "response": {
            "status": 200,
            "headers": { "etag": "W/\"e1\"", "x-poll-interval": "60" },
            "body": [thread("31"), thread("32")]
        }
    });
    let revalidate = json!({
        "request": { "method": "GET", "url": LISTING, "headers": { "if-none-match": "W/\"e1\"" } },
        "response": { "status": 304, "headers": { "x-poll-interval": "60" } }
    });
    let viewer = json!({
        "request": {
            "method": "GET",
            "url": "https://api.github.com/user",
            "headers": { "authorization": format!("Bearer {TOKEN}") }
        },
        "response": {
            "status": 200,
            "headers": { "x-oauth-scopes": "notifications, repo" },
            "body": { "login": "octocat", "id": 1, "name": null,
                      "avatar_url": "https://avatars.githubusercontent.com/u/1?v=4" }
        }
    });
    // No DELETE exchange is recorded: strict replay fails if the second instance ever sends one.
    let transport = replay(Value::Array(vec![viewer, listing, revalidate]));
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
    let (_root, paths) = temp_paths();
    let cache = Arc::new(CacheDb::open(&paths).unwrap());
    let context = |data: &Arc<DataDb>, cx: &mut TestAppContext| {
        cx.update(|cx| GitHubContext {
            session: session.clone(),
            cache: cache.clone(),
            writes: cx.new(|_| lycoris_state::GitHubWrites::new(session.clone(), data.clone())),
            activity: cx.new(|_| WindowActivity::new()),
            capabilities: cx.new(|_| lycoris_state::Capabilities::new()),
        })
    };
    let first_data = Arc::new(DataDb::open(&paths).unwrap());
    let first_context = context(&first_data, cx);
    let first = cx.new(|cx| Inbox::new(first_context, first_data.clone(), cx));
    cx.run_until_parked();
    let held = ThreadKey {
        host: "github.com".to_owned(),
        id: ThreadId::new("32"),
    };
    first.update(cx, |inbox, cx| {
        inbox.hold_done(std::slice::from_ref(&held), Duration::from_secs(8), cx);
    });
    advance(cx, 2_000);

    // The second instance: its own connection to the same database.
    let second_data = Arc::new(DataDb::open(&paths).unwrap());
    let second_context = context(&second_data, cx);
    let second = cx.new(|cx| Inbox::new(second_context, second_data, cx));
    cx.run_until_parked();

    // The user takes the done back in the first instance, within its 8 s.
    first.update(cx, |inbox, cx| {
        inbox.release_done(std::slice::from_ref(&held), cx);
    });
    advance(cx, 10_000);
    let deletes = transport
        .requests()
        .iter()
        .filter(|request| {
            request.method() == "DELETE" && request.url().path() == "/notifications/threads/32"
        })
        .count();
    drop(second);
    assert_eq!(
        deletes, 0,
        "the thread whose done was undone in the first instance was marked done by the second"
    );
}
