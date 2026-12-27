//! `data/lycoris.sqlite3`: state that must survive restarts and "Clear cache".
//!
//! Schema version 2 adds the user's own GitHub bookkeeping: notifications saved for
//! later (`saved_notifications`) and when each pull request or issue was last opened in the app
//! (`item_views`, for unread dots). Version 3 remembers per repository that the user declined
//! History's offer to write a commit-graph (`repositories.commit_graph_offer_dismissed`).
//! Version 4 remembers per repository whether the history graph's "All branches" shows the
//! remote-only branches (`repositories.graph_remote_only`, [`RemoteOnlyBranches`]).
//! Version 5 keeps unsent composer text: `item_drafts` per GitHub item and thread,
//! `commit_drafts` per repository (accessors in `drafts.rs`).
//! Version 6 keeps how the user arranges repositories and branches: a display alias
//! and a manual position per repository (`repositories.alias`, `repositories.sort_order`), each
//! repository's branch order (`repositories.branch_sort`, [`BranchSort`]) and its pinned
//! branches (`branch_pins`); accessors in `pins.rs`.
//! Version 7 remembers per repository whether a fork's pull requests and issues
//! target its parent or the fork (`repositories.contribution_target`); accessors in
//! `contribution.rs`.
//! Version 8 keeps the settings that belong to one repository: the editor it opens
//! files in (`repositories.editor`); accessors in `repo_settings.rs`.
//! Version 9 remembers interface state that is not a setting (the window's place, the
//! sidebar, each repository's last screen): `ui_state` for the app and `repo_ui_state` per
//! repository, read once when the file is opened; accessors in `ui_state.rs`.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use rusqlite::{OptionalExtension as _, Row, ToSql, params};

use crate::pins::BranchSort;
use crate::secrets::AccountKey;
use crate::sqlite::{Database, from_millis, to_millis};
use crate::ui_state::UiStateEntry;
use crate::{Paths, StoreError};

