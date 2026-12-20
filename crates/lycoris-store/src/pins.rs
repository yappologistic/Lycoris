//! How the user arranges repositories and branches (schema version 6): a display alias and a
//! manual position per repository, each repository's branch order and its
//! pinned branches.
//!
//! The values live on the `repositories` row (`alias`, `sort_order`, `branch_sort`) and in the
//! `branch_pins` table, whose rows go with their repository (`ON DELETE CASCADE`). A pin names
//! a branch by its full ref name (`refs/heads/main`); a pin whose branch no longer exists is
//! kept and simply matches nothing, so a branch deleted and fetched back is pinned again.
//!
//! # Threading
//!
//! Like every [`DataDb`] method, these block on SQLite: call them from background tasks.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use rusqlite::params;

use crate::StoreError;
use crate::data_db::{DataDb, RepoId};
use crate::sqlite::{from_millis, to_millis};

/// The longest alias kept, in characters; longer text is cut (a title-bar name, not a note).
pub const MAX_ALIAS_CHARS: usize = 80;

/// A pinned branch as [`DataDb::branch_pins`] reads it: its full ref name and when it was
/// pinned.
pub type BranchPin = (String, DateTime<Utc>);

/// How one repository's branches are sorted in the branch switcher and on the Branches
/// screen. Pinned branches stay on top in either order.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum BranchSort {
    /// Alphabetical by name (the default).
    #[default]
    Name,
    /// Most recent commit first.
    Date,
}

impl BranchSort {
    /// The column value: `NULL` for the default, else `'date'`.
    fn to_column(self) -> Option<&'static str> {
        match self {
            BranchSort::Name => None,
            BranchSort::Date => Some("date"),
        }
    }

    /// Reads the column; an unknown value (from a newer build) falls back to the default.
    pub(crate) fn from_column(value: Option<&str>) -> BranchSort {
        match value {
            Some("date") => BranchSort::Date,
            _ => BranchSort::Name,
        }
    }
}

/// The alias to store for what the user typed: trimmed, cut to [`MAX_ALIAS_CHARS`], and
/// `None` when nothing is left (the folder name shows again).
pub fn clean_alias(text: &str) -> Option<String> {
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.chars().take(MAX_ALIAS_CHARS).collect())
}

impl DataDb {
    /// Sets or clears (`None`) the name a repository shows in the app's lists. The value is
    /// stored as given; pass it through [`clean_alias`] first. Returns whether the repository
    /// is listed.
    pub fn set_alias(&self, id: RepoId, alias: Option<&str>) -> Result<bool, StoreError> {
        self.update_repo(
            "UPDATE repositories SET alias = ?2 WHERE id = ?1",
            id,
            alias,
        )
    }

    /// Saves the user's manual order: each repository's position in `order`, in one
    /// transaction. Repositories left out keep their position (or none). Ids that are not
    /// listed are skipped.
    pub fn set_repo_order(&self, order: &[RepoId]) -> Result<(), StoreError> {
        self.db.write(|tx| {
            let mut statement =
                tx.prepare("UPDATE repositories SET sort_order = ?2 WHERE id = ?1")?;
            for (position, id) in order.iter().enumerate() {
                let position = i64::try_from(position).unwrap_or(i64::MAX);
                statement.execute(params![id.0, position])?;
            }
            Ok(())
        })
    }

    /// Sets how a repository's branches are sorted. Returns whether the repository is listed.
    pub fn set_branch_sort(&self, id: RepoId, sort: BranchSort) -> Result<bool, StoreError> {
        self.update_repo(
            "UPDATE repositories SET branch_sort = ?2 WHERE id = ?1",
            id,
            sort.to_column(),
        )
    }

    /// Pins (`Some(when)`) or unpins (`None`) a branch of a repository, by full ref name.
    /// Pinning a pinned branch keeps its first time; unpinning one that is not pinned does
    /// nothing. Fails when the repository is not listed (the pin would have no owner).
    pub fn set_branch_pinned(
        &self,
        id: RepoId,
        name: &str,
        pinned_at: Option<DateTime<Utc>>,
    ) -> Result<(), StoreError> {
        self.db.write(|tx| {
            match pinned_at {
                Some(at) => tx.execute(
                    "INSERT INTO branch_pins (repo_id, name, pinned_at) VALUES (?1, ?2, ?3)
                     ON CONFLICT (repo_id, name) DO NOTHING",
                    params![id.0, name, to_millis(at)],
                ),
                None => tx.execute(
                    "DELETE FROM branch_pins WHERE repo_id = ?1 AND name = ?2",
                    params![id.0, name],
                ),
            }
            .map(drop)
        })
    }

    /// Moves a pin to a branch's new name after a rename (keeping when it was pinned).
    /// Returns whether the old name was pinned.
    pub fn rename_branch_pin(&self, id: RepoId, from: &str, to: &str) -> Result<bool, StoreError> {
        self.db.write(|tx| {
            tx.execute(
                "UPDATE OR REPLACE branch_pins SET name = ?3 WHERE repo_id = ?1 AND name = ?2",
                params![id.0, from, to],
            )
            .map(|changed| changed > 0)
        })
    }

    /// Every repository's pinned branches, by repository, in the order they were pinned
    /// (pins made in the same millisecond in the order they were written): what the app
    /// loads once at start.
    pub fn branch_pins(&self) -> Result<HashMap<RepoId, Vec<BranchPin>>, StoreError> {
        self.db.read(|conn| {
            let mut statement = conn.prepare(
                "SELECT repo_id, name, pinned_at FROM branch_pins
                 ORDER BY repo_id, pinned_at, rowid",
            )?;
            let mut pins: HashMap<RepoId, Vec<BranchPin>> = HashMap::new();
            let rows = statement.query_map([], |row| {
                Ok((
                    RepoId(row.get(0)?),
                    row.get::<_, String>(1)?,
                    from_millis(row.get(2)?),
                ))
            })?;
            for row in rows {
                let (id, name, at) = row?;
                pins.entry(id).or_default().push((name, at));
            }
            Ok(pins)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_alias_is_trimmed_cut_and_empty_clears_it() {
        assert_eq!(clean_alias("  web  "), Some("web".to_owned()));
        assert_eq!(clean_alias(" \t "), None);
        assert_eq!(
            clean_alias(&"é".repeat(MAX_ALIAS_CHARS + 5)).map(|alias| alias.chars().count()),
            Some(MAX_ALIAS_CHARS)
        );
    }

    #[test]
    fn the_branch_sort_column_round_trips_and_unknown_values_fall_back() {
        for sort in [BranchSort::Name, BranchSort::Date] {
            assert_eq!(BranchSort::from_column(sort.to_column()), sort);
        }
        assert_eq!(BranchSort::from_column(Some("size")), BranchSort::Name);
    }
}
