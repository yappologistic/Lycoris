//! A commit's changed files without its patch: which paths changed and how (a tree-to-tree
//! listing, `git diff --name-status`), and, separately and only when asked, how many lines each
//! gained and lost (`git diff --numstat`).
//!
//! The History detail lists a commit's files before it shows any of them. Building the whole
//! patch for that is what made a commit touching tens of thousands of files take seconds and
//! gigabytes: [`Repository::commit_files`] reads only the two trees (and,
//! for rename detection, the blobs of added and deleted files), never writes a patch, and
//! parses one short record per file. The line counts read every changed blob, so they are a
//! second call the view makes after the list is up; a single file's patch is still
//! [`Repository::diff`] with a path filter.
//!
//! Both use the same sides and the same rename detection as [`DiffTarget::Commit`]: the first
//! parent (the empty tree for a root commit) against the commit, `--find-renames`, so the list
//! names exactly the files that diff shows, in the same order.
//!
//! A type change (a regular file becoming a symlink, say) is one record in git's listings
//! (`T`) but two files in its patch: the old file deleted, then the new one added, under the
//! same path. The list follows the patch (a [`FileStatus::Deleted`] entry, then a
//! [`FileStatus::Added`] one), so each entry is one file of the diff; its line counts are one
//! record under that path, the two files' counts added together, as git's `--numstat` gives
//! them.
//!
//! [`DiffTarget::Commit`]: crate::DiffTarget::Commit

use bstr::{BStr, BString, ByteSlice as _};
use lycoris_diff::FileStatus;

use crate::diff::EMPTY_TREE;
use crate::{GitError, Interrupt, Oid, Repository};

/// One file a commit changed, as its diff's file header would name it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ChangedFile {
    /// The path before the change; `None` for an added file.
    pub old_path: Option<BString>,
    /// The path after the change; `None` for a deleted file.
    pub new_path: Option<BString>,
    /// What happened to the file. A type change is two entries, deleted then added (module
    /// docs), as the parsed diff shows it.
    pub status: FileStatus,
    /// Rename or copy similarity in percent (0–100); `None` for other changes.
    pub similarity: Option<u8>,
}

impl ChangedFile {
    /// The path to show: the new path, or the old one for a deleted file. (git names a path
    /// in every record, so one of the two is always set.)
    pub fn path(&self) -> &BStr {
        self.new_path
            .as_ref()
            .or(self.old_path.as_ref())
            .map_or(b"".as_bstr(), |path| path.as_bstr())
    }
}

/// How many lines a changed file gained and lost.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LineCounts {
    /// A text change.
    Text {
        /// Lines added.
        added: u64,
        /// Lines removed.
        removed: u64,
    },
    /// A binary change: git counts no lines.
    Binary,
}

/// One file's line counts, by its path after the change (before it, for a deleted file): the
/// same path as [`ChangedFile::path`]. A type change's two entries share one record (module
/// docs).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FileLineCounts {
    /// The file.
    pub path: BString,
    /// Its counts.
    pub counts: LineCounts,
}

impl Repository {
    /// The files commit `oid` changed against its first parent (the empty tree for a root
    /// commit), in git's path order, without building any patch. See the module docs.
    #[tracing::instrument(skip_all, fields(repo = %self.work_dir().display(), %oid))]
    pub fn commit_files(
        &self,
        oid: Oid,
        interrupt: &Interrupt,
    ) -> Result<Vec<ChangedFile>, GitError> {
        let output = self.commit_listing(oid, "--name-status", interrupt)?;
        parse_name_status(&output)
    }

    /// The lines each file of commit `oid` gained and lost, in the same order as
    /// [`commit_files`](Self::commit_files), one record per path (a type change's two entries
    /// share one, see the module docs). Reads every changed blob, so the History detail asks
    /// for it after the list is shown; it can be cancelled with `interrupt`.
    #[tracing::instrument(skip_all, fields(repo = %self.work_dir().display(), %oid))]
    pub fn commit_line_counts(
        &self,
        oid: Oid,
        interrupt: &Interrupt,
    ) -> Result<Vec<FileLineCounts>, GitError> {
        let output = self.commit_listing(oid, "--numstat", interrupt)?;
        parse_numstat(&output)
    }

    /// `git diff <format> -z` of commit `oid` against its first parent, with the same rename
    /// detection as the commit's diff.
    fn commit_listing(
        &self,
        oid: Oid,
        format: &str,
        interrupt: &Interrupt,
    ) -> Result<Vec<u8>, GitError> {
        let parent = self.parent(oid, 0)?;
        let output = self
            .git()
            .args([
                "diff",
                "--no-color",
                "--no-ext-diff",
                "--no-textconv",
                "--submodule=short",
                format,
                "-z",
                "--find-renames",
                "--end-of-options",
            ])
            .arg(parent.as_deref().unwrap_or(EMPTY_TREE))
            .arg(oid.to_string())
            .arg("--")
            .background_read()
            .run(interrupt)?
            .ensure_success()?;
        Ok(output.stdout)
    }
}

/// An output git does not write: the listing is not what this parser expects.
fn malformed(what: &str) -> GitError {
    GitError::Parse {
        command: "git diff -z".to_owned(),
        detail: what.to_owned(),
    }
}

