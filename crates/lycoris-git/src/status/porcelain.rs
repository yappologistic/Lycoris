//! The status as git itself reports it: `git status --porcelain=v2 -z`, read into a
//! [`Status`].
//!
//! [`Repository::status`] computes the status in process. That read cannot start when `HEAD`
//! is on a branch whose file cannot be decoded (zero-length after a crash, or garbled): the
//! library looks the current commit up before it compares anything. git treats such a branch
//! as one with no commits yet and compares the index with nothing, so every file in the index
//! is a staged addition and the working directory is read as ever. For that case the
//! status is asked of git, which is slower (one process) but says exactly what the user's
//! terminal says.
//!
//! So is the status of a sparse checkout. The library refuses a sparse index, which holds whole
//! folders as one entry (`git sparse-checkout set --sparse-index`), and without one it passes
//! over every file outside the chosen folders, also one that is on disk and changed.
//!
//! The records (`-z`: each ends in a NUL, paths are raw bytes):
//!
//! | record | fields after the tag |
//! |---|---|
//! | `1` | `XY sub mH mI mW hH hI path` |
//! | `2` | `XY sub mH mI mW hH hI Xscore path`, then the source path as the next record |
//! | `u` | `XY sub m1 m2 m3 mW h1 h2 h3 path` |
//! | `?` | `path` (an untracked nested repository ends in `/`) |
//!
//! `X` is the staged side and `Y` the working directory side (`.` for none); `sub` is `N...`
//! or `S<c><m><u>` for a submodule. No warning about outdated stat data is produced: git does
//! not report any.

use bstr::{BString, ByteSlice as _};

use super::{Change, ConflictKind, Status, StatusEntry, SubmoduleChanges};
use crate::{GitError, Interrupt, Oid, Repository};

impl Repository {
    /// The status read by `git status`. A background read: git takes no optional locks, so
    /// the index is not refreshed. Blocks; `interrupt` stops it.
    pub(super) fn status_from_git(&self, interrupt: &Interrupt) -> Result<Status, GitError> {
        let output = self
            .git()
            .args(["status", "--porcelain=v2", "-z", "--untracked-files=all"])
            .background_read()
            .run(interrupt)?
            .ensure_success()?;
        let mut entries = parse(&output.stdout)?;
        entries.sort_by(|a, b| a.path.cmp(&b.path));
        // A file that only the index has lost is two records, `D.` and `?`: one entry here.
        entries.dedup_by(|untracked, staged| {
            let same = untracked.path == staged.path
                && untracked.worktree == Some(Change::Untracked)
                && staged.worktree.is_none();
            if same {
                staged.worktree = untracked.worktree;
            }
            same
        });
        Ok(Status {
            entries,
            warnings: Vec::new(),
        })
    }
}

/// An output git does not write: the listing is not what this parser expects.
fn malformed(what: &str) -> GitError {
    GitError::Parse {
        command: "git status --porcelain=v2 -z".to_owned(),
        detail: what.to_owned(),
    }
}

/// Parses the records of `git status --porcelain=v2 -z`, in git's order. Header records
/// (`#`) and ignored files (`!`) are skipped.
fn parse(stdout: &[u8]) -> Result<Vec<StatusEntry>, GitError> {
    let mut entries = Vec::new();
    let mut records = stdout.split(|&byte| byte == 0);
    while let Some(record) = records.next() {
        let Some((&tag, rest)) = record.split_first() else {
            continue;
        };
        let rest = rest.strip_prefix(b" ").unwrap_or(rest);
        match tag {
            b'1' => entries.push(changed_1(rest)?),
            b'2' => {
                let source = records
                    .next()
                    .filter(|source| !source.is_empty())
                    .ok_or_else(|| malformed("a rename without the path it came from"))?;
                entries.push(changed_2(rest, source)?);
            }
            b'u' => entries.push(unmerged(rest)?),
            b'?' => entries.push(StatusEntry {
                worktree: Some(Change::Untracked),
                ..unchanged(rest)
            }),
            b'#' | b'!' => {}
            _ => return Err(malformed("a record of an unknown kind")),
        }
    }
    Ok(entries)
}

