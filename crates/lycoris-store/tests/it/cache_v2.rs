//! Schema version 2 of the cache: the migration from a version-1 file, the new tables,
//! job-log files, eviction as of a given time, "Clear cache" and per-host clearing; and the
//! data database's saved notifications and item views.

use std::fs;

use chrono::{DateTime, Duration, Utc};
use lycoris_store::{
    AccountKey, CacheDb, CachedDetail, CachedIssue, CachedNotification, CachedRepo, CachedRepoId,
    CachedResponse, CachedRun, DETAIL_MAX_AGE, DataDb, JobLogKey, Paths, RESPONSE_MAX_AGE,
    RUNS_KEPT, SyncState,
};

fn open() -> (tempfile::TempDir, Paths, CacheDb) {
    let root = tempfile::tempdir().unwrap();
    let paths = Paths::under(root.path());
    let db = CacheDb::open(&paths).unwrap();
    (root, paths, db)
}

/// 2025-12-06T05:46:40Z plus `seconds`; the version-1 fixture's rows are at `at(0)`.
fn at(seconds: i64) -> DateTime<Utc> {
    DateTime::UNIX_EPOCH + Duration::seconds(1_765_000_000 + seconds)
}

fn days(n: i64) -> Duration {
    Duration::days(n)
}

fn repo(db: &CacheDb, host: &str, name: &str) -> CachedRepoId {
    db.upsert_repo(&CachedRepo {
        host: host.to_owned(),
        owner: "octo".to_owned(),
        name: name.to_owned(),
        node_id: None,
        json: "{}".to_owned(),
        synced_at: at(0),
    })
    .unwrap()
}

fn issue(repo: CachedRepoId, number: u32, state: &str, updated: i64) -> CachedIssue {
    CachedIssue {
        repo,
        number,
        node_id: Some(format!("I_{number}")),
        state: state.to_owned(),
        state_reason: None,
        title: format!("Issue {number}"),
        author: Some("octo".to_owned()),
        updated_at: at(updated),
        list_json: format!("{{\"number\":{number}}}"),
    }
}

fn notification(host: &str, id: &str) -> CachedNotification {
    CachedNotification {
        host: host.to_owned(),
        id: id.to_owned(),
        repo: "octo/a".to_owned(),
        subject_type: "PullRequest".to_owned(),
        subject_url: Some("https://api.github.com/repos/octo/a/pulls/7".to_owned()),
        reason: "review_requested".to_owned(),
        unread: true,
        updated_at: at(0),
        json: "{}".to_owned(),
    }
}

fn detail(scope: &str, host: &str, closed: bool, updated: DateTime<Utc>) -> CachedDetail {
    CachedDetail {
        scope: scope.to_owned(),
        host: host.to_owned(),
        closed,
        updated_at: updated,
        synced_at: updated,
        body: br#"{"title":"Spin the widget"}"#.to_vec(),
    }
}

fn run(repo: CachedRepoId, id: i64, updated: i64) -> CachedRun {
    CachedRun {
        repo,
        id,
        workflow_id: 1,
        head_branch: Some("main".to_owned()),
        event: "push".to_owned(),
        status: "completed".to_owned(),
        conclusion: Some("success".to_owned()),
        actor: Some("octo".to_owned()),
        updated_at: at(updated),
        json: format!("{{\"id\":{id}}}"),
    }
}

fn log_key(host: &str, job_id: i64) -> JobLogKey {
    JobLogKey {
        host: host.to_owned(),
        owner: "octo".to_owned(),
        name: "a".to_owned(),
        job_id,
        attempt: 1,
    }
}

#[test]
fn migrating_a_version_1_file_keeps_its_responses_and_pulls() {
    let root = tempfile::tempdir().unwrap();
    let paths = Paths::under(root.path());
    let file = paths.cache_db_file();
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    let raw = rusqlite::Connection::open(&file).unwrap();
    raw.execute_batch(include_str!("../fixtures/cache_v1.sql"))
        .unwrap();
    drop(raw);

    let db = CacheDb::open(&paths).unwrap();

    let response = db
        .get_response("https://api.github.com/repos/octo/a/pulls?state=open")
        .unwrap()
        .unwrap();
    assert_eq!(response.etag.as_deref(), Some("W/\"v1\""));
    let repo = db.repo_id("github.com", "octo", "a").unwrap().unwrap();
    let pulls = db.pulls(repo, Some("open")).unwrap();
    assert_eq!(pulls.len(), 1);
    assert_eq!(pulls[0].title, "Spin the widget");
    // The new column reads as absent for rows written before it existed.
    let state = db
        .sync_state("https://api.github.com/repos/octo/a/pulls#open")
        .unwrap()
        .unwrap();
    assert_eq!(state.etag.as_deref(), Some("W/\"p1\""));
    assert_eq!(state.last_modified, None);
    // The new tables are there and empty.
    assert_eq!(db.issues(repo, None).unwrap(), []);
    let raw = rusqlite::Connection::open(&file).unwrap();
    let version: u32 = raw
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, 3);
}

