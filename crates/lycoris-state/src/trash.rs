//! Moving a folder to the freedesktop trash ("Move to trash…" for
//! a repository).
//!
//! The [trash specification] keeps each trashed item in `Trash/files/<name>`
//! next to a `Trash/info/<name>.trashinfo` that records where it came from
//! and when it left, which is what lets a file manager put it back. The info
//! file is created first with `create_new`, so it doubles as the claim on
//! `<name>`: two moves can never pick the same name.
//!
//! Only the home trash (`$XDG_DATA_HOME/Trash`) is used; the caller passes
//! its root. A folder on another file system can't be renamed into it, and
//! the move fails with an error instead of copying a whole repository across
//! devices.
//!
//! [trash specification]: https://specifications.freedesktop.org/trash-spec/latest/

use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use chrono::NaiveDateTime;

/// Moves `path` into the trash at `trash` and records it as deleted at
/// `deleted_at` (local time, as the specification asks). Returns where the
/// item now lives.
///
/// `path` must be absolute. A name already taken in the trash gets a
/// counter (`widgets 2`, `widgets 3`, …). On failure nothing is left behind
/// in the trash and `path` is untouched.
pub fn move_to_trash(path: &Path, trash: &Path, deleted_at: NaiveDateTime) -> io::Result<PathBuf> {
    if !path.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "only an absolute path can be trashed",
        ));
    }
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the path has no usable folder name",
        ));
    };
    // Fail before claiming a name, so a missing folder leaves no info file.
    fs::symlink_metadata(path)?;
    let files = trash.join("files");
    let info = trash.join("info");
    fs::create_dir_all(&files)?;
    fs::create_dir_all(&info)?;

    let record = format!(
        "[Trash Info]\nPath={}\nDeletionDate={}\n",
        percent_encode(path),
        deleted_at.format("%Y-%m-%dT%H:%M:%S"),
    );
    for counter in 1u32.. {
        let candidate = match counter {
            1 => name.to_owned(),
            n => format!("{name} {n}"),
        };
        let target = files.join(&candidate);
        if fs::symlink_metadata(&target).is_ok() {
            continue;
        }
        let info_path = info.join(format!("{candidate}.trashinfo"));
        let mut claim = match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&info_path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        };
        let moved = claim
            .write_all(record.as_bytes())
            .and_then(|()| fs::rename(path, &target));
        return match moved {
            Ok(()) => Ok(target),
            Err(error) => {
                // Best effort: the claim means nothing without the item.
                let _ = fs::remove_file(&info_path);
                Err(error)
            }
        };
    }
    Err(io::Error::other("no free name in the trash"))
}

/// Percent-encodes a path for the `Path=` key: every byte but the RFC 3986
/// unreserved characters and `/`.
fn percent_encode(path: &Path) -> String {
    let mut encoded = String::new();
    for &byte in path.as_os_str().as_encoded_bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~/".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn noon() -> NaiveDateTime {
        NaiveDate::from_ymd_opt(2026, 12, 18)
            .and_then(|day| day.and_hms_opt(12, 30, 5))
            .unwrap()
    }

    fn folder(root: &Path, name: &str) -> PathBuf {
        let path = root.join(name);
        fs::create_dir_all(path.join(".git")).unwrap();
        fs::write(path.join("README.md"), "hello").unwrap();
        path
    }

    #[test]
    fn a_folder_moves_into_files_with_a_record_of_where_it_came_from() {
        let root = tempfile::tempdir().unwrap();
        let trash = root.path().join("Trash");
        let repo = folder(root.path(), "my widgets");

        let moved = move_to_trash(&repo, &trash, noon()).unwrap();

        assert_eq!(moved, trash.join("files/my widgets"));
        assert!(!repo.exists(), "the folder left its place");
        assert_eq!(
            fs::read_to_string(moved.join("README.md")).unwrap(),
            "hello"
        );
        assert!(moved.join(".git").is_dir());
        let record = fs::read_to_string(trash.join("info/my widgets.trashinfo")).unwrap();
        let expected_path = format!("{}/my%20widgets", root.path().display());
        assert_eq!(
            record,
            format!("[Trash Info]\nPath={expected_path}\nDeletionDate=2026-12-18T12:30:05\n"),
        );
    }

    #[test]
    fn a_name_already_in_the_trash_gets_a_counter() {
        let root = tempfile::tempdir().unwrap();
        let trash = root.path().join("Trash");
        let first = folder(&root.path().join("a"), "widgets");
        let second = folder(&root.path().join("b"), "widgets");
        let third = folder(&root.path().join("c"), "widgets");

        move_to_trash(&first, &trash, noon()).unwrap();
        let moved = move_to_trash(&second, &trash, noon()).unwrap();
        let again = move_to_trash(&third, &trash, noon()).unwrap();

        assert_eq!(moved, trash.join("files/widgets 2"));
        assert_eq!(again, trash.join("files/widgets 3"));
        let record = fs::read_to_string(trash.join("info/widgets 2.trashinfo")).unwrap();
        assert!(record.contains("/b/widgets\n"), "{record}");
    }

    #[test]
    fn a_missing_folder_leaves_nothing_in_the_trash() {
        let root = tempfile::tempdir().unwrap();
        let trash = root.path().join("Trash");

        let error = move_to_trash(&root.path().join("gone"), &trash, noon()).unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert!(!trash.join("info/gone.trashinfo").exists());
    }

    #[test]
    fn a_relative_path_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let error = move_to_trash(Path::new("widgets"), root.path(), noon()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn the_path_key_keeps_slashes_and_encodes_everything_else() {
        assert_eq!(
            percent_encode(Path::new("/home/ada/a b/é#%")),
            "/home/ada/a%20b/%C3%A9%23%25",
        );
    }
}