/// An entry for `path` with nothing set.
fn unchanged(path: &[u8]) -> StatusEntry {
    StatusEntry {
        path: BString::from(path),
        index: None,
        index_oid: None,
        worktree: None,
        renamed_from: None,
        conflict: None,
        submodule: None,
    }
}

/// Splits a record into its first `N - 1` space-separated fields and the path (which may
/// hold spaces itself), on the stack with no heap allocation.
fn fields<const N: usize>(record: &[u8]) -> Result<[&[u8]; N], GitError> {
    let mut out = [&[][..]; N];
    let mut iter = record.splitn(N, |&byte| byte == b' ');
    for slot in &mut out {
        *slot = iter
            .next()
            .ok_or_else(|| malformed("a record with too few fields"))?;
    }
    if out.last().is_some_and(|path| !path.is_empty()) {
        Ok(out)
    } else {
        Err(malformed("a record with too few fields"))
    }
}

/// A `1` record (8 fields).
fn changed_1(record: &[u8]) -> Result<StatusEntry, GitError> {
    let [xy, sub, _, _, _, _, staged_id, path] = fields::<8>(record)?;
    changed_fields(xy, sub, staged_id, path, None)
}

/// A `2` record (9 fields, with the path it was renamed or copied from).
fn changed_2(record: &[u8], source: &[u8]) -> Result<StatusEntry, GitError> {
    let [xy, sub, _, _, _, _, staged_id, _, path] = fields::<9>(record)?;
    changed_fields(xy, sub, staged_id, path, Some(source))
}

fn changed_fields(
    xy: &[u8],
    sub: &[u8],
    staged_id: &[u8],
    path: &[u8],
    source: Option<&[u8]>,
) -> Result<StatusEntry, GitError> {
    let &[x, y] = xy else {
        return Err(malformed("a change that is not two letters"));
    };
    let index = match x {
        b'.' => None,
        b'A' => Some(Change::Added),
        b'M' => Some(Change::Modified),
        b'T' => Some(Change::TypeChanged),
        b'D' => Some(Change::Deleted),
        b'R' => Some(Change::Renamed),
        b'C' => Some(Change::Copied),
        _ => return Err(malformed("an unknown staged change")),
    };
    let worktree = match y {
        b'.' => None,
        // Intent to add (`git add -N`).
        b'A' => Some(Change::Added),
        b'M' => Some(Change::Modified),
        b'T' => Some(Change::TypeChanged),
        b'D' => Some(Change::Deleted),
        _ => return Err(malformed("an unknown working directory change")),
    };
    // Every staged change but a deletion leaves an entry in the index.
    let index_oid = match index {
        None | Some(Change::Deleted) => None,
        Some(_) => Some(object_id(staged_id)?),
    };
    Ok(StatusEntry {
        index,
        index_oid,
        worktree,
        renamed_from: source
            .filter(|_| matches!(index, Some(Change::Renamed | Change::Copied)))
            .map(BString::from),
        submodule: submodule(sub)?,
        ..unchanged(path)
    })
}

/// A `u` record: an unmerged path. Only the kind of conflict is kept.
fn unmerged(record: &[u8]) -> Result<StatusEntry, GitError> {
    let [xy, sub, _, _, _, _, _, _, _, path] = fields::<10>(record)?;
    let conflict = match xy {
        b"DD" => ConflictKind::BothDeleted,
        b"AU" => ConflictKind::AddedByUs,
        b"UD" => ConflictKind::DeletedByThem,
        b"UA" => ConflictKind::AddedByThem,
        b"DU" => ConflictKind::DeletedByUs,
        b"AA" => ConflictKind::BothAdded,
        b"UU" => ConflictKind::BothModified,
        _ => return Err(malformed("an unknown kind of conflict")),
    };
    Ok(StatusEntry {
        conflict: Some(conflict),
        submodule: submodule(sub)?,
        ..unchanged(path)
    })
}