/// Schema steps; `PRAGMA user_version` counts how many have run.
///
/// Append only from the first release on: a step that has shipped is never edited, every change
/// is a new step. Before the first release step 1 was edited in place (the `AUTOINCREMENT` ids
/// below), which was accepted because no database outside development existed yet.
///
/// Every id column is `AUTOINCREMENT`: other state refers to rows by id (oplog refs under
/// `refs/lycoris/oplog/<id>`, notices and undo toasts, repository models), so a deleted id
/// must never be handed out again. A plain `INTEGER PRIMARY KEY` reuses the highest id
/// after its row is deleted.
const MIGRATIONS: &[&str] = &[
    r"
    CREATE TABLE repositories (
        id             INTEGER PRIMARY KEY AUTOINCREMENT,
        path           BLOB    NOT NULL UNIQUE,  -- OS bytes: paths need not be UTF-8
        account_host   TEXT,
        account_login  TEXT,
        pinned         INTEGER NOT NULL DEFAULT 0,
        added_at       INTEGER NOT NULL,         -- ms since the Unix epoch, like every time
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
    );
",
    r"
    CREATE TABLE saved_notifications (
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
        kind      TEXT    NOT NULL,     -- 'pull' or 'issue'
        number    INTEGER NOT NULL,
        viewed_at INTEGER NOT NULL,
        PRIMARY KEY (host, owner, name, kind, number)
    );
",
    r"
    ALTER TABLE repositories
        ADD COLUMN commit_graph_offer_dismissed INTEGER NOT NULL DEFAULT 0;
",
    r"
    ALTER TABLE repositories
        ADD COLUMN graph_remote_only INTEGER;  -- NULL automatic, 1 shown, 0 hidden
",
    r"
    CREATE TABLE item_drafts (
        account_host  TEXT    NOT NULL,
        account_login TEXT    NOT NULL,
        host          TEXT    NOT NULL,
        owner         TEXT    NOT NULL,
        name          TEXT    NOT NULL,
        item          TEXT    NOT NULL,  -- 'pull/12', 'issue/3', 'new-issue', 'new-pull/<head>'
        thread        TEXT    NOT NULL,  -- '' for the item's own composer, else the slot
        record        BLOB    NOT NULL,
        updated_at    INTEGER NOT NULL,
        PRIMARY KEY (account_host, account_login, host, owner, name, item, thread)
    );
    CREATE TABLE commit_drafts (
        repo_id    INTEGER PRIMARY KEY REFERENCES repositories(id) ON DELETE CASCADE,
        record     BLOB    NOT NULL,
        updated_at INTEGER NOT NULL
    );
",
    r"
    ALTER TABLE repositories ADD COLUMN alias TEXT;          -- NULL: the folder name
    ALTER TABLE repositories ADD COLUMN sort_order INTEGER;  -- NULL: pinned, then last opened
    ALTER TABLE repositories ADD COLUMN branch_sort TEXT;    -- NULL: 'name'; 'date'
    CREATE TABLE branch_pins (
        repo_id   INTEGER NOT NULL REFERENCES repositories(id) ON DELETE CASCADE,
        name      TEXT    NOT NULL,   -- full ref name
        pinned_at INTEGER NOT NULL,
        PRIMARY KEY (repo_id, name)
    );
",
    r"
    ALTER TABLE repositories ADD COLUMN contribution_target TEXT;  -- NULL: 'parent' for forks; 'fork'
",
    r"
    ALTER TABLE repositories ADD COLUMN editor TEXT;  -- NULL: integrations.editor
",
    r"
    CREATE TABLE ui_state (
        key   TEXT PRIMARY KEY,
        value TEXT NOT NULL
    );
    CREATE TABLE repo_ui_state (
        repo_id INTEGER NOT NULL REFERENCES repositories(id) ON DELETE CASCADE,
        key     TEXT    NOT NULL,
        value   TEXT    NOT NULL,
        PRIMARY KEY (repo_id, key)
    );
",
];

/// Whether the history graph's "All branches" shows the remote-only branches (remote-tracking
/// branches no local branch tracks or shares a name with) of one repository: the user's
/// choice in the scope menu, remembered across restarts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RemoteOnlyBranches {
    /// The user has not chosen: History decides by how many there are.
    #[default]
    Automatic,
    /// Always shown.
    Shown,
    /// Always hidden.
    Hidden,
}

impl RemoteOnlyBranches {
    /// The column value: `NULL`, 1 or 0.
    fn to_column(self) -> Option<bool> {
        match self {
            RemoteOnlyBranches::Automatic => None,
            RemoteOnlyBranches::Shown => Some(true),
            RemoteOnlyBranches::Hidden => Some(false),
        }
    }

    fn from_column(value: Option<bool>) -> RemoteOnlyBranches {
        match value {
            None => RemoteOnlyBranches::Automatic,
            Some(true) => RemoteOnlyBranches::Shown,
            Some(false) => RemoteOnlyBranches::Hidden,
        }
    }
}

/// A repository's row id in [`DataDb`]; `lycoris-state` keys repository models and notices
/// by it. Stable for as long as the repository stays in the list, and never reused after it
/// is removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RepoId(pub(crate) i64);

impl RepoId {
    /// The row id as a number.
    pub fn get(self) -> i64 {
        self.0
    }
}

/// An oplog entry's row id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct OplogId(i64);

impl OplogId {
    /// The row id as a number. It names the entry outside the database, such as in
    /// `refs/lycoris/oplog/<id>`, so ids are never reused, even after the entry is deleted.
    pub fn get(self) -> i64 {
        self.0
    }
}

/// A queued GitHub write's row id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PendingWriteId(i64);

impl PendingWriteId {
    /// The row id as a number.
    pub fn get(self) -> i64 {
        self.0
    }
}

