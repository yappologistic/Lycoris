//! Cache schema step 3: `recent_pushes`, the branches pushed from Lycoris. The
//! migration from a version-2 file written by the shipped build keeps every row, a fresh
//! database has the schema of an upgraded one, and the table keeps one row per branch, drops
//! what is older than the cutoff and goes with its host.
//!
//! `tests/fixtures/cache_v2.sqlite3` was written through `CacheDb`'s own API by the build
//! before step 3 existed (a response, a repository, a notification thread and a sync state)
//! and compacted with `VACUUM INTO`.

use std::fs;

use chrono::{DateTime, Duration, Utc};
use lycoris_store::{CacheDb, Paths, RecentPush};

/// 2025-12-06T05:46:40Z plus `seconds`; the fixture's rows are at `at(0)`.
fn at(seconds: i64) -> DateTime<Utc> {
    DateTime::UNIX_EPOCH + Duration::seconds(1_765_000_000 + seconds)
}

fn push(host: &str, name: &str, branch: &str, pushed_at: DateTime<Utc>) -> RecentPush {
    RecentPush {
        host: host.to_owned(),
        owner: "octo".to_owned(),
        name: name.to_owned(),
        branch: branch.to_owned(),
        pushed_at,
    }
}

fn open() -> (tempfile::TempDir, Paths, CacheDb) {
    let root = tempfile::tempdir().unwrap();
    let paths = Paths::under(root.path());
    let db = CacheDb::open(&paths).unwrap();
    (root, paths, db)
}

/// Every table, index and trigger of the database at `file`, as SQLite stores them.
fn schema(file: &std::path::Path) -> Vec<(String, String)> {
    let raw = rusqlite::Connection::open(file).unwrap();
    let mut statement = raw
        .prepare("SELECT name, sql FROM sqlite_schema WHERE sql IS NOT NULL ORDER BY name")
        .unwrap();
    statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn user_version(file: &std::path::Path) -> u32 {
    rusqlite::Connection::open(file)
        .unwrap()
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap()
}

#[test]
fn a_version_2_cache_from_the_shipped_build_upgrades_and_keeps_every_row() {
    let root = tempfile::tempdir().unwrap();
    let paths = Paths::under(root.path());
    let file = paths.cache_db_file();
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, include_bytes!("../fixtures/cache_v2.sqlite3")).unwrap();
    assert_eq!(user_version(&file), 2, "the fixture is a version-2 file");

    let db = CacheDb::open(&paths).unwrap();

    assert_eq!(user_version(&file), 3);
    let response = db
        .get_response("https://api.github.com/repos/octo/a/pulls?state=open")
        .unwrap()
        .unwrap();
    assert_eq!(response.etag.as_deref(), Some("W/\"v2\""));
    assert_eq!(response.body.as_deref(), Some(b"[]".as_slice()));
    assert!(db.repo_id("github.com", "octo", "a").unwrap().is_some());
    let threads = db.notifications("github.com").unwrap();
    assert_eq!(threads.len(), 1);
    assert_eq!(threads[0].id, "41");
    let state = db
        .sync_state("https://api.github.com/notifications")
        .unwrap()
        .unwrap();
    assert_eq!(state.etag.as_deref(), Some("W/\"n2\""));
    // The new table is there, empty and usable.
    assert_eq!(db.recent_pushes(at(0)).unwrap(), []);
    db.record_push(&push("github.com", "a", "main", at(5)))
        .unwrap();
    assert_eq!(db.recent_pushes(at(0)).unwrap().len(), 1);
}

#[test]
fn a_fresh_cache_has_the_schema_of_an_upgraded_one() {
    let (_fresh_root, fresh_paths, fresh) = open();
    drop(fresh);

    let root = tempfile::tempdir().unwrap();
    let paths = Paths::under(root.path());
    let file = paths.cache_db_file();
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, include_bytes!("../fixtures/cache_v2.sqlite3")).unwrap();
    drop(CacheDb::open(&paths).unwrap());

    assert_eq!(schema(&file), schema(&fresh_paths.cache_db_file()));
    assert_eq!(user_version(&fresh_paths.cache_db_file()), 3);
}

#[test]
fn one_row_per_branch_keeps_the_latest_push() {
    let (_root, _paths, db) = open();
    db.record_push(&push("github.com", "a", "main", at(10)))
        .unwrap();
    db.record_push(&push("github.com", "a", "topic", at(20)))
        .unwrap();
    db.record_push(&push("github.com", "b", "main", at(30)))
        .unwrap();
    // The same branch again: the time moves forward, never back.
    db.record_push(&push("github.com", "a", "main", at(40)))
        .unwrap();
    db.record_push(&push("github.com", "a", "topic", at(5)))
        .unwrap();

    assert_eq!(
        db.recent_pushes(at(0)).unwrap(),
        [
            push("github.com", "a", "topic", at(20)),
            push("github.com", "b", "main", at(30)),
            push("github.com", "a", "main", at(40)),
        ]
    );
}

#[test]
fn pushes_older_than_the_cutoff_are_dropped_for_good() {
    let (_root, paths, db) = open();
    db.record_push(&push("github.com", "a", "old", at(0)))
        .unwrap();
    db.record_push(&push("github.com", "a", "edge", at(100)))
        .unwrap();
    db.record_push(&push("github.com", "a", "new", at(200)))
        .unwrap();

    // A push exactly at the cutoff is still inside the window.
    let kept = db.recent_pushes(at(100)).unwrap();
    assert_eq!(
        kept.iter()
            .map(|push| push.branch.as_str())
            .collect::<Vec<_>>(),
        ["edge", "new"]
    );
    // Dropped from the file, not just filtered: an earlier cutoff does not bring it back,
    // and neither does opening the file again.
    assert_eq!(db.recent_pushes(at(0)).unwrap(), kept);
    drop(db);
    let reopened = CacheDb::open(&paths).unwrap();
    assert_eq!(reopened.recent_pushes(at(0)).unwrap(), kept);
}

#[test]
fn signing_out_of_a_host_forgets_its_pushes_and_clearing_the_cache_does_not() {
    let (_root, _paths, db) = open();
    db.record_push(&push("github.com", "a", "main", at(10)))
        .unwrap();
    db.record_push(&push("ghe.example.com", "a", "main", at(20)))
        .unwrap();

    db.clear().unwrap();
    assert_eq!(db.recent_pushes(at(0)).unwrap().len(), 2);

    db.clear_host("ghe.example.com").unwrap();
    assert_eq!(
        db.recent_pushes(at(0)).unwrap(),
        [push("github.com", "a", "main", at(10))]
    );
}