/// The submodule field: `N...` for anything else, `S<c><m><u>` for a submodule with what
/// changed inside it.
fn submodule(field: &[u8]) -> Result<Option<SubmoduleChanges>, GitError> {
    match *field {
        [b'N', ..] => Ok(None),
        [b'S', commit, modified, untracked] => Ok(Some(SubmoduleChanges {
            commit_changed: commit == b'C',
            modified: modified == b'M',
            untracked: untracked == b'U',
        })),
        _ => Err(malformed("an unknown submodule state")),
    }
}

fn object_id(hex: &[u8]) -> Result<Oid, GitError> {
    hex.to_str()
        .ok()
        .and_then(|hex| hex.parse().ok())
        .ok_or_else(|| malformed("an object id that is not one"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391";
    const ZERO: &str = "0000000000000000000000000000000000000000";

    fn record(text: &str) -> Vec<u8> {
        let mut bytes = text.as_bytes().to_vec();
        bytes.push(0);
        bytes
    }

    #[test]
    fn a_staged_addition_with_a_change_after_it_is_read_with_the_id_it_staged() {
        let out = record(&format!(
            "1 AM N... 000000 100644 100644 {ZERO} {ID} a b.txt"
        ));
        let entries = parse(&out).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path, "a b.txt", "a path keeps its spaces");
        assert_eq!(entries[0].index, Some(Change::Added));
        assert_eq!(entries[0].index_oid, Some(ID.parse().unwrap()));
        assert_eq!(entries[0].worktree, Some(Change::Modified));
        assert_eq!(entries[0].submodule, None);
    }

    #[test]
    fn a_staged_deletion_and_an_unstaged_change_keep_no_staged_id() {
        let mut out = record(&format!("1 D. N... 100644 000000 000000 {ID} {ZERO} gone"));
        out.extend(record(&format!(
            "1 .M N... 100644 100644 100644 {ID} {ID} kept"
        )));
        let entries = parse(&out).unwrap();
        assert_eq!(entries[0].index, Some(Change::Deleted));
        assert_eq!(entries[0].index_oid, None);
        assert_eq!(entries[1].index, None);
        assert_eq!(entries[1].index_oid, None);
        assert_eq!(entries[1].worktree, Some(Change::Modified));
    }

    #[test]
    fn a_rename_takes_its_source_from_the_next_record() {
        let mut out = record(&format!(
            "2 R. N... 100644 100644 100644 {ID} {ID} R100 new name"
        ));
        out.extend(record("old name"));
        out.extend(record("? left over"));
        let entries = parse(&out).unwrap();
        assert_eq!(entries.len(), 2, "the source is not an entry of its own");
        assert_eq!(entries[0].path, "new name");
        assert_eq!(entries[0].index, Some(Change::Renamed));
        assert_eq!(entries[0].renamed_from, Some(BString::from("old name")));
        assert_eq!(entries[1].path, "left over");
        assert_eq!(entries[1].worktree, Some(Change::Untracked));
    }

    #[test]
    fn an_unmerged_path_keeps_only_its_kind_of_conflict() {
        let out = record(&format!(
            "u UD N... 100644 100644 000000 100644 {ID} {ID} {ZERO} both.txt"
        ));
        let entries = parse(&out).unwrap();
        assert_eq!(entries[0].conflict, Some(ConflictKind::DeletedByThem));
        assert_eq!((entries[0].index, entries[0].worktree), (None, None));
    }

    #[test]
    fn a_submodule_says_what_changed_inside_it() {
        let out = record(&format!("1 .M SC.U 160000 160000 160000 {ID} {ID} lib"));
        let entries = parse(&out).unwrap();
        assert_eq!(
            entries[0].submodule,
            Some(SubmoduleChanges {
                commit_changed: true,
                modified: false,
                untracked: true,
            })
        );
    }

    #[test]
    fn headers_are_skipped_and_anything_else_unknown_is_an_error() {
        let mut out = record("# branch.oid (initial)");
        out.extend(record("? new"));
        assert_eq!(parse(&out).unwrap().len(), 1);

        assert!(parse(&record("x what")).is_err());
        assert!(parse(&record("1 A. N... 000000 100644")).is_err());
        assert!(
            parse(&record(&format!(
                "2 R. N... 100644 100644 100644 {ID} {ID} R100 new"
            )))
            .is_err()
        );
    }
}