/// A repository in the app's list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoEntry {
    /// Row id.
    pub id: RepoId,
    /// Working directory (or git dir for a bare repository), as added.
    pub path: PathBuf,
    /// The GitHub account this repository's GitHub requests use, if bound.
    pub account: Option<AccountKey>,
    /// Pinned to the top of the switcher.
    pub pinned: bool,
    /// When it was added.
    pub added_at: DateTime<Utc>,
    /// When it was last opened, if ever.
    pub last_opened_at: Option<DateTime<Utc>>,
    /// The name the user gave it in the app's lists; `None` shows the folder name.
    pub alias: Option<String>,
    /// Its place in the user's manual order, lower first; `None` until the user
    /// moves a repository, and for repositories added since (they follow the ordered ones).
    pub sort_order: Option<i64>,
    /// How its branches are sorted in the branch switcher and on the Branches screen.
    pub branch_sort: BranchSort,
}

/// An operation journal entry to record. The encoding of `record` belongs to `lycoris-git`.
#[derive(Debug, Clone, Copy)]
pub struct NewOplogEntry<'a> {
    /// The repository the operation ran in.
    pub repo: RepoId,
    /// Operation kind, for filtering and display without decoding the record.
    pub kind: &'a str,
    /// When the operation started.
    pub recorded_at: DateTime<Utc>,
    /// The encoded record.
    pub record: &'a [u8],
}

/// A stored operation journal entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OplogEntry {
    /// Row id; later entries have larger ids.
    pub id: OplogId,
    /// The repository the operation ran in.
    pub repo: RepoId,
    /// Operation kind.
    pub kind: String,
    /// When the operation started.
    pub recorded_at: DateTime<Utc>,
    /// The encoded record.
    pub record: Vec<u8>,
}

/// A GitHub write to queue until it is sent. The encoding of `record` belongs to
/// `lycoris-state`.
#[derive(Debug, Clone, Copy)]
pub struct NewPendingWrite<'a> {
    /// The account that sends it; writes are sent serially per account.
    pub account: &'a AccountKey,
    /// The repository it concerns, if any.
    pub repo: Option<RepoId>,
    /// Write kind, for display without decoding the record.
    pub kind: &'a str,
    /// When the user made the change.
    pub created_at: DateTime<Utc>,
    /// The encoded write.
    pub record: &'a [u8],
}

/// A queued GitHub write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingWrite {
    /// Row id; later writes have larger ids.
    pub id: PendingWriteId,
    /// The account that sends it.
    pub account: AccountKey,
    /// The repository it concerns; `None` also when that repository was removed since.
    pub repo: Option<RepoId>,
    /// Write kind.
    pub kind: String,
    /// When the user made the change.
    pub created_at: DateTime<Utc>,
    /// The encoded write.
    pub record: Vec<u8>,
}

/// The app database: the repository list, the operation journal (undo) and queued GitHub
/// writes. Never deleted by "Clear cache".
///
/// `Send + Sync`; share it behind an `Arc`. Every method blocks on SQLite: call from
/// background tasks. Writes are serialized; reads run concurrently on pooled connections.
#[derive(Debug)]
pub struct DataDb {
    pub(crate) db: Database,
    /// The interface state stored when the file was opened (`ui_state.rs`).
    pub(crate) ui_state_at_open: Vec<UiStateEntry>,
}

/// An `oplog` row read as `id, repo_id, kind, recorded_at, record`.
fn oplog_entry(row: &Row<'_>) -> rusqlite::Result<OplogEntry> {
    Ok(OplogEntry {
        id: OplogId(row.get(0)?),
        repo: RepoId(row.get(1)?),
        kind: row.get(2)?,
        recorded_at: from_millis(row.get(3)?),
        record: row.get(4)?,
    })
}

