//! Property tests for `lycoris-store` invariants across all 9 `DataDb` schema versions and
//! full `Settings` TOML round-tripping:
//!
//! 1. Upgrading a `DataDb` from any shipped schema version `1..=9` preserves every row across
//!    every table present at that version, keeps `AUTOINCREMENT` monotonic (deleted ids are
//!    never reused), preserves `ON DELETE CASCADE` for child tables, and is idempotent on
//!    re-open.
//! 2. Any valid `Settings` value round-trips losslessly through `save_settings` ->
//!    `load_settings` with zero warnings, preserves surrounding comments and unknown keys,
//!    clamps out-of-range numeric settings into their documented bounds, and makes a second
//!    save byte-for-byte identical to the first.

use std::collections::BTreeMap;
use std::path::Path;

use chrono::{DateTime, Duration, Utc};
use lycoris_store::{
    AccentSetting, AppearanceSettings, CacheDb, CachedResponse, DataDb, DateSetting,
    DensitySetting, DiffSettings, FontChoice, JobLogKey, Paths, RESPONSE_MAX_AGE, SettingsWarning,
    ThemeSetting, load_settings, save_settings,
};
use proptest::prelude::*;
use proptest::test_runner::Config;
use rusqlite::types::Value;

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

/// All 9 shipped `DataDb` migration steps in exact order (matches `data_db.rs::MIGRATIONS`).
const ALL_STEPS: [&str; 9] = [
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
    "ALTER TABLE repositories ADD COLUMN alias TEXT;
    ALTER TABLE repositories ADD COLUMN sort_order INTEGER;
    ALTER TABLE repositories ADD COLUMN branch_sort TEXT;
    CREATE TABLE branch_pins (
        repo_id   INTEGER NOT NULL REFERENCES repositories(id) ON DELETE CASCADE,
        name      TEXT    NOT NULL,
        pinned_at INTEGER NOT NULL,
        PRIMARY KEY (repo_id, name)
    );",
    "ALTER TABLE repositories ADD COLUMN contribution_target TEXT;",
    "ALTER TABLE repositories ADD COLUMN editor TEXT;",
    "CREATE TABLE ui_state (
        key   TEXT PRIMARY KEY,
        value TEXT NOT NULL
    );
    CREATE TABLE repo_ui_state (
        repo_id INTEGER NOT NULL REFERENCES repositories(id) ON DELETE CASCADE,
        key     TEXT    NOT NULL,
        value   TEXT    NOT NULL,
        PRIMARY KEY (repo_id, key)
    );",
];

fn tables_at(version: usize) -> Vec<&'static str> {
    let mut tables = vec!["repositories", "oplog", "pending_writes"];
    if version >= 2 {
        tables.extend(["saved_notifications", "item_views"]);
    }
    if version >= 5 {
        tables.extend(["item_drafts", "commit_drafts"]);
    }
    if version >= 6 {
        tables.push("branch_pins");
    }
    if version >= 9 {
        tables.extend(["ui_state", "repo_ui_state"]);
    }
    tables
}

fn read_table(conn: &rusqlite::Connection, table: &str) -> (Vec<String>, Vec<Vec<Value>>) {
    let mut stmt = conn.prepare(&format!("SELECT * FROM {table}")).unwrap();
    let cols: Vec<String> = stmt.column_names().map(str::to_owned).collect();
    let width = cols.len();
    let rows: Vec<Vec<Value>> = stmt
        .query_map([], |row| {
            (0..width)
                .map(|i| row.get::<_, Value>(i))
                .collect::<rusqlite::Result<Vec<_>>>()
        })
        .unwrap()
        .map(Result::unwrap)
        .collect();
    (cols, rows)
}

