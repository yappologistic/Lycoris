//! Property tests that generalise the store bugs fixed so far:
//! schema migrations, the settings file round trip,
//! drafts written by two instances, and leases.
//!
//! Case counts are small so the suite stays fast; `PROPTEST_CASES=<n>` raises every property
//! here for a long fuzz run. Failures are not persisted to files.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use chrono::{DateTime, Duration, Utc};
use lycoris_store::{
    AccountKey, DataDb, DraftChange, DraftRowKey, ItemDraftKey, Paths, RETIRED_KEYS,
    SettingsWarning, load_settings, save_settings,
};
use proptest::prelude::*;
use proptest::test_runner::Config;
use rusqlite::types::Value;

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

fn at(millis: i64) -> DateTime<Utc> {
    DateTime::UNIX_EPOCH + Duration::milliseconds(1_765_000_000_000 + millis)
}

// ---------------------------------------------------------------------------------------------
// Migrations
// ---------------------------------------------------------------------------------------------

/// The schema steps 1 to 5 exactly as they shipped (append-only from the first release:
/// `data_db.rs` `MIGRATIONS`). A database at version `k` is the first `k` of them.
const SHIPPED_STEPS: [&str; 5] = [
    "CREATE TABLE repositories (
        id             INTEGER PRIMARY KEY AUTOINCREMENT,
        path           BLOB    NOT NULL UNIQUE,
        account_host   TEXT,
        account_login  TEXT,
        pinned         INTEGER NOT NULL DEFAULT 0,
        added_at       INTEGER NOT NULL,
        last_opened_at INTEGER,
        CHECK ((account_host IS NULL) = (account_login IS NULL))
    );
    CREATE TABLE oplog (
        id          INTEGER PRIMARY KEY AUTOINCREMENT,
        repo_id     INTEGER NOT NULL REFERENCES repositories(id) ON DELETE CASCADE,
        kind        TEXT    NOT NULL,
        recorded_at INTEGER NOT NULL,
        record      BLOB    NOT NULL
    );
    CREATE INDEX oplog_by_repo ON oplog (repo_id, id DESC);
    CREATE TABLE pending_writes (
        id            INTEGER PRIMARY KEY AUTOINCREMENT,
        account_host  TEXT    NOT NULL,
        account_login TEXT    NOT NULL,
        repo_id       INTEGER REFERENCES repositories(id) ON DELETE SET NULL,
        kind          TEXT    NOT NULL,
        created_at    INTEGER NOT NULL,
        record        BLOB    NOT NULL
    );",
    "CREATE TABLE saved_notifications (
        account_host  TEXT    NOT NULL,
        account_login TEXT    NOT NULL,
        thread_id     TEXT    NOT NULL,
        saved_at      INTEGER NOT NULL,
        PRIMARY KEY (account_host, account_login, thread_id)
    );
    CREATE TABLE item_views (
        host      TEXT    NOT NULL,
        owner     TEXT    NOT NULL,
        name      TEXT    NOT NULL,
        kind      TEXT    NOT NULL,
        number    INTEGER NOT NULL,
        viewed_at INTEGER NOT NULL,
        PRIMARY KEY (host, owner, name, kind, number)
    );",
    "ALTER TABLE repositories
        ADD COLUMN commit_graph_offer_dismissed INTEGER NOT NULL DEFAULT 0;",
    "ALTER TABLE repositories
        ADD COLUMN graph_remote_only INTEGER;",
    "CREATE TABLE item_drafts (
        account_host  TEXT    NOT NULL,
        account_login TEXT    NOT NULL,
        host          TEXT    NOT NULL,
        owner         TEXT    NOT NULL,
        name          TEXT    NOT NULL,
        item          TEXT    NOT NULL,
        thread        TEXT    NOT NULL,
        record        BLOB    NOT NULL,
        updated_at    INTEGER NOT NULL,
        PRIMARY KEY (account_host, account_login, host, owner, name, item, thread)
    );
    CREATE TABLE commit_drafts (
        repo_id    INTEGER PRIMARY KEY REFERENCES repositories(id) ON DELETE CASCADE,
        record     BLOB    NOT NULL,
        updated_at INTEGER NOT NULL
    );",
];

