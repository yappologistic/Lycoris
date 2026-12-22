//! The crate's error type.

use std::io;
use std::path::PathBuf;

/// A failure while reading or writing app files or databases.
///
/// Variants carry the path involved and keep the underlying error as the source, so the
/// full chain can be logged. Display strings are lowercase without trailing punctuation;
/// the UI adds wording.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// The home directory could not be determined, so the XDG directories cannot be resolved.
    #[error("could not locate the home directory")]
    NoHomeDir,

    /// A file system operation failed.
    #[error("failed to {action} {}", path.display())]
    Io {
        /// What was being done, as a verb phrase: "create directory", "write", "rename".
        action: &'static str,
        /// The path the operation was applied to.
        path: PathBuf,
        /// The underlying error.
        #[source]
        source: io::Error,
    },

    /// `settings.toml` is not valid TOML, so nothing was written to it: it is the user's to fix.
    #[error("{} is not valid TOML: {message}", path.display())]
    InvalidSettings {
        /// The settings file.
        path: PathBuf,
        /// The parser's description of the problem.
        message: String,
    },

    /// The settings could not be serialized to TOML.
    #[error("failed to serialize settings")]
    SerializeSettings(#[source] toml::ser::Error),

    /// A SQLite call failed.
    #[error("database error in {}", path.display())]
    Database {
        /// The database file.
        path: PathBuf,
        /// The underlying error.
        #[source]
        source: rusqlite::Error,
    },

    /// The database was written by a newer version of the app; it is left untouched.
    #[error("{} has schema version {found}, newer than the supported {supported}", path.display())]
    NewerSchema {
        /// The database file.
        path: PathBuf,
        /// `PRAGMA user_version` found in the file.
        found: u32,
        /// The newest version this build knows.
        supported: u32,
    },

    /// A cached response body could not be compressed or decompressed.
    #[error("failed to {action} a cached response body for {url}")]
    Compression {
        /// "compress" or "decompress".
        action: &'static str,
        /// The cache key.
        url: String,
        /// The underlying error.
        #[source]
        source: io::Error,
    },
}

impl StoreError {
    /// Whether SQLite read the database file as damaged, or as no database at all: the file
    /// can only be set aside (`DataDb::open_or_set_aside`).
    pub fn is_damaged_database(&self) -> bool {
        matches!(
            self,
            StoreError::Database {
                source: rusqlite::Error::SqliteFailure(failure, _),
                ..
            } if matches!(
                failure.code,
                rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase
            )
        )
    }

    /// Builds a closure that wraps an `io::Error` with an action and a path, for `map_err`.
    pub(crate) fn io(
        action: &'static str,
        path: impl Into<PathBuf>,
    ) -> impl FnOnce(io::Error) -> Self {
        let path = path.into();
        move |source| StoreError::Io {
            action,
            path,
            source,
        }
    }
}