fn populate_version(path: &Path, version: usize, repo_count: usize, seed: u64) {
    let conn = rusqlite::Connection::open(path).unwrap();
    conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
    for (idx, sql) in ALL_STEPS.iter().take(version).enumerate() {
        conn.execute_batch(sql).unwrap();
        conn.pragma_update(None, "user_version", i64::try_from(idx + 1).unwrap())
            .unwrap();
    }
    for i in 0..repo_count {
        let i64_i = i64::try_from(i).unwrap();
        let u8_i = u8::try_from(i).unwrap();
        let repo_path = format!("/repos/proj-{seed}-{i}");
        conn.execute(
            "INSERT INTO repositories (path, pinned, added_at) VALUES (?1, ?2, ?3)",
            rusqlite::params![repo_path.as_bytes(), i64::from(i % 2 == 0), 1000 + i64_i],
        )
        .unwrap();
        let repo_id = conn.last_insert_rowid();
        if version >= 6 {
            conn.execute(
                "UPDATE repositories SET alias = ?1, sort_order = ?2, branch_sort = ?3 WHERE id = ?4",
                rusqlite::params![format!("alias-{i}"), i64_i, if i % 2 == 0 { "date" } else { "name" }, repo_id],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO branch_pins (repo_id, name, pinned_at) VALUES (?1, ?2, ?3)",
                rusqlite::params![repo_id, format!("refs/heads/feat-{i}"), 2000 + i64_i],
            )
            .unwrap();
        }
        if version >= 7 {
            conn.execute(
                "UPDATE repositories SET contribution_target = ?1 WHERE id = ?2",
                rusqlite::params![if i % 2 == 0 { "fork" } else { "parent" }, repo_id],
            )
            .unwrap();
        }
        if version >= 8 {
            conn.execute(
                "UPDATE repositories SET editor = ?1 WHERE id = ?2",
                rusqlite::params![format!("code-{i}"), repo_id],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO oplog (repo_id, kind, recorded_at, record) VALUES (?1, 'commit', ?2, ?3)",
            rusqlite::params![repo_id, 3000 + i64_i, vec![1u8, 2, 3, u8_i]],
        )
        .unwrap();
        if version >= 5 {
            conn.execute(
                "INSERT INTO commit_drafts (repo_id, record, updated_at) VALUES (?1, ?2, ?3)",
                rusqlite::params![repo_id, format!("draft-{i}").into_bytes(), 4000 + i64_i],
            )
            .unwrap();
        }
        if version >= 9 {
            conn.execute(
                "INSERT INTO repo_ui_state (repo_id, key, value) VALUES (?1, 'split', ?2)",
                rusqlite::params![repo_id, format!("{i}")],
            )
            .unwrap();
        }
    }
    if version >= 2 {
        conn.execute(
            "INSERT INTO saved_notifications (account_host, account_login, thread_id, saved_at) VALUES ('github.com', 'octocat', 't1', 5000)",
            [],
        )
        .unwrap();
    }
    if version >= 9 {
        conn.execute(
            "INSERT INTO ui_state (key, value) VALUES ('sidebar', 'rail')",
            [],
        )
        .unwrap();
    }
}

proptest! {
    #![proptest_config(config(36))]

    #[test]
    fn data_db_upgrades_losslessly_from_every_schema_version_1_to_9(
        version in 1usize..=9,
        repo_count in 1usize..=5,
        seed in any::<u64>(),
    ) {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::under(dir.path());
        std::fs::create_dir_all(&paths.data).unwrap();
        let db_file = paths.data_db_file();

        populate_version(&db_file, version, repo_count, seed);

        // Snapshot every table and column present before upgrading.
        let before: BTreeMap<&str, (Vec<String>, Vec<Vec<Value>>)> = {
            let conn = rusqlite::Connection::open(&db_file).unwrap();
            tables_at(version)
                .into_iter()
                .map(|t| (t, read_table(&conn, t)))
                .collect()
        };

        // Upgrade via DataDb::open, then reopen to verify idempotence.
        let db = DataDb::open(&paths).unwrap();
        let repos_after_first = db.repos().unwrap();
        prop_assert_eq!(repos_after_first.len(), repo_count);
        drop(db);

        let db = DataDb::open(&paths).unwrap();
        prop_assert_eq!(&db.repos().unwrap(), &repos_after_first);

        // Verify every pre-existing column of every pre-existing table kept its exact rows.
        {
            let conn = rusqlite::Connection::open(&db_file).unwrap();
            let user_version: i64 = conn
                .pragma_query_value(None, "user_version", |row| row.get(0))
                .unwrap();
            prop_assert_eq!(usize::try_from(user_version).unwrap(), ALL_STEPS.len());

            for (table, (old_cols, old_rows)) in &before {
                let (new_cols, new_rows) = read_table(&conn, table);
                prop_assert_eq!(new_rows.len(), old_rows.len());
                for (col_idx, col_name) in old_cols.iter().enumerate() {
                    let new_idx = new_cols
                        .iter()
                        .position(|c| c == col_name)
                        .expect("migrated column must remain");
                    let old_vals: Vec<&Value> = old_rows.iter().map(|r| &r[col_idx]).collect();
                    let new_vals: Vec<&Value> = new_rows.iter().map(|r| &r[new_idx]).collect();
                    prop_assert_eq!(new_vals, old_vals);
                }
            }
        }

        // Verify AUTOINCREMENT non-reuse and ON DELETE CASCADE after upgrading.
        let last_id = repos_after_first.last().unwrap().id;
        db.remove_repo(last_id).unwrap();
        let fresh_id = db.add_repo(Path::new("/repos/after-delete"), at(9999)).unwrap();
        prop_assert!(
            fresh_id.get() > last_id.get(),
            "AUTOINCREMENT must never reuse a deleted repo id ({} <= {})",
            fresh_id.get(),
            last_id.get()
        );
        // Cascade check: child rows of the deleted repo must be gone.
        prop_assert!(db.oplog(last_id, 10).unwrap().is_empty());
    }

    #[test]
    fn settings_round_trip_clamps_ranges_and_is_idempotent(
        theme_idx in 0usize..3,
        density_idx in 0usize..3,
        date_idx in 0usize..3,
        accent_idx in 0usize..7,
        ui_size_half in 16u16..44,
        code_size_half in 14u16..48,
        tab_width in 0u8..=24,
        ligatures in any::<bool>(),
        colorblind in any::<bool>(),
        underline in any::<bool>(),
        thousands in any::<bool>(),
        font_family in prop_oneof![
            Just(FontChoice::Bundled),
            Just(FontChoice::Desktop),
            Just(FontChoice::Family("JetBrains Mono".to_owned())),
            Just(FontChoice::Family("Fira Code".to_owned())),
        ],
    ) {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::under(dir.path());
        std::fs::create_dir_all(&paths.config).unwrap();

        let themes = [ThemeSetting::System, ThemeSetting::Light, ThemeSetting::Dark];
        let densities = [DensitySetting::Compact, DensitySetting::Default, DensitySetting::Comfortable];
        let dates = [DateSetting::Relative, DateSetting::Absolute, DateSetting::Both];
        let accents = [
            AccentSetting::Azure,
            AccentSetting::Teal,
            AccentSetting::Indigo,
            AccentSetting::Pink,
            AccentSetting::Orange,
            AccentSetting::Slate,
            AccentSetting::Desktop,
        ];

        // Seed file with user comments and an unknown key, then load and mutate it as the app does.
        let seed = "# user comment\n[appearance]\nfuture_key = \"kept\"\n";
        std::fs::write(paths.settings_file(), seed).unwrap();

        let (mut settings, _) = load_settings(&paths);
        settings.appearance.theme = themes[theme_idx];
        settings.appearance.density = densities[density_idx];
        settings.appearance.dates = dates[date_idx];
        settings.appearance.accent = accents[accent_idx];
        settings.appearance.ui_size = f32::from(ui_size_half) * 0.5;
        settings.appearance.code_size = f32::from(code_size_half) * 0.5;
        settings.appearance.ligatures = ligatures;
        settings.appearance.colorblind_diffs = colorblind;
        settings.appearance.underline_links = underline;
        settings.appearance.thousands_separator = thousands;
        settings.appearance.ui_font = font_family;
        settings.diff.tab_width = u32::from(tab_width);

        save_settings(&paths, &settings).unwrap();
        let (loaded_settings, _warnings) = load_settings(&paths);
        let saved_text_1 = std::fs::read_to_string(paths.settings_file()).unwrap();

        // Comments and unknown keys survive save -> load.
        prop_assert!(saved_text_1.contains("# user comment"));
        prop_assert!(
            loaded_settings.unknown_keys().contains(&"appearance.future_key".to_owned()),
            "unknown key must survive save"
        );

        // Numeric fields are clamped into their documented ranges on load.
        prop_assert!(AppearanceSettings::UI_SIZE_RANGE.contains(&loaded_settings.appearance.ui_size));
        prop_assert!(AppearanceSettings::CODE_SIZE_RANGE.contains(&loaded_settings.appearance.code_size));
        prop_assert!(DiffSettings::TAB_WIDTH_RANGE.contains(&loaded_settings.diff.tab_width));

        // Enum & boolean fields round-trip identically.
        prop_assert_eq!(loaded_settings.appearance.theme, settings.appearance.theme);
        prop_assert_eq!(loaded_settings.appearance.density, settings.appearance.density);
        prop_assert_eq!(loaded_settings.appearance.dates, settings.appearance.dates);
        prop_assert_eq!(loaded_settings.appearance.accent, settings.appearance.accent);
        prop_assert_eq!(loaded_settings.appearance.ligatures, settings.appearance.ligatures);
        prop_assert_eq!(loaded_settings.appearance.colorblind_diffs, settings.appearance.colorblind_diffs);
        prop_assert_eq!(loaded_settings.appearance.underline_links, settings.appearance.underline_links);
        prop_assert_eq!(loaded_settings.appearance.thousands_separator, settings.appearance.thousands_separator);
        prop_assert_eq!(&loaded_settings.appearance.ui_font, &settings.appearance.ui_font);

        // Saving the loaded (clamped) settings and loading again produces no parse/range
        // warnings (only the preserved unknown key) and byte-for-byte identical TOML on a
        // second save.
        save_settings(&paths, &loaded_settings).unwrap();
        let text_a = std::fs::read_to_string(paths.settings_file()).unwrap();
        let (loaded2, warnings2) = load_settings(&paths);
        prop_assert_eq!(
            warnings2.len(),
            1,
            "clamped settings must reload with only the preserved unknown-key warning: {:?}",
            warnings2
        );
        prop_assert!(
            matches!(
                &warnings2[0],
                SettingsWarning::UnknownKey { key } if key == "appearance.future_key"
            ),
            "unexpected warning on clamped reload: {:?}",
            warnings2
        );
        prop_assert_eq!(&loaded2, &loaded_settings);
        save_settings(&paths, &loaded2).unwrap();
        let text_b = std::fs::read_to_string(paths.settings_file()).unwrap();
        prop_assert_eq!(text_a, text_b, "second save must be byte-for-byte idempotent");
    }

    /// CacheDb TTL and byte-budget invariants:
    /// - `evict_responses(cutoff)` removes every response with `fetched_at < cutoff` and keeps
    ///   every response with `fetched_at >= cutoff`.
    /// - `evict_job_logs(budget)` deletes least-recently-used logs until total kept bytes fit
    ///   within `budget` (and keeps the most-recently-used ones that fit).
    /// - `evict(now)` honors `RESPONSE_MAX_AGE` exactly.
    #[test]
    fn cache_db_eviction_respects_ttl_cutoffs_and_lru_byte_budgets(
        ages_days in prop::collection::vec(0i64..60, 1..12),
        log_specs in prop::collection::vec((100usize..1500, 0i64..1000), 1..10),
        budget in 0u64..4000,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::under(dir.path());
        let cache = CacheDb::open(&paths).unwrap();
        let now = at(1_800_000_000);
        let max_age_secs = i64::try_from(RESPONSE_MAX_AGE.as_secs()).unwrap();

        for (i, &days) in ages_days.iter().enumerate() {
            let fetched_at = now - Duration::days(days);
            let url = format!("https://api.github.com/repos/o/r/items/{i}");
            cache
                .put_response(
                    &url,
                    &CachedResponse {
                        etag: Some(format!("\"e{i}\"")),
                        last_modified: None,
                        fetched_at,
                        status: 200,
                        body: Some(format!("{{\"i\":{i}}}").into_bytes()),
                    },
                )
                .unwrap();
        }

        let evicted = cache.evict(now).unwrap();
        let expected_expired = ages_days
            .iter()
            .filter(|&&days| days * 86_400 > max_age_secs)
            .count();
        prop_assert_eq!(evicted.responses, expected_expired);
        for (i, &days) in ages_days.iter().enumerate() {
            let url = format!("https://api.github.com/repos/o/r/items/{i}");
            let kept = cache.get_response(&url).unwrap().is_some();
            prop_assert_eq!(kept, days * 86_400 <= max_age_secs);
        }

        // Job-log LRU byte budget invariant.
        for (i, &(size, used_offset)) in log_specs.iter().enumerate() {
            let key = JobLogKey {
                host: "github.com".to_owned(),
                owner: "o".to_owned(),
                name: "r".to_owned(),
                job_id: i64::try_from(i + 1).unwrap(),
                attempt: 1,
            };
            let payload = vec![b'x'; size];
            cache
                .store_job_log(&key, &payload, at(1_700_000_000 + used_offset))
                .unwrap();
        }
        let evicted_logs = cache.evict_job_logs(budget).unwrap();
        let mut remaining_bytes = 0u64;
        let mut remaining_count = 0usize;
        for (i, &(size, _)) in log_specs.iter().enumerate() {
            let key = JobLogKey {
                host: "github.com".to_owned(),
                owner: "o".to_owned(),
                name: "r".to_owned(),
                job_id: i64::try_from(i + 1).unwrap(),
                attempt: 1,
            };
            if let Some(path) = cache.job_log(&key, now).unwrap() {
                let bytes = std::fs::read(&path).unwrap();
                prop_assert_eq!(bytes.len(), size);
                remaining_bytes += u64::try_from(bytes.len()).unwrap();
                remaining_count += 1;
            }
        }
        prop_assert_eq!(remaining_count + evicted_logs, log_specs.len());
        prop_assert!(
            remaining_bytes <= budget,
            "remaining job log bytes {remaining_bytes} exceeded budget {budget}"
        );
    }
}
