//! What both SQLite databases share: opening with the required pragmas, migrations by
//! `PRAGMA user_version`, one writer connection and a small pool of reader connections.

use std::fs::OpenOptions;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, Utc};
use parking_lot::Mutex;
use rusqlite::{Connection, OpenFlags, Transaction, TransactionBehavior};

use crate::StoreError;

/// How long a connection waits for a lock held by another connection before failing.
const BUSY_TIMEOUT: Duration = Duration::from_millis(2000);
/// Idle reader connections kept open; more are opened on demand and closed after use.
const MAX_IDLE_READERS: usize = 4;

/// A database file with one writer and pooled readers.
///
/// WAL mode lets readers run while the writer commits, so reads never wait for writes.
/// The writer mutex serializes writes inside the process; `busy_timeout` covers other
/// processes (a second app instance). Locks are held only for the duration of one closure
/// and never across anything but the SQLite call itself.
#[derive(Debug)]
pub(crate) struct Database {
    path: PathBuf,
    writer: Mutex<Connection>,
    idle_readers: Mutex<Vec<Connection>>,
}

impl Database {
    /// Opens (creating if needed) the file at `path`, applies the pragmas and runs every
    /// migration past the file's `user_version`. Fails with [`StoreError::NewerSchema`],
    /// leaving the file untouched, when it was written by a newer build.
    pub(crate) fn open(path: &Path, migrations: &[&str]) -> Result<Database, StoreError> {
        if let Some(dir) = path.parent() {
            crate::atomic::create_private_dir(dir)
                .map_err(StoreError::io("create directory", dir))?;
        }
        // Created private before SQLite opens it; its `-wal` and `-shm` files take its mode.
        OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(crate::atomic::NEW_FILE_MODE)
            .open(path)
            .map_err(StoreError::io("create", path))?;
        let db_error = |source| StoreError::Database {
            path: path.to_owned(),
            source,
        };

        let mut writer = Connection::open(path).map_err(db_error)?;
        configure(&writer).map_err(db_error)?;
        let journal_mode: String = writer
            .pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get(0))
            .map_err(db_error)?;
        debug_assert_eq!(
            journal_mode.to_ascii_lowercase(),
            "wal",
            "{} is not in WAL mode",
            path.display()
        );
        migrate(&mut writer, path, migrations)?;

        Ok(Database {
            path: path.to_owned(),
            writer: Mutex::new(writer),
            idle_readers: Mutex::new(Vec::new()),
        })
    }

    /// The database file.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Runs `f` inside a write transaction, committing when it returns `Ok`.
    ///
    /// The transaction is `IMMEDIATE`: it takes the write lock up front, waiting up to the busy
    /// timeout for another process to release it. A deferred transaction that reads first
    /// would instead fail at its first write (`SQLITE_BUSY_SNAPSHOT`, which no timeout covers)
    /// whenever another process committed in between.
    pub(crate) fn write<T>(
        &self,
        f: impl FnOnce(&Transaction<'_>) -> rusqlite::Result<T>,
    ) -> Result<T, StoreError> {
        let mut writer = self.writer.lock();
        let result = writer
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .and_then(|tx| {
                let value = f(&tx)?;
                tx.commit()?;
                Ok(value)
            });
        result.map_err(|source| self.error(source))
    }

    /// Rebuilds the file to drop the space freed by deleted rows (`VACUUM`, which cannot run
    /// inside a transaction), then truncates the write-ahead log. Holds the writer meanwhile.
    pub(crate) fn vacuum(&self) -> Result<(), StoreError> {
        let writer = self.writer.lock();
        writer
            .execute_batch("VACUUM; PRAGMA wal_checkpoint(TRUNCATE);")
            .map_err(|source| self.error(source))
    }

    /// Runs `f` on a read-only connection from the pool.
    pub(crate) fn read<T>(
        &self,
        f: impl FnOnce(&Connection) -> rusqlite::Result<T>,
    ) -> Result<T, StoreError> {
        let pooled = self.idle_readers.lock().pop();
        let reader = match pooled {
            Some(reader) => reader,
            None => self.open_reader().map_err(|source| self.error(source))?,
        };
        let result = f(&reader);
        let mut idle = self.idle_readers.lock();
        if idle.len() < MAX_IDLE_READERS {
            idle.push(reader);
        }
        drop(idle);
        result.map_err(|source| self.error(source))
    }

    fn open_reader(&self) -> rusqlite::Result<Connection> {
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_URI;
        let reader = Connection::open_with_flags(&self.path, flags)?;
        configure(&reader)?;
        Ok(reader)
    }

    fn error(&self, source: rusqlite::Error) -> StoreError {
        StoreError::Database {
            path: self.path.clone(),
            source,
        }
    }
}