#[test]
fn issues_notifications_details_and_runs_round_trip() {
    let (_root, _paths, db) = open();
    let a = repo(&db, "github.com", "a");
    db.upsert_issues(&[issue(a, 1, "open", 10), issue(a, 2, "closed", 20)])
        .unwrap();
    db.upsert_issues(&[issue(a, 1, "open", 30)]).unwrap();
    let numbers = |state| {
        db.issues(a, state)
            .unwrap()
            .into_iter()
            .map(|issue| issue.number)
            .collect::<Vec<_>>()
    };
    assert_eq!(numbers(None), [1, 2], "most recently updated first");
    assert_eq!(numbers(Some("closed")), [2]);

    db.upsert_notifications(&[
        notification("github.com", "1"),
        notification("github.com", "2"),
    ])
    .unwrap();
    assert!(db.delete_notification("github.com", "1").unwrap());
    assert!(!db.delete_notification("github.com", "1").unwrap());
    let ids: Vec<_> = db
        .notifications("github.com")
        .unwrap()
        .into_iter()
        .map(|thread| thread.id)
        .collect();
    assert_eq!(ids, ["2"]);

    let stored = detail(
        "https://api.github.com/repos/octo/a/issues/1",
        "github.com",
        false,
        at(0),
    );
    db.put_detail(&stored).unwrap();
    assert_eq!(db.detail(&stored.scope).unwrap(), Some(stored));

    db.upsert_runs(&[run(a, 100, 0), run(a, 101, 5)]).unwrap();
    let runs: Vec<_> = db
        .runs(a, 10)
        .unwrap()
        .into_iter()
        .map(|run| run.id)
        .collect();
    assert_eq!(runs, [101, 100]);
}

#[test]
fn eviction_follows_the_age_rules_as_of_now() {
    let (_root, _paths, db) = open();
    let now = at(0) + days(200);
    let response = |fetched_at| CachedResponse {
        etag: Some("W/\"x\"".to_owned()),
        last_modified: None,
        fetched_at,
        status: 200,
        body: None,
    };
    let stale = now - days(31);
    let fresh = now - days(29);
    db.put_response("https://api.github.com/stale", &response(stale))
        .unwrap();
    db.put_response("https://api.github.com/fresh", &response(fresh))
        .unwrap();
    let old_closed = detail("old-closed", "github.com", true, now - days(91));
    let recent_closed = detail("recent-closed", "github.com", true, now - days(89));
    let old_open = detail("old-open", "github.com", false, now - days(400));
    for stored in [&old_closed, &recent_closed, &old_open] {
        db.put_detail(stored).unwrap();
    }

    let evicted = db.evict(now).unwrap();

    assert_eq!((evicted.responses, evicted.details), (1, 1));
    assert!(
        db.get_response("https://api.github.com/stale")
            .unwrap()
            .is_none()
    );
    assert!(
        db.get_response("https://api.github.com/fresh")
            .unwrap()
            .is_some()
    );
    assert!(
        db.detail("old-closed").unwrap().is_none(),
        "closed for 90+ days"
    );
    assert!(db.detail("recent-closed").unwrap().is_some());
    assert!(db.detail("old-open").unwrap().is_some(), "open items stay");
    assert_eq!(RESPONSE_MAX_AGE.as_secs(), 30 * 24 * 3600);
    assert_eq!(DETAIL_MAX_AGE.as_secs(), 90 * 24 * 3600);
}

/// Stores a job of `run_id` in `repo` the way earlier versions did (nothing writes jobs now).
fn put_job(paths: &Paths, repo: &str, run_id: i64, id: i64) {
    rusqlite::Connection::open(paths.cache_db_file())
        .unwrap()
        .execute(
            "INSERT INTO jobs (repo_id, run_id, id, attempt, status, conclusion, json)
             SELECT repos.id, ?2, ?3, 1, 'completed', 'success', '{}' FROM repos WHERE name = ?1",
            rusqlite::params![repo, run_id, id],
        )
        .unwrap();
}

