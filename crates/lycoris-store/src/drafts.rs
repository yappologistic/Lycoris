//! Unsent composer text in the app database (schema version 5): a comment, a reply, a review
//! summary, a new issue or pull request, and each repository's commit message.
//!
//! The store keeps rows and nothing else: `lycoris-state`'s `DraftStore` holds the drafts in
//! memory, encodes each one into the opaque `record`, and writes the rows that changed in one
//! batch after the user stops typing.
//!
//! # Two instances on one database
//!
//! Nothing here replaces the table as a whole. Each change names one row:
//!
//! - [`DraftChange::Save`] is an upsert that wins only when its `updated_at` is not older than
//!   the stored row's, so the text typed last wins per key, whichever instance flushes last.
//! - [`DraftChange::Delete`] removes a row only when it is not newer than `up_to` (the moment
//!   the user sent or discarded it), so a draft that another instance edited after that stays.
//!
//! A row this instance never loaded is therefore never deleted by it.

use chrono::{DateTime, Utc};
use rusqlite::{Transaction, params};

use crate::secrets::AccountKey;
use crate::sqlite::{from_millis, to_millis};
use crate::{DataDb, RepoId, StoreError};

/// Which composer a draft row belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum DraftRowKey {
    /// A composer on GitHub: an item's comment box, a thread's reply, a review summary, a new
    /// issue or pull request.
    Item(ItemDraftKey),
    /// The commit message of a repository in the list. Removing the repository removes it.
    Commit(RepoId),
}

/// The key of a GitHub composer's draft. The strings are chosen by `lycoris-state`; the store
/// only compares them.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ItemDraftKey {
    /// The account that will send it.
    pub account: AccountKey,
    /// The repository's host.
    pub host: String,
    /// The repository's owner.
    pub owner: String,
    /// The repository's name.
    pub name: String,
    /// The item: a pull request, an issue, or a new one.
    pub item: String,
    /// The composer within the item; empty for the item's own comment box.
    pub thread: String,
}

/// A stored draft.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraftRow {
    /// Which composer it belongs to.
    pub key: DraftRowKey,
    /// The encoded draft (owned by `lycoris-state`).
    pub record: Vec<u8>,
    /// When the user last changed it.
    pub updated_at: DateTime<Utc>,
}

/// One row to write (module docs: how each change treats a row another instance wrote).
#[derive(Debug, Clone, Copy)]
pub enum DraftChange<'a> {
    /// Stores the draft unless the row holds a newer one.
    Save {
        /// The row.
        key: &'a DraftRowKey,
        /// The encoded draft.
        record: &'a [u8],
        /// When the user last changed it.
        updated_at: DateTime<Utc>,
    },
    /// Removes the row unless it was changed after `up_to`.
    Delete {
        /// The row.
        key: &'a DraftRowKey,
        /// When the user sent or discarded it.
        up_to: DateTime<Utc>,
    },
}

impl DataDb {
    /// Every stored draft. Blocking.
    pub fn drafts(&self) -> Result<Vec<DraftRow>, StoreError> {
        self.db.read(|conn| {
            let mut items = conn.prepare(
                "SELECT account_host, account_login, host, owner, name, item, thread,
                        record, updated_at
                 FROM item_drafts",
            )?;
            let mut rows: Vec<DraftRow> = items
                .query_map([], |row| {
                    Ok(DraftRow {
                        key: DraftRowKey::Item(ItemDraftKey {
                            account: AccountKey {
                                host: row.get(0)?,
                                login: row.get(1)?,
                            },
                            host: row.get(2)?,
                            owner: row.get(3)?,
                            name: row.get(4)?,
                            item: row.get(5)?,
                            thread: row.get(6)?,
                        }),
                        record: row.get(7)?,
                        updated_at: from_millis(row.get(8)?),
                    })
                })?
                .collect::<rusqlite::Result<_>>()?;
            let mut commits =
                conn.prepare("SELECT repo_id, record, updated_at FROM commit_drafts")?;
            let commit_rows = commits.query_map([], |row| {
                Ok(DraftRow {
                    key: DraftRowKey::Commit(RepoId(row.get(0)?)),
                    record: row.get(1)?,
                    updated_at: from_millis(row.get(2)?),
                })
            })?;
            for row in commit_rows {
                rows.push(row?);
            }
            Ok(rows)
        })
    }

    /// Applies `changes` in one transaction: all of them or, on an error, none. A commit draft
    /// of a repository that is no longer listed is skipped. Blocking.
    pub fn write_drafts(&self, changes: &[DraftChange<'_>]) -> Result<(), StoreError> {
        if changes.is_empty() {
            return Ok(());
        }
        self.db.write(|tx| {
            for change in changes {
                match *change {
                    DraftChange::Save {
                        key,
                        record,
                        updated_at,
                    } => save(tx, key, record, to_millis(updated_at))?,
                    DraftChange::Delete { key, up_to } => delete(tx, key, to_millis(up_to))?,
                }
            }
            Ok(())
        })
    }
}

fn save(tx: &Transaction<'_>, key: &DraftRowKey, record: &[u8], at: i64) -> rusqlite::Result<()> {
    match key {
        DraftRowKey::Item(key) => tx.execute(
            "INSERT INTO item_drafts
                 (account_host, account_login, host, owner, name, item, thread, record, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT (account_host, account_login, host, owner, name, item, thread)
             DO UPDATE SET record = excluded.record, updated_at = excluded.updated_at
             WHERE excluded.updated_at >= item_drafts.updated_at",
            params![
                key.account.host,
                key.account.login,
                key.host,
                key.owner,
                key.name,
                key.item,
                key.thread,
                record,
                at
            ],
        ),
        DraftRowKey::Commit(repo) => tx.execute(
            "INSERT INTO commit_drafts (repo_id, record, updated_at)
             SELECT ?1, ?2, ?3 WHERE EXISTS (SELECT 1 FROM repositories WHERE id = ?1)
             ON CONFLICT (repo_id)
             DO UPDATE SET record = excluded.record, updated_at = excluded.updated_at
             WHERE excluded.updated_at >= commit_drafts.updated_at",
            params![repo.0, record, at],
        ),
    }
    .map(drop)
}

fn delete(tx: &Transaction<'_>, key: &DraftRowKey, up_to: i64) -> rusqlite::Result<()> {
    match key {
        DraftRowKey::Item(key) => tx.execute(
            "DELETE FROM item_drafts
             WHERE account_host = ?1 AND account_login = ?2 AND host = ?3 AND owner = ?4
               AND name = ?5 AND item = ?6 AND thread = ?7 AND updated_at <= ?8",
            params![
                key.account.host,
                key.account.login,
                key.host,
                key.owner,
                key.name,
                key.item,
                key.thread,
                up_to
            ],
        ),
        DraftRowKey::Commit(repo) => tx.execute(
            "DELETE FROM commit_drafts WHERE repo_id = ?1 AND updated_at <= ?2",
            params![repo.0, up_to],
        ),
    }
    .map(drop)
}
