//! Where the Files tab's files and diffs come from.
//!
//! - **GitHub** ([`entries_from_rest`], [`rest_file_diff`]): the REST listing, with each
//!   file's patch parsed into a [`FileDiff`] when it is shown. A file without a patch is a
//!   binary file or a diff too large for GitHub to show ([`RestDiff`]).
//! - **The local clone** ([`resolve`], [`entries_from_files`], [`with_line_counts`]): when the
//!   pull request's base repository is the active repository, the clone lists the picked
//!   commits' files (`git diff --name-status`, no patch built), counts their lines after
//!   (`--numstat`), and the tab reads each file's patch alone when it is shown, through the
//!   repository model's diff cache. A pull request of thousands of files never builds or
//!   holds its whole diff. [`resolve`] turns a [`CommitRange`] into the diff to ask for, and
//!   says when the head must be fetched first (`refs/lycoris/pr/<n>`).
//!
//! Everything here is plain data or blocking git calls; the tab runs it off the UI thread.

use std::collections::HashMap;
use std::sync::Arc;

use bstr::{BString, ByteSlice as _};
use lycoris_diff::{Content, FileDiff, FileStatus};
use lycoris_git::{ChangedFile, FileLineCounts, GitError, LineCounts, Oid, Repository};
use lycoris_github::{FileChange, PullFile, PullFiles};

use super::CommitRange;
use super::tree::FileEntry;

/// The tab's entries from GitHub's listing, in its order.
pub(crate) fn entries_from_rest(files: &PullFiles) -> Vec<FileEntry> {
    files
        .files
        .iter()
        .map(|file| FileEntry {
            path: file.path.clone(),
            previous_path: file.previous_path.clone(),
            change: file.status,
            additions: file.additions,
            deletions: file.deletions,
        })
        .collect()
}

/// The tab's entries from the clone's file list (`git diff --name-status` of the range, or
/// of one commit), in git's order, without any patch: every count is zero until
/// [`with_line_counts`] fills them in.
pub(crate) fn entries_from_files(files: &[ChangedFile]) -> Vec<FileEntry> {
    files
        .iter()
        .map(|file| FileEntry {
            path: file.path().to_str_lossy().into_owned(),
            previous_path: match file.status {
                FileStatus::Renamed | FileStatus::Copied => file
                    .old_path
                    .as_ref()
                    .map(|old| old.to_str_lossy().into_owned()),
                _ => None,
            },
            change: match file.status {
                FileStatus::Added => FileChange::Added,
                FileStatus::Deleted => FileChange::Removed,
                FileStatus::Modified => FileChange::Modified,
                FileStatus::Renamed => FileChange::Renamed,
                FileStatus::Copied => FileChange::Copied,
            },
            additions: 0,
            deletions: 0,
        })
        .collect()
}

/// `entries` with the lines git counted for them (`git diff --numstat`), matched by path. A
/// type change is two entries sharing one record: the first takes it. A binary file counts
/// no lines.
pub(crate) fn with_line_counts(entries: &[FileEntry], counts: &[FileLineCounts]) -> Vec<FileEntry> {
    let mut by_path: HashMap<&[u8], LineCounts> = counts
        .iter()
        .map(|file| (file.path.as_slice(), file.counts))
        .collect();
    entries
        .iter()
        .map(|entry| {
            let mut entry = entry.clone();
            if let Some(LineCounts::Text { added, removed }) = by_path.remove(entry.path.as_bytes())
            {
                entry.additions = added;
                entry.deletions = removed;
            }
            entry
        })
        .collect()
}

/// What GitHub's listing has for one file's diff.
#[derive(Clone, Debug)]
pub(crate) enum RestDiff {
    /// The patch, parsed.
    Diff(Arc<FileDiff>),
    /// GitHub sent no patch for a file with changed lines: the diff is too large to show.
    TooLarge,
}

