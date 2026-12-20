//! Remembered interface state in the app database: the version 9 migration from a file the
//! version 8 build wrote, and the `ui_state` accessors.

use std::path::Path;

use chrono::{DateTime, Utc};
use lycoris_store::{DataDb, Paths, UiScope, UiStateChange, UiStateEntry};
use rusqlite::types::Value;

/// A schema version 8 database written by an earlier build's own `DataDb` (not hand-written
/// SQL) before step 9 existed, then compacted with `VACUUM INTO`: the version 7 fixture's
/// rows (four repositories and a retired id, an account binding, a pin, an alias, a manual
/// order, a contribution target, branch pins, oplog entries, queued writes, a saved
/// notification, an item view, drafts) upgraded by that build, plus an editor on `/src/alpha`
/// and a fifth repository, `/src/epsilon`, with an editor of its own.
const V8_FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/data_v8.sqlite3"
);

/// The tables version 8 has, `sqlite_sequence` included (it keeps deleted ids from coming back).
const V8_TABLES: [&str; 9] = [
    "repositories",
    "oplog",
    "pending_writes",
    "saved_notifications",
    "item_views",
    "item_drafts",
    "commit_drafts",
    "branch_pins",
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

/// The `CREATE` statement of every table and index, by name.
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

fn copy_fixture() -> (tempfile::TempDir, Paths) {
    let root = tempfile::tempdir().unwrap();
    let paths = Paths::under(root.path());
    let file = paths.data_db_file();
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::copy(V8_FIXTURE, &file).unwrap();
    (root, paths)
}

fn app(key: &str, value: &str) -> UiStateEntry {
    UiStateEntry {
        scope: UiScope::App,
        key: key.to_owned(),
        value: value.to_owned(),
    }
}

fn set<'a>(scope: UiScope, key: &'a str, value: &'a str) -> UiStateChange<'a> {
    UiStateChange {
        scope,
        key,
        value: Some(value),
    }
}

fn forget(scope: UiScope, key: &str) -> UiStateChange<'_> {
    UiStateChange {
        scope,
        key,
        value: None,
    }
}

/// Every row the version 8 build wrote is still there value for value and no existing table
/// changes; the step only adds the two state tables, empty, and they work on the upgraded
/// file.
#[test]
fn a_version_8_database_upgrades_to_9_and_keeps_every_row() {
    let (_root, paths) = copy_fixture();
    let file = paths.data_db_file();
    let (before_rows, before_schema) = {
        let raw = rusqlite::Connection::open(&file).unwrap();
        assert_eq!(user_version(&raw), 8, "the fixture is a version 8 file");
        let rows: Vec<_> = V8_TABLES.iter().map(|table| dump(&raw, table)).collect();
        assert_eq!(rows[0].len(), 5, "five repositories listed");
        assert_eq!(rows[1].len(), 2, "two oplog entries");
        assert_eq!(rows[2].len(), 2, "two queued writes");
        assert_eq!(rows[7].len(), 3, "three branch pins");
        (rows, schema(&raw))
    };

    let db = DataDb::open(&paths).unwrap();

    let raw = rusqlite::Connection::open(&file).unwrap();
    assert_eq!(user_version(&raw), 9);
    for (table, before) in V8_TABLES.iter().zip(&before_rows) {
        assert_eq!(
            &dump(&raw, table),
            before,
            "{table} kept every row as it was"
        );
    }
    let after_schema = schema(&raw);
    for entry in &before_schema {
        assert!(
            after_schema.contains(entry),
            "{} keeps its definition",
            entry.0
        );
    }
    let added: Vec<&str> = after_schema
        .iter()
        .filter(|entry| !before_schema.contains(entry))
        .map(|(name, _)| name.as_str())
        .filter(|name| !name.starts_with("sqlite_autoindex_"))
        .collect();
    assert_eq!(added, ["repo_ui_state", "ui_state"], "only the two tables");
    assert_eq!(dump(&raw, "ui_state"), Vec::<Vec<Value>>::new());
    assert_eq!(dump(&raw, "repo_ui_state"), Vec::<Vec<Value>>::new());
    assert_eq!(
        db.ui_state_at_open(),
        [],
        "an upgraded file remembers nothing yet"
    );

    // The version 8 rows read back through the API as before.
    let repos = db.repos().unwrap();
    let paths_in_order: Vec<&Path> = repos.iter().map(|repo| repo.path.as_path()).collect();
    assert_eq!(
        paths_in_order,
        [
            Path::new("/src/beta"),
            Path::new("/src/alpha"),
            Path::new("/src/gamma"),
            Path::new("/src/delta"),
            Path::new("/src/epsilon"),
        ],
        "pinned first, then the manual order, then the ones added since"
    );
    let alpha = &repos[1];
    let epsilon = &repos[4];
    assert_eq!(alpha.alias.as_deref(), Some("web"));
    assert_eq!(
        db.repository_editor(alpha.id).unwrap().as_deref(),
        Some("zed")
    );
    assert_eq!(
        db.repository_editor(epsilon.id).unwrap().as_deref(),
        Some("helix")
    );
    assert_eq!(db.branch_pins().unwrap()[&alpha.id].len(), 2);
    assert_eq!(db.oplog(alpha.id, 10).unwrap()[0].record, b"op-one-after");
    assert_eq!(db.pending_writes().unwrap().len(), 2);
    assert_eq!(db.drafts().unwrap().len(), 2);
    // The removed repository's id stays retired.
    assert_eq!(db.add_repo(Path::new("/src/new"), at(99)).unwrap().get(), 7);

    // The new tables take values for the app and for an upgraded repository.
    db.write_ui_state(&[
        set(UiScope::App, "sidebar", "rail"),
        set(UiScope::Repository(alpha.id), "screen", "history"),
    ])
    .unwrap();
    drop(db);
    let db = DataDb::open(&paths).unwrap();
    assert_eq!(
        db.ui_state_at_open(),
        [
            app("sidebar", "rail"),
            UiStateEntry {
                scope: UiScope::Repository(alpha.id),
                key: "screen".to_owned(),
                value: "history".to_owned(),
            },
        ]
    );
}