/// Per-connection settings; `journal_mode` is stored in the file and set once by the writer.
fn configure(connection: &Connection) -> rusqlite::Result<()> {
    connection.busy_timeout(BUSY_TIMEOUT)?;
    connection.pragma_update(None, "synchronous", "NORMAL")?;
    connection.pragma_update(None, "foreign_keys", "ON")
}

/// Applies `migrations[user_version..]` in order, each in its own transaction together with
/// the `user_version` bump, so a crash leaves the file at a consistent version.
pub(crate) fn migrate(
    connection: &mut Connection,
    path: &Path,
    migrations: &[&str],
) -> Result<(), StoreError> {
    let db_error = |source| StoreError::Database {
        path: path.to_owned(),
        source,
    };
    let found: u32 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(db_error)?;
    let supported = u32::try_from(migrations.len()).unwrap_or(u32::MAX);
    if found > supported {
        return Err(StoreError::NewerSchema {
            path: path.to_owned(),
            found,
            supported,
        });
    }
    for (version, sql) in (found + 1..).zip(
        migrations
            .iter()
            .skip(usize::try_from(found).unwrap_or(usize::MAX)),
    ) {
        // Under the write lock, a second instance migrating at the same moment either applied
        // this step already (skip it) or waits for this one.
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_error)?;
        let current: u32 = tx
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .map_err(db_error)?;
        if current >= version {
            continue;
        }
        tx.execute_batch(sql).map_err(db_error)?;
        tx.pragma_update(None, "user_version", version)
            .map_err(db_error)?;
        tx.commit().map_err(db_error)?;
        tracing::debug!(path = %path.display(), version, "migrated database");
    }
    Ok(())
}

/// Timestamps are stored as integer milliseconds since the Unix epoch.
pub(crate) fn to_millis(time: DateTime<Utc>) -> i64 {
    time.timestamp_millis()
}

/// The inverse of [`to_millis`]; out-of-range values (never written by us) read as the epoch.
pub(crate) fn from_millis(millis: i64) -> DateTime<Utc> {
    DateTime::from_timestamp_millis(millis).unwrap_or(DateTime::UNIX_EPOCH)
}

#[cfg(test)]
mod tests {
    use super::*;

    const STEPS: [&str; 3] = [
        "CREATE TABLE a (x INTEGER);",
        "ALTER TABLE a ADD COLUMN y INTEGER;",
        "CREATE TABLE b (z TEXT);",
    ];

    /// A write that reads first still waits for another process's write instead of failing
    /// with `SQLITE_BUSY_SNAPSHOT` once that process commits.
    #[test]
    fn a_read_then_write_waits_for_another_connections_write() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db.sqlite3");
        let db = Database::open(&path, &STEPS).unwrap();
        // Stands in for a second app instance.
        let mut other = Connection::open(&path).unwrap();
        let held = other
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        held.execute("INSERT INTO b (z) VALUES ('other')", [])
            .unwrap();

