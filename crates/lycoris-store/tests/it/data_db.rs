//! `DataDb`: schema, repository list, operation journal and queued writes.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;

use chrono::{DateTime, Duration, Utc};
use lycoris_store::{
    AccountKey, DataDb, NewOplogEntry, NewPendingWrite, Paths, RemoteOnlyBranches, StoreError,
};

fn open() -> (tempfile::TempDir, Paths, DataDb) {
    let root = tempfile::tempdir().unwrap();
    let paths = Paths::under(root.path());
    let db = DataDb::open(&paths).unwrap();
    (root, paths, db)
}

fn at(seconds: i64) -> DateTime<Utc> {
    DateTime::UNIX_EPOCH + Duration::seconds(1_765_000_000 + seconds)
}

#[test]
fn opening_creates_a_migrated_wal_database() {
    let (_root, paths, db) = open();

    assert_eq!(db.path(), paths.data_db_file());
    let raw = rusqlite::Connection::open(paths.data_db_file()).unwrap();
    let version: u32 = raw
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    let journal: String = raw
        .pragma_query_value(None, "journal_mode", |row| row.get(0))
        .unwrap();
    assert_eq!(version, 9);
    assert_eq!(journal, "wal");
}

#[test]
fn reopening_keeps_the_data() {
    let (_root, paths, db) = open();
    let id = db.add_repo(Path::new("/src/lycoris"), at(0)).unwrap();
    drop(db);

    let db = DataDb::open(&paths).unwrap();

    assert_eq!(
        db.repo(id).unwrap().unwrap().path,
        Path::new("/src/lycoris")
    );
}

#[test]
fn declining_the_commit_graph_offer_is_remembered_per_repository() {
    let (_root, paths, db) = open();
    let big = db.add_repo(Path::new("/src/big"), at(0)).unwrap();
    let other = db.add_repo(Path::new("/src/other"), at(1)).unwrap();
    assert!(!db.commit_graph_offer_dismissed(big).unwrap());

    assert!(db.dismiss_commit_graph_offer(big).unwrap());
    drop(db);
    let db = DataDb::open(&paths).unwrap();

    assert!(
        db.commit_graph_offer_dismissed(big).unwrap(),
        "kept across restarts"
    );
    assert!(
        !db.commit_graph_offer_dismissed(other).unwrap(),
        "per repository"
    );
    db.remove_repo(big).unwrap();
    assert!(!db.commit_graph_offer_dismissed(big).unwrap());
    assert!(!db.dismiss_commit_graph_offer(big).unwrap(), "not listed");
}

#[test]
fn the_remote_only_branches_choice_is_remembered_per_repository() {
    let (_root, paths, db) = open();
    let big = db.add_repo(Path::new("/src/big"), at(0)).unwrap();
    let other = db.add_repo(Path::new("/src/other"), at(1)).unwrap();
    assert_eq!(
        db.remote_only_branches(big).unwrap(),
        RemoteOnlyBranches::Automatic
    );

    assert!(
        db.set_remote_only_branches(big, RemoteOnlyBranches::Hidden)
            .unwrap()
    );
    assert!(
        db.set_remote_only_branches(other, RemoteOnlyBranches::Shown)
            .unwrap()
    );
    drop(db);
    let db = DataDb::open(&paths).unwrap();
    assert_eq!(
        db.remote_only_branches(big).unwrap(),
        RemoteOnlyBranches::Hidden,
        "kept across restarts"
    );
    assert_eq!(
        db.remote_only_branches(other).unwrap(),
        RemoteOnlyBranches::Shown
    );

    // Back to automatic, and nothing for a repository that is not listed.
    assert!(
        db.set_remote_only_branches(big, RemoteOnlyBranches::Automatic)
            .unwrap()
    );
    assert_eq!(
        db.remote_only_branches(big).unwrap(),
        RemoteOnlyBranches::Automatic
    );
    db.remove_repo(other).unwrap();
    assert_eq!(
        db.remote_only_branches(other).unwrap(),
        RemoteOnlyBranches::Automatic
    );
    assert!(
        !db.set_remote_only_branches(other, RemoteOnlyBranches::Shown)
            .unwrap(),
        "not listed"
    );
}

