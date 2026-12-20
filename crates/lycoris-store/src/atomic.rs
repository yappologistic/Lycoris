//! Atomic file replacement, and the private modes of what the app creates.
//!
//! Settings, databases, logs and caches hold account names, repository paths and private
//! repositories' data, so what the app creates is the user's alone: directories `0700`, files
//! `0600`, whatever the umask. Existing files keep their modes; an existing directory the app
//! keeps its data in is checked ([`create_private_dir`]).

use std::fs::{self, DirBuilder, File, Permissions};
use std::io::{self, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, PermissionsExt as _};
use std::path::Path;

use crate::StoreError;

/// Mode for a file the app creates; an existing file keeps its own mode.
pub(crate) const NEW_FILE_MODE: u32 = 0o600;

/// Mode for a directory the app creates.
const NEW_DIR_MODE: u32 = 0o700;

/// Creates `dir` and any missing parents, each `0700`, and makes sure `dir` itself is the
/// user's alone. An existing `dir` that belongs to another user is refused
/// (`PermissionDenied`): another user may have made it first, in a shared place, to read or
/// replace what the app keeps there; the caller falls back as when it cannot create one. One
/// of the user's own that group or others may use is made `0700`, as a new one would be.
/// Parents that already exist are left as they are (`~/.cache`, `$XDG_RUNTIME_DIR`).
///
/// For the app's own directories only; [`write_atomic`] writes into folders the desktop shares
/// (`~/.config/autostart`) and leaves them as they are.
pub fn create_private_dir(dir: &Path) -> io::Result<()> {
    create_dirs(dir)?;
    // `metadata` follows a link: what counts is the directory the files will land in.
    let metadata = fs::metadata(dir)?;
    let mode = metadata.permissions().mode();
    match existing_dir(metadata.uid(), mode, rustix::process::geteuid().as_raw()) {
        ExistingDir::Private => Ok(()),
        ExistingDir::Open => fs::set_permissions(dir, Permissions::from_mode(NEW_DIR_MODE)),
        ExistingDir::Foreign => Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} belongs to another user", dir.display()),
        )),
    }
}

/// What [`create_private_dir`] finds at its directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExistingDir {
    /// The user's, and theirs alone.
    Private,
    /// The user's, but group or others have some access: it is made `0700`.
    Open,
    /// Another user's: refused.
    Foreign,
}

/// Judges a directory owned by `owner` with `mode`, for the user `user`.
fn existing_dir(owner: u32, mode: u32, user: u32) -> ExistingDir {
    if owner != user {
        ExistingDir::Foreign
    } else if mode & 0o077 != 0 {
        ExistingDir::Open
    } else {
        ExistingDir::Private
    }
}

/// Creates `dir` and any missing parents, each `0700`; existing ones are left as they are.
fn create_dirs(dir: &Path) -> io::Result<()> {
    DirBuilder::new()
        .recursive(true)
        .mode(NEW_DIR_MODE)
        .create(dir)
}

/// Replaces `path` with `contents` so that readers see either the old file or the new one,
/// never a partial write, even if the process dies or the disk fills up midway.
///
/// Protocol: create a temporary file in the same directory (so the rename stays on one file
/// system), write and `fsync` it, give it the old file's permissions, rename it over `path`,
/// then `fsync` the directory so the rename itself is durable. On any failure before the
/// rename the temporary file is removed and `path` is untouched. Creates the parent
/// directory when it is missing.
///
/// When `path` is a symbolic link (a dotfiles manager keeps `settings.toml` elsewhere), the
/// file it points to is replaced, in that file's directory, and the link stays: replacing the
/// link itself would cut the file off from where the user keeps it. A link whose target does
/// not exist is replaced as before.
pub fn write_atomic(path: &Path, contents: &[u8]) -> Result<(), StoreError> {
    let target = link_target(path);
    let path = target.as_deref().unwrap_or(path);
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    create_dirs(dir).map_err(StoreError::io("create directory", dir))?;

    let mut temp = tempfile::Builder::new()
        .prefix(".tmp-")
        .tempfile_in(dir)
        .map_err(StoreError::io("create a temporary file in", dir))?;
    temp.write_all(contents)
        .and_then(|()| temp.as_file().sync_all())
        .map_err(StoreError::io("write", temp.path()))?;

    let mode = match fs::metadata(path) {
        Ok(existing) => existing.permissions().mode(),
        Err(_) => NEW_FILE_MODE,
    };
    temp.as_file()
        .set_permissions(Permissions::from_mode(mode))
        .map_err(StoreError::io("set permissions of", temp.path()))?;

    temp.persist(path).map_err(|error| StoreError::Io {
        action: "replace",
        path: path.to_owned(),
        source: error.error,
    })?;

    File::open(dir)
        .and_then(|dir| dir.sync_all())
        .map_err(StoreError::io("sync directory", dir))
}

/// The existing file `path` points to when it is a symbolic link (followed to the end), or
/// `None` when it is not a link or its target does not exist.
fn link_target(path: &Path) -> Option<std::path::PathBuf> {
    let is_link =
        fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_symlink());
    is_link.then(|| fs::canonicalize(path).ok()).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only the user's own directory is used, and only once it is theirs alone.
    #[test]
    fn an_existing_directory_is_used_only_when_it_is_the_users_alone() {
        assert_eq!(existing_dir(1000, 0o700, 1000), ExistingDir::Private);
        assert_eq!(existing_dir(1000, 0o755, 1000), ExistingDir::Open);
        assert_eq!(existing_dir(1000, 0o710, 1000), ExistingDir::Open);
        assert_eq!(existing_dir(1000, 0o702, 1000), ExistingDir::Open);
        assert_eq!(existing_dir(1001, 0o700, 1000), ExistingDir::Foreign);
        assert_eq!(existing_dir(0, 0o1777, 1000), ExistingDir::Foreign);
    }
}