/// The tables each shipped version has.
fn tables_at(version: usize) -> Vec<&'static str> {
    let mut tables = vec!["repositories", "oplog", "pending_writes"];
    if version >= 2 {
        tables.extend(["saved_notifications", "item_views"]);
    }
    if version >= 5 {
        tables.extend(["item_drafts", "commit_drafts"]);
    }
    tables
}

/// One repository row of an old database: account (as a user number), pinned, added at,
/// opened at, commit-graph offer dismissed, remote-only choice.
type OldRepo = (Option<u8>, bool, i64, Option<i64>, bool, Option<bool>);

/// The rows of an old database, written with plain SQL as an older build would have.
#[derive(Debug, Clone)]
struct OldRows {
    version: usize,
    repos: Vec<OldRepo>,
    oplog: Vec<(usize, u8, i64, Vec<u8>)>,
    writes: Vec<(u8, Option<usize>, i64, Vec<u8>)>,
    saved: Vec<(u8, i64)>,
    views: Vec<(u8, u16, i64)>,
    drafts: Vec<(u8, u8, Vec<u8>, i64)>,
    commit_drafts: Vec<(usize, Vec<u8>, i64)>,
    delete_last_repo: bool,
}

fn old_rows() -> impl Strategy<Value = OldRows> {
    let bytes = || prop::collection::vec(any::<u8>(), 0..8);
    (
        1usize..=5,
        prop::collection::vec(
            (
                prop::option::of(0u8..3),
                any::<bool>(),
                0i64..1_000_000,
                prop::option::of(0i64..1_000_000),
                any::<bool>(),
                prop::option::of(any::<bool>()),
            ),
            1..5,
        ),
        prop::collection::vec((0usize..8, 0u8..4, 0i64..1_000, bytes()), 0..6),
        prop::collection::vec(
            (0u8..3, prop::option::of(0usize..8), 0i64..1_000, bytes()),
            0..4,
        ),
        prop::collection::vec((0u8..6, 0i64..1_000), 0..5),
        prop::collection::vec((0u8..2, 0u16..500, 0i64..1_000), 0..5),
        prop::collection::vec((0u8..3, 0u8..3, bytes(), 0i64..1_000), 0..5),
        (
            prop::collection::vec((0usize..8, bytes(), 0i64..1_000), 0..3),
            any::<bool>(),
        ),
    )
        .prop_map(
            |(
                version,
                repos,
                oplog,
                writes,
                saved,
                views,
                drafts,
                (commit_drafts, delete_last_repo),
            )| OldRows {
                version,
                repos,
                oplog,
                writes,
                saved,
                views,
                drafts,
                commit_drafts,
                delete_last_repo,
            },
        )
}

