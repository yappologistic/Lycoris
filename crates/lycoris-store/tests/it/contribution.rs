//! Where a fork's pull requests and issues go, in the app database: the version 7 migration
//! from a file the version 6 build wrote, and the accessors.

use std::path::Path;

use chrono::{DateTime, Utc};
use lycoris_store::{BranchSort, ContributionTarget, DataDb, Paths};
use rusqlite::types::Value;

/// A schema version 6 database written by an earlier build's own `DataDb` (not hand-written
/// SQL), then compacted with `VACUUM INTO`: the version 5 fixture's rows (two repositories and
/// a retired id, an account binding, a pin, oplog entries, queued writes, a saved
/// notification, an item view, drafts) upgraded by that build, plus a third repository, an
/// alias, a manual order, a branch order and three branch pins (one pinned and unpinned
/// again).
const V6_FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/data_v6.sqlite3"
);

/// The tables version 6 has, `sqlite_sequence` included (it keeps deleted ids from coming back).
const V6_TABLES: [&str; 9] = [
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
    std::fs::copy(V6_FIXTURE, &file).unwrap();
    (root, paths)
}

/// Every row the version 6 build wrote is still there value for value, the new column starts
/// empty (the default target), only `repositories` changes definition and nothing is added
/// beside it.
#[test]
fn a_version_6_database_upgrades_to_7_and_keeps_every_row() {
    let (_root, paths) = copy_fixture();
    let file = paths.data_db_file();
    let (before_rows, before_schema) = {
        let raw = rusqlite::Connection::open(&file).unwrap();
        assert_eq!(user_version(&raw), 6, "the fixture is a version 6 file");
        let rows: Vec<_> = V6_TABLES.iter().map(|table| dump(&raw, table)).collect();
        assert_eq!(rows[0].len(), 3, "three repositories listed");
        assert_eq!(rows[1].len(), 2, "two oplog entries");
        assert_eq!(rows[7].len(), 3, "three branch pins");
        (rows, schema(&raw))
    };

    let db = DataDb::open(&paths).unwrap();

    let raw = rusqlite::Connection::open(&file).unwrap();
    assert_eq!(user_version(&raw), 9);
    for (table, before) in V6_TABLES.iter().zip(&before_rows) {
        let rows = dump(&raw, table);
        assert_eq!(rows.len(), before.len(), "{table} has as many rows");
        for (row, old) in rows.iter().zip(before) {
            assert_eq!(&row[..old.len()], &old[..], "{table} kept the row");
            if *table == "repositories" {
                assert_eq!(
                    &row[old.len()..],
                    &[Value::Null, Value::Null],
                    "contribution_target and version 8's column start empty"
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
    assert_eq!(
        added,
        [
            "repo_ui_state",
            "sqlite_autoindex_repo_ui_state_1",
            "sqlite_autoindex_ui_state_1",
            "ui_state"
        ],
        "nothing is added but version 9's interface state tables"
    );

    // The version 6 rows read back through the API as before.
    let repos = db.repos().unwrap();
    let paths_in_order: Vec<&Path> = repos.iter().map(|repo| repo.path.as_path()).collect();
    assert_eq!(
        paths_in_order,
        [
            Path::new("/src/beta"),
            Path::new("/src/alpha"),
            Path::new("/src/gamma")
        ],
        "pinned first, then the manual order"
    );
    let alpha = &repos[1];
    assert_eq!(
        (alpha.alias.as_deref(), alpha.sort_order, alpha.branch_sort),
        (Some("web"), Some(0), BranchSort::Date)
    );
    assert!(alpha.account.is_some());
    let pins = db.branch_pins().unwrap();
    assert_eq!(
        pins[&alpha.id],
        [
            ("refs/heads/main".to_owned(), at(70)),
            ("refs/heads/dev".to_owned(), at(71))
        ]
    );
    assert_eq!(pins[&repos[2].id].len(), 1);
    assert_eq!(db.oplog(alpha.id, 10).unwrap()[0].record, b"op-one-after");
    assert_eq!(db.pending_writes().unwrap().len(), 2);
    assert_eq!(db.drafts().unwrap().len(), 2);
    // The removed repository's id stays retired.
    assert_eq!(db.add_repo(Path::new("/src/new"), at(99)).unwrap().get(), 5);
    // Every upgraded repository starts at the default, and the new value works.
    for repo in &repos {
        assert_eq!(
            db.contribution_target(repo.id).unwrap(),
            ContributionTarget::Parent
        );
    }
    assert!(
        db.set_contribution_target(alpha.id, ContributionTarget::Fork)
            .unwrap()
    );
    assert_eq!(
        db.contribution_target(alpha.id).unwrap(),
        ContributionTarget::Fork
    );
}

/// A fresh database and an upgraded one have the same schema, so code never has to care how a
/// file reached version 7.
#[test]
fn a_fresh_version_7_schema_equals_an_upgraded_one() {
    let (_upgraded_root, upgraded) = copy_fixture();
    drop(DataDb::open(&upgraded).unwrap());
    let (_fresh_root, fresh, db) = open();
    drop(db);

    let upgraded = rusqlite::Connection::open(upgraded.data_db_file()).unwrap();
    let fresh = rusqlite::Connection::open(fresh.data_db_file()).unwrap();

    assert_eq!(user_version(&fresh), 9);
    assert_eq!(schema(&fresh), schema(&upgraded));
}

/// The choice is per repository, survives a reopen, goes back to the default, and a repository
/// that is not listed reads as the default and takes no value.
#[test]
fn the_contribution_target_is_kept_per_repository_across_a_reopen() {
    let (_root, paths, db) = open();
    let fork = db.add_repo(Path::new("/src/fork"), at(0)).unwrap();
    let other = db.add_repo(Path::new("/src/other"), at(1)).unwrap();
    assert_eq!(
        db.contribution_target(fork).unwrap(),
        ContributionTarget::Parent
    );

    assert!(
        db.set_contribution_target(fork, ContributionTarget::Fork)
            .unwrap()
    );
    drop(db);
    let db = DataDb::open(&paths).unwrap();

    assert_eq!(
        db.contribution_target(fork).unwrap(),
        ContributionTarget::Fork
    );
    assert_eq!(
        db.contribution_target(other).unwrap(),
        ContributionTarget::Parent,
        "the other repository keeps the default"
    );
    let raw = rusqlite::Connection::open(paths.data_db_file()).unwrap();
    let stored: Vec<Option<String>> = raw
        .prepare("SELECT contribution_target FROM repositories ORDER BY id")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(stored, [Some("fork".to_owned()), None]);

    assert!(
        db.set_contribution_target(fork, ContributionTarget::Parent)
            .unwrap()
    );
    assert_eq!(
        db.contribution_target(fork).unwrap(),
        ContributionTarget::Parent
    );

    db.remove_repo(other).unwrap();
    assert!(
        !db.set_contribution_target(other, ContributionTarget::Fork)
            .unwrap(),
        "a repository that is not listed takes no value"
    );
    assert_eq!(
        db.contribution_target(other).unwrap(),
        ContributionTarget::Parent
    );
}

/// A value this build does not know (written by a newer one) reads as the default instead of
/// failing the read.
#[test]
fn an_unknown_contribution_target_reads_as_the_default() {
    let (_root, paths, db) = open();
    let id = db.add_repo(Path::new("/src/a"), at(0)).unwrap();
    drop(db);
    let raw = rusqlite::Connection::open(paths.data_db_file()).unwrap();
    raw.execute(
        "UPDATE repositories SET contribution_target = 'upstream-of-upstream'",
        [],
    )
    .unwrap();
    drop(raw);

    let db = DataDb::open(&paths).unwrap();

    assert_eq!(
        db.contribution_target(id).unwrap(),
        ContributionTarget::Parent
    );
}
