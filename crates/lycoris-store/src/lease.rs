//! Leases: how a running instance marks app-database records as its own for as long as it
//! runs, so that a second instance on the same database leaves them alone.
//!
//! A [`Lease`] is a file in `leases/` beside the app database, locked (`flock`, exclusive)
//! while the lease lives. The record stores the lease's [`id`](Lease::id); another instance
//! asks [`DataDb::lease_held`], which tries the lock: if it is taken, the holder is alive. The
//! kernel drops the lock when the holder exits, crashes included, so a record never stays
//! claimed by an instance that is gone; the file of a crashed holder is deleted by the next
//! check that finds it unlocked.
//!
//! # The primary instance
//!
//! The same mechanism decides which instance is the primary one, the one a second launch
//! hands over to (`lycoris_app::single_instance`): [`take_primary_in`] locks the fixed
//! file `leases/primary.lock` without waiting. Whoever holds the lock is the primary; the
//! kernel releases it when that process exits or crashes, so the next launch takes it again
//! (the file itself stays; only the lock counts). Its name does not start with `lease-`, so
//! [`DataDb::lease_held`] never looks at it. Locking before the database opens keeps a
//! second launch's exit fast.

use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};

use crate::atomic::create_private_dir;
use crate::{DataDb, StoreError};

/// The prefix of every lease file name; [`DataDb::lease_held`] looks at nothing else.
const PREFIX: &str = "lease-";
/// The suffix of every lease file name.
const SUFFIX: &str = ".lock";
/// The primary instance's lock file in `leases/` (module docs).
const PRIMARY: &str = "primary.lock";

/// The primary instance's lock, held until dropped (module docs). Keep it for the whole run.
#[derive(Debug)]
pub struct PrimaryLock {
    _file: File,
}

/// Takes the primary lock in `data_dir/leases/` (the directory of the app database,
/// [`Paths::data`](crate::Paths::data)) without waiting: `None` when another running
/// instance holds it. Creates the directory (0700) when missing. One `open` and one `flock`;
/// blocking only on the file system.
pub fn take_primary_in(data_dir: &Path) -> Result<Option<PrimaryLock>, StoreError> {
    let dir = data_dir.join("leases");
    create_private_dir(&dir).map_err(StoreError::io("create directory", &dir))?;
    let path = dir.join(PRIMARY);
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(&path)
        .map_err(StoreError::io("open", &path))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(PrimaryLock { _file: file })),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => Err(StoreError::io("lock", &path)(error)),
    }
}

/// A claim held by this instance until it is dropped (module docs).
#[derive(Debug)]
pub struct Lease {
    id: String,
    path: PathBuf,
    _file: File,
}

impl Lease {
    /// The name other instances check with [`DataDb::lease_held`].
    pub fn id(&self) -> &str {
        &self.id
    }
}

impl Drop for Lease {
    /// Deletes the file; closing it (right after) releases the lock.
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

impl DataDb {
    /// Takes a new lease (module docs). Blocking.
    pub fn take_lease(&self) -> Result<Lease, StoreError> {
        let dir = self.leases_dir();
        create_private_dir(&dir).map_err(StoreError::io("create directory", &dir))?;
        let (file, path) = tempfile::Builder::new()
            .prefix(PREFIX)
            .suffix(SUFFIX)
            .tempfile_in(&dir)
            .and_then(|file| file.keep().map_err(|error| error.error))
            .map_err(StoreError::io("create a lease in", &dir))?;
        let locked = match file.try_lock() {
            Ok(()) => Ok(()),
            Err(TryLockError::WouldBlock) => Err(io::Error::from(io::ErrorKind::WouldBlock)),
            Err(TryLockError::Error(error)) => Err(error),
        };
        if let Err(error) = locked {
            let _ = std::fs::remove_file(&path);
            return Err(StoreError::io("lock", &path)(error));
        }
        let id = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_owned();
        Ok(Lease {
            id,
            path,
            _file: file,
        })
    }

    /// Whether the lease `id` is held by a running instance, this one included. An id that
    /// is not a lease name, a lease whose file is gone, or one nobody holds (its holder
    /// crashed; the file is deleted now) is not held. Blocking.
    pub fn lease_held(&self, id: &str) -> bool {
        let valid = id.starts_with(PREFIX)
            && id.ends_with(SUFFIX)
            && !id.contains(['/', '\0'])
            && id != "."
            && id != "..";
        if !valid {
            return false;
        }
        let path = self.leases_dir().join(id);
        let Ok(file) = File::open(&path) else {
            return false;
        };
        match file.try_lock() {
            Err(TryLockError::WouldBlock) => true,
            Ok(()) => {
                let _ = std::fs::remove_file(&path);
                false
            }
            Err(TryLockError::Error(error)) => {
                tracing::warn!(%error, "could not check a lease; taking it as ended");
                false
            }
        }
    }

    /// `leases/` beside the database file.
    fn leases_dir(&self) -> PathBuf {
        self.path()
            .parent()
            .map_or_else(|| PathBuf::from("leases"), |dir| dir.join("leases"))
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead as _, BufReader};
    use std::time::{Duration, Instant};

    use super::*;
    use crate::Paths;

    #[test]
    fn a_second_take_of_the_primary_lock_gets_none_until_the_first_is_dropped() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::under(root.path());
        let db = DataDb::open(&paths).unwrap();
        let first = take_primary_in(&paths.data)
            .unwrap()
            .expect("nobody holds it yet");
        assert!(
            take_primary_in(&paths.data).unwrap().is_none(),
            "the same lock, taken before the database opens"
        );
        drop(first);
        assert!(take_primary_in(&paths.data).unwrap().is_some());
        // Not a lease: `lease_held` ignores it.
        assert!(!db.lease_held(PRIMARY));
    }

    #[test]
    fn the_lock_of_a_holder_that_was_killed_is_taken_again() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::under(root.path());
        let file = paths.data.join("leases").join(PRIMARY);
        drop(take_primary_in(&paths.data).unwrap());
        // Another process takes the lock on its own descriptor, then is killed (SIGKILL: no
        // clean-up of any kind runs).
        #[expect(
            clippy::disallowed_methods,
            reason = "the test needs a real second process that holds a lock and dies"
        )]
        let mut holder = std::process::Command::new("sh")
            .args([
                "-c",
                r#"exec 9>>"$1" && flock -n 9 && echo locked && exec sleep 30"#,
                "sh",
            ])
            .arg(&file)
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(holder.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        assert_eq!(line, "locked\n");
        assert!(
            take_primary_in(&paths.data).unwrap().is_none(),
            "held by the other process"
        );
        holder.kill().unwrap();
        holder.wait().unwrap();
        assert!(
            take_primary_in(&paths.data).unwrap().is_some(),
            "the kernel released the dead holder's lock"
        );
    }

    #[test]
    fn trying_the_primary_lock_takes_under_a_millisecond() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::under(root.path());
        let _held = take_primary_in(&paths.data).unwrap().unwrap();
        let mut tries: Vec<Duration> = (0..9)
            .map(|_| {
                let started = Instant::now();
                assert!(take_primary_in(&paths.data).unwrap().is_none());
                started.elapsed()
            })
            .collect();
        tries.sort();
        let median = tries[tries.len() / 2];
        assert!(median <= Duration::from_millis(1), "{tries:?}");
    }
}
