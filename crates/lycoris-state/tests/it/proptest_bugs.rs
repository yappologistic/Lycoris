//! Property tests that generalise the model-layer bugs fixed so far:
//! watcher bursts on real inotify, and `ScopeSync`
//! over any sequence of unchanged and changed polls.
//!
//! The watcher property is a plain test (inotify delivers on its own thread, which the
//! deterministic executor rejects); the scope property drives a manual proptest runner inside
//! one GPUI test, so failing cases still shrink. Case counts are small so the suite stays
//! fast; `PROPTEST_CASES=<n>` raises every property here for a long fuzz run. Failures are not
//! persisted to files.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use futures::StreamExt as _;
use futures::future::BoxFuture;
use gpui::{AppContext as _, Entity, TestAppContext};
use lycoris_git::{GitEnv, Repository, RepositoryOptions};
use lycoris_github::{ApiError, Client, Host, ReplayTransport, Secret};
use lycoris_state::{
    Capabilities, FetchContext, FsWatcher, GitHubContext, GitHubScope, GitHubWrites, ProbeRequest,
    ScopeAnswer, ScopeEvent, ScopeSync, WatchEvent, WindowActivity,
};
use lycoris_store::{CacheDb, CachedDetail, DataDb, MemoryStore, StoreError, SyncState};
use lycoris_testkit::TestRepo;
use proptest::prelude::*;
use proptest::test_runner::{Config, TestError, TestRunner};
use serde_json::{Value, json};

use crate::support::{
    FakeGh, advance, record_events, replay, session, temp_paths, viewer_exchange,
};

/// `default` cases, or `PROPTEST_CASES` when set; no failure files.
#[expect(
    clippy::disallowed_methods,
    reason = "`PROPTEST_CASES` is proptest's own knob for a longer run, read by its tests"
)]
fn config(default: u32) -> Config {
    let cases = std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default);
    Config {
        cases,
        failure_persistence: None,
        ..Config::default()
    }
}

/// [`config`] with room to shrink: the automatic limit is four steps per case, too few for a
/// property with few, slow cases. Only a failing run spends it.
fn config_shrinking(default: u32, shrink_steps: u32) -> Config {
    Config {
        max_shrink_iters: shrink_steps,
        ..config(default)
    }
}

// ---------------------------------------------------------------------------------------------
// Watcher bursts
// ---------------------------------------------------------------------------------------------

/// How long one wait may take before the case fails.
const PATIENCE: Duration = Duration::from_secs(10);
/// The watcher's batch window (`watcher/batch.rs` `BATCH_WINDOW`).
const WINDOW: Duration = Duration::from_millis(25);
/// Folders a burst writes into: tracked ones that exist and are watched, and new ones the
/// watcher must pick up while the burst runs.
const FOLDERS: &[&str] = &["src", "src/deep", "docs", "new-a", "new-a/inner", "new-b"];

/// One write of a burst: file `file` in folder `folder`, written `times` times in a row.
#[derive(Debug, Clone)]
struct Write {
    folder: usize,
    file: u8,
    times: u8,
}

fn write() -> impl Strategy<Value = Write> {
    (0..FOLDERS.len(), 0u8..12, 1u8..4).prop_map(|(folder, file, times)| Write {
        folder,
        file,
        times,
    })
}

/// A repository being watched, with every event forwarded to `events`.
struct Watched {
    repo: TestRepo,
    events: mpsc::Receiver<WatchEvent>,
    _registration: lycoris_state::RepoWatcher,
    _watcher: FsWatcher,
}

fn watch() -> Watched {
    let repo = TestRepo::script(
        "write src/lib.rs one
         write src/deep/mod.rs two
         write docs/a.md three
         commit first",
    );
    let options = RepositoryOptions {
        env: GitEnv::hermetic(repo.home()),
        ..RepositoryOptions::default()
    };
    let repository = Repository::discover_with(repo.path(), options).unwrap();
    let watcher = FsWatcher::start().unwrap();
    let (registration, mut stream) =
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
    let watched = Watched {
        repo,
        events,
        _registration: registration,
        _watcher: watcher,
    };
    // Every existing folder is watched once a probe file in its deepest one is reported.
    let probe = watched.repo.path().join("src/deep/probe.txt");
    let mut ready = false;
    for attempt in 0..100 {
        std::fs::write(&probe, format!("{attempt}\n")).unwrap();
        if let Ok(WatchEvent::Changed(changes)) =
            watched.events.recv_timeout(Duration::from_millis(100))
            && changes.iter().any(|(path, _)| path == &probe)
        {
            ready = true;
            break;
        }
    }
    assert!(ready, "the repository is watched");
    while watched
        .events
        .recv_timeout(Duration::from_millis(60))
        .is_ok()
    {}
    watched
}