/// Renames the damaged database `file` to `<name>.bad-<UTC time>` (a counter added when that
/// name is taken), and its `-wal` and `-shm` files beside it under the same new name, so
/// SQLite never applies the old log to the new file. Returns the new path of the database, or
/// `None` when it could not be moved.
pub(crate) fn set_aside(file: &Path) -> Option<PathBuf> {
    let stamp = Utc::now().format("%Y%m%dT%H%M%SZ");
    let name = file.file_name()?.to_string_lossy().into_owned();
    let mut aside = file.with_file_name(format!("{name}.bad-{stamp}"));
    let mut counter = 1;
    while aside.exists() {
        aside = file.with_file_name(format!("{name}.bad-{stamp}-{counter}"));
        counter += 1;
    }
    if let Err(error) = std::fs::rename(file, &aside) {
        tracing::warn!(path = %file.display(), %error, "could not move the damaged database aside");
        return None;
    }
    for suffix in ["-wal", "-shm"] {
        let mut from = file.as_os_str().to_owned();
        from.push(suffix);
        let mut to = aside.as_os_str().to_owned();
        to.push(suffix);
        if Path::new(&from).exists()
            && let Err(error) = std::fs::rename(&from, &to)
        {
            // A log left beside the new file would be applied to it: remove it instead.
            tracing::warn!(%error, "could not move the damaged database's {suffix} file aside");
            std::fs::remove_file(&from).ok();
        }
    }
    Some(aside)
}

impl DataDb {
    /// Opens `paths.data_db_file()`, creating and migrating it as needed, and reads the
    /// remembered interface state ([`DataDb::ui_state_at_open`]).
    pub fn open(paths: &Paths) -> Result<DataDb, StoreError> {
        let db = Database::open(&paths.data_db_file(), MIGRATIONS)?;
        let ui_state_at_open = crate::ui_state::read_at_open(&db)?;
        Ok(DataDb {
            db,
            ui_state_at_open,
        })
    }

    /// [`DataDb::open`], except that a file SQLite reads as damaged or as no database at all
    /// is moved aside (with its `-wal` and `-shm` files) to `lycoris.sqlite3.bad-<UTC time>`
    /// and a new, empty database is started in its place. Returns the database and where the
    /// damaged file went, so the caller can say so once; the next launch opens the new file.
    ///
    /// Every other failure is returned as it is and leaves the file alone: a database written
    /// by a newer build ([`StoreError::NewerSchema`]) is still good for that build, and a file
    /// that cannot be read or written would not move either.
    pub fn open_or_set_aside(paths: &Paths) -> Result<(DataDb, Option<PathBuf>), StoreError> {
        match DataDb::open(paths) {
            Ok(db) => Ok((db, None)),
            Err(error) if error.is_damaged_database() => {
                let file = paths.data_db_file();
                let Some(aside) = set_aside(&file) else {
                    return Err(error);
                };
                tracing::warn!(%error, aside = %aside.display(), "set the damaged app database aside");
                Ok((DataDb::open(paths)?, Some(aside)))
            }
            Err(error) => Err(error),
        }
    }

    /// The database file.
    pub fn path(&self) -> &Path {
        self.db.path()
    }

    /// Adds a repository, or returns the existing id when `path` is already listed.
    pub fn add_repo(&self, path: &Path, added_at: DateTime<Utc>) -> Result<RepoId, StoreError> {
        let path = path.as_os_str().as_bytes();
        self.db.write(|tx| {
            tx.execute(
                "INSERT INTO repositories (path, added_at) VALUES (?1, ?2)
                 ON CONFLICT (path) DO NOTHING",
                params![path, to_millis(added_at)],
            )?;
            tx.query_row(
                "SELECT id FROM repositories WHERE path = ?1",
                [path],
                |row| row.get(0),
            )
            .map(RepoId)
        })
    }