#[test]
fn a_version_2_database_gains_the_column_and_keeps_its_rows() {
    let root = tempfile::tempdir().unwrap();
    let paths = Paths::under(root.path());
    std::fs::create_dir_all(paths.data_db_file().parent().unwrap()).unwrap();
    {
        // Schema version 2 as it first shipped, with one repository.
        let raw = rusqlite::Connection::open(paths.data_db_file()).unwrap();
        raw.execute_batch(
            "CREATE TABLE repositories (
                id INTEGER PRIMARY KEY AUTOINCREMENT, path BLOB NOT NULL UNIQUE,
                account_host TEXT, account_login TEXT, pinned INTEGER NOT NULL DEFAULT 0,
                added_at INTEGER NOT NULL, last_opened_at INTEGER,
                CHECK ((account_host IS NULL) = (account_login IS NULL)));
             CREATE TABLE oplog (id INTEGER PRIMARY KEY AUTOINCREMENT, repo_id INTEGER NOT NULL
                REFERENCES repositories(id) ON DELETE CASCADE, kind TEXT NOT NULL,
                recorded_at INTEGER NOT NULL, record BLOB NOT NULL);
             CREATE TABLE pending_writes (id INTEGER PRIMARY KEY AUTOINCREMENT,
                account_host TEXT NOT NULL, account_login TEXT NOT NULL, repo_id INTEGER
                REFERENCES repositories(id) ON DELETE SET NULL, kind TEXT NOT NULL,
                created_at INTEGER NOT NULL, record BLOB NOT NULL);
             CREATE TABLE saved_notifications (account_host TEXT NOT NULL,
                account_login TEXT NOT NULL, thread_id TEXT NOT NULL, saved_at INTEGER NOT NULL,
                PRIMARY KEY (account_host, account_login, thread_id));
             CREATE TABLE item_views (host TEXT NOT NULL, owner TEXT NOT NULL,
                name TEXT NOT NULL, kind TEXT NOT NULL, number INTEGER NOT NULL,
                viewed_at INTEGER NOT NULL, PRIMARY KEY (host, owner, name, kind, number));
             INSERT INTO repositories (path, added_at) VALUES (CAST('/src/old' AS BLOB), 0);
             PRAGMA user_version = 2;",
        )
        .unwrap();
    }

    let db = DataDb::open(&paths).unwrap();

    let repos = db.repos().unwrap();
    assert_eq!(repos.len(), 1);
    assert_eq!(repos[0].path, Path::new("/src/old"));
    assert!(!db.commit_graph_offer_dismissed(repos[0].id).unwrap());
    assert!(db.dismiss_commit_graph_offer(repos[0].id).unwrap());
    assert_eq!(
        db.remote_only_branches(repos[0].id).unwrap(),
        RemoteOnlyBranches::Automatic,
        "versions 3 and 4 ran"
    );
}

#[test]
fn a_database_from_a_newer_build_is_refused_untouched() {
    let (_root, paths, db) = open();
    db.add_repo(Path::new("/src/a"), at(0)).unwrap();
    drop(db);
    let raw = rusqlite::Connection::open(paths.data_db_file()).unwrap();
    raw.pragma_update(None, "user_version", 10).unwrap();
    drop(raw);

    let error = DataDb::open(&paths).unwrap_err();

    assert!(
        matches!(
            error,
            StoreError::NewerSchema {
                found: 10,
                supported: 9,
                ..
            }
        ),
        "{error:?}"
    );
    let raw = rusqlite::Connection::open(paths.data_db_file()).unwrap();
    let rows: i64 = raw
        .query_row("SELECT count(*) FROM repositories", [], |row| row.get(0))
        .unwrap();
    assert_eq!(rows, 1);
}