/// Whether `path` is reported by `changed`: itself, or a folder holding it (a new folder is
/// reported as a whole when its files were written before its watch existed).
fn reported(path: &Path, changed: &BTreeSet<PathBuf>) -> bool {
    path.ancestors().any(|ancestor| changed.contains(ancestor))
}

proptest! {
    #![proptest_config(config_shrinking(8, 512))]

    /// Any burst of writes across watched and brand-new folders reaches the model with
    /// nothing lost (every written file is reported, by itself or a new folder holding it,
    /// or an overflow says "anything changed"), each path at most once per event, and as a
    /// number of events bounded by the batch windows the burst spans, not by its writes.
    ///
    /// Covers: a watcher storm (it sent one event per inotify event: 78–94k events
    /// per 50k files, unbounded channel drains on the UI thread) and its fix (one batch per
    /// repository per 25 ms window, each path once), plus "new folders are picked up" from
    /// `watcher.rs`.
    #[test]
    fn a_burst_of_writes_arrives_complete_and_batched(writes in prop::collection::vec(write(), 1..80)) {
        let watched = watch();
        let root = watched.repo.path().to_path_buf();
        let mut written = BTreeSet::new();
        let started = Instant::now();
        for write in &writes {
            let folder = root.join(FOLDERS[write.folder]);
            std::fs::create_dir_all(&folder).unwrap();
            let path = folder.join(format!("f{}.txt", write.file));
            for time in 0..write.times {
                std::fs::write(&path, format!("{time}\n")).unwrap();
            }
            written.insert(path);
        }
        let sentinel = root.join("sentinel.txt");
        std::fs::write(&sentinel, "after\n").unwrap();

        let mut changed = BTreeSet::new();
        let (mut events, mut overflow) = (0usize, false);
        let deadline = Instant::now() + PATIENCE;
        let mut last = started;
        while !(overflow || (changed.contains(&sentinel) && written.iter().all(|path| reported(path, &changed)))) {
            let left = deadline.saturating_duration_since(Instant::now());
            let Ok(event) = watched.events.recv_timeout(left) else {
                let missing: Vec<_> = written.iter().filter(|path| !reported(path, &changed)).collect();
                return Err(TestCaseError::fail(format!("nothing more arrived; missing {missing:?}")));
            };
            last = Instant::now();
            events += 1;
            match event {
                WatchEvent::Changed(batch) => {
                    let paths: Vec<_> = batch.into_iter().map(|(path, _)| path).collect();
                    let distinct: BTreeSet<_> = paths.iter().cloned().collect();
                    prop_assert_eq!(distinct.len(), paths.len(), "a path twice in one event: {:?}", paths);
                    changed.extend(distinct);
                }
                WatchEvent::Overflow => overflow = true,
                WatchEvent::WatchLimitReached => prop_assert!(false, "watch limit reached"),
            }
        }
        // One batch per window the burst spanned, plus the windows it starts and ends in and
        // one for a rescan's own report.
        let windows = (last - started).as_millis().div_ceil(WINDOW.as_millis());
        let bound = usize::try_from(windows).unwrap_or(usize::MAX).saturating_add(3);
        let writes_made: usize = writes.iter().map(|write| usize::from(write.times)).sum();
        prop_assert!(events <= bound, "{} events for {} writes over {:?} (bound {})", events, writes_made, last - started, bound);
    }
}

// ---------------------------------------------------------------------------------------------
// ScopeSync polls
// ---------------------------------------------------------------------------------------------

