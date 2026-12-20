//! Where a fork's pull requests and issues go (schema version 7): the parent
//! repository or the fork itself, chosen per repository.
//!
//! The choice lives on the `repositories` row (`contribution_target`). `NULL` is the default,
//! [`ContributionTarget::Parent`]: work in a fork is usually offered to the repository it was
//! forked from. The value means nothing for a repository that is not a fork; it is kept all
//! the same, so a repository that becomes a fork's clone later starts from the default.
//!
//! # Threading
//!
//! Like every [`DataDb`] method, these block on SQLite: call them from background tasks.

use rusqlite::OptionalExtension as _;

use crate::StoreError;
use crate::data_db::{DataDb, RepoId};

/// Which repository a fork's pull requests and issues are listed from and opened against.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ContributionTarget {
    /// The repository the fork was made from (the default).
    #[default]
    Parent,
    /// The fork itself.
    Fork,
}

impl ContributionTarget {
    /// The column value: `NULL` for the default, else `'fork'`.
    fn to_column(self) -> Option<&'static str> {
        match self {
            ContributionTarget::Parent => None,
            ContributionTarget::Fork => Some("fork"),
        }
    }

    /// Reads the column; an unknown value (from a newer build) falls back to the default.
    fn from_column(value: Option<&str>) -> ContributionTarget {
        match value {
            Some("fork") => ContributionTarget::Fork,
            _ => ContributionTarget::Parent,
        }
    }
}

impl DataDb {
    /// Remembers which repository a fork's pull requests and issues target. Returns whether
    /// the repository is listed.
    pub fn set_contribution_target(
        &self,
        id: RepoId,
        target: ContributionTarget,
    ) -> Result<bool, StoreError> {
        self.update_repo(
            "UPDATE repositories SET contribution_target = ?2 WHERE id = ?1",
            id,
            target.to_column(),
        )
    }

    /// Which repository a fork's pull requests and issues target:
    /// [`ContributionTarget::Parent`] until the user chooses, and for a repository that is not
    /// listed.
    pub fn contribution_target(&self, id: RepoId) -> Result<ContributionTarget, StoreError> {
        self.db.read(|conn| {
            conn.query_row(
                "SELECT contribution_target FROM repositories WHERE id = ?1",
                [id.0],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()
            .map(|value| ContributionTarget::from_column(value.flatten().as_deref()))
        })
    }
}
