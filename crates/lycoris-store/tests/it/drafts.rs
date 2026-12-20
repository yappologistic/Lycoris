//! Drafts in the app database: the version 5 migration from a file the shipped build wrote, and
//! how saves and deletes treat rows another instance wrote.

use std::path::Path;

use chrono::{DateTime, Utc};
use lycoris_store::{
    AccountKey, DataDb, DraftChange, DraftRow, DraftRowKey, ItemDraftKey, Paths, RemoteOnlyBranches,
};
use rusqlite::types::Value;

/// A schema version 4 database written by the v0.2.0 build's own `DataDb` (not hand-written
/// SQL): three repositories added and one removed (a gap in the id sequence), an account
/// binding, pinning, both version 3 and 4 columns, oplog entries updated and deleted, two queued
/// writes (one unlinked), saved notifications and item views. Compacted with `VACUUM INTO`.
const V4_FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/data_v4.sqlite3"
);

/// The tables version 4 has, `sqlite_sequence` included (it keeps deleted ids from coming back).
const V4_TABLES: [&str; 6] = [
    "repositories",
    "oplog",
    "pending_writes",
    "saved_notifications",
    "item_views",
    "sqlite_sequence",
];

fn at(seconds: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(1_764_000_000 + seconds, 0).unwrap()
}

fn open() -> (tempfile::TempDir, Paths, DataDb) {
    let root = tempfile::tempdir().unwrap();
    let paths = Paths::under(root.path());
    let db = DataDb::open(&paths).unwrap();
    (root, paths, db)
}