/// Builds the old database at `paths` and returns the highest repository id ever handed out.
fn write_old_database(paths: &Paths, rows: &OldRows) -> i64 {
    std::fs::create_dir_all(paths.data_db_file().parent().unwrap()).unwrap();
    let raw = rusqlite::Connection::open(paths.data_db_file()).unwrap();
    for step in &SHIPPED_STEPS[..rows.version] {
        raw.execute_batch(step).unwrap();
    }
    let repo_count = rows.repos.len();
    for (index, (account, pinned, added, opened, dismissed, remote_only)) in
        rows.repos.iter().enumerate()
    {
        let (host, login) = match account {
            Some(n) => (Some("github.com".to_owned()), Some(format!("user{n}"))),
            None => (None, None),
        };
        raw.execute(
            "INSERT INTO repositories (path, account_host, account_login, pinned, added_at, last_opened_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            rusqlite::params![format!("/src/r{index}").into_bytes(), host, login, pinned, added, opened],
        )
        .unwrap();
        if rows.version >= 3 {
            raw.execute(
                "UPDATE repositories SET commit_graph_offer_dismissed = ?1 WHERE id = ?2",
                rusqlite::params![dismissed, i64::try_from(index + 1).unwrap()],
            )
            .unwrap();
        }
        if rows.version >= 4 {
            raw.execute(
                "UPDATE repositories SET graph_remote_only = ?1 WHERE id = ?2",
                rusqlite::params![remote_only, i64::try_from(index + 1).unwrap()],
            )
            .unwrap();
        }
    }
    let repo_id = |index: usize| i64::try_from(index % repo_count + 1).unwrap();
    for (repo, kind, recorded, record) in &rows.oplog {
        raw.execute(
            "INSERT INTO oplog (repo_id, kind, recorded_at, record) VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![repo_id(*repo), format!("kind{kind}"), recorded, record],
        )
        .unwrap();
    }
    for (login, repo, created, record) in &rows.writes {
        raw.execute(
            "INSERT INTO pending_writes (account_host, account_login, repo_id, kind, created_at, record)
             VALUES ('github.com', ?1, ?2, 'comment', ?3, ?4)",
            rusqlite::params![format!("user{login}"), repo.map(repo_id), created, record],
        )
        .unwrap();
    }
    if rows.version >= 2 {
        for (thread, saved) in &rows.saved {
            raw.execute(
                "INSERT OR IGNORE INTO saved_notifications VALUES ('github.com', 'user0', ?1, ?2)",
                rusqlite::params![format!("t{thread}"), saved],
            )
            .unwrap();
        }
        for (kind, number, viewed) in &rows.views {
            raw.execute(
                "INSERT OR IGNORE INTO item_views VALUES ('github.com', 'acme', 'widgets', ?1, ?2, ?3)",
                rusqlite::params![if *kind == 0 { "pull" } else { "issue" }, number, viewed],
            )
            .unwrap();
        }
    }
    if rows.version >= 5 {
        for (item, thread, record, updated) in &rows.drafts {
            raw.execute(
                "INSERT OR IGNORE INTO item_drafts
                 VALUES ('github.com', 'user0', 'github.com', 'acme', 'widgets', ?1, ?2, ?3, ?4)",
                rusqlite::params![format!("pull/{item}"), format!("{thread}"), record, updated],
            )
            .unwrap();
        }
        for (repo, record, updated) in &rows.commit_drafts {
            raw.execute(
                "INSERT OR IGNORE INTO commit_drafts VALUES (?1, ?2, ?3)",
                rusqlite::params![repo_id(*repo), record, updated],
            )
            .unwrap();
        }
    }
    let highest = i64::try_from(repo_count).unwrap();
    if rows.delete_last_repo {
        raw.execute("DELETE FROM repositories WHERE id = ?1", [highest])
            .unwrap();
    }
    raw.pragma_update(None, "user_version", i64::try_from(rows.version).unwrap())
        .unwrap();
    highest
}