    /// Every listed repository: pinned first; within pinned and unpinned, the user's manual
    /// order, then most recently opened, then oldest added.
    pub fn repos(&self) -> Result<Vec<RepoEntry>, StoreError> {
        self.db.read(|conn| {
            let mut statement = conn.prepare(&format!(
                "SELECT {REPO_COLUMNS} FROM repositories
                 ORDER BY pinned DESC, sort_order IS NULL, sort_order,
                          last_opened_at IS NULL, last_opened_at DESC, id",
            ))?;
            statement.query_map([], repo_entry)?.collect()
        })
    }

    /// One repository, if it is listed.
    pub fn repo(&self, id: RepoId) -> Result<Option<RepoEntry>, StoreError> {
        self.db.read(|conn| {
            conn.query_row(
                &format!("SELECT {REPO_COLUMNS} FROM repositories WHERE id = ?1"),
                [id.0],
                repo_entry,
            )
            .optional()
        })
    }

    /// Removes a repository from the list together with its oplog entries; its queued
    /// GitHub writes stay, unlinked. Returns whether it was listed.
    pub fn remove_repo(&self, id: RepoId) -> Result<bool, StoreError> {
        self.db.write(|tx| {
            tx.execute("DELETE FROM repositories WHERE id = ?1", [id.0])
                .map(|changed| changed > 0)
        })
    }

    /// Points a repository at a new location (the user located a moved folder). Fails when
    /// another listed repository already has that path.
    pub fn set_repo_path(&self, id: RepoId, path: &Path) -> Result<bool, StoreError> {
        let path = path.as_os_str().as_bytes();
        self.update_repo("UPDATE repositories SET path = ?2 WHERE id = ?1", id, path)
    }

    /// Pins or unpins a repository.
    pub fn set_pinned(&self, id: RepoId, pinned: bool) -> Result<bool, StoreError> {
        self.update_repo(
            "UPDATE repositories SET pinned = ?2 WHERE id = ?1",
            id,
            pinned,
        )
    }

    /// Records that a repository was opened.
    pub fn mark_opened(&self, id: RepoId, at: DateTime<Utc>) -> Result<bool, StoreError> {
        self.update_repo(
            "UPDATE repositories SET last_opened_at = ?2 WHERE id = ?1",
            id,
            to_millis(at),
        )
    }

    /// Whether the user declined History's offer to write a commit-graph for a repository
    /// (false for one that is not listed).
    pub fn commit_graph_offer_dismissed(&self, id: RepoId) -> Result<bool, StoreError> {
        self.db.read(|conn| {
            conn.query_row(
                "SELECT commit_graph_offer_dismissed FROM repositories WHERE id = ?1",
                [id.0],
                |row| row.get::<_, bool>(0),
            )
            .optional()
            .map(Option::unwrap_or_default)
        })
    }

    /// Remembers that the user declined History's offer to write a commit-graph for a
    /// repository, so it is not made again. Returns whether the repository is listed.
    pub fn dismiss_commit_graph_offer(&self, id: RepoId) -> Result<bool, StoreError> {
        self.update_repo(
            "UPDATE repositories SET commit_graph_offer_dismissed = ?2 WHERE id = ?1",
            id,
            true,
        )
    }

    /// Whether the history graph shows a repository's remote-only branches
    /// ([`RemoteOnlyBranches::Automatic`] until the user chooses, and for a repository that is
    /// not listed).
    pub fn remote_only_branches(&self, id: RepoId) -> Result<RemoteOnlyBranches, StoreError> {
        self.db.read(|conn| {
            conn.query_row(
                "SELECT graph_remote_only FROM repositories WHERE id = ?1",
                [id.0],
                |row| row.get::<_, Option<bool>>(0),
            )
            .optional()
            .map(|value| RemoteOnlyBranches::from_column(value.flatten()))
        })
    }

    /// Remembers whether the history graph shows a repository's remote-only branches.
    /// Returns whether the repository is listed.
    pub fn set_remote_only_branches(
        &self,
        id: RepoId,
        choice: RemoteOnlyBranches,
    ) -> Result<bool, StoreError> {
        self.update_repo(
            "UPDATE repositories SET graph_remote_only = ?2 WHERE id = ?1",
            id,
            choice.to_column(),
        )
    }