/// `file`'s diff from its patch, with its paths and status from the listing (a patch carries
/// neither). A file with no patch and no counted lines is a binary file or a pure rename.
pub(crate) fn rest_file_diff(file: &PullFile) -> RestDiff {
    let status = match file.status {
        FileChange::Added => FileStatus::Added,
        FileChange::Removed => FileStatus::Deleted,
        FileChange::Renamed => FileStatus::Renamed,
        FileChange::Copied => FileStatus::Copied,
        FileChange::Modified
        | FileChange::Changed
        | FileChange::Unchanged
        | FileChange::Unknown => FileStatus::Modified,
    };
    let content = match &file.patch {
        Some(patch) => lycoris_diff::parse(patch.as_bytes())
            .files
            .into_iter()
            .next()
            .map_or(Content::Text(Vec::new()), |parsed| parsed.content),
        None if file.additions + file.deletions > 0 => return RestDiff::TooLarge,
        None if status == FileStatus::Renamed => Content::Text(Vec::new()),
        None => Content::Binary {
            old_size: None,
            new_size: None,
        },
    };
    let path = Some(BString::from(file.path.as_str()));
    let old_path = file
        .previous_path
        .as_deref()
        .map(BString::from)
        .or_else(|| path.clone());
    RestDiff::Diff(Arc::new(FileDiff {
        old_path: (status != FileStatus::Added).then_some(old_path).flatten(),
        new_path: (status != FileStatus::Deleted).then_some(path).flatten(),
        status,
        old_mode: None,
        new_mode: None,
        similarity: None,
        content,
    }))
}

/// The pull request as the clone sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LocalPull {
    /// The head commit GitHub reports.
    pub(crate) head: String,
    /// The base commit GitHub compares the head with (`baseRefOid`); empty when unknown.
    /// Never the clone's remote-tracking ref, which can be behind a base the head merged in.
    pub(crate) base: String,
}

/// The diff git is asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum LocalDiff {
    /// One commit against its first parent.
    Commit(Oid),
    /// One commit against another.
    Range {
        /// The old side.
        from: Oid,
        /// The new side.
        to: Oid,
    },
}

/// What [`resolve`] found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Resolved {
    /// Ask for this diff.
    Ready(LocalDiff),
    /// The head commit (or, for all commits, the base commit) is not in the clone: fetch the
    /// pull request and its base branch first.
    NeedsFetch,
    /// The clone cannot show this (the base branch or a picked commit is unknown); GitHub's
    /// listing stands.
    Unavailable,
}