/// Every row of every table `version` has, in the columns that version has, by rowid.
fn dump(path: &Path, version: usize) -> BTreeMap<&'static str, Vec<Vec<Value>>> {
    let raw = rusqlite::Connection::open(path).unwrap();
    let mut tables = BTreeMap::new();
    let old = rusqlite::Connection::open_in_memory().unwrap();
    for step in &SHIPPED_STEPS[..version] {
        old.execute_batch(step).unwrap();
    }
    for table in tables_at(version) {
        let columns: Vec<String> = old
            .prepare(&format!("SELECT name FROM pragma_table_info('{table}')"))
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let sql = format!("SELECT {} FROM {table} ORDER BY rowid", columns.join(", "));
        let rows: Vec<Vec<Value>> = raw
            .prepare(&sql)
            .unwrap()
            .query_map([], |row| {
                (0..columns.len())
                    .map(|index| row.get::<_, Value>(index))
                    .collect()
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        tables.insert(table, rows);
    }
    tables
}

proptest! {
    #![proptest_config(config(48))]

    /// Any version 1–5 database, with any rows in its tables, upgrades on open without losing
    /// or changing a row in the columns it had, every accessor reads the result, and an id
    /// deleted before the upgrade is never handed out again.
    ///
    /// Covers: a shipped step edited, a step deleting rows, `from_column` of the remote-only
    /// choice, the version 2 and version 4 upgrade examples
    /// in `data_db.rs` and `drafts.rs`, and step 1's `AUTOINCREMENT` rule.
    #[test]
    fn any_old_database_upgrades_without_losing_a_row(rows in old_rows()) {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::under(root.path());
        let highest = write_old_database(&paths, &rows);
        let before = dump(&paths.data_db_file(), rows.version);

        let db = DataDb::open(&paths).unwrap();
        let repos = db.repos().unwrap();
        prop_assert_eq!(repos.len(), before["repositories"].len());
        for repo in &repos {
            db.remote_only_branches(repo.id).unwrap();
            db.commit_graph_offer_dismissed(repo.id).unwrap();
            db.oplog(repo.id, 100).unwrap();
        }
        prop_assert_eq!(db.pending_writes().unwrap().len(), before["pending_writes"].len());
        let drafts = db.drafts().unwrap();
        let old_drafts = before.get("item_drafts").map_or(0, Vec::len) + before.get("commit_drafts").map_or(0, Vec::len);
        prop_assert_eq!(drafts.len(), old_drafts);
        let new_id = db.add_repo(Path::new("/src/new"), at(0)).unwrap();
        prop_assert!(new_id.get() > highest, "id {} handed out again (highest {})", new_id.get(), highest);
        db.remove_repo(new_id).unwrap();
        drop(db);

        let after = dump(&paths.data_db_file(), rows.version);
        prop_assert_eq!(after, before);
    }
}

// ---------------------------------------------------------------------------------------------
// Settings file
// ---------------------------------------------------------------------------------------------

/// The sections that keep keys they do not know (`Settings::unknown_keys`).
const SECTIONS: [&str; 8] = [
    "appearance",
    "git",
    "behaviour",
    "diff",
    "integrations",
    "github",
    "notifications",
    "merge",
];

/// A key this version does not know: where it goes (`None` top level, `Some(n < 8)` in a
/// known section, `Some(8)` in a section of its own), its name and its value as TOML.
#[derive(Debug, Clone)]
struct Unknown {
    section: Option<usize>,
    key: String,
    value: String,
}

fn unknown() -> impl Strategy<Value = Unknown> {
    let value = prop_oneof![
        (0i64..1000).prop_map(|n| n.to_string()),
        "[a-z ]{0,6}".prop_map(|text| format!("\"{text}\"")),
        any::<bool>().prop_map(|flag| flag.to_string()),
        prop::collection::vec(0u8..9, 0..3).prop_map(|items| format!(
            "[{}]",
            items
                .iter()
                .map(u8::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        )),
        (0u8..9).prop_map(|n| format!("{{ inner = {n} }}")),
    ];
    (
        prop::option::of(0usize..=SECTIONS.len()),
        "zz_[a-z]{1,5}",
        value,
    )
        .prop_map(|(section, key, value)| Unknown {
            section,
            key,
            value,
        })
}

/// The full default file with `unknowns`, the retired keys and comments added.
fn hand_edited(full: &str, unknowns: &[Unknown], retired: bool, comments: &[usize]) -> String {
    let mut top = String::new();
    let mut per_section: BTreeMap<&str, String> = BTreeMap::new();
    let mut own = String::new();
    for unknown in unknowns {
        let line = format!("{} = {}\n", unknown.key, unknown.value);
        match unknown.section {
            None => top.push_str(&line),
            Some(index) if index < SECTIONS.len() => {
                per_section
                    .entry(SECTIONS[index])
                    .or_default()
                    .push_str(&line);
            }
            Some(_) => own.push_str(&line),
        }
    }
    if retired {
        for key in RETIRED_KEYS {
            let (section, key) = key.split_once('.').unwrap();
            let extra = per_section
                .entry(SECTIONS.iter().find(|name| **name == section).unwrap())
                .or_default();
            writeln!(extra, "{key} = \"default\"").unwrap();
        }
    }
    let mut out = top;
    for (number, line) in full.lines().enumerate() {
        if comments.contains(&number) {
            writeln!(out, "# note {number}").unwrap();
        }
        out.push_str(line);
        out.push('\n');
        if let Some(name) = line
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
            && let Some(extra) = per_section.remove(name)
        {
            out.push_str(&extra);
        }
    }
    for (name, extra) in per_section {
        write!(out, "\n[{name}]\n{extra}").unwrap();
    }
    if !own.is_empty() {
        write!(out, "\n[zz_future]\n{own}").unwrap();
    }
    out
}

fn unknown_warnings(warnings: &[SettingsWarning]) -> Vec<String> {
    let mut keys: Vec<String> = warnings
        .iter()
        .filter_map(|warning| match warning {
            SettingsWarning::UnknownKey { key } => Some(key.clone()),
            _ => None,
        })
        .collect();
    keys.sort();
    keys
}

/// The value at a dotted path of a TOML document, if any.
fn lookup<'a>(table: &'a toml::Table, path: &[&str]) -> Option<&'a toml::Value> {
    let (first, rest) = path.split_first()?;
    let value = table.get(*first)?;
    if rest.is_empty() {
        Some(value)
    } else {
        lookup(value.as_table()?, rest)
    }
}