/// Parses `--name-status -z`: a status field (`M`, `A`, `D`, `T`, or `R`/`C` with a
/// similarity), then the path, or for a rename or copy the old and the new path, each ended by
/// NUL. A type change (`T`) becomes a deletion and an addition, as in the patch.
pub(crate) fn parse_name_status(output: &[u8]) -> Result<Vec<ChangedFile>, GitError> {
    let mut fields = output
        .split(|&byte| byte == 0)
        .filter(|field| !field.is_empty());
    let mut files = Vec::new();
    while let Some(status) = fields.next() {
        let mut path = || {
            fields
                .next()
                .map(BString::from)
                .ok_or_else(|| malformed("a status without its path"))
        };
        let similarity = || {
            status
                .get(1..)
                .and_then(|digits| digits.to_str().ok()?.parse().ok())
        };
        let file = match status.first() {
            Some(b'A') => ChangedFile {
                old_path: None,
                new_path: Some(path()?),
                status: FileStatus::Added,
                similarity: None,
            },
            Some(b'D') => ChangedFile {
                old_path: Some(path()?),
                new_path: None,
                status: FileStatus::Deleted,
                similarity: None,
            },
            Some(b'M') => {
                let path = path()?;
                ChangedFile {
                    old_path: Some(path.clone()),
                    new_path: Some(path),
                    status: FileStatus::Modified,
                    similarity: None,
                }
            }
            Some(b'T') => {
                let path = path()?;
                files.push(ChangedFile {
                    old_path: Some(path.clone()),
                    new_path: None,
                    status: FileStatus::Deleted,
                    similarity: None,
                });
                ChangedFile {
                    old_path: None,
                    new_path: Some(path),
                    status: FileStatus::Added,
                    similarity: None,
                }
            }
            Some(kind @ (b'R' | b'C')) => ChangedFile {
                old_path: Some(path()?),
                new_path: Some(path()?),
                status: if *kind == b'R' {
                    FileStatus::Renamed
                } else {
                    FileStatus::Copied
                },
                similarity: similarity(),
            },
            _ => {
                return Err(malformed(&format!(
                    "status {:?}",
                    status.as_bstr().to_str_lossy()
                )));
            }
        };
        files.push(file);
    }
    Ok(files)
}

/// Parses `--numstat -z`: `<added>\t<removed>\t<path>` NUL, or for a rename or copy
/// `<added>\t<removed>\t` NUL `<old>` NUL `<new>` NUL; a binary file counts `-\t-`.
pub(crate) fn parse_numstat(output: &[u8]) -> Result<Vec<FileLineCounts>, GitError> {
    let mut fields = output.split(|&byte| byte == 0);
    let mut files = Vec::new();
    while let Some(record) = fields.next() {
        if record.is_empty() {
            continue;
        }
        let mut columns = record.splitn(3, |&byte| byte == b'\t');
        let (Some(added), Some(removed), Some(path)) =
            (columns.next(), columns.next(), columns.next())
        else {
            return Err(malformed("a numstat record without three columns"));
        };
        let path = if path.is_empty() {
            // A rename or copy: the old path, then the new one.
            fields
                .next()
                .and_then(|_old| fields.next())
                .ok_or_else(|| malformed("a rename without its paths"))?
        } else {
            path
        };
        let counts = match (added, removed) {
            (b"-", b"-") => LineCounts::Binary,
            _ => LineCounts::Text {
                added: count(added)?,
                removed: count(removed)?,
            },
        };
        files.push(FileLineCounts {
            path: BString::from(path),
            counts,
        });
    }
    Ok(files)
}

fn count(column: &[u8]) -> Result<u64, GitError> {
    column
        .to_str()
        .ok()
        .and_then(|digits| digits.parse().ok())
        .ok_or_else(|| malformed("a line count that is not a number"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_status_records_keep_both_paths_of_a_rename() {
        let output =
            b"M\0src/lib.rs\0R087\0old name.txt\0new\tname.txt\0A\0added\0D\0gone\0T\0link\0";
        let files = parse_name_status(output).unwrap();
        let summary: Vec<_> = files
            .iter()
            .map(|file| (file.status, file.path().to_string(), file.similarity))
            .collect();
        assert_eq!(
            summary,
            [
                (FileStatus::Modified, "src/lib.rs".to_owned(), None),
                (FileStatus::Renamed, "new\tname.txt".to_owned(), Some(87)),
                (FileStatus::Added, "added".to_owned(), None),
                (FileStatus::Deleted, "gone".to_owned(), None),
                (FileStatus::Deleted, "link".to_owned(), None),
                (FileStatus::Added, "link".to_owned(), None),
            ]
        );
        assert_eq!(files[1].old_path, Some(BString::from("old name.txt")));
    }

    #[test]
    fn a_truncated_or_unknown_record_is_an_error_not_a_guess() {
        assert!(parse_name_status(b"M\0").is_err());
        assert!(parse_name_status(b"R100\0old\0").is_err());
        assert!(parse_name_status(b"Z\0path\0").is_err());
        assert!(parse_numstat(b"3\t1\0").is_err());
        assert!(parse_numstat(b"x\t1\tpath\0").is_err());
    }

    #[test]
    fn numstat_counts_text_binary_and_renamed_files() {
        let output = b"3\t1\tsrc/lib.rs\0-\t-\tlogo.png\0 0\t2\t\0old\0new\0";
        let output = output.replace(b" ", b"");
        let files = parse_numstat(&output).unwrap();
        assert_eq!(
            files,
            [
                FileLineCounts {
                    path: "src/lib.rs".into(),
                    counts: LineCounts::Text {
                        added: 3,
                        removed: 1
                    }
                },
                FileLineCounts {
                    path: "logo.png".into(),
                    counts: LineCounts::Binary
                },
                FileLineCounts {
                    path: "new".into(),
                    counts: LineCounts::Text {
                        added: 0,
                        removed: 2
                    }
                },
            ]
        );
    }
}