#[test]
fn adding_a_listed_path_returns_its_existing_id() {
    let (_root, _paths, db) = open();

    let first = db.add_repo(Path::new("/src/a"), at(0)).unwrap();
    let again = db.add_repo(Path::new("/src/a"), at(50)).unwrap();
    let other = db.add_repo(Path::new("/src/b"), at(60)).unwrap();

    assert_eq!(first, again);
    assert_ne!(first, other);
    assert_eq!(db.repos().unwrap().len(), 2);
    assert_eq!(
        db.repo(first).unwrap().unwrap().added_at,
        at(0),
        "re-adding keeps the row"
    );
}

#[test]
fn paths_that_are_not_utf8_round_trip() {
    let (_root, _paths, db) = open();
    let path = PathBuf::from(OsStr::from_bytes(b"/src/caf\xe9"));

    let id = db.add_repo(&path, at(0)).unwrap();

    assert_eq!(db.repo(id).unwrap().unwrap().path, path);
}

#[test]
fn repositories_list_pinned_then_recently_opened_then_oldest_added() {
    let (_root, _paths, db) = open();
    let never_opened = db.add_repo(Path::new("/src/never"), at(0)).unwrap();
    let old = db.add_repo(Path::new("/src/old"), at(1)).unwrap();
    let recent = db.add_repo(Path::new("/src/recent"), at(2)).unwrap();
    let pinned = db.add_repo(Path::new("/src/pinned"), at(3)).unwrap();
    let never_opened_later = db.add_repo(Path::new("/src/never-later"), at(4)).unwrap();
    db.mark_opened(old, at(10)).unwrap();
    db.mark_opened(recent, at(20)).unwrap();
    db.set_pinned(pinned, true).unwrap();

    let order: Vec<_> = db
        .repos()
        .unwrap()
        .into_iter()
        .map(|repo| repo.id)
        .collect();

    assert_eq!(
        order,
        [pinned, recent, old, never_opened, never_opened_later]
    );
}

#[test]
fn repository_fields_update_and_report_missing_rows() {
    let (_root, _paths, db) = open();
    let id = db.add_repo(Path::new("/src/a"), at(0)).unwrap();
    let account = AccountKey::new("github.com", "octo");

    assert!(db.bind_account(id, Some(&account)).unwrap());
    assert!(db.set_pinned(id, true).unwrap());
    assert!(db.mark_opened(id, at(30)).unwrap());
    assert!(db.set_repo_path(id, Path::new("/moved/a")).unwrap());
    let repo = db.repo(id).unwrap().unwrap();
    assert_eq!(repo.account, Some(account));
    assert!(repo.pinned);
    assert_eq!(repo.last_opened_at, Some(at(30)));
    assert_eq!(repo.path, Path::new("/moved/a"));

    assert!(db.bind_account(id, None).unwrap());
    assert_eq!(db.repo(id).unwrap().unwrap().account, None);

    assert!(db.remove_repo(id).unwrap());
    assert!(!db.remove_repo(id).unwrap());
    assert!(!db.set_pinned(id, false).unwrap());
    assert_eq!(db.repo(id).unwrap(), None);
}

#[test]
fn moving_onto_another_listed_path_fails() {
    let (_root, _paths, db) = open();
    let a = db.add_repo(Path::new("/src/a"), at(0)).unwrap();
    db.add_repo(Path::new("/src/b"), at(0)).unwrap();

    assert!(db.set_repo_path(a, Path::new("/src/b")).is_err());
    assert_eq!(db.repo(a).unwrap().unwrap().path, Path::new("/src/a"));
}