proptest! {
    #![proptest_config(config(64))]

    /// A settings file with any unknown keys (top level, in a known section, in a section of
    /// their own), the retired keys and comments loads with one warning per unknown key and
    /// none for a retired one; saving it keeps every unknown key with its value and every
    /// comment, drops the retired keys, loads back to the same settings, and a second save
    /// changes nothing.
    ///
    /// Covers: the 0.2.0 retirement of `appearance.density` (every 0.1.0 file warned),
    /// "settings reloads cannot undo a concurrent change" (a save must give back what loads),
    /// and the comment-preserving save.
    #[test]
    fn unknown_and_retired_keys_survive_a_save_as_documented(
        unknowns in prop::collection::vec(unknown(), 0..6),
        retired in any::<bool>(),
        comments in prop::collection::vec(0usize..60, 0..4),
    ) {
        // Later duplicates of a key in the same place would make the file invalid TOML.
        let mut seen = std::collections::BTreeSet::new();
        let unknowns: Vec<Unknown> = unknowns
            .into_iter()
            .filter(|unknown| seen.insert((unknown.section.map(|n| n.min(SECTIONS.len())), unknown.key.clone())))
            .collect();
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::under(root.path());
        save_settings(&paths, &lycoris_store::Settings::default()).unwrap();
        let full = std::fs::read_to_string(paths.settings_file()).unwrap();
        let text = hand_edited(&full, &unknowns, retired, &comments);
        std::fs::write(paths.settings_file(), &text).unwrap();

        let (settings, warnings) = load_settings(&paths);
        let mut expected: Vec<String> = unknowns
            .iter()
            .map(|unknown| match unknown.section {
                None => unknown.key.clone(),
                Some(index) if index < SECTIONS.len() => format!("{}.{}", SECTIONS[index], unknown.key),
                Some(_) => "zz_future".to_owned(),
            })
            .collect();
        expected.sort();
        expected.dedup();
        prop_assert_eq!(unknown_warnings(&warnings), expected.clone(), "file:\n{}", text);
        let invalid = warnings.iter().any(|warning| matches!(warning, SettingsWarning::InvalidFile { .. }));
        prop_assert!(!invalid, "the file stays valid TOML:\n{}", text);

        save_settings(&paths, &settings).unwrap();
        let saved = std::fs::read_to_string(paths.settings_file()).unwrap();
        let parsed: toml::Table = saved.parse().unwrap();
        for unknown in &unknowns {
            let path: Vec<&str> = match unknown.section {
                None => vec![unknown.key.as_str()],
                Some(index) if index < SECTIONS.len() => vec![SECTIONS[index], unknown.key.as_str()],
                Some(_) => vec!["zz_future", unknown.key.as_str()],
            };
            let wanted: toml::Table = format!("v = {}", unknown.value).parse().unwrap();
            let kept = lookup(&parsed, &path);
            prop_assert_eq!(kept, wanted.get("v"), "{:?} kept:\n{}", path, saved);
        }
        for key in RETIRED_KEYS {
            let path: Vec<&str> = key.split('.').collect();
            prop_assert_eq!(lookup(&parsed, &path), None, "{} removed:\n{}", key, saved);
        }
        for number in &comments {
            let comment = format!("# note {number}");
            if text.contains(&comment) {
                prop_assert!(saved.contains(&comment), "{} kept:\n{}", comment, saved);
            }
        }

        let (again, warnings) = load_settings(&paths);
        prop_assert_eq!(&again, &settings, "loads back the same settings");
        prop_assert_eq!(unknown_warnings(&warnings), expected);
        save_settings(&paths, &again).unwrap();
        prop_assert_eq!(std::fs::read_to_string(paths.settings_file()).unwrap(), saved, "a second save changes nothing");
    }
}

