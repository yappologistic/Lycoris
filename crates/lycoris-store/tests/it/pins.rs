//! Repository aliases, manual order, branch order and branch pins in the app database: the
//! version 6 migration from a file the version 5 build wrote, and the accessors.

use std::path::Path;

use chrono::{DateTime, Utc};
use lycoris_store::{BranchSort, DataDb, DraftRowKey, Paths, RemoteOnlyBranches};
use rusqlite::types::Value;

/// A schema version 5 database written by an earlier build's own `DataDb` (not hand-written
/// SQL), then compacted with `VACUUM INTO`: three repositories added and one removed (a gap in
/// the id sequence, and its commit draft gone with it), an account binding, a pin, the version
/// 3 and 4 columns, oplog entries updated and deleted, two queued writes (one unlinked), a
/// saved notification, an item view, an item draft and a commit draft.
const V5_FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/data_v5.sqlite3"
);

/// The tables version 5 has, `sqlite_sequence` included (it keeps deleted ids from coming back).
const V5_TABLES: [&str; 8] = [
    "repositories",
    "oplog",
    "pending_writes",
    "saved_notifications",
    "item_views",
    "item_drafts",
    "commit_drafts",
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
    std::fs::copy(V5_FIXTURE, &file).unwrap();
    (root, paths)
}

/// Every row the version 5 build wrote is still there value for value, the new columns
/// start empty, only `repositories` changes definition, and the new table works.
#[test]
fn a_version_5_database_upgrades_to_6_and_keeps_every_row() {
    let (_root, paths) = copy_fixture();
    let file = paths.data_db_file();
    let (before_rows, before_schema) = {
        let raw = rusqlite::Connection::open(&file).unwrap();
        assert_eq!(user_version(&raw), 5, "the fixture is a version 5 file");
        let rows: Vec<_> = V5_TABLES.iter().map(|table| dump(&raw, table)).collect();
        assert_eq!(rows[0].len(), 2, "two repositories listed");
        assert_eq!(rows[5].len(), 1, "one item draft");
        assert_eq!(
            rows[6].len(),
            1,
            "one commit draft (the removed repository's went)"
        );
        (rows, schema(&raw))
    };

    let db = DataDb::open(&paths).unwrap();

    let raw = rusqlite::Connection::open(&file).unwrap();
    assert_eq!(user_version(&raw), 9);
    for (table, before) in V5_TABLES.iter().zip(&before_rows) {
        let rows = dump(&raw, table);
        assert_eq!(rows.len(), before.len(), "{table} has as many rows");
        for (row, old) in rows.iter().zip(before) {
            assert_eq!(&row[..old.len()], &old[..], "{table} kept the row");
            if *table == "repositories" {
                assert_eq!(
                    &row[old.len()..],
                    &[
                        Value::Null,
                        Value::Null,
                        Value::Null,
                        Value::Null,
                        Value::Null
                    ],
                    "alias, sort_order, branch_sort and the columns of versions 7 and 8 start empty"
                );
            } else {
                assert_eq!(row.len(), old.len(), "{table} has no new column");
            }
        }
    }
    let after_schema = schema(&raw);
    let changed: Vec<&str> = before_schema
        .iter()
        .filter(|entry| !after_schema.contains(entry))
        .map(|(name, _)| name.as_str())
        .collect();
    assert_eq!(
        changed,
        ["repositories"],
        "only the repository table changes"
    );
    let added: Vec<&str> = after_schema
        .iter()
        .filter(|(name, _)| !before_schema.iter().any(|(old, _)| old == name))
        .map(|(name, _)| name.as_str())
        .collect();
    // Version 9's interface state tables come with the same upgrade.
    assert_eq!(
        added,
        [
            "branch_pins",
            "repo_ui_state",
            "sqlite_autoindex_branch_pins_1",
            "sqlite_autoindex_repo_ui_state_1",
            "sqlite_autoindex_ui_state_1",
            "ui_state"
        ]
    );

    // The version 5 rows read back through the API as before, with the defaults.
    let repos = db.repos().unwrap();
    let paths_in_order: Vec<&Path> = repos.iter().map(|repo| repo.path.as_path()).collect();
    assert_eq!(
        paths_in_order,
        [Path::new("/src/beta"), Path::new("/src/alpha")],
        "pinned first, as before"
    );
    let alpha = &repos[1];
    assert_eq!(
        (alpha.alias.as_deref(), alpha.sort_order, alpha.branch_sort),
        (None, None, BranchSort::Name)
    );
    assert!(alpha.account.is_some());
    assert!(db.commit_graph_offer_dismissed(alpha.id).unwrap());
    assert_eq!(
        db.remote_only_branches(alpha.id).unwrap(),
        RemoteOnlyBranches::Shown
    );
    assert_eq!(db.oplog(alpha.id, 10).unwrap()[0].record, b"op-one-after");
    assert_eq!(db.pending_writes().unwrap().len(), 2);
    assert!(
        db.drafts()
            .unwrap()
            .iter()
            .any(|row| row.key == DraftRowKey::Commit(alpha.id))
    );
    // The removed repository's id stays retired.
    assert_eq!(db.add_repo(Path::new("/src/new"), at(99)).unwrap().get(), 4);
    // The new values work on an upgraded file.
    db.set_alias(alpha.id, Some("web")).unwrap();
    db.set_branch_pinned(alpha.id, "refs/heads/main", Some(at(1)))
        .unwrap();
    assert_eq!(
        db.repo(alpha.id).unwrap().unwrap().alias.as_deref(),
        Some("web")
    );
    assert_eq!(db.branch_pins().unwrap()[&alpha.id].len(), 1);
}