#[test]
fn the_oplog_lists_newest_first_per_repository() {
    let (_root, _paths, db) = open();
    let a = db.add_repo(Path::new("/src/a"), at(0)).unwrap();
    let b = db.add_repo(Path::new("/src/b"), at(0)).unwrap();
    let record = |repo, kind, seconds, bytes: &'static [u8]| NewOplogEntry {
        repo,
        kind,
        recorded_at: at(seconds),
        record: bytes,
    };
    let first = db.record_op(&record(a, "commit", 1, b"one")).unwrap();
    db.record_op(&record(b, "discard", 2, b"other repo"))
        .unwrap();
    let second = db.record_op(&record(a, "discard", 3, b"two")).unwrap();
    let third = db
        .record_op(&record(a, "branch-delete", 3, b"three"))
        .unwrap();

    assert!(
        first.get() > 0 && first.get() < second.get() && second.get() < third.get(),
        "ids are positive and grow"
    );
    assert_ne!(a.get(), b.get());

    // Without the records the caller has, the rest is the same.
    for (limit, known) in [
        (10, None),
        (10, Some(second)),
        (2, Some(third)),
        (1, Some(first)),
    ] {
        let expected: Vec<_> = db
            .oplog(a, limit)
            .unwrap()
            .into_iter()
            .map(|entry| (entry.id, (Some(entry.id) != known).then_some(entry)))
            .collect();
        let read = db.oplog_unless(a, limit, |id| Some(id) == known).unwrap();
        assert_eq!(read, expected);
    }

    let latest_two = db.oplog(a, 2).unwrap();
    let ids: Vec<_> = latest_two.iter().map(|entry| entry.id).collect();
    assert_eq!(
        ids,
        [third, second],
        "same timestamp still orders by insertion"
    );
    assert_eq!(latest_two[0].kind, "branch-delete");
    assert_eq!(latest_two[0].record, b"three");
    assert_eq!(latest_two[0].recorded_at, at(3));
    assert_eq!(latest_two[0].repo, a);

    assert!(db.delete_op(third).unwrap());
    assert!(!db.delete_op(third).unwrap());
    let ids: Vec<_> = db
        .oplog(a, 10)
        .unwrap()
        .iter()
        .map(|entry| entry.id)
        .collect();
    assert_eq!(ids, [second, first]);

    assert_eq!(db.clear_oplog(a).unwrap(), 2);
    assert_eq!(db.oplog(a, 10).unwrap(), []);
    assert_eq!(
        db.oplog(b, 10).unwrap().len(),
        1,
        "other repositories keep their history"
    );
}

#[test]
fn updating_an_entry_replaces_only_its_record() {
    let (_root, _paths, db) = open();
    let repo = db.add_repo(Path::new("/src/a"), at(0)).unwrap();
    let entry = |kind, seconds, record: &'static [u8]| NewOplogEntry {
        repo,
        kind,
        recorded_at: at(seconds),
        record,
    };
    let first = db.record_op(&entry("commit", 1, b"before")).unwrap();
    let second = db.record_op(&entry("discard", 2, b"other")).unwrap();

    assert!(db.update_op(first, b"after").unwrap());
    let entries = db.oplog(repo, 10).unwrap();
    assert_eq!(entries.len(), 2, "updated in place, not added");
    assert_eq!(entries[1].id, first, "keeps its id and its place");
    assert_eq!(entries[1].record, b"after");
    assert_eq!(entries[1].kind, "commit");
    assert_eq!(entries[1].recorded_at, at(1));
    assert_eq!(entries[0].id, second);
    assert_eq!(entries[0].record, b"other", "other entries are untouched");

    assert!(db.delete_op(first).unwrap());
    assert!(
        !db.update_op(first, b"late").unwrap(),
        "a deleted entry stays deleted"
    );
    assert_eq!(db.oplog(repo, 10).unwrap().len(), 1);
}

