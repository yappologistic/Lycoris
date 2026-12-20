//! Interface state remembered across restarts (schema version 9): where the window was,
//! whether the sidebar is collapsed, the screen each repository showed last, and whatever
//! else the app wants back at the next launch without it being a setting.
//!
//! It is a small key and value store with two scopes ([`UiScope`]): the whole app
//! (`ui_state`) and one repository (`repo_ui_state`, whose rows go with the repository when
//! it is removed). Keys and values are text; the app owns their names and encodings, and a
//! value this build cannot read is the app's to ignore. Nothing here is a setting: the user
//! never edits it, and losing it only costs a default.
//!
//! # Reading at start
//!
//! [`DataDb::open`] reads every row once, on the connection it has just opened, and keeps
//! them as [`DataDb::ui_state_at_open`]. That is the app's only read: the window opens from
//! memory, so restoring adds no query to the launch after the database is open and nothing
//! arrives in a later frame.
//!
//! # Threading
//!
//! [`DataDb::ui_state_at_open`] touches no file and may be called from the UI thread.
//! [`DataDb::ui_state`] and [`DataDb::write_ui_state`] block on SQLite like every other
//! [`DataDb`] method: call them from background tasks.

use rusqlite::{Connection, params};

use crate::StoreError;
use crate::data_db::{DataDb, RepoId};
use crate::sqlite::Database;

/// What a remembered value belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum UiScope {
    /// The whole app: the window, the sidebar.
    App,
    /// One repository in the list; its values are dropped when it is removed.
    Repository(RepoId),
}

/// One remembered value.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct UiStateEntry {
    /// What it belongs to.
    pub scope: UiScope,
    /// Its name within the scope.
    pub key: String,
    /// The value, as the app encoded it.
    pub value: String,
}

/// One change for [`DataDb::write_ui_state`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UiStateChange<'a> {
    /// What the value belongs to.
    pub scope: UiScope,
    /// Its name within the scope.
    pub key: &'a str,
    /// The new value; `None` forgets it.
    pub value: Option<&'a str>,
}

impl DataDb {
    /// Every value that was stored when this database was opened, app-wide ones first, then
    /// by repository, each group by key. Memory only (module docs): later writes, by this
    /// process or another, do not change it.
    pub fn ui_state_at_open(&self) -> &[UiStateEntry] {
        &self.ui_state_at_open
    }

    /// Every stored value as the file has it now, in the order of
    /// [`DataDb::ui_state_at_open`].
    pub fn ui_state(&self) -> Result<Vec<UiStateEntry>, StoreError> {
        self.db.read(entries)
    }

    /// Applies `changes` in order, in one transaction. A value for a repository that is no
    /// longer listed is skipped, so a write racing a removal never fails or leaves a row
    /// behind.
    pub fn write_ui_state(&self, changes: &[UiStateChange<'_>]) -> Result<(), StoreError> {
        if changes.is_empty() {
            return Ok(());
        }
        self.db.write(|tx| {
            for change in changes {
                match (change.scope, change.value) {
                    (UiScope::App, Some(value)) => tx.execute(
                        "INSERT INTO ui_state (key, value) VALUES (?1, ?2)
                         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                        params![change.key, value],
                    )?,
                    (UiScope::App, None) => {
                        tx.execute("DELETE FROM ui_state WHERE key = ?1", [change.key])?
                    }
                    (UiScope::Repository(repo), Some(value)) => tx.execute(
                        "INSERT INTO repo_ui_state (repo_id, key, value)
                         SELECT id, ?2, ?3 FROM repositories WHERE id = ?1
                         ON CONFLICT (repo_id, key) DO UPDATE SET value = excluded.value",
                        params![repo.0, change.key, value],
                    )?,
                    (UiScope::Repository(repo), None) => tx.execute(
                        "DELETE FROM repo_ui_state WHERE repo_id = ?1 AND key = ?2",
                        params![repo.0, change.key],
                    )?,
                };
            }
            Ok(())
        })
    }
}

/// Reads every row on the connection the database was opened with: at that moment no reader
/// connection exists yet, and opening one would cost more than the query.
pub(crate) fn read_at_open(db: &Database) -> Result<Vec<UiStateEntry>, StoreError> {
    db.write(|tx| entries(tx))
}

fn entries(connection: &Connection) -> rusqlite::Result<Vec<UiStateEntry>> {
    let mut rows = Vec::new();
    let mut app = connection.prepare("SELECT key, value FROM ui_state ORDER BY key")?;
    let app = app.query_map([], |row| {
        Ok(UiStateEntry {
            scope: UiScope::App,
            key: row.get(0)?,
            value: row.get(1)?,
        })
    })?;
    for entry in app {
        rows.push(entry?);
    }
    let mut repo = connection
        .prepare("SELECT repo_id, key, value FROM repo_ui_state ORDER BY repo_id, key")?;
    let repo = repo.query_map([], |row| {
        Ok(UiStateEntry {
            scope: UiScope::Repository(RepoId(row.get(0)?)),
            key: row.get(1)?,
            value: row.get(2)?,
        })
    })?;
    for entry in repo {
        rows.push(entry?);
    }
    Ok(rows)
}
