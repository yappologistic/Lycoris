//! Settings that belong to one repository (schema version 8): the editor that
//! "Open in editor" uses for it.
//!
//! The value lives on the `repositories` row (`editor`) and names an entry of the editor
//! catalog, exactly like `integrations.editor` in the settings file. `NULL` is the default:
//! the repository follows `integrations.editor`. The store does not know the catalog: a name
//! no longer in it (written by a newer build, or for an editor since removed) is kept and
//! returned as it is. There is no fallback to the app-wide choice for such a name: the
//! launcher reads a name outside the catalog as a command of the user's own and, when no
//! such program is installed, says that the editor is not installed.
//!
//! # Threading
//!
//! Like every [`DataDb`] method, these block on SQLite: call them from background tasks.

use rusqlite::OptionalExtension as _;

use crate::StoreError;
use crate::data_db::{DataDb, RepoId};

impl DataDb {
    /// Sets or clears (`None`, or text that is empty once trimmed) the editor one repository
    /// opens files in. Returns whether the repository is listed.
    pub fn set_repository_editor(
        &self,
        id: RepoId,
        editor: Option<&str>,
    ) -> Result<bool, StoreError> {
        let editor = editor.map(str::trim).filter(|editor| !editor.is_empty());
        self.update_repo(
            "UPDATE repositories SET editor = ?2 WHERE id = ?1",
            id,
            editor,
        )
    }

    /// The editor one repository opens files in: `None` when it follows
    /// `integrations.editor`, and for a repository that is not listed.
    pub fn repository_editor(&self, id: RepoId) -> Result<Option<String>, StoreError> {
        self.db.read(|conn| {
            conn.query_row(
                "SELECT editor FROM repositories WHERE id = ?1",
                [id.0],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()
            .map(Option::flatten)
        })
    }
}
