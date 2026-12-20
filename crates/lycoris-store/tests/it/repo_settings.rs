//! Per-repository settings in the app database: the version 8 migration from a file the
//! version 7 build wrote, and the editor accessors.

use std::path::Path;

use chrono::{DateTime, Utc};
use lycoris_store::{ContributionTarget, DataDb, Paths};
use rusqlite::types::Value;

/// A schema version 7 database written by an earlier build's own `DataDb` (not hand-written
/// SQL), then compacted with `VACUUM INTO`: the version 6 fixture's rows (three repositories
/// and a retired id, an account binding, a pin, an alias, a manual order, branch pins, oplog
/// entries, queued writes, a saved notification, an item view, drafts) upgraded by that
/// build, plus a contribution target on one repository and a fourth repository that was
/// opened once.
const V7_FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/data_v7.sqlite3"
);

/// The tables version 7 has, `sqlite_sequence` included (it keeps deleted ids from coming back).
const V7_TABLES: [&str; 9] = [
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
    std::fs::copy(V7_FIXTURE, &file).unwrap();
    (root, paths)
}

/// Every row the version 7 build wrote is still there value for value, the new column starts
/// empty (the repository follows the app-wide editor), only `repositories` changes
/// definition and nothing is added beside it.
#[test]
fn a_version_7_database_upgrades_to_8_and_keeps_every_row() {
    let (_root, paths) = copy_fixture();
    let file = paths.data_db_file();
    let (before_rows, before_schema) = {
        let raw = rusqlite::Connection::open(&file).unwrap();
        assert_eq!(user_version(&raw), 7, "the fixture is a version 7 file");
        let rows: Vec<_> = V7_TABLES.iter().map(|table| dump(&raw, table)).collect();
        assert_eq!(rows[0].len(), 4, "four repositories listed");
        assert_eq!(rows[1].len(), 2, "two oplog entries");
        assert_eq!(rows[2].len(), 2, "two queued writes");
        assert_eq!(rows[7].len(), 3, "three branch pins");
        (rows, schema(&raw))
    };

    let db = DataDb::open(&paths).unwrap();

    let raw = rusqlite::Connection::open(&file).unwrap();
    assert_eq!(user_version(&raw), 9);
    for (table, before) in V7_TABLES.iter().zip(&before_rows) {
        let rows = dump(&raw, table);
        assert_eq!(rows.len(), before.len(), "{table} has as many rows");
        for (row, old) in rows.iter().zip(before) {
            assert_eq!(&row[..old.len()], &old[..], "{table} kept the row");
            if *table == "repositories" {
                assert_eq!(&row[old.len()..], &[Value::Null], "editor starts empty");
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

    // The version 7 rows read back through the API as before.
    let repos = db.repos().unwrap();
    let paths_in_order: Vec<&Path> = repos.iter().map(|repo| repo.path.as_path()).collect();
    assert_eq!(
        paths_in_order,
        [
            Path::new("/src/beta"),
            Path::new("/src/alpha"),
            Path::new("/src/gamma"),
            Path::new("/src/delta"),
        ],
        "pinned first, then the manual order, then the one added since"
    );
    let alpha = &repos[1];
    assert_eq!(alpha.alias.as_deref(), Some("web"));
    assert!(alpha.account.is_some());
    assert_eq!(
        db.contribution_target(alpha.id).unwrap(),
        ContributionTarget::Fork
    );
    assert_eq!(db.branch_pins().unwrap()[&alpha.id].len(), 2);
    assert_eq!(db.oplog(alpha.id, 10).unwrap()[0].record, b"op-one-after");
    assert_eq!(db.pending_writes().unwrap().len(), 2);
    assert_eq!(db.drafts().unwrap().len(), 2);
    // The removed repository's id stays retired.
    assert_eq!(db.add_repo(Path::new("/src/new"), at(99)).unwrap().get(), 6);
    // Every upgraded repository follows the app-wide editor, and the new value works.
    for repo in &repos {
        assert_eq!(db.repository_editor(repo.id).unwrap(), None);
    }
    assert!(db.set_repository_editor(alpha.id, Some("zed")).unwrap());
    assert_eq!(
        db.repository_editor(alpha.id).unwrap().as_deref(),
        Some("zed")
    );
}

/// A fresh database and an upgraded one have the same schema, so code never has to care how a
/// file reached version 8.
#[test]
fn a_fresh_version_8_schema_equals_an_upgraded_one() {
    let (_upgraded_root, upgraded) = copy_fixture();
    drop(DataDb::open(&upgraded).unwrap());
    let (_fresh_root, fresh, db) = open();
    drop(db);

    let upgraded = rusqlite::Connection::open(upgraded.data_db_file()).unwrap();
    let fresh = rusqlite::Connection::open(fresh.data_db_file()).unwrap();

    assert_eq!(user_version(&fresh), 9);
    assert_eq!(schema(&fresh), schema(&upgraded));
}

/// The editor is per repository, survives a reopen, and clears back to "follow the app".
#[test]
fn the_editor_is_kept_per_repository_across_a_reopen() {
    let (_root, paths, db) = open();
    let app = db.add_repo(Path::new("/src/app"), at(0)).unwrap();
    let docs = db.add_repo(Path::new("/src/docs"), at(1)).unwrap();
    assert_eq!(db.repository_editor(app).unwrap(), None);

    assert!(db.set_repository_editor(app, Some("helix")).unwrap());
    drop(db);
    let db = DataDb::open(&paths).unwrap();

    assert_eq!(db.repository_editor(app).unwrap().as_deref(), Some("helix"));
    assert_eq!(
        db.repository_editor(docs).unwrap(),
        None,
        "the other repository still follows the app-wide editor"
    );
    let raw = rusqlite::Connection::open(paths.data_db_file()).unwrap();
    let stored: Vec<Option<String>> = raw
        .prepare("SELECT editor FROM repositories ORDER BY id")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(stored, [Some("helix".to_owned()), None]);

    assert!(db.set_repository_editor(app, None).unwrap());
    assert_eq!(db.repository_editor(app).unwrap(), None);
}

/// Blank text clears the override instead of storing an editor named "", and the name is
/// stored without the spaces around it.
#[test]
fn blank_text_clears_the_editor_and_names_are_trimmed() {
    let (_root, paths, db) = open();
    let id = db.add_repo(Path::new("/src/app"), at(0)).unwrap();

    assert!(db.set_repository_editor(id, Some("  vscode ")).unwrap());
    assert_eq!(db.repository_editor(id).unwrap().as_deref(), Some("vscode"));

    assert!(db.set_repository_editor(id, Some("   ")).unwrap());
    assert_eq!(db.repository_editor(id).unwrap(), None);
    let raw = rusqlite::Connection::open(paths.data_db_file()).unwrap();
    let stored: Option<String> = raw
        .query_row("SELECT editor FROM repositories", [], |row| row.get(0))
        .unwrap();
    assert_eq!(stored, None, "NULL, not an empty string");
}

/// A repository that is not listed takes no value and reads as "follow the app".
#[test]
fn a_repository_that_is_not_listed_has_no_editor() {
    let (_root, _paths, db) = open();
    let id = db.add_repo(Path::new("/src/app"), at(0)).unwrap();
    assert!(db.set_repository_editor(id, Some("zed")).unwrap());
    db.remove_repo(id).unwrap();

    assert!(!db.set_repository_editor(id, Some("zed")).unwrap());
    assert_eq!(db.repository_editor(id).unwrap(), None);
}

#[test]
fn new_worktrees_go_beside_the_repository_or_into_the_set_folder() {
    use std::path::{Path, PathBuf};

    use lycoris_store::Settings;

    let home = Path::new("/home/ada");
    let repository = Path::new("/home/ada/src/widgets");
    let mut settings = Settings::default().worktrees;

    assert_eq!(settings.folder, "", "nothing is set by default");
    assert_eq!(
        settings.default_path(repository, "topic", home),
        PathBuf::from("/home/ada/src/widgets-worktrees/topic")
    );
    // A branch name with a slash nests, as git's own layout does.
    assert_eq!(
        settings.default_path(repository, "fix/crash", home),
        PathBuf::from("/home/ada/src/widgets-worktrees/fix/crash")
    );

    settings.folder = "~/trees".to_owned();
    assert_eq!(
        settings.default_path(repository, "topic", home),
        PathBuf::from("/home/ada/trees/widgets/topic")
    );
    settings.folder = "/mnt/fast".to_owned();
    assert_eq!(
        settings.default_path(repository, "topic", home),
        PathBuf::from("/mnt/fast/widgets/topic")
    );

    // The section survives a save and a load with its key.
    let mut whole = Settings::default();
    whole.worktrees.folder = "~/trees".to_owned();
    let text = toml::to_string(&whole).unwrap();
    assert!(text.contains("[worktrees]\nfolder = \"~/trees\""), "{text}");
    let back: Settings = toml::from_str(&text).unwrap();
    assert_eq!(back.worktrees.folder, "~/trees");
}