/// Turns `range` into the diff to ask git for, in `repository`, for `pull`: all commits are
/// the head against its merge base with GitHub's base commit (what GitHub shows), one commit
/// is the range from its parent to it (the commit alone for a root commit), a range runs from
/// the parent of its first commit to its last, and "since" runs from that commit to the head.
/// Blocks.
pub(crate) fn resolve(
    repository: &Repository,
    pull: &LocalPull,
    range: &CommitRange,
) -> Result<Resolved, GitError> {
    let Ok(head) = pull.head.parse::<Oid>() else {
        return Ok(Resolved::Unavailable);
    };
    if !repository
        .commits_exist(&[pull.head.as_str()])?
        .first()
        .copied()
        .unwrap_or(false)
    {
        return Ok(Resolved::NeedsFetch);
    }
    let commit = |oid: &str| -> Result<Option<Oid>, GitError> {
        let Ok(parsed) = oid.parse::<Oid>() else {
            return Ok(None);
        };
        let exists = repository
            .commits_exist(&[oid])?
            .first()
            .copied()
            .unwrap_or(false);
        Ok(exists.then_some(parsed))
    };
    Ok(match range {
        CommitRange::All => {
            // A body cached before the base commit was read: GitHub's listing stands.
            if pull.base.parse::<Oid>().is_err() {
                return Ok(Resolved::Unavailable);
            }
            let Some(base) = commit(&pull.base)? else {
                return Ok(Resolved::NeedsFetch);
            };
            match repository.merge_base(base, head)? {
                Some(from) => Resolved::Ready(LocalDiff::Range { from, to: head }),
                None => Resolved::Unavailable,
            }
        }
        // Against its parent as a range, so the list and every file's diff share one read
        // of the diff cache; a root commit has no parent to name.
        CommitRange::One(oid) => match commit(oid)? {
            Some(to) => match repository.resolve_commit(&format!("{oid}^"))? {
                Some(from) => Resolved::Ready(LocalDiff::Range { from, to }),
                None => Resolved::Ready(LocalDiff::Commit(to)),
            },
            None => Resolved::Unavailable,
        },
        CommitRange::Range { first, last } => {
            let (Some(_), Some(to)) = (commit(first)?, commit(last)?) else {
                return Ok(Resolved::Unavailable);
            };
            match repository.resolve_commit(&format!("{first}^"))? {
                Some(from) => Resolved::Ready(LocalDiff::Range { from, to }),
                // The first commit is a root commit: only the last one can be shown alone.
                None => Resolved::Unavailable,
            }
        }
        CommitRange::Since(oid) => match commit(oid)? {
            Some(from) => Resolved::Ready(LocalDiff::Range { from, to: head }),
            None => Resolved::Unavailable,
        },
    })
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::time::{Duration, Instant};

    use super::super::tree;
    use super::*;

    /// All commits are diffed from the merge base with GitHub's base commit: one the clone
    /// lacks is fetched first, and an unknown one (a body cached before it was read) leaves
    /// GitHub's listing.
    #[test]
    fn all_commits_need_githubs_base_commit() {
        let repo = lycoris_testkit::TestRepo::script(
            "write a.txt one\ncommit First\nswitch -c feature\nwrite b.txt two\ncommit Add b",
        );
        let repository = Repository::discover_with(
            repo.path(),
            lycoris_git::RepositoryOptions {
                env: lycoris_git::GitEnv::hermetic(repo.home()),
                ..lycoris_git::RepositoryOptions::default()
            },
        )
        .unwrap();
        let base = repo.rev_parse("main");
        let head = repo.rev_parse("feature");
        let resolved = |base: &str| {
            let pull = LocalPull {
                head: head.clone(),
                base: base.to_owned(),
            };
            resolve(&repository, &pull, &CommitRange::All).unwrap()
        };
        assert_eq!(
            resolved(&base),
            Resolved::Ready(LocalDiff::Range {
                from: base.parse().unwrap(),
                to: head.parse().unwrap(),
            })
        );
        assert_eq!(
            resolved("2222222222222222222222222222222222222222"),
            Resolved::NeedsFetch,
            "a base commit the clone lacks is fetched"
        );
        assert_eq!(resolved(""), Resolved::Unavailable, "no base commit known");
    }

    fn file(status: FileChange, patch: Option<&str>, additions: u64) -> PullFile {
        PullFile {
            path: "src/new.rs".to_owned(),
            previous_path: (status == FileChange::Renamed).then(|| "src/old.rs".to_owned()),
            status,
            additions,
            deletions: 0,
            patch: patch.map(str::to_owned),
            sha: None,
        }
    }

    #[test]
    fn a_patch_takes_the_listings_paths_and_status() {
        let RestDiff::Diff(diff) =
            rest_file_diff(&file(FileChange::Renamed, Some("@@ -1 +1 @@\n-a\n+b"), 1))
        else {
            panic!("a patch is a diff");
        };
        assert_eq!(diff.status, FileStatus::Renamed);
        assert_eq!(diff.old_path, Some(BString::from("src/old.rs")));
        assert_eq!(diff.new_path, Some(BString::from("src/new.rs")));
        let Content::Text(hunks) = &diff.content else {
            panic!("a text patch");
        };
        assert_eq!(hunks[0].lines.len(), 2);
    }

    #[test]
    fn a_missing_patch_is_binary_a_rename_or_too_large() {
        assert!(matches!(
            rest_file_diff(&file(FileChange::Modified, None, 0)),
            RestDiff::Diff(diff) if matches!(diff.content, Content::Binary { .. })
        ));
        assert!(matches!(
            rest_file_diff(&file(FileChange::Renamed, None, 0)),
            RestDiff::Diff(diff) if diff.content == Content::Text(Vec::new())
        ));
        assert!(matches!(
            rest_file_diff(&file(FileChange::Modified, None, 4)),
            RestDiff::TooLarge
        ));
    }

    fn changed(status: FileStatus, old: Option<&str>, new: Option<&str>) -> ChangedFile {
        ChangedFile {
            old_path: old.map(BString::from),
            new_path: new.map(BString::from),
            status,
            similarity: None,
        }
    }

    fn counted(path: &str, counts: LineCounts) -> FileLineCounts {
        FileLineCounts {
            path: BString::from(path),
            counts,
        }
    }

    /// The clone's list names each file by its new path (its old one when deleted), keeps a
    /// rename's old path for the per-file read, and takes git's counts by path: a binary file
    /// counts nothing, and of a type change's two entries only the first takes the record.
    #[test]
    fn the_clones_list_takes_its_counts_by_path() {
        let entries = entries_from_files(&[
            changed(FileStatus::Renamed, Some("src/old.rs"), Some("src/new.rs")),
            changed(FileStatus::Deleted, Some("gone.txt"), None),
            changed(FileStatus::Modified, Some("logo.png"), Some("logo.png")),
            changed(FileStatus::Deleted, Some("link"), None),
            changed(FileStatus::Added, None, Some("link")),
        ]);
        let text = |added, removed| LineCounts::Text { added, removed };
        let entries = with_line_counts(
            &entries,
            &[
                counted("src/new.rs", text(3, 1)),
                counted("gone.txt", text(0, 9)),
                counted("logo.png", LineCounts::Binary),
                counted("link", text(4, 1)),
            ],
        );
        let summary: Vec<(&str, Option<&str>, FileChange, u64, u64)> = entries
            .iter()
            .map(|entry| {
                (
                    entry.path.as_str(),
                    entry.previous_path.as_deref(),
                    entry.change,
                    entry.additions,
                    entry.deletions,
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                ("src/new.rs", Some("src/old.rs"), FileChange::Renamed, 3, 1),
                ("gone.txt", None, FileChange::Removed, 0, 9),
                ("logo.png", None, FileChange::Modified, 0, 0),
                ("link", None, FileChange::Removed, 4, 1),
                ("link", None, FileChange::Added, 0, 0),
            ]
        );
    }

    fn median(mut samples: Vec<Duration>) -> Duration {
        samples.sort_unstable();
        samples[samples.len() / 2]
    }

    /// What the Files tab does off the UI thread before its first frame over the clone, once
    /// git listed the files: the entries built, the tree's rows and the file order, a filter,
    /// and the counts merged in when they come. Over a synthetic list of 30,000 files (more
    /// than the largest commit of a busy repository). Prints medians of five runs:
    ///
    /// ```sh
    /// cargo nextest run -p lycoris-app --run-ignored only -E 'test(pull_files_timing)' \
    ///     --no-capture
    /// ```
    #[test]
    #[ignore = "prints timings"]
    fn pull_files_timing() {
        let files: Vec<ChangedFile> = (0..30_000)
            .map(|file| {
                let path = format!("packages/part_{:02}/src/file_{file:05}.ts", file % 40);
                changed(FileStatus::Added, None, Some(&path))
            })
            .collect();
        let counts: Vec<FileLineCounts> = files
            .iter()
            .map(|file| {
                counted(
                    &file.path().to_str_lossy(),
                    LineCounts::Text {
                        added: 20,
                        removed: 0,
                    },
                )
            })
            .collect();
        let (mut entries_time, mut rows_time, mut filter_time, mut counts_time) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let mut sizes = (0, 0);
        for _ in 0..5 {
            let start = Instant::now();
            let entries = entries_from_files(&files);
            entries_time.push(start.elapsed());
            let start = Instant::now();
            let rows = tree::rows(&entries, "", &HashSet::new());
            let order = tree::file_order(&entries);
            rows_time.push(start.elapsed());
            let start = Instant::now();
            let filtered = tree::rows(&entries, "src", &HashSet::new());
            filter_time.push(start.elapsed());
            let start = Instant::now();
            let entries = with_line_counts(&entries, &counts);
            counts_time.push(start.elapsed());
            assert_eq!(order.len(), entries.len());
            assert!(filtered.len() <= rows.len());
            assert!(entries.iter().all(|entry| entry.additions == 20));
            sizes = (entries.len(), rows.len());
        }
        println!(
            "pull files: {} files, {} rows | entries {:?} | rows + order {:?} | filter {:?} | counts {:?}",
            sizes.0,
            sizes.1,
            median(entries_time),
            median(rows_time),
            median(filter_time),
            median(counts_time),
        );
    }
}