/// The ids of every job stored.
fn job_ids(paths: &Paths) -> Vec<i64> {
    let raw = rusqlite::Connection::open(paths.cache_db_file()).unwrap();
    let mut jobs = raw.prepare("SELECT id FROM jobs ORDER BY id").unwrap();
    jobs.query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

/// Workflow runs and sync states used to stay for ever: every run ever listed kept its row and
/// jobs, every scope ever synced its validators.
#[test]
fn eviction_drops_old_workflow_runs_with_their_jobs_and_old_sync_states() {
    let (_root, paths, db) = open();
    let now = at(0) + days(200);
    let seconds = |time: DateTime<Utc>| (time - at(0)).num_seconds();
    let a = repo(&db, "github.com", "a");
    let old = run(a, 1, seconds(now - days(91)));
    let recent = run(a, 2, seconds(now - days(89)));
    db.upsert_runs(&[old, recent]).unwrap();
    // The repository has run often since: both are past the rows eviction keeps for a list.
    let newer: Vec<CachedRun> = (0..RUNS_KEPT)
        .map(|n| run(a, 1000 + i64::try_from(n).unwrap(), seconds(now - days(1))))
        .collect();
    db.upsert_runs(&newer).unwrap();
    put_job(&paths, "a", 1, 10);
    put_job(&paths, "a", 2, 20);
    let state = |synced_at| SyncState {
        cursor: Some("c".to_owned()),
        etag: Some("W/\"e\"".to_owned()),
        last_modified: None,
        synced_at,
    };
    db.set_sync_state("pull:old", &state(now - days(91)))
        .unwrap();
    db.set_sync_state("pull:recent", &state(now - days(89)))
        .unwrap();

    let evicted = db.evict(now).unwrap();

    assert_eq!((evicted.runs, evicted.sync_states), (1, 1));
    let kept: Vec<i64> = db
        .runs(a, usize::MAX)
        .unwrap()
        .iter()
        .map(|run| run.id)
        .collect();
    assert_eq!(kept.len(), RUNS_KEPT + 1);
    assert!(
        kept.contains(&2) && !kept.contains(&1),
        "of the two, only the run updated within 90 days stays"
    );
    assert_eq!(job_ids(&paths), [20], "the old run's job went with it");
    assert_eq!(db.sync_state("pull:old").unwrap(), None);
    assert_eq!(
        db.sync_state("pull:recent").unwrap(),
        Some(state(now - days(89)))
    );
    assert_eq!(
        db.evict(now).unwrap(),
        lycoris_store::Evicted::default(),
        "a second pass finds nothing left to evict"
    );
}

/// A repository that has not run for months keeps the runs its list is read back from. The
/// list's stored ETag outlives them, so with the rows gone by age alone the Actions screen
/// came back with a shorter list (or only its newest runs) and GitHub confirmed it with a 304.
#[test]
fn eviction_keeps_the_runs_a_list_is_read_back_from_however_old() {
    let (_root, paths, db) = open();
    let now = at(0) + days(400);
    let seconds = |time: DateTime<Utc>| (time - at(0)).num_seconds();
    let quiet = repo(&db, "github.com", "quiet");
    let busy = repo(&db, "github.com", "busy");
    // Three runs, the newest a week old: github.com lists all three.
    db.upsert_runs(&[
        run(quiet, 1, seconds(now - days(300))),
        run(quiet, 2, seconds(now - days(120))),
        run(quiet, 3, seconds(now - days(7))),
    ])
    .unwrap();
    // More old runs than a list is ever read from: only the oldest two are past the kept rows.
    let old: Vec<CachedRun> = (0..RUNS_KEPT + 2)
        .map(|n| {
            let n = i64::try_from(n).unwrap();
            run(busy, n, seconds(now - days(100)) + n)
        })
        .collect();
    db.upsert_runs(&old).unwrap();
    put_job(&paths, "quiet", 1, 7);

    let evicted = db.evict(now).unwrap();

    assert_eq!(evicted.runs, 2, "only what no list reads");
    let ids = |repo| -> Vec<i64> {
        db.runs(repo, usize::MAX)
            .unwrap()
            .iter()
            .map(|run| run.id)
            .collect()
    };
    assert_eq!(
        ids(quiet),
        [3, 2, 1],
        "the quiet repository's list is whole"
    );
    assert_eq!(job_ids(&paths), [7], "with the jobs read for it");
    let busy_ids = ids(busy);
    assert_eq!(busy_ids.len(), RUNS_KEPT);
    assert_eq!(
        (busy_ids.first(), busy_ids.last()),
        (Some(&i64::try_from(RUNS_KEPT + 1).unwrap()), Some(&2)),
        "the two least recently updated went, the rest are the rows a list asks for"
    );
}

#[test]
fn the_least_recently_used_job_logs_go_beyond_the_budget() {
    let (_root, _paths, db) = open();
    let text = vec![b'x'; 100];
    let oldest = db
        .store_job_log(&log_key("github.com", 1), &text, at(0))
        .unwrap();
    db.store_job_log(&log_key("github.com", 2), &text, at(1))
        .unwrap();
    db.store_job_log(&log_key("github.com", 3), &text, at(2))
        .unwrap();
    // Reading log 1 makes it the most recently used.
    assert_eq!(
        db.job_log(&log_key("github.com", 1), at(3)).unwrap(),
        Some(oldest.clone())
    );

    assert_eq!(db.evict_job_logs(250).unwrap(), 1);

    assert!(oldest.is_file(), "recently read, kept");
    assert_eq!(db.job_log(&log_key("github.com", 2), at(4)).unwrap(), None);
    assert!(
        db.job_log(&log_key("github.com", 3), at(4))
            .unwrap()
            .is_some()
    );
}

#[test]
fn a_job_log_whose_file_went_is_forgotten() {
    let (_root, _paths, db) = open();
    let path = db
        .store_job_log(&log_key("github.com", 1), b"log", at(0))
        .unwrap();
    fs::remove_file(&path).unwrap();
    assert_eq!(db.job_log(&log_key("github.com", 1), at(1)).unwrap(), None);
}

#[test]
fn job_log_names_cannot_leave_the_log_directory() {
    let (_root, _paths, db) = open();
    let mut key = log_key("github.com", 1);
    for hostile in ["..", ".", "", "a/b", "a\\b", "a\0b"] {
        key.owner = hostile.to_owned();
        assert!(db.job_log_path(&key).is_err(), "{hostile:?}");
        assert!(db.store_job_log(&key, b"x", at(0)).is_err(), "{hostile:?}");
    }
    key.owner = "octo".to_owned();
    let path = db.job_log_path(&key).unwrap();
    assert!(path.ends_with("logs/github.com/octo/a/1-1.log"), "{path:?}");
}

/// Writes an avatar image of `bytes` bytes (with an ETag beside it when `etag`) into the
/// cache's avatar directory, last fetched `ago` seconds before now; returns the image file.
fn avatar(db: &CacheDb, name: &str, bytes: usize, etag: bool, ago: u64) -> std::path::PathBuf {
    let dir = db.avatar_dir();
    fs::create_dir_all(dir).unwrap();
    let image = dir.join(format!("{name}.img"));
    fs::write(&image, vec![b'p'; bytes]).unwrap();
    if etag {
        fs::write(image.with_extension("etag"), "\"e\"").unwrap();
    }
    let fetched = std::time::SystemTime::now() - std::time::Duration::from_secs(ago);
    fs::File::options()
        .write(true)
        .open(&image)
        .unwrap()
        .set_modified(fetched)
        .unwrap();
    image
}

#[test]
fn the_avatars_fetched_longest_ago_go_beyond_the_budget() {
    let (_root, paths, db) = open();
    assert_eq!(db.avatar_dir(), paths.cache.join("avatars"));
    assert_eq!(
        db.evict_avatars(0).unwrap(),
        0,
        "no directory yet: nothing to do"
    );
    let oldest = avatar(&db, "oldest", 100, true, 300);
    let middle = avatar(&db, "middle", 100, false, 200);
    let newest = avatar(&db, "newest", 100, true, 100);
    // Each ETag is 3 bytes: the newest two (103 + 100) fit in 210, the oldest does not.
    assert_eq!(db.evict_avatars(u64::MAX).unwrap(), 0, "everything fits");

    assert_eq!(db.evict_avatars(210).unwrap(), 1);

    assert!(!oldest.exists());
    assert!(
        !oldest.with_extension("etag").exists(),
        "its ETag goes with it"
    );
    assert!(middle.is_file() && newest.is_file());
    assert!(newest.with_extension("etag").is_file());
}

#[test]
fn avatars_count_toward_the_cache_size_and_clearing_removes_them() {
    let (_root, _paths, db) = open();
    let before = db.size();
    let image = avatar(&db, "a", 4096, true, 0);
    assert_eq!(db.size(), before + 4096 + 3);

    db.clear().unwrap();

    assert!(!image.exists());
    assert!(!db.avatar_dir().exists());
}

#[test]
fn clearing_the_cache_empties_the_file_and_the_log_directory() {
    let (_root, paths, db) = open();
    let a = repo(&db, "github.com", "a");
    db.upsert_issues(&[issue(a, 1, "open", 0)]).unwrap();
    db.upsert_notifications(&[notification("github.com", "1")])
        .unwrap();
    db.set_sync_state(
        "https://api.github.com/repos/octo/a/issues",
        &SyncState {
            etag: Some("W/\"1\"".to_owned()),
            ..SyncState::default()
        },
    )
    .unwrap();
    // A megabyte of incompressible text, so the file shrinks visibly once it is gone.
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    let filler: Vec<u8> = (0..1_000_000)
        .map(|_| {
            // xorshift64: noise zlib cannot shrink.
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state.to_le_bytes()[0]
        })
        .collect();
    db.put_response(
        "https://api.github.com/big",
        &CachedResponse {
            etag: None,
            last_modified: None,
            fetched_at: at(0),
            status: 200,
            body: Some(filler),
        },
    )
    .unwrap();
    let log = db
        .store_job_log(&log_key("github.com", 1), b"log", at(0))
        .unwrap();
    let before = db.size();
    assert!(before > 1_000_000, "{before}");

    db.clear().unwrap();

    assert_eq!(db.repo_id("github.com", "octo", "a").unwrap(), None);
    assert_eq!(db.issues(a, None).unwrap(), [], "cascades from repos");
    assert_eq!(db.notifications("github.com").unwrap(), []);
    assert_eq!(
        db.sync_state("https://api.github.com/repos/octo/a/issues")
            .unwrap(),
        None
    );
    assert!(
        db.get_response("https://api.github.com/big")
            .unwrap()
            .is_none()
    );
    assert!(!log.exists());
    assert!(!paths.cache.join("logs").exists());
    let after = db.size();
    assert!(after < before / 4, "compacted: {before} → {after}");
}

#[test]
fn clearing_a_host_covers_the_new_tables_and_its_logs() {
    let (_root, _paths, db) = open();
    let public = repo(&db, "github.com", "a");
    let enterprise = repo(&db, "ghe.example.com", "a");
    db.upsert_issues(&[issue(public, 1, "open", 0), issue(enterprise, 1, "open", 0)])
        .unwrap();
    db.upsert_runs(&[run(public, 1, 0), run(enterprise, 1, 0)])
        .unwrap();
    db.upsert_notifications(&[
        notification("github.com", "1"),
        notification("ghe.example.com", "1"),
    ])
    .unwrap();
    db.put_detail(&detail("public", "github.com", false, at(0)))
        .unwrap();
    db.put_detail(&detail("enterprise", "ghe.example.com", false, at(0)))
        .unwrap();
    for scope in [
        "https://api.github.com/repos/octo/a/issues",
        "https://ghe.example.com/api/v3/repos/octo/a/issues",
    ] {
        db.set_sync_state(scope, &SyncState::default()).unwrap();
    }
    let public_log = db
        .store_job_log(&log_key("github.com", 1), b"log", at(0))
        .unwrap();
    let enterprise_log = db
        .store_job_log(&log_key("ghe.example.com", 1), b"log", at(0))
        .unwrap();

    db.clear_host("github.com").unwrap();

    assert_eq!(db.issues(public, None).unwrap(), []);
    assert_eq!(db.runs(public, 10).unwrap(), []);
    assert_eq!(db.notifications("github.com").unwrap(), []);
    assert_eq!(db.detail("public").unwrap(), None);
    assert_eq!(
        db.sync_state("https://api.github.com/repos/octo/a/issues")
            .unwrap(),
        None
    );
    assert!(!public_log.exists());

    assert_eq!(db.issues(enterprise, None).unwrap().len(), 1);
    assert_eq!(db.runs(enterprise, 10).unwrap().len(), 1);
    assert_eq!(db.notifications("ghe.example.com").unwrap().len(), 1);
    assert!(db.detail("enterprise").unwrap().is_some());
    assert!(
        db.sync_state("https://ghe.example.com/api/v3/repos/octo/a/issues")
            .unwrap()
            .is_some()
    );
    assert!(enterprise_log.is_file());
}

/// Between a sign-out and the deletion nobody is handed the host's logs.
#[test]
fn withheld_logs_are_not_found_until_the_host_is_cleared() {
    let root = tempfile::tempdir().unwrap();
    let db = CacheDb::open(&Paths::under(root.path())).unwrap();
    let (public, enterprise) = (log_key("github.com", 1), log_key("ghe.example.com", 1));
    for key in [&public, &enterprise] {
        db.store_job_log(key, b"log", at(0)).unwrap();
    }

    db.withhold("github.com");
    assert_eq!(db.job_log(&public, at(1)).unwrap(), None);
    assert!(db.job_log(&enterprise, at(1)).unwrap().is_some());

    db.clear_host("github.com").unwrap();
    assert_eq!(db.job_log(&public, at(2)).unwrap(), None);
    db.store_job_log(&public, b"newer", at(3)).unwrap();
    assert!(db.job_log(&public, at(4)).unwrap().is_some());
}

/// The same for responses, also when the host signs out again after the deletion.
#[test]
fn withheld_responses_are_not_found_until_the_host_is_cleared() {
    let root = tempfile::tempdir().unwrap();
    let db = CacheDb::open(&Paths::under(root.path())).unwrap();
    let (public, enterprise) = (
        "https://api.github.com/repos/octo/a/pulls",
        "https://ghe.example.com/api/v3/repos/octo/a/pulls",
    );
    let response = CachedResponse {
        etag: None,
        last_modified: None,
        fetched_at: at(0),
        status: 200,
        body: Some(b"[]".to_vec()),
    };
    for url in [public, enterprise] {
        db.put_response(url, &response).unwrap();
    }

    db.withhold("github.com");
    assert_eq!(db.get_response(public).unwrap(), None);
    assert!(db.get_response(enterprise).unwrap().is_some());

    db.clear_host("github.com").unwrap();
    db.put_response(public, &response).unwrap();
    assert!(db.get_response(public).unwrap().is_some());
    db.withhold("github.com");
    assert_eq!(db.get_response(public).unwrap(), None);
}

/// When the deletion after a sign-out failed, "Clear cache" makes up for it: the old logs are
/// gone, and new ones are served again.
#[test]
fn clearing_the_cache_ends_the_withholding_of_logs() {
    let root = tempfile::tempdir().unwrap();
    let db = CacheDb::open(&Paths::under(root.path())).unwrap();
    let key = log_key("github.com", 1);
    db.store_job_log(&key, b"log", at(0)).unwrap();
    db.withhold("github.com");

    db.clear().unwrap();

    assert_eq!(db.job_log(&key, at(1)).unwrap(), None);
    db.store_job_log(&key, b"newer", at(2)).unwrap();
    assert!(db.job_log(&key, at(3)).unwrap().is_some());
}

#[test]
fn saved_notifications_are_per_account() {
    let root = tempfile::tempdir().unwrap();
    let db = DataDb::open(&Paths::under(root.path())).unwrap();
    let ada = AccountKey {
        host: "github.com".to_owned(),
        login: "ada".to_owned(),
    };
    let grace = AccountKey {
        host: "github.com".to_owned(),
        login: "grace".to_owned(),
    };
    db.save_notification(&ada, "1", at(0)).unwrap();
    db.save_notification(&ada, "2", at(5)).unwrap();
    db.save_notification(&grace, "3", at(0)).unwrap();

    assert_eq!(
        db.saved_notifications(&ada).unwrap(),
        [("2".to_owned(), at(5)), ("1".to_owned(), at(0))]
    );
    assert!(db.unsave_notification(&ada, "2").unwrap());
    assert!(!db.unsave_notification(&ada, "2").unwrap());
    assert_eq!(db.saved_notifications(&ada).unwrap().len(), 1);
    assert_eq!(db.saved_notifications(&grace).unwrap().len(), 1);
}

#[test]
fn item_views_keep_the_latest_open_per_item() {
    let root = tempfile::tempdir().unwrap();
    let db = DataDb::open(&Paths::under(root.path())).unwrap();
    db.mark_viewed("github.com", "octo", "a", "pull", 7, at(0))
        .unwrap();
    db.mark_viewed("github.com", "octo", "a", "pull", 7, at(9))
        .unwrap();
    db.mark_viewed("github.com", "octo", "a", "issue", 7, at(1))
        .unwrap();
    db.mark_viewed("github.com", "octo", "b", "pull", 8, at(1))
        .unwrap();

    let views = db.views("github.com", "octo", "a", "pull").unwrap();
    assert_eq!(views.len(), 1);
    assert_eq!(views.get(&7), Some(&at(9)));
}