/// Every row of `table`, in row order, as SQLite values.
fn dump(connection: &rusqlite::Connection, table: &str) -> Vec<Vec<Value>> {
    let mut statement = connection
        .prepare(&format!("SELECT * FROM {table} ORDER BY rowid"))
        .unwrap();
    let columns = statement.column_count();
    statement
        .query_map([], |row| (0..columns).map(|index| row.get(index)).collect())
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

/// The `CREATE` statement of every table and index.
fn schema(connection: &rusqlite::Connection) -> Vec<(String, Option<String>)> {
    let mut statement = connection
        .prepare("SELECT name, sql FROM sqlite_master ORDER BY name")
        .unwrap();
    statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn user_version(connection: &rusqlite::Connection) -> u32 {
    connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap()
}

fn item(thread: &str) -> DraftRowKey {
    DraftRowKey::Item(ItemDraftKey {
        account: AccountKey {
            host: "github.com".into(),
            login: "octocat".into(),
        },
        host: "github.com".into(),
        owner: "octo".into(),
        name: "repo".into(),
        item: "pull/7".into(),
        thread: thread.into(),
    })
}

fn save<'a>(key: &'a DraftRowKey, record: &'a str, seconds: i64) -> DraftChange<'a> {
    DraftChange::Save {
        key,
        record: record.as_bytes(),
        updated_at: at(seconds),
    }
}

fn records(db: &DataDb) -> Vec<(DraftRowKey, String, DateTime<Utc>)> {
    let mut rows: Vec<_> = db
        .drafts()
        .unwrap()
        .into_iter()
        .map(
            |DraftRow {
                 key,
                 record,
                 updated_at,
             }| { (key, String::from_utf8(record).unwrap(), updated_at) },
        )
        .collect();
    rows.sort();
    rows
}

/// The first migration since a release shipped. Every row the shipped build wrote is still
/// there, byte for byte, the old tables' definitions are untouched, and the new tables work.
#[test]
fn a_version_4_database_from_the_shipped_build_upgrades_and_keeps_every_row() {
    let root = tempfile::tempdir().unwrap();
    let paths = Paths::under(root.path());
    let file = paths.data_db_file();
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::copy(V4_FIXTURE, &file).unwrap();
    let (before_rows, before_schema) = {
        let raw = rusqlite::Connection::open(&file).unwrap();
        assert_eq!(user_version(&raw), 4, "the fixture is a version 4 file");
        let rows: Vec<_> = V4_TABLES.iter().map(|table| dump(&raw, table)).collect();
        assert_eq!(rows[0].len(), 2, "two repositories listed");
        assert_eq!(rows[1].len(), 2, "two oplog entries");
        assert_eq!(rows[2].len(), 2, "two queued writes");
        (rows, schema(&raw))
    };

    let db = DataDb::open(&paths).unwrap();

    let raw = rusqlite::Connection::open(&file).unwrap();
    assert_eq!(user_version(&raw), 9);
    for (table, before) in V4_TABLES.iter().zip(&before_rows) {
        // Version 6 appends columns to `repositories`; the version 4 columns come first.
        let rows = dump(&raw, table);
        assert_eq!(rows.len(), before.len(), "{table} has as many rows");
        let after: Vec<Vec<Value>> = rows
            .into_iter()
            .zip(before)
            .map(|(row, old)| row[..old.len()].to_vec())
            .collect();
        assert_eq!(&after, before, "{table} kept every row");
    }
    let after_schema = schema(&raw);
    for entry in &before_schema {
        // `repositories` gains version 6's columns (checked in `pins.rs`).
        if entry.0 != "repositories" {
            assert!(after_schema.contains(entry), "{entry:?} is unchanged");
        }
    }
    let added: Vec<&str> = after_schema
        .iter()
        .filter(|entry| !before_schema.contains(entry) && entry.0 != "repositories")
        .map(|(name, _)| name.as_str())
        .collect();
    assert_eq!(
        added,
        [
            "branch_pins",
            "commit_drafts",
            "item_drafts",
            "repo_ui_state",
            "sqlite_autoindex_branch_pins_1",
            "sqlite_autoindex_item_drafts_1",
            "sqlite_autoindex_repo_ui_state_1",
            "sqlite_autoindex_ui_state_1",
            "ui_state"
        ],
        "version 5 only adds the draft tables (version 6 the branch pins, version 9 the \
         interface state)"
    );

    // The shipped rows read back through the API as before.
    let repos = db.repos().unwrap();
    assert_eq!(repos.len(), 2);
    let alpha = repos
        .iter()
        .find(|repo| repo.path == Path::new("/src/alpha"))
        .unwrap();
    assert!(db.commit_graph_offer_dismissed(alpha.id).unwrap());
    assert_eq!(
        db.remote_only_branches(alpha.id).unwrap(),
        RemoteOnlyBranches::Shown
    );
    assert_eq!(db.pending_writes().unwrap().len(), 2);
    assert_eq!(db.oplog(alpha.id, 10).unwrap()[0].record, b"op-one-after");
    // The removed repository's id stays retired.
    assert_eq!(db.add_repo(Path::new("/src/new"), at(99)).unwrap().get(), 4);
    // The draft tables are empty and usable.
    assert_eq!(db.drafts().unwrap(), Vec::new());
    let commit = DraftRowKey::Commit(alpha.id);
    db.write_drafts(&[save(&commit, "summary", 1), save(&item(""), "hello", 1)])
        .unwrap();
    assert_eq!(db.drafts().unwrap().len(), 2);
}

/// Reopening the migrated file runs nothing again (a repeated `CREATE TABLE` would fail).
#[test]
fn drafts_survive_a_reopen() {
    let (_root, paths, db) = open();
    let id = db.add_repo(Path::new("/src/a"), at(0)).unwrap();
    let commit = DraftRowKey::Commit(id);
    db.write_drafts(&[
        save(&commit, "fix the parser", 5),
        save(&item(""), "lgtm", 6),
    ])
    .unwrap();
    drop(db);

    let db = DataDb::open(&paths).unwrap();

    assert_eq!(
        records(&db),
        [
            (item(""), "lgtm".to_owned(), at(6)),
            (commit, "fix the parser".to_owned(), at(5)),
        ]
    );
}

/// Two instances save the same key: the text typed last wins, whichever flushes last.
#[test]
fn the_draft_typed_last_wins_whichever_instance_writes_last() {
    let (_root, paths, first) = open();
    let second = DataDb::open(&paths).unwrap();
    let key = item("reply/T_1");

    second.write_drafts(&[save(&key, "newer", 20)]).unwrap();
    first.write_drafts(&[save(&key, "older", 10)]).unwrap();

    assert_eq!(records(&first), [(key.clone(), "newer".to_owned(), at(20))]);
    first.write_drafts(&[save(&key, "newest", 30)]).unwrap();
    assert_eq!(records(&second), [(key, "newest".to_owned(), at(30))]);
}

/// Sending or discarding deletes only that row and only if nobody changed it since; a row this
/// instance never loaded is never touched.
#[test]
fn a_delete_never_removes_a_newer_draft_or_another_row() {
    let (_root, paths, first) = open();
    let second = DataDb::open(&paths).unwrap();
    let mine = item("");
    let theirs = item("reply/T_2");
    first.write_drafts(&[save(&mine, "sent soon", 10)]).unwrap();
    second
        .write_drafts(&[save(&theirs, "other instance", 11)])
        .unwrap();
    // The second instance edits `mine` after the first sent it at 15.
    second
        .write_drafts(&[save(&mine, "edited later", 20)])
        .unwrap();

    first
        .write_drafts(&[DraftChange::Delete {
            key: &mine,
            up_to: at(15),
        }])
        .unwrap();

    assert_eq!(
        records(&first),
        [
            (mine.clone(), "edited later".to_owned(), at(20)),
            (theirs.clone(), "other instance".to_owned(), at(11)),
        ]
    );
    second
        .write_drafts(&[DraftChange::Delete {
            key: &mine,
            up_to: at(20),
        }])
        .unwrap();
    assert_eq!(
        records(&first),
        [(theirs, "other instance".to_owned(), at(11))]
    );
}

/// A commit draft follows its repository: skipped once it is gone, removed with it.
#[test]
fn a_commit_draft_goes_with_its_repository() {
    let (_root, _paths, db) = open();
    let kept = db.add_repo(Path::new("/src/kept"), at(0)).unwrap();
    let removed = db.add_repo(Path::new("/src/removed"), at(0)).unwrap();
    let kept_key = DraftRowKey::Commit(kept);
    let removed_key = DraftRowKey::Commit(removed);
    db.write_drafts(&[save(&kept_key, "a", 1), save(&removed_key, "b", 1)])
        .unwrap();

    db.remove_repo(removed).unwrap();
    db.write_drafts(&[save(&removed_key, "c", 2), save(&kept_key, "d", 2)])
        .unwrap();

    assert_eq!(records(&db), [(kept_key, "d".to_owned(), at(2))]);
}

/// Append-only guard: a database created now and the shipped version 4 file after its upgrade
/// have the same schema. Editing a shipped step changes the first and not the second.
#[test]
fn a_fresh_database_has_the_schema_of_an_upgraded_one() {
    let (_fresh_root, fresh_paths, fresh) = open();
    let root = tempfile::tempdir().unwrap();
    let paths = Paths::under(root.path());
    std::fs::create_dir_all(paths.data_db_file().parent().unwrap()).unwrap();
    std::fs::copy(V4_FIXTURE, paths.data_db_file()).unwrap();
    let upgraded = DataDb::open(&paths).unwrap();
    drop((fresh, upgraded));

    let fresh = rusqlite::Connection::open(fresh_paths.data_db_file()).unwrap();
    let upgraded = rusqlite::Connection::open(paths.data_db_file()).unwrap();

    assert_eq!(schema(&fresh), schema(&upgraded));
}