    /// Binds a repository to a GitHub account, or unbinds it with `None`.
    pub fn bind_account(
        &self,
        id: RepoId,
        account: Option<&AccountKey>,
    ) -> Result<bool, StoreError> {
        let host = account.map(|account| account.host.as_str());
        let login = account.map(|account| account.login.as_str());
        self.db.write(|tx| {
            tx.execute(
                "UPDATE repositories SET account_host = ?2, account_login = ?3 WHERE id = ?1",
                params![id.0, host, login],
            )
            .map(|changed| changed > 0)
        })
    }

    /// Runs a one-row `UPDATE` whose parameters are `?1 = id` and `?2 = value`; returns
    /// whether the row exists.
    pub(crate) fn update_repo(
        &self,
        sql: &str,
        id: RepoId,
        value: impl ToSql,
    ) -> Result<bool, StoreError> {
        self.db.write(|tx| {
            tx.execute(sql, params![id.0, value])
                .map(|changed| changed > 0)
        })
    }

    /// Appends an operation journal entry.
    pub fn record_op(&self, entry: &NewOplogEntry<'_>) -> Result<OplogId, StoreError> {
        self.db.write(|tx| {
            tx.execute(
                "INSERT INTO oplog (repo_id, kind, recorded_at, record) VALUES (?1, ?2, ?3, ?4)",
                params![
                    entry.repo.0,
                    entry.kind,
                    to_millis(entry.recorded_at),
                    entry.record
                ],
            )?;
            Ok(OplogId(tx.last_insert_rowid()))
        })
    }