// ---------------------------------------------------------------------------------------------
// Drafts from two instances
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum DraftOp {
    Save {
        instance: bool,
        key: usize,
        record: u8,
        at: i64,
    },
    Delete {
        instance: bool,
        key: usize,
        up_to: i64,
    },
}

fn draft_op() -> impl Strategy<Value = DraftOp> {
    prop_oneof![
        (any::<bool>(), 0usize..3, any::<u8>(), 0i64..20).prop_map(
            |(instance, key, record, at)| DraftOp::Save {
                instance,
                key,
                record,
                at
            }
        ),
        (any::<bool>(), 0usize..3, 0i64..20).prop_map(|(instance, key, up_to)| DraftOp::Delete {
            instance,
            key,
            up_to
        }),
    ]
}

proptest! {
    #![proptest_config(config(128))]

    /// Two instances writing drafts to one database in any order end with what the rule says:
    /// a save wins unless the stored row is newer, a delete removes a row only when it is not
    /// newer than the moment the user sent or discarded it. Equal times: the save wins, and so
    /// does the delete.
    ///
    /// Covers: drafts (newer wins per key, a draft another instance edited after a send
    /// stays), two instances racing over shared rows, and durability (a write that is
    /// repeated lands once).
    #[test]
    fn drafts_from_two_instances_follow_newer_wins(ops in prop::collection::vec(draft_op(), 0..24)) {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::under(root.path());
        let first = DataDb::open(&paths).unwrap();
        let second = DataDb::open(&paths).unwrap();
        let repo = first.add_repo(Path::new("/src/a"), at(0)).unwrap();
        let account = AccountKey::new("github.com", "ann");
        let keys = [
            DraftRowKey::Item(ItemDraftKey {
                account: account.clone(),
                host: "github.com".into(),
                owner: "acme".into(),
                name: "widgets".into(),
                item: "pull/1".into(),
                thread: String::new(),
            }),
            DraftRowKey::Item(ItemDraftKey {
                account,
                host: "github.com".into(),
                owner: "acme".into(),
                name: "widgets".into(),
                item: "pull/1".into(),
                thread: "r42".into(),
            }),
            DraftRowKey::Commit(repo),
        ];
        let mut model: BTreeMap<usize, (Vec<u8>, i64)> = BTreeMap::new();
        for op in &ops {
            match op {
                DraftOp::Save { instance, key, record, at: when } => {
                    let db = if *instance { &first } else { &second };
                    db.write_drafts(&[DraftChange::Save { key: &keys[*key], record: &[*record], updated_at: at(*when) }]).unwrap();
                    if model.get(key).is_none_or(|(_, stored)| *stored <= *when) {
                        model.insert(*key, (vec![*record], *when));
                    }
                }
                DraftOp::Delete { instance, key, up_to } => {
                    let db = if *instance { &first } else { &second };
                    db.write_drafts(&[DraftChange::Delete { key: &keys[*key], up_to: at(*up_to) }]).unwrap();
                    if model.get(key).is_some_and(|(_, stored)| *stored <= *up_to) {
                        model.remove(key);
                    }
                }
            }
        }
        let mut stored: Vec<(DraftRowKey, Vec<u8>, DateTime<Utc>)> = second
            .drafts()
            .unwrap()
            .into_iter()
            .map(|row| (row.key, row.record, row.updated_at))
            .collect();
        stored.sort_by(|a, b| a.0.cmp(&b.0));
        let mut expected: Vec<(DraftRowKey, Vec<u8>, DateTime<Utc>)> = model
            .into_iter()
            .map(|(key, (record, when))| (keys[key].clone(), record, at(when)))
            .collect();
        expected.sort_by(|a, b| a.0.cmp(&b.0));
        prop_assert_eq!(stored, expected);
    }
}