const TOKEN: &str = "ghp_FAKEproptestscope";
const PROBE: &str = "https://api.github.com/repos/octo/widgets/issues?per_page=1";
const SYNC_KEY: &str = "https://api.github.com/repos/octo/widgets/issues/7";
const POLL: Duration = Duration::from_secs(60);

/// The title of issue 7 on `octo/widgets`, cached as a detail row (as in `github_scope.rs`).
#[derive(Clone)]
struct IssueTitle;

impl GitHubScope for IssueTitle {
    type Value = String;

    fn host(&self) -> &'static str {
        "github.com"
    }

    fn key(&self) -> String {
        "repos/octo/widgets/issues/7".to_owned()
    }

    fn read_cache(&self, cache: &CacheDb) -> Result<Option<String>, StoreError> {
        Ok(cache
            .detail(SYNC_KEY)?
            .map(|detail| String::from_utf8_lossy(&detail.body).into_owned()))
    }

    fn write_cache(&self, cache: &CacheDb, value: &String) -> Result<(), StoreError> {
        cache.put_detail(&detail(value))
    }

    fn probe(&self) -> Option<ProbeRequest> {
        Some(ProbeRequest::new(
            &["repos", "octo", "widgets", "issues"],
            &[("per_page", "1")],
        ))
    }

    fn fetch(
        &self,
        client: Client,
        _context: FetchContext,
    ) -> BoxFuture<'static, Result<ScopeAnswer<String>, ApiError>> {
        Box::pin(async move {
            let data: Value = client
                .graphql_document(
                    "IssueTitle",
                    "query IssueTitle { repository(owner: \"octo\", name: \"widgets\") { issue(number: 7) { title } } }".to_owned(),
                    json!({}),
                )
                .await?;
            let title = data["repository"]["issue"]["title"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            Ok(ScopeAnswer::fresh(title))
        })
    }

    fn next_poll(&self, _value: Option<&String>) -> Option<Duration> {
        Some(POLL)
    }
}

fn detail(title: &str) -> CachedDetail {
    let now = chrono::Utc::now();
    CachedDetail {
        scope: SYNC_KEY.to_owned(),
        host: "github.com".to_owned(),
        closed: false,
        updated_at: now,
        synced_at: now,
        body: title.as_bytes().to_vec(),
    }
}

/// The probe sent with `etag`, answered `status` with `new_etag`.
fn probe(etag: &str, status: u16, new_etag: &str) -> Value {
    let body = if status == 304 {
        Value::Null
    } else {
        json!([{ "number": 7 }])
    };
    json!({
        "request": { "method": "GET", "url": PROBE, "headers": { "if-none-match": etag } },
        "response": {
            "status": status,
            "headers": { "etag": new_etag, "x-ratelimit-remaining": "4990" },
            "body": body
        }
    })
}

/// The GraphQL fetch answered with `title`.
fn fetch(title: &str) -> Value {
    json!({
        "request": {
            "method": "POST",
            "url": "https://api.github.com/graphql",
            "body": { "operationName": "IssueTitle" }
        },
        "response": {
            "status": 200,
            "body": { "data": { "repository": { "issue": { "title": title } } } }
        }
    })
}