/// A fresh database and an upgraded one have the same schema, so code never has to care how a
/// file reached version 9.
#[test]
fn a_fresh_version_9_schema_equals_an_upgraded_one() {
    let (_upgraded_root, upgraded) = copy_fixture();
    drop(DataDb::open(&upgraded).unwrap());
    let (_fresh_root, fresh, db) = open();
    drop(db);

    let upgraded = rusqlite::Connection::open(upgraded.data_db_file()).unwrap();
    let fresh = rusqlite::Connection::open(fresh.data_db_file()).unwrap();

    assert_eq!(user_version(&fresh), 9);
    assert_eq!(schema(&fresh), schema(&upgraded));
}

/// Values are kept per scope and key across a reopen; writing a key again replaces it, and
/// `None` forgets it. Changes of one call apply in order.
#[test]
fn values_round_trip_per_scope_and_the_latest_write_wins() {
    let (_root, paths, db) = open();
    let one = db.add_repo(Path::new("/src/one"), at(0)).unwrap();
    let two = db.add_repo(Path::new("/src/two"), at(1)).unwrap();
    assert_eq!(db.ui_state().unwrap(), []);

    db.write_ui_state(&[
        set(UiScope::App, "window", "old"),
        set(UiScope::App, "sidebar", "rail"),
        set(UiScope::Repository(two), "screen", "branches"),
        set(UiScope::Repository(one), "screen", "history"),
        // The same key under another scope is another value.
        set(UiScope::Repository(one), "window", "per-repository"),
        // Later in the same call: the latest wins.
        set(UiScope::App, "window", "new"),
    ])
    .unwrap();
    let repo = |id, key: &str, value: &str| UiStateEntry {
        scope: UiScope::Repository(id),
        key: key.to_owned(),
        value: value.to_owned(),
    };
    let stored = [
        app("sidebar", "rail"),
        app("window", "new"),
        repo(one, "screen", "history"),
        repo(one, "window", "per-repository"),
        repo(two, "screen", "branches"),
    ];
    assert_eq!(db.ui_state().unwrap(), stored);
    drop(db);

    let db = DataDb::open(&paths).unwrap();
    assert_eq!(db.ui_state_at_open(), stored, "read when the file opens");
    assert_eq!(db.ui_state().unwrap(), stored);

    db.write_ui_state(&[
        forget(UiScope::App, "sidebar"),
        forget(UiScope::Repository(one), "window"),
        set(UiScope::Repository(two), "screen", "changes"),
        // Forgetting what was never stored is not an error.
        forget(UiScope::App, "never"),
    ])
    .unwrap();
    assert_eq!(
        db.ui_state().unwrap(),
        [
            app("window", "new"),
            repo(one, "screen", "history"),
            repo(two, "screen", "changes"),
        ]
    );
    db.write_ui_state(&[]).unwrap();
}

/// What was read at open is a snapshot: the app reads it without touching the file, so a
/// later write (this process's own included) does not change it.
#[test]
fn the_state_read_at_open_does_not_follow_later_writes() {
    let (_root, paths, db) = open();
    db.write_ui_state(&[set(UiScope::App, "window", "first")])
        .unwrap();
    assert_eq!(
        db.ui_state_at_open(),
        [],
        "the file was empty when it opened"
    );
    drop(db);

    let db = DataDb::open(&paths).unwrap();
    db.write_ui_state(&[set(UiScope::App, "window", "second")])
        .unwrap();

    assert_eq!(db.ui_state_at_open(), [app("window", "first")]);
    assert_eq!(db.ui_state().unwrap(), [app("window", "second")]);
}

/// A repository's values go with it, and a write that arrives after it was removed (the
/// debounced save racing the removal) is skipped without failing the rest of the batch.
#[test]
fn a_removed_repository_takes_its_values_and_late_writes_for_it_are_skipped() {
    let (_root, _paths, db) = open();
    let kept = db.add_repo(Path::new("/src/kept"), at(0)).unwrap();
    let gone = db.add_repo(Path::new("/src/gone"), at(1)).unwrap();
    db.write_ui_state(&[
        set(UiScope::Repository(kept), "screen", "history"),
        set(UiScope::Repository(gone), "screen", "branches"),
    ])
    .unwrap();

    assert!(db.remove_repo(gone).unwrap());
    let kept_entry = UiStateEntry {
        scope: UiScope::Repository(kept),
        key: "screen".to_owned(),
        value: "history".to_owned(),
    };
    assert_eq!(db.ui_state().unwrap(), std::slice::from_ref(&kept_entry));

    db.write_ui_state(&[
        set(UiScope::Repository(gone), "screen", "changes"),
        set(UiScope::App, "sidebar", "rail"),
        forget(UiScope::Repository(gone), "screen"),
    ])
    .unwrap();
    assert_eq!(
        db.ui_state().unwrap(),
        [app("sidebar", "rail"), kept_entry],
        "the listed values are written, nothing for the removed repository"
    );
}