#[test]
fn a_deleted_newest_id_is_never_handed_out_again() {
    // Oplog refs (`refs/lycoris/oplog/<id>`), undo toasts and notices name rows by id; a
    // reused id would point them at a different row.
    let (_root, paths, db) = open();
    let first_repo = db.add_repo(Path::new("/src/a"), at(0)).unwrap();
    let entry = |repo| NewOplogEntry {
        repo,
        kind: "commit",
        recorded_at: at(1),
        record: b"x",
    };
    let account = AccountKey::new("github.com", "octo");
    let write = NewPendingWrite {
        account: &account,
        repo: None,
        kind: "create-pull",
        created_at: at(2),
        record: b"pr",
    };
    let first_op = db.record_op(&entry(first_repo)).unwrap();
    let first_write = db.queue_write(&write).unwrap();

    assert!(db.delete_op(first_op).unwrap());
    assert!(db.delete_write(first_write).unwrap());
    assert!(db.remove_repo(first_repo).unwrap());
    // Reopening must not reset the counters either.
    drop(db);
    let db = DataDb::open(&paths).unwrap();

    let second_repo = db.add_repo(Path::new("/src/b"), at(3)).unwrap();
    let second_op = db.record_op(&entry(second_repo)).unwrap();
    let second_write = db.queue_write(&write).unwrap();
    assert!(
        second_repo > first_repo,
        "{second_repo:?} after {first_repo:?}"
    );
    assert!(second_op > first_op, "{second_op:?} after {first_op:?}");
    assert!(
        second_write > first_write,
        "{second_write:?} after {first_write:?}"
    );
}

#[test]
fn removing_a_repository_drops_its_oplog_and_unlinks_its_queued_writes() {
    let (_root, _paths, db) = open();
    let repo = db.add_repo(Path::new("/src/a"), at(0)).unwrap();
    let account = AccountKey::new("github.com", "octo");
    db.record_op(&NewOplogEntry {
        repo,
        kind: "commit",
        recorded_at: at(1),
        record: b"x",
    })
    .unwrap();
    db.queue_write(&NewPendingWrite {
        account: &account,
        repo: Some(repo),
        kind: "create-pull",
        created_at: at(2),
        record: b"pr",
    })
    .unwrap();

    db.remove_repo(repo).unwrap();

    assert_eq!(db.oplog(repo, 10).unwrap(), []);
    let writes = db.pending_writes().unwrap();
    assert_eq!(
        writes.len(),
        1,
        "a queued GitHub write is not lost with the list entry"
    );
    assert_eq!(writes[0].repo, None);
}

#[test]
fn queued_writes_come_back_oldest_first_until_deleted() {
    let (_root, _paths, db) = open();
    let repo = db.add_repo(Path::new("/src/a"), at(0)).unwrap();
    let octo = AccountKey::new("github.com", "octo");
    let cat = AccountKey::new("github.example.com", "cat");
    let first = db
        .queue_write(&NewPendingWrite {
            account: &octo,
            repo: Some(repo),
            kind: "create-pull",
            created_at: at(5),
            record: b"first",
        })
        .unwrap();
    let second = db
        .queue_write(&NewPendingWrite {
            account: &cat,
            repo: None,
            kind: "rerun-jobs",
            created_at: at(1),
            record: b"second",
        })
        .unwrap();

    let writes = db.pending_writes().unwrap();
    assert_eq!(
        writes.iter().map(|write| write.id).collect::<Vec<_>>(),
        [first, second]
    );
    assert_eq!(writes[0].account, octo);
    assert_eq!(writes[0].repo, Some(repo));
    assert_eq!(writes[0].kind, "create-pull");
    assert_eq!(writes[0].created_at, at(5));
    assert_eq!(writes[0].record, b"first");
    assert_eq!(writes[1].account, cat);

    assert!(db.delete_write(first).unwrap());
    assert!(!db.delete_write(first).unwrap());
    assert_eq!(db.pending_writes().unwrap().len(), 1);
}

/// Writers on several threads are serialized and readers run alongside them.
#[test]
fn concurrent_writers_and_readers_share_one_database() {
    let (_root, _paths, db) = open();
    let db = Arc::new(db);

    let handles: Vec<_> = (0..4)
        .map(|thread| {
            let db = Arc::clone(&db);
            thread::spawn(move || {
                for index in 0..25 {
                    let path = format!("/src/t{thread}/r{index}");
                    db.add_repo(Path::new(&path), at(index)).unwrap();
                    assert_ne!(db.repos().unwrap().len(), 0);
                }
            })
        })
        .collect();
    for handle in handles {
        handle.join().unwrap();
    }

    let mut ids: Vec<_> = db
        .repos()
        .unwrap()
        .into_iter()
        .map(|repo| repo.id)
        .collect();
    assert_eq!(ids.len(), 100);
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 100);
}

