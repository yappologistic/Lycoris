//! The log file's one-generation rotation.

use std::fs::{self, OpenOptions};
use std::io;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::PathBuf;

use crate::atomic::{NEW_FILE_MODE, create_private_dir};
use crate::{Paths, StoreError};

/// Name of the current run's log file inside [`Paths::log_dir`].
pub const LOG_FILE_NAME: &str = "lycoris.log";
/// Name the previous run's log is kept under.
pub const PREVIOUS_LOG_FILE_NAME: &str = "lycoris.log.1";

/// Starts a fresh log for this run: moves `lycoris.log` to `lycoris.log.1` (replacing the
/// run before it), creates an empty `lycoris.log` and returns its path.
///
/// Afterwards the log directory holds exactly the current log and at most one previous one.
/// Call once at startup, before the subscriber opens the file.
pub fn rotate_log(paths: &Paths) -> Result<PathBuf, StoreError> {
    let dir = paths.log_dir();
    create_private_dir(&dir).map_err(StoreError::io("create directory", &dir))?;
    let current = dir.join(LOG_FILE_NAME);
    let previous = dir.join(PREVIOUS_LOG_FILE_NAME);
    match fs::rename(&current, &previous) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(StoreError::Io {
                action: "rotate",
                path: current,
                source: error,
            });
        }
    }
    // Moved away just above, so this creates it, private (module docs of `atomic`).
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(NEW_FILE_MODE)
        .open(&current)
        .map_err(StoreError::io("create", &current))?;
    Ok(current)
}