/// A fresh database and an upgraded one have the same schema, so code never has to care how a
/// file reached version 6.
#[test]
fn a_fresh_version_6_schema_equals_an_upgraded_one() {
    let (_upgraded_root, upgraded) = copy_fixture();
    drop(DataDb::open(&upgraded).unwrap());
    let (_fresh_root, fresh, db) = open();
    drop(db);

    let upgraded = rusqlite::Connection::open(upgraded.data_db_file()).unwrap();
    let fresh = rusqlite::Connection::open(fresh.data_db_file()).unwrap();

    assert_eq!(user_version(&fresh), 9);
    assert_eq!(schema(&fresh), schema(&upgraded));
}

/// Aliases, the manual order, the branch order and branch pins survive a reopen; the manual
/// order ranks within pinned and unpinned, and repositories added later follow it.
#[test]
fn arrangement_survives_a_reopen_and_orders_the_list() {
    let (_root, paths, db) = open();
    let a = db.add_repo(Path::new("/src/a"), at(0)).unwrap();
    let b = db.add_repo(Path::new("/src/b"), at(1)).unwrap();
    let c = db.add_repo(Path::new("/src/c"), at(2)).unwrap();
    db.mark_opened(a, at(10)).unwrap();
    db.set_pinned(b, true).unwrap();
    db.set_repo_order(&[b, c, a]).unwrap();
    let later = db.add_repo(Path::new("/src/later"), at(3)).unwrap();
    db.mark_opened(later, at(20)).unwrap();
    db.set_alias(c, Some("web")).unwrap();
    db.set_branch_sort(c, BranchSort::Date).unwrap();
    db.set_branch_pinned(c, "refs/heads/main", Some(at(5)))
        .unwrap();
    db.set_branch_pinned(c, "refs/heads/dev", Some(at(4)))
        .unwrap();
    // Pinning again keeps the first time.
    db.set_branch_pinned(c, "refs/heads/dev", Some(at(9)))
        .unwrap();
    drop(db);

    let db = DataDb::open(&paths).unwrap();

    let order: Vec<_> = db.repos().unwrap().iter().map(|repo| repo.id).collect();
    assert_eq!(
        order,
        [b, c, a, later],
        "pinned, then manual, then the rest"
    );
    let c_entry = db.repo(c).unwrap().unwrap();
    assert_eq!(c_entry.alias.as_deref(), Some("web"));
    assert_eq!(c_entry.branch_sort, BranchSort::Date);
    assert_eq!(c_entry.sort_order, Some(1));
    assert_eq!(
        db.branch_pins().unwrap()[&c],
        [
            ("refs/heads/dev".to_owned(), at(4)),
            ("refs/heads/main".to_owned(), at(5))
        ]
    );

    db.set_alias(c, None).unwrap();
    db.set_branch_sort(c, BranchSort::Name).unwrap();
    db.set_branch_pinned(c, "refs/heads/dev", None).unwrap();
    let c_entry = db.repo(c).unwrap().unwrap();
    assert_eq!(
        (c_entry.alias, c_entry.branch_sort),
        (None, BranchSort::Name)
    );
    assert_eq!(db.branch_pins().unwrap()[&c].len(), 1);
}

/// A rename moves the pin and keeps its time; removing the repository drops its pins.
#[test]
fn a_pin_follows_a_rename_and_goes_with_its_repository() {
    let (_root, _paths, db) = open();
    let id = db.add_repo(Path::new("/src/a"), at(0)).unwrap();
    db.set_branch_pinned(id, "refs/heads/old", Some(at(3)))
        .unwrap();

    assert!(
        db.rename_branch_pin(id, "refs/heads/old", "refs/heads/new")
            .unwrap()
    );
    assert!(
        !db.rename_branch_pin(id, "refs/heads/old", "refs/heads/x")
            .unwrap()
    );
    assert_eq!(
        db.branch_pins().unwrap()[&id],
        [("refs/heads/new".to_owned(), at(3))]
    );

    db.remove_repo(id).unwrap();
    assert!(db.branch_pins().unwrap().is_empty());
}