/// A lease taken through one connection is seen as held through another
/// (a second instance), until it is dropped or its holder is gone.
#[test]
fn a_lease_is_held_while_its_holder_lives_and_ends_with_it() {
    let (_root, paths, first) = open();
    let second = DataDb::open(&paths).unwrap();
    let lease = first.take_lease().unwrap();
    let id = lease.id().to_owned();
    assert!(second.lease_held(&id), "another instance sees it held");
    assert!(first.lease_held(&id), "and so does its own");
    let other = first.take_lease().unwrap();
    assert_ne!(other.id(), id, "every lease has its own id");

    drop(lease);
    assert!(!second.lease_held(&id), "dropped: no longer held");
    assert!(second.lease_held(other.id()), "the other one still is");

    // A holder that crashed leaves its file unlocked: not held, and the file goes.
    let leases = paths.data_db_file().parent().unwrap().join("leases");
    std::fs::write(leases.join("lease-crashed.lock"), "").unwrap();
    assert!(!second.lease_held("lease-crashed.lock"));
    assert!(!leases.join("lease-crashed.lock").exists());

    for bogus in [
        "",
        "lease-x",
        "../lycoris.sqlite3",
        "lease-/../../x.lock",
        "settings.lock",
    ] {
        assert!(!second.lease_held(bogus), "{bogus:?} is no lease");
    }
}

/// A `data.db` SQLite cannot read as a database is moved aside with its log, a new
/// database starts in its place and keeps what is added, and the next open finds nothing to
/// move. Before, the file stayed and every launch ran session-only.
#[test]
fn a_damaged_data_db_is_set_aside_once_and_a_new_one_kept() {
    let root = tempfile::tempdir().unwrap();
    let paths = Paths::under(root.path());
    let file = paths.data_db_file();
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let garbage = vec![b'x'; 8192];
    std::fs::write(&file, &garbage).unwrap();
    let mut wal = file.as_os_str().to_owned();
    wal.push("-wal");
    std::fs::write(&wal, b"old log").unwrap();

    let (data, aside) = DataDb::open_or_set_aside(&paths).unwrap();
    let aside = aside.expect("the damaged file was set aside");
    assert_eq!(std::fs::read(&aside).unwrap(), garbage, "kept as it was");
    let name = aside.file_name().unwrap().to_string_lossy().into_owned();
    let original = file.file_name().unwrap().to_string_lossy().into_owned();
    assert!(name.starts_with(&format!("{original}.bad-")), "{name}");
    assert_ne!(
        std::fs::read(&wal).ok().as_deref(),
        Some(&b"old log"[..]),
        "the old log is never left beside the new database"
    );
    let id = data.add_repo(root.path(), Utc::now()).unwrap();
    drop(data);

    let (again, aside) = DataDb::open_or_set_aside(&paths).unwrap();
    assert_eq!(aside, None, "the new database opens as it is");
    assert!(
        again.repos().unwrap().iter().any(|repo| repo.id == id),
        "what was added to the new database is kept"
    );
}

/// A database written by a newer build is still that build's: it is never moved aside.
#[test]
fn a_newer_data_db_is_left_where_it_is() {
    let root = tempfile::tempdir().unwrap();
    let paths = Paths::under(root.path());
    drop(DataDb::open(&paths).unwrap());
    let raw = rusqlite::Connection::open(paths.data_db_file()).unwrap();
    raw.pragma_update(None, "user_version", 999).unwrap();
    drop(raw);
    let Err(error) = DataDb::open_or_set_aside(&paths) else {
        panic!("a newer file is refused");
    };
    assert!(!error.is_damaged_database(), "{error}");
    let siblings = std::fs::read_dir(paths.data_db_file().parent().unwrap())
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().contains(".bad-"))
        .count();
    assert_eq!(siblings, 0, "nothing was set aside");
}