/// A signed-in context whose cache holds `title` with the probe ETag `etag`; `exchanges`
/// answer the polls.
fn scope_fixture(
    cx: &mut TestAppContext,
    title: &str,
    etag: &str,
    exchanges: Vec<Value>,
) -> (GitHubContext, Arc<ReplayTransport>, tempfile::TempDir) {
    let mut all = vec![viewer_exchange(TOKEN, "octocat")];
    all.extend(exchanges);
    let replay = replay(Value::Array(all));
    let (_, session) = session(
        cx,
        Arc::new(MemoryStore::new()),
        replay.clone(),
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
    let cache = Arc::new(CacheDb::open(&paths).unwrap());
    let data = Arc::new(DataDb::open(&paths).unwrap());
    cache.put_detail(&detail(title)).unwrap();
    let validators = SyncState {
        etag: Some(etag.to_owned()),
        synced_at: chrono::Utc::now(),
        ..SyncState::default()
    };
    cache.set_sync_state(SYNC_KEY, &validators).unwrap();
    let writes = cx.new(|_| GitHubWrites::new(session.clone(), data));
    let context = GitHubContext {
        session,
        cache,
        writes,
        activity: cx.new(|_| WindowActivity::new()),
        capabilities: cx.new(|_| Capabilities::new()),
    };
    (context, replay, root)
}

fn value(scope: &Entity<ScopeSync<IssueTitle>>, cx: &mut TestAppContext) -> Option<String> {
    scope.read_with(cx, |scope, _| scope.value().cloned())
}

/// A poll's answer: `None` is "unchanged" (304), `Some(title)` a change fetched as `title`
/// (which may equal what is shown: GitHub's ETag moved, the title did not).
fn polls() -> impl Strategy<Value = Vec<Option<u8>>> {
    prop::collection::vec(prop::option::of(0u8..3), 1..7)
}

/// Any sequence of polls, each answered "unchanged" (304) or changed: every probe carries
/// the ETag of the last answer, a 304 sends no fetch, no `Changed` event and leaves the
/// value, a change sends exactly one fetch and one `Changed`, and the cache ends holding the
/// last value with the last ETag.
///
/// Covers: scopes (a 304 must keep the value its validators vouch for) and the "quiet when
/// nothing changed" rule (a 304 once sent `Changed`, so every poll rebuilt feeds: 2 × 10–14 ms
/// per 304),
/// over sequences rather than one poll.
#[gpui::test]
fn any_sequence_of_polls_changes_exactly_what_changed(cx: &mut TestAppContext) {
    let cx = RefCell::new(cx);
    let mut runner = TestRunner::new(config(48));
    let result = runner.run(&polls(), |polls| {
        let cx = &mut **cx.borrow_mut();
        let mut etag = 0u32;
        let mut exchanges = Vec::new();
        for poll in &polls {
            let sent = format!("W/\"{etag}\"");
            match poll {
                None => exchanges.push(probe(&sent, 304, &sent)),
                Some(title) => {
                    etag += 1;
                    exchanges.push(probe(&sent, 200, &format!("W/\"{etag}\"")));
                    exchanges.push(fetch(&format!("title {title}")));
                }
            }
        }
        let (context, replay, _root) = scope_fixture(cx, "cached", "W/\"0\"", exchanges);
        let scope = cx.new(|cx| ScopeSync::new(IssueTitle, context.clone(), cx));
        cx.run_until_parked();
        let events = record_events::<_, ScopeEvent>(&scope, cx);

        let mut shown = "cached".to_owned();
        let mut changes = 0usize;
        for (index, poll) in polls.iter().enumerate() {
            if index == 0 {
                scope.update(cx, |scope, cx| scope.set_shown(true, cx));
                cx.run_until_parked();
            } else {
                advance(cx, u64::try_from(POLL.as_millis()).unwrap());
            }
            if let Some(title) = poll {
                shown = format!("title {title}");
                changes += 1;
            }
            let value = value(&scope, cx);
            prop_assert_eq!(
                value.as_deref(),
                Some(shown.as_str()),
                "after poll {} of {:?}",
                index,
                polls
            );
            let seen = events.lock().clone();
            prop_assert_eq!(
                seen.len(),
                changes,
                "events {:?} after poll {} of {:?}",
                seen,
                index,
                polls
            );
            prop_assert!(seen.iter().all(|event| *event == ScopeEvent::Changed));
        }
        prop_assert_eq!(replay.unmatched(), Vec::<String>::new());
        prop_assert_eq!(replay.unused(), Vec::<String>::new());
        let state = context.cache.sync_state(SYNC_KEY).unwrap().unwrap();
        prop_assert_eq!(state.etag, Some(format!("W/\"{etag}\"")));
        let cached = context
            .cache
            .detail(SYNC_KEY)
            .unwrap()
            .map(|detail| detail.body);
        prop_assert_eq!(cached, Some(shown.into_bytes()));
        // Stop polling before the next case's fixture shares the executor.
        scope.update(cx, |scope, cx| scope.set_shown(false, cx));
        cx.run_until_parked();
        Ok(())
    });
    match result {
        Ok(()) => {}
        Err(TestError::Fail(reason, value)) => panic!("{reason}\nminimal failing input: {value:?}"),
        Err(TestError::Abort(reason)) => panic!("aborted: {reason}"),
    }
}