        std::thread::scope(|scope| {
            let (has_read, read_done) = std::sync::mpsc::channel();
            let db = &db;
            let writer = scope.spawn(move || {
                db.write(|tx| {
                    let rows: i64 = tx.query_row("SELECT count(*) FROM b", [], |row| row.get(0))?;
                    let _ = has_read.send(());
                    tx.execute("INSERT INTO b (z) VALUES (?1)", [rows.to_string()])
                })
            });
            // An immediate transaction waits for the lock before reading, so this times out;
            // a deferred one reads first and then must survive the commit below.
            let _ = read_done.recv_timeout(Duration::from_millis(300));
            held.commit().unwrap();
            assert_eq!(writer.join().unwrap().unwrap(), 1);
        });

        let rows: Vec<String> = db
            .read(|connection| {
                let mut statement = connection.prepare("SELECT z FROM b ORDER BY rowid")?;
                statement.query_map([], |row| row.get(0))?.collect()
            })
            .unwrap();
        assert_eq!(rows, ["other", "1"], "the write saw the other commit");
    }

    /// The per-connection pragmas hold on the writer and on pooled readers alike.
    #[test]
    fn every_connection_gets_the_required_pragmas() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("db.sqlite3"), &STEPS).unwrap();
        let pragmas = |connection: &Connection| -> rusqlite::Result<(String, i64, i64, i64)> {
            Ok((
                connection.pragma_query_value(None, "journal_mode", |row| row.get(0))?,
                connection.pragma_query_value(None, "synchronous", |row| row.get(0))?,
                connection.pragma_query_value(None, "foreign_keys", |row| row.get(0))?,
                connection.pragma_query_value(None, "busy_timeout", |row| row.get(0))?,
            ))
        };
        // synchronous: 1 = NORMAL.
        let expected = ("wal".to_owned(), 1, 1, 2000);

        assert_eq!(db.write(|tx| pragmas(tx)).unwrap(), expected);
        assert_eq!(db.read(pragmas).unwrap(), expected);
        let readonly =
            db.read(|connection| connection.execute("INSERT INTO b (z) VALUES ('x')", []));
        assert!(readonly.is_err(), "readers are read-only");
    }

    fn user_version(connection: &Connection) -> u32 {
        connection
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap()
    }

    /// From every earlier version (including empty) the runner applies exactly the missing
    /// steps: re-running an applied step would fail (duplicate table or column).
    #[test]
    fn migrations_reach_the_latest_version_from_every_earlier_one() {
        for start in 0..=STEPS.len() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("db.sqlite3");
            let mut connection = Connection::open(&path).unwrap();
            migrate(&mut connection, &path, &STEPS[..start]).unwrap();
            assert_eq!(user_version(&connection), u32::try_from(start).unwrap());

            migrate(&mut connection, &path, &STEPS).unwrap();

            assert_eq!(user_version(&connection), 3);
            connection
                .execute("INSERT INTO a (x, y) VALUES (1, 2)", [])
                .unwrap();
            connection
                .execute("INSERT INTO b (z) VALUES ('ok')", [])
                .unwrap();
        }
    }

    #[test]
    fn a_failing_migration_leaves_the_previous_version() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db.sqlite3");
        let mut connection = Connection::open(&path).unwrap();
        let broken = [STEPS[0], "CREATE TABLE b (z TEXT); THIS IS NOT SQL;"];

        assert!(migrate(&mut connection, &path, &broken).is_err());

        assert_eq!(user_version(&connection), 1);
        let has_b: bool = connection
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE name = 'b'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(!has_b, "the failed step's statements were rolled back");
    }

    #[test]
    fn a_newer_file_is_refused_and_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db.sqlite3");
        let mut connection = Connection::open(&path).unwrap();
        migrate(&mut connection, &path, &STEPS).unwrap();

        let error = migrate(&mut connection, &path, &STEPS[..1]).unwrap_err();

        assert!(
            matches!(
                error,
                StoreError::NewerSchema {
                    found: 3,
                    supported: 1,
                    ..
                }
            ),
            "{error:?}"
        );
        assert_eq!(user_version(&connection), 3);
    }
}