// ---------------------------------------------------------------------------------------------
// Leases
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum LeaseOp {
    Take(bool),
    Drop(prop::sample::Index),
    Check(prop::sample::Index),
    CheckName(&'static str),
}

fn lease_op() -> impl Strategy<Value = LeaseOp> {
    prop_oneof![
        any::<bool>().prop_map(LeaseOp::Take),
        any::<prop::sample::Index>().prop_map(LeaseOp::Drop),
        any::<prop::sample::Index>().prop_map(LeaseOp::Check),
        prop_oneof![
            Just("lease-.lock"),
            Just("primary.lock"),
            Just("lease-../victim.lock"),
            Just("../victim"),
            Just("lease-\0.lock"),
            Just(".."),
            Just(""),
        ]
        .prop_map(LeaseOp::CheckName),
    ]
}

proptest! {
    #![proptest_config(config(64))]

    /// Over any sequence of instances taking and dropping leases and checking ids, a lease is
    /// held exactly while its holder keeps it, a dropped lease is never held again, a name that
    /// is not a lease is never held, and checking never deletes anything outside `leases/`.
    ///
    /// Covers: a second instance that sent a Done the first held (the fix added leases), and
    /// held records (an instance's own held record must read as held by it
    /// while it lives, and as free once dropped).
    #[test]
    fn a_lease_is_held_exactly_while_its_holder_keeps_it(ops in prop::collection::vec(lease_op(), 0..20)) {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::under(root.path());
        let first = DataDb::open(&paths).unwrap();
        let second = DataDb::open(&paths).unwrap();
        let victim = paths.data_db_file().parent().unwrap().join("victim");
        std::fs::write(&victim, "keep").unwrap();
        let mut alive: Vec<lycoris_store::Lease> = Vec::new();
        let mut dropped: Vec<String> = Vec::new();
        for op in ops {
            match op {
                LeaseOp::Take(instance) => {
                    let db = if instance { &first } else { &second };
                    alive.push(db.take_lease().unwrap());
                }
                LeaseOp::Drop(index) if !alive.is_empty() => {
                    let lease = alive.remove(index.index(alive.len()));
                    dropped.push(lease.id().to_owned());
                }
                LeaseOp::Check(index) if !alive.is_empty() => {
                    let lease = &alive[index.index(alive.len())];
                    prop_assert!(first.lease_held(lease.id()) && second.lease_held(lease.id()));
                }
                LeaseOp::CheckName(name) => {
                    prop_assert!(!first.lease_held(name), "{:?} is not a lease", name);
                }
                LeaseOp::Drop(_) | LeaseOp::Check(_) => {}
            }
            for id in &dropped {
                prop_assert!(!second.lease_held(id), "dropped lease {} still held", id);
            }
        }
        prop_assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep");
    }
}