    /// A repository's most recent oplog entries, newest first, at most `limit`.
    pub fn oplog(&self, repo: RepoId, limit: usize) -> Result<Vec<OplogEntry>, StoreError> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.db.read(|conn| {
            let mut statement = conn.prepare(
                "SELECT id, repo_id, kind, recorded_at, record FROM oplog
                 WHERE repo_id = ?1 ORDER BY id DESC LIMIT ?2",
            )?;
            statement
                .query_map(params![repo.0, limit], oplog_entry)?
                .collect()
        })
    }

    /// The entries [`DataDb::oplog`] returns, where one whose id is `known` comes without the
    /// entry: a record of many files is megabytes, and is read only when it is new to the
    /// caller.
    pub fn oplog_unless(
        &self,
        repo: RepoId,
        limit: usize,
        known: impl Fn(OplogId) -> bool,
    ) -> Result<Vec<(OplogId, Option<OplogEntry>)>, StoreError> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.db.read(|conn| {
            let mut ids =
                conn.prepare("SELECT id FROM oplog WHERE repo_id = ?1 ORDER BY id DESC LIMIT ?2")?;
            let ids: Vec<OplogId> = ids
                .query_map(params![repo.0, limit], |row| row.get(0).map(OplogId))?
                .collect::<Result<_, _>>()?;
            let mut one = conn.prepare(
                "SELECT id, repo_id, kind, recorded_at, record FROM oplog WHERE id = ?1",
            )?;
            let mut entries = Vec::with_capacity(ids.len());
            for id in ids {
                if known(id) {
                    entries.push((id, None));
                } else if let Some(entry) = one.query_row([id.0], oplog_entry).optional()? {
                    // Without a row it was deleted since the ids were read.
                    entries.push((id, Some(entry)));
                }
            }
            Ok(entries)
        })
    }

    /// Every oplog entry of `repo` as id and time, newest first, without the records: what
    /// pruning the keep-alive refs needs.
    pub fn oplog_times(&self, repo: RepoId) -> Result<Vec<(OplogId, DateTime<Utc>)>, StoreError> {
        self.db.read(|conn| {
            let mut statement = conn
                .prepare("SELECT id, recorded_at FROM oplog WHERE repo_id = ?1 ORDER BY id DESC")?;
            statement
                .query_map(params![repo.0], |row| {
                    Ok((OplogId(row.get(0)?), from_millis(row.get(1)?)))
                })?
                .collect()
        })
    }

    /// Replaces the record of an oplog entry, keeping its id, kind and time: the write queue
    /// stores the state after its job into the entry it recorded before the job. Returns
    /// whether the entry existed.
    pub fn update_op(&self, id: OplogId, record: &[u8]) -> Result<bool, StoreError> {
        self.db.write(|tx| {
            tx.execute(
                "UPDATE oplog SET record = ?2 WHERE id = ?1",
                params![id.0, record],
            )
            .map(|changed| changed > 0)
        })
    }

    /// Deletes one oplog entry; returns whether it existed.
    pub fn delete_op(&self, id: OplogId) -> Result<bool, StoreError> {
        self.db.write(|tx| {
            tx.execute("DELETE FROM oplog WHERE id = ?1", [id.0])
                .map(|n| n > 0)
        })
    }

    /// Deletes a repository's whole oplog ("Clear undo history"); returns how many entries
    /// were removed.
    pub fn clear_oplog(&self, repo: RepoId) -> Result<usize, StoreError> {
        self.db
            .write(|tx| tx.execute("DELETE FROM oplog WHERE repo_id = ?1", [repo.0]))
    }

    /// Queues a GitHub write.
    pub fn queue_write(&self, write: &NewPendingWrite<'_>) -> Result<PendingWriteId, StoreError> {
        self.db.write(|tx| {
            tx.execute(
                "INSERT INTO pending_writes
                     (account_host, account_login, repo_id, kind, created_at, record)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    write.account.host,
                    write.account.login,
                    write.repo.map(|repo| repo.0),
                    write.kind,
                    to_millis(write.created_at),
                    write.record,
                ],
            )?;
            Ok(PendingWriteId(tx.last_insert_rowid()))
        })
    }

    /// Every queued write, oldest first (the order they must be sent in per account).
    pub fn pending_writes(&self) -> Result<Vec<PendingWrite>, StoreError> {
        self.db.read(|conn| {
            let mut statement = conn.prepare(
                "SELECT id, account_host, account_login, repo_id, kind, created_at, record
                 FROM pending_writes ORDER BY id",
            )?;
            statement
                .query_map([], |row| {
                    Ok(PendingWrite {
                        id: PendingWriteId(row.get(0)?),
                        account: AccountKey {
                            host: row.get(1)?,
                            login: row.get(2)?,
                        },
                        repo: row.get::<_, Option<i64>>(3)?.map(RepoId),
                        kind: row.get(4)?,
                        created_at: from_millis(row.get(5)?),
                        record: row.get(6)?,
                    })
                })?
                .collect()
        })
    }

    /// Replaces a queued write's encoded record (to note that it is being sent); returns
    /// whether it existed.
    pub fn update_write_record(
        &self,
        id: PendingWriteId,
        record: &[u8],
    ) -> Result<bool, StoreError> {
        self.db.write(|tx| {
            tx.execute(
                "UPDATE pending_writes SET record = ?2 WHERE id = ?1",
                params![id.0, record],
            )
            .map(|n| n > 0)
        })
    }

    /// Removes a queued write once it was sent or abandoned; returns whether it existed.
    pub fn delete_write(&self, id: PendingWriteId) -> Result<bool, StoreError> {
        self.db.write(|tx| {
            tx.execute("DELETE FROM pending_writes WHERE id = ?1", [id.0])
                .map(|n| n > 0)
        })
    }

    /// Saves a notification thread for later (saving it again moves its time to `saved_at`).
    pub fn save_notification(
        &self,
        account: &AccountKey,
        thread_id: &str,
        saved_at: DateTime<Utc>,
    ) -> Result<(), StoreError> {
        self.db.write(|tx| {
            tx.execute(
                "INSERT OR REPLACE INTO saved_notifications
                     (account_host, account_login, thread_id, saved_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![account.host, account.login, thread_id, to_millis(saved_at)],
            )
            .map(drop)
        })
    }

    /// Un-saves a notification thread; returns whether it was saved.
    pub fn unsave_notification(
        &self,
        account: &AccountKey,
        thread_id: &str,
    ) -> Result<bool, StoreError> {
        self.db.write(|tx| {
            tx.execute(
                "DELETE FROM saved_notifications
                 WHERE account_host = ?1 AND account_login = ?2 AND thread_id = ?3",
                params![account.host, account.login, thread_id],
            )
            .map(|n| n > 0)
        })
    }

    /// The account's saved threads with when each was saved, most recently saved first.
    pub fn saved_notifications(
        &self,
        account: &AccountKey,
    ) -> Result<Vec<(String, DateTime<Utc>)>, StoreError> {
        self.db.read(|conn| {
            let mut statement = conn.prepare(
                "SELECT thread_id, saved_at FROM saved_notifications
                 WHERE account_host = ?1 AND account_login = ?2
                 ORDER BY saved_at DESC, thread_id",
            )?;
            statement
                .query_map(params![account.host, account.login], |row| {
                    Ok((row.get(0)?, from_millis(row.get(1)?)))
                })?
                .collect()
        })
    }

    /// Records that the user opened item `number` (`kind` is `pull` or `issue`) of
    /// `host/owner/name` at `at`.
    pub fn mark_viewed(
        &self,
        host: &str,
        owner: &str,
        name: &str,
        kind: &str,
        number: u64,
        at: DateTime<Utc>,
    ) -> Result<(), StoreError> {
        let number = i64::try_from(number).unwrap_or(i64::MAX);
        self.db.write(|tx| {
            tx.execute(
                "INSERT OR REPLACE INTO item_views (host, owner, name, kind, number, viewed_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![host, owner, name, kind, number, to_millis(at)],
            )
            .map(drop)
        })
    }

    /// When each item of one kind in `host/owner/name` was last opened, by number.
    pub fn views(
        &self,
        host: &str,
        owner: &str,
        name: &str,
        kind: &str,
    ) -> Result<HashMap<u64, DateTime<Utc>>, StoreError> {
        self.db.read(|conn| {
            let mut statement = conn.prepare(
                "SELECT number, viewed_at FROM item_views
                 WHERE host = ?1 AND owner = ?2 AND name = ?3 AND kind = ?4",
            )?;
            statement
                .query_map(params![host, owner, name, kind], |row| {
                    let number: i64 = row.get(0)?;
                    Ok((u64::try_from(number).unwrap_or(0), from_millis(row.get(1)?)))
                })?
                .collect()
        })
    }
}

/// The columns [`repo_entry`] reads, in its order.
const REPO_COLUMNS: &str = "id, path, account_host, account_login, pinned, added_at, \
    last_opened_at, alias, sort_order, branch_sort";

fn repo_entry(row: &Row<'_>) -> rusqlite::Result<RepoEntry> {
    let path: Vec<u8> = row.get(1)?;
    let host: Option<String> = row.get(2)?;
    let login: Option<String> = row.get(3)?;
    Ok(RepoEntry {
        id: RepoId(row.get(0)?),
        path: PathBuf::from(OsStr::from_bytes(&path)),
        account: host
            .zip(login)
            .map(|(host, login)| AccountKey { host, login }),
        pinned: row.get(4)?,
        added_at: from_millis(row.get(5)?),
        last_opened_at: row.get::<_, Option<i64>>(6)?.map(from_millis),
        alias: row.get(7)?,
        sort_order: row.get(8)?,
        branch_sort: BranchSort::from_column(row.get::<_, Option<String>>(9)?.as_deref()),
    })
}
