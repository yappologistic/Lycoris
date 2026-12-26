//! Resolving conflicted paths, detecting leftover conflict markers, and
//! naming the two sides of a conflict by branch.
//!
//! During a merge, cherry-pick or revert "ours" is the current branch and "theirs" the commit
//! coming in. During a rebase it is the other way round from the user's point of view: "ours"
//! is the branch being rebased onto and "theirs" the user's own commit being replayed.
//! [`Resolution`] keeps git's meaning (stage 2 and stage 3 of the index), and
//! [`Repository::conflict_sides`] names each side so the UI never shows the words ours/theirs.

mod text;
mod version;

use std::path::Component;

use bstr::{BStr, BString, ByteSlice as _};

use crate::{BranchKind, GitCommand, GitError, Head, Interrupt, Oid, Operation, Repository};

pub use text::{BlockChoice, BlockSide, ConflictBlock, ConflictText, marker_blocks};

/// How to resolve one conflicted path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resolution {
    /// Take git's "ours" side (index stage 2) for the whole file, or delete the path if that
    /// side deleted it.
    Ours,
    /// Take git's "theirs" side (index stage 3), or delete the path if that side deleted it.
    Theirs,
    /// Stage the working tree as it is (after editing out the markers); a missing file is
    /// staged as deleted.
    MarkResolved,
    /// Delete the path from the index and the working tree.
    Delete,
}

/// The two sides of the conflicts of the operation in progress, as the UI names them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConflictSides {
    /// git's "ours" side (index stage 2, [`Resolution::Ours`]).
    pub ours: ConflictSide,
    /// git's "theirs" side (index stage 3, [`Resolution::Theirs`]).
    pub theirs: ConflictSide,
}

/// One side of a conflict.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConflictSide {
    /// A branch name when one points at the side's commit (the branch being rebased for a
    /// rebase's "theirs"), otherwise the abbreviated commit id.
    pub label: BString,
    /// The side's commit, when git records it.
    pub commit: Option<Oid>,
}

/// What changed in the working tree since git stopped on conflicts: what aborting the
/// operation would throw away, from [`Repository::resolution_work`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolutionWork {
    /// The tracked files are as git left them when it stopped; aborting loses nothing.
    Untouched,
    /// These tracked files differ from what git left: resolutions (or other edits) that
    /// aborting discards.
    Changed {
        /// The paths, as `git diff --name-only` lists them.
        paths: Vec<BString>,
    },
    /// git left nothing to compare with (no `AUTO_MERGE`): the operation stopped without
    /// merging anything (an `edit` or failed `exec` step of a rebase) or with a merge strategy other than
    /// `ort`. The caller falls back on what it saw happen.
    Unknown,
}

/// What [`Repository::read_conflict`] found at a conflicted path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConflictRead {
    /// A text file, split into its conflict blocks (none when the markers were edited out).
    Text(ConflictText),
    /// The path has no unmerged index entries: it was resolved meanwhile.
    NotConflicted,
    /// No regular file is at the path: a side deleted it, or it is a symbolic link or a
    /// submodule. Those conflicts are resolved by choosing a side, not by editing.
    NoFile,
    /// The file holds a NUL byte: git merged it as binary and wrote no blocks.
    Binary,
    /// The file is larger than [`MAX_EDITABLE_BYTES`].
    TooLarge {
        /// Its size in bytes.
        size: u64,
    },
}

/// What [`Repository::save_resolution`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveOutcome {
    /// The file holds the resolved text and is staged; the path is no longer conflicted.
    Saved,
    /// The file is not what the caller read: it was changed since (outside the app). Nothing
    /// was written.
    ChangedOnDisk,
    /// The path has no unmerged entries any more (resolved meanwhile). Nothing was written.
    NotConflicted,
}

/// The largest conflicted file the editor reads, in bytes. A conflicted file is source text
/// someone resolves by hand; anything larger opens in the external tool or editor instead.
pub const MAX_EDITABLE_BYTES: u64 = 16 * 1024 * 1024;

/// The default length of git's conflict markers (`<<<<<<<`).
const DEFAULT_MARKER_SIZE: usize = 7;

/// Length of the abbreviated ids used as labels.
const SHORT_ID: usize = 7;

/// The index mode of a submodule (gitlink) entry.
const GITLINK_MODE: &[u8] = b"160000";

/// One entry of the index for a path, from `git ls-files --stage`.
#[derive(Debug)]
struct StageEntry {
    mode: BString,
    oid: BString,
    stage: u8,
}

impl Repository {
    /// Compares the working tree with `AUTO_MERGE`, the tree git's `ort` strategy wrote to
    /// it when the merge, rebase step, cherry-pick or revert stopped (`git diff
    /// AUTO_MERGE`, "changes you've made so far to resolve textual conflicts"). It reads the
    /// files themselves, so it holds across restarts, unlike counting conflicts as they get
    /// resolved.
    ///
    /// git 2.42 and later remove `AUTO_MERGE` when the operation moves on; an older git may
    /// leave one from an earlier stop, which shows up as [`ResolutionWork::Changed`]: the
    /// error is on the side of asking. A background read; `interrupt` stops it. Blocks.
    pub fn resolution_work(&self, interrupt: &Interrupt) -> Result<ResolutionWork, GitError> {
        let tree = self
            .git()
            .args([
                "rev-parse",
                "--verify",
                "--quiet",
                "--end-of-options",
                "AUTO_MERGE^{tree}",
            ])
            .background_read()
            .run(interrupt)?;
        if !tree.success() {
            return Ok(ResolutionWork::Unknown);
        }
        let tree = tree.stdout.trim_ascii().to_str_lossy().into_owned();
        let output = self
            .git()
            .args(["diff", "--name-only", "-z", "--no-renames", "--no-ext-diff"])
            .arg(tree)
            .arg("--")
            .background_read()
            .run(interrupt)?
            .ensure_success()?;
        let paths: Vec<BString> = output
            .stdout
            .split_str("\0")
            .filter(|path| !path.is_empty())
            .map(BString::from)
            .collect();
        Ok(if paths.is_empty() {
            ResolutionWork::Untouched
        } else {
            ResolutionWork::Changed { paths }
        })
    }

    /// Resolves the conflicted `path` (relative to the working directory) as `resolution`
    /// says, giving the index git's own commands give (`checkout --ours|--theirs` then `add`,
    /// `rm`, `add`). A submodule takes the chosen side's commit. Paths are literal (no glob
    /// patterns), and may lie outside a sparse checkout (`--sparse`): a merge writes a conflicted
    /// file to disk there too. A path without unmerged entries is refused ([`GitError::NotFound`]) rather
    /// than touched.
    ///
    /// Not destructive by itself: the operation's oplog entry was recorded when it started, and
    /// [`Repository::abort_operation`] undoes every resolution.
    pub fn resolve(&self, path: &BStr, resolution: Resolution) -> Result<(), GitError> {
        let stages = self.unmerged_stages(path)?;
        if stages.is_empty() {
            return Err(GitError::NotFound {
                what: format!("a conflict at {path}"),
            });
        }
        let side = match resolution {
            Resolution::Ours => 2,
            Resolution::Theirs => 3,
            Resolution::MarkResolved => {
                if self.is_sparse_checkout() && self.is_gone(path) {
                    // `git add` cannot, outside the chosen folders.
                    return self.stage_deletions(&[path.to_owned()]);
                }
                return self.run_literal(&["add", "--sparse", "--"], path);
            }
            Resolution::Delete => {
                return self.run_literal(&["rm", "--sparse", "--quiet", "--"], path);
            }
        };
        let Some(entry) = stages.iter().find(|entry| entry.stage == side) else {
            // That side deleted the path.
            return self.run_literal(&["rm", "--sparse", "--quiet", "--"], path);
        };
        if entry.mode == GITLINK_MODE {
            // `checkout --ours` cannot write a submodule; set the commit in the index directly.
            return self.run_literal(
                &[
                    "update-index",
                    "--cacheinfo",
                    &entry.mode.to_str_lossy(),
                    &entry.oid.to_str_lossy(),
                ],
                path,
            );
        }
        let flag = if side == 2 { "--ours" } else { "--theirs" };
        self.run_literal(&["checkout", flag, "--"], path)?;
        self.run_literal(&["add", "--sparse", "--"], path)
    }

    /// Whether the working-tree file at `path` still contains a conflict block: a start
    /// marker, a separator and an end marker, in that order, each a whole marker at the start
    /// of a line. The marker length follows the `conflict-marker-size` attribute (default 7).
    /// A missing file has none.
    pub fn has_conflict_markers(&self, path: &BStr) -> Result<bool, GitError> {
        let full = self.contained_path(path)?;
        let size = self.marker_size(path)?;
        file_has_conflict_block(&full, size)
    }

    /// Reads the conflicted file at `path` for the conflict editor: its blocks (with the
    /// marker length of the path's `conflict-marker-size` attribute) and whether git's
    /// "ours" and "theirs" versions end without a newline (from index stages 2 and 3, see
    /// [`ConflictText`]). Expected states are [`ConflictRead`] variants. A background read.
    /// Blocks.
    pub fn read_conflict(&self, path: &BStr) -> Result<ConflictRead, GitError> {
        let stages = self.unmerged_stages(path)?;
        if stages.is_empty() {
            return Ok(ConflictRead::NotConflicted);
        }
        let full = self.contained_path(path)?;
        let contents = match read_regular_file(&full, MAX_EDITABLE_BYTES)? {
            RegularFile::Missing => return Ok(ConflictRead::NoFile),
            RegularFile::TooLarge(size) => return Ok(ConflictRead::TooLarge { size }),
            RegularFile::Read(contents) => contents,
        };
        if contents.contains(&0) {
            return Ok(ConflictRead::Binary);
        }
        let size = self.marker_size(path)?;
        let repo = self.gix();
        // The versions git merged (base, ours, theirs): they say which side lacks a final
        // newline and settle a block holding a marker-like line. A submodule side (a gitlink)
        // has no text to read.
        let stage = |stage: u8| -> Result<Option<Vec<u8>>, GitError> {
            let Some(entry) = stages
                .iter()
                .find(|entry| entry.stage == stage && entry.mode != GITLINK_MODE)
            else {
                return Ok(None);
            };
            let oid = gix::ObjectId::from_hex(&entry.oid).map_err(|error| {
                GitError::gix(format!("cannot read the index entry of {path}"), error)
            })?;
            let blob = repo
                .find_blob(oid)
                .map_err(|error| GitError::gix(format!("cannot read a side of {path}"), error))?;
            Ok(Some(blob.detach().data))
        };
        let (base, ours, theirs) = (stage(1)?, stage(2)?, stage(3)?);
        let missing_newline = |side: &Option<Vec<u8>>| {
            side.as_ref()
                .and_then(|data| data.last())
                .is_some_and(|&byte| byte != b'\n')
        };
        let text = ConflictText::parse(contents, size)
            .with_missing_final_newline(missing_newline(&ours), missing_newline(&theirs))
            .with_sides(base.as_deref(), ours.as_deref(), theirs.as_deref());
        Ok(ConflictRead::Text(text))
    }

    /// Writes `resolved` to the conflicted file at `path` and stages it, as
    /// [`Resolution::MarkResolved`] does after a hand edit: the conflict editor's save.
    /// The file must still hold exactly `expected` (what the editor read), so an edit made
    /// outside the app since is never overwritten ([`SaveOutcome::ChangedOnDisk`]). The new
    /// content goes to a file beside it that then replaces it (`rename`), keeping its
    /// permissions, so a crash leaves the old file or the new one, never half of one.
    ///
    /// Not destructive by itself: the job records [`OpKind::Resolve`](crate::OpKind) with
    /// the path's [`CaptureScope`](crate::CaptureScope) first, so Undo brings the conflict
    /// back. Blocks.
    pub fn save_resolution(
        &self,
        path: &BStr,
        expected: &[u8],
        resolved: &[u8],
    ) -> Result<SaveOutcome, GitError> {
        if self.unmerged_stages(path)?.is_empty() {
            return Ok(SaveOutcome::NotConflicted);
        }
        let full = self.contained_path(path)?;
        let limit = MAX_EDITABLE_BYTES.max(u64::try_from(expected.len()).unwrap_or(u64::MAX));
        match read_regular_file(&full, limit)? {
            RegularFile::Read(current) if current == expected => {}
            RegularFile::Read(_) | RegularFile::Missing | RegularFile::TooLarge(_) => {
                return Ok(SaveOutcome::ChangedOnDisk);
            }
        }
        replace_file(&full, resolved)?;
        self.run_literal(&["add", "--sparse", "--"], path)?;
        Ok(SaveOutcome::Saved)
    }

    /// The files among `paths` whose working-tree content still contains a conflict block,
    /// in the order given, judged as [`Repository::has_conflict_markers`] judges one file but
    /// with a single `git check-attr --stdin` for all of them (the Continue warning checks
    /// every staged file). Missing files have none.
    ///
    /// A background read; `interrupt` stops it with [`GitError::Cancelled`]. Blocks.
    pub fn files_with_conflict_markers(
        &self,
        paths: &[BString],
        interrupt: &Interrupt,
    ) -> Result<Vec<BString>, GitError> {
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        let files = paths
            .iter()
            .map(|path| self.contained_path(path.as_bstr()))
            .collect::<Result<Vec<_>, _>>()?;
        let sizes = self.marker_sizes(paths, interrupt)?;
        let mut marked = Vec::new();
        for ((path, full), size) in paths.iter().zip(&files).zip(sizes) {
            if interrupt.is_interrupted() {
                return Err(GitError::Cancelled {
                    what: "looking for conflict markers".to_owned(),
                });
            }
            if file_has_conflict_block(full, size)? {
                marked.push(path.clone());
            }
        }
        Ok(marked)
    }

    /// The absolute path of `path` inside the working directory; a path that would leave it
    /// (`..`, absolute) names no file there.
    fn contained_path(&self, path: &BStr) -> Result<std::path::PathBuf, GitError> {
        let relative = path.to_path().map_err(|_| GitError::NotFound {
            what: format!("a file at {path}"),
        })?;
        if !relative
            .components()
            .all(|component| matches!(component, Component::Normal(_)))
        {
            return Err(GitError::NotFound {
                what: format!("a file inside the working directory at {path}"),
            });
        }
        Ok(self.work_dir().join(relative))
    }

    /// Names the two sides of the conflicts of the operation in progress: for a merge, the
    /// current branch and the branch merged in; for a rebase, the branch rebased onto
    /// (ours) and the branch being rebased (theirs); for a cherry-pick, the current branch and
    /// the commit being applied (`abc1234`); for a revert, the current branch and the
    /// commit's inverse (`revert of abc1234`). `None` when no merge, rebase, cherry-pick or
    /// revert is in progress.
    pub fn conflict_sides(&self) -> Result<Option<ConflictSides>, GitError> {
        let current = || -> Result<ConflictSide, GitError> {
            Ok(match self.head()? {
                Head::Branch { name, oid } => ConflictSide {
                    label: name,
                    commit: Some(oid),
                },
                Head::Detached { oid } => ConflictSide {
                    label: oid.short(SHORT_ID).into(),
                    commit: Some(oid),
                },
                Head::Unborn { name } => ConflictSide {
                    label: name,
                    commit: None,
                },
            })
        };
        let sides = match self.operation()? {
            Operation::Merge { heads, .. } => ConflictSides {
                ours: current()?,
                theirs: self.side_for(heads.first().copied())?,
            },
            Operation::Rebase {
                head_name,
                onto,
                stopped_at,
                ..
            } => ConflictSides {
                ours: self.side_for(onto)?,
                theirs: match head_name {
                    Some(name) => ConflictSide {
                        label: name,
                        commit: stopped_at,
                    },
                    None => self.side_for(stopped_at)?,
                },
            },
            Operation::CherryPick { oid, .. } => ConflictSides {
                ours: current()?,
                theirs: ConflictSide {
                    label: oid.map_or_else(BString::default, |oid| oid.short(SHORT_ID).into()),
                    commit: oid,
                },
            },
            // The side applied is the commit's inverse, so its id alone would read as the
            // commit itself.
            Operation::Revert { oid, .. } => ConflictSides {
                ours: current()?,
                theirs: ConflictSide {
                    label: oid.map_or_else(BString::default, |oid| {
                        format!("revert of {}", oid.short(SHORT_ID)).into()
                    }),
                    commit: oid,
                },
            },
            Operation::None | Operation::Bisect | Operation::ApplyMailbox => return Ok(None),
        };
        Ok(Some(sides))
    }

    /// The side for `commit`: named after a local branch pointing at it, else a
    /// remote-tracking branch, else its abbreviated id.
    fn side_for(&self, commit: Option<Oid>) -> Result<ConflictSide, GitError> {
        let Some(commit) = commit else {
            return Ok(ConflictSide {
                label: BString::default(),
                commit: None,
            });
        };
        let branches = self.branches()?;
        let named = [BranchKind::Local, BranchKind::Remote]
            .into_iter()
            .find_map(|kind| {
                branches
                    .iter()
                    .find(|branch| branch.kind == kind && branch.oid == commit)
            });
        Ok(ConflictSide {
            label: named.map_or_else(
                || commit.short(SHORT_ID).into(),
                |branch| branch.name.clone(),
            ),
            commit: Some(commit),
        })
    }

    /// Whether exactly `path` has unmerged index entries (stages 1–3).
    pub(crate) fn has_unmerged_stages(&self, path: &BStr) -> Result<bool, GitError> {
        Ok(!self.unmerged_stages(path)?.is_empty())
    }

    /// The unmerged index entries (stages 1–3) of exactly `path`.
    fn unmerged_stages(&self, path: &BStr) -> Result<Vec<StageEntry>, GitError> {
        let output = self
            .literal_git()
            .args(["ls-files", "--stage", "-z", "--"])
            .arg(path.to_os_str_lossy())
            .background_read()
            .run(&Interrupt::new())?
            .ensure_success()?;
        // Records are `<mode> <oid> <stage>\t<path>`; a pathspec also matches files below a
        // directory, so only records for exactly `path` count.
        Ok(output
            .stdout
            .split_str("\0")
            .filter_map(|record| {
                let (info, entry_path) = record.split_once_str("\t")?;
                if entry_path != path.as_bytes() {
                    return None;
                }
                let mut fields = info.split_str(" ");
                let mode = BString::from(fields.next()?);
                let oid = BString::from(fields.next()?);
                let stage = fields.next()?.to_str().ok()?.parse().ok()?;
                (stage != 0).then_some(StageEntry { mode, oid, stage })
            })
            .collect())
    }

    /// The `conflict-marker-size` attribute of `path`, or the default.
    fn marker_size(&self, path: &BStr) -> Result<usize, GitError> {
        let sizes = self.marker_sizes(&[path.to_owned()], &Interrupt::new())?;
        Ok(sizes.first().copied().unwrap_or(DEFAULT_MARKER_SIZE))
    }

    /// The `conflict-marker-size` attribute of each of `paths` (or the default), in the same
    /// order, from one `git check-attr -z --stdin`.
    fn marker_sizes(
        &self,
        paths: &[BString],
        interrupt: &Interrupt,
    ) -> Result<Vec<usize>, GitError> {
        let mut input = Vec::new();
        for path in paths {
            input.extend_from_slice(path);
            input.push(0);
        }
        let output = self
            .git()
            .args(["check-attr", "-z", "--stdin", "conflict-marker-size"])
            .stdin(input)
            .background_read()
            .run(interrupt)?
            .ensure_success()?;
        // Records are `<path>\0conflict-marker-size\0<value>\0`, one per input path in input
        // order; the value is `unspecified` when unset.
        let mut values = output
            .stdout
            .split_str("\0")
            .collect::<Vec<_>>()
            .as_chunks::<3>()
            .0
            .iter()
            .map(|[_path, _attribute, value]| {
                value
                    .to_str()
                    .ok()
                    .and_then(|value| value.parse().ok())
                    .filter(|&size| size > 0)
                    .unwrap_or(DEFAULT_MARKER_SIZE)
            })
            .collect::<Vec<usize>>();
        debug_assert_eq!(values.len(), paths.len(), "one check-attr record per path");
        values.resize(paths.len(), DEFAULT_MARKER_SIZE);
        Ok(values)
    }

    /// Runs `git <arguments> <path>` with literal pathspecs, requiring success.
    fn run_literal(&self, arguments: &[&str], path: &BStr) -> Result<(), GitError> {
        self.literal_git()
            .args(arguments)
            .arg(path.to_os_str_lossy())
            .run(&Interrupt::new())?
            .ensure_success()?;
        Ok(())
    }

    /// A git command that takes every pathspec literally, so a file named `*.txt` means only
    /// itself.
    pub(crate) fn literal_git(&self) -> GitCommand<'static> {
        self.git()
            .env(&self.env().clone().with_var("GIT_LITERAL_PATHSPECS", "1"))
    }
}

/// How much of a file the marker check reads. A conflicted file is a text file someone edits
/// by hand; past this much, markers further on go unnoticed rather than the read growing
/// without bound.
const MARKER_SCAN_BYTES: u64 = 64 * 1024 * 1024;

/// Whether the file at `full` holds a conflict block with markers `size` characters long.
///
/// Only a regular file can: git writes markers into nothing else. A missing path, a symlink
/// (staged as a link, whatever it points at: a directory, a FIFO, `/dev/zero`), a directory
/// or a device holds none, and is never opened through. The file read must still be the one
/// looked at (same device and inode), and at most [`MARKER_SCAN_BYTES`] of it is read.
fn file_has_conflict_block(full: &std::path::Path, size: usize) -> Result<bool, GitError> {
    Ok(match read_regular_file(full, u64::MAX)? {
        RegularFile::Read(contents) => contains_conflict_block(&contents, size),
        RegularFile::Missing | RegularFile::TooLarge(_) => false,
    })
}

/// What [`read_regular_file`] found.
enum RegularFile {
    /// No regular file is there (missing, a symbolic link, a directory, a device, or
    /// replaced between the look and the open).
    Missing,
    /// A regular file larger than the limit, with its size.
    TooLarge(u64),
    /// The file's bytes (at most [`MARKER_SCAN_BYTES`]).
    Read(Vec<u8>),
}

/// Reads the regular file at `full` when it is at most `limit` bytes. Never opens through a
/// symbolic link, and the file read must be the one looked at (same device and inode); at
/// most [`MARKER_SCAN_BYTES`] of it is read.
fn read_regular_file(full: &std::path::Path, limit: u64) -> Result<RegularFile, GitError> {
    use std::io::Read as _;
    use std::os::unix::fs::MetadataExt as _;

    use crate::oplog::paths::is_absent;

    let read_error = |source| GitError::ReadFile {
        path: full.to_owned(),
        source,
    };
    let looked_at = match std::fs::symlink_metadata(full) {
        Ok(meta) => meta,
        Err(error) if is_absent(&error) => return Ok(RegularFile::Missing),
        Err(source) => return Err(read_error(source)),
    };
    if !looked_at.is_file() {
        return Ok(RegularFile::Missing);
    }
    if looked_at.len() > limit {
        return Ok(RegularFile::TooLarge(looked_at.len()));
    }
    let file = match std::fs::File::open(full) {
        Ok(file) => file,
        Err(error) if is_absent(&error) => return Ok(RegularFile::Missing),
        Err(source) => return Err(read_error(source)),
    };
    let opened = file.metadata().map_err(read_error)?;
    if !opened.is_file() || (opened.dev(), opened.ino()) != (looked_at.dev(), looked_at.ino()) {
        // Replaced between the look and the open: not the file that was looked at.
        return Ok(RegularFile::Missing);
    }
    let mut contents = Vec::new();
    file.take(MARKER_SCAN_BYTES)
        .read_to_end(&mut contents)
        .map_err(read_error)?;
    Ok(RegularFile::Read(contents))
}

/// Replaces the regular file at `full` with `contents`, keeping its permissions
/// ([`write_whole`]).
fn replace_file(full: &std::path::Path, contents: &[u8]) -> Result<(), GitError> {
    write_whole(full, contents, permissions_of(full)?)
}

/// The permission bits of the file at `full`.
pub(crate) fn permissions_of(full: &std::path::Path) -> Result<u32, GitError> {
    use std::os::unix::fs::PermissionsExt as _;

    std::fs::symlink_metadata(full)
        .map(|metadata| metadata.permissions().mode() & 0o7777)
        .map_err(|source| GitError::WriteFile {
            path: full.to_owned(),
            source,
        })
}

/// Makes `full` a file of `contents` with the permission bits `mode`: written to a new file in
/// the same directory, flushed, then renamed over what is there. When that fails, for one
/// because the disk is full, `full` is as it was.
pub(crate) fn write_whole(
    full: &std::path::Path,
    contents: &[u8],
    mode: u32,
) -> Result<(), GitError> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    use std::os::unix::fs::PermissionsExt as _;

    let write_error = |source| GitError::WriteFile {
        path: full.to_owned(),
        source,
    };
    let name = full.file_name().unwrap_or_default().to_string_lossy();
    let staging = full.with_file_name(format!(".{name}.lycoris-{}", std::process::id()));
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(&staging)
        .and_then(|mut file| {
            file.write_all(contents)?;
            // The mode it was created with had the umask taken off.
            file.set_permissions(std::fs::Permissions::from_mode(mode))?;
            file.sync_all()
        });
    if let Err(source) = written {
        let _ = std::fs::remove_file(&staging);
        return Err(write_error(source));
    }
    std::fs::rename(&staging, full).map_err(|source| {
        let _ = std::fs::remove_file(&staging);
        write_error(source)
    })
}

/// Whether `contents` holds a conflict block with markers `size` characters long, by git's
/// rule for a marker line (`is_cmarker` in `rerere.c`): exactly `size` marker characters, then
/// a space for `<` and `>`, or any whitespace (or the end of the line) for `=`.
fn contains_conflict_block(contents: &[u8], size: usize) -> bool {
    let is_marker = |line: &[u8], marker: u8| -> bool {
        let Some((run, rest)) = line.split_at_checked(size) else {
            return false;
        };
        if !run.iter().all(|&byte| byte == marker) {
            return false;
        }
        match rest.first() {
            Some(b' ') => true,
            Some(byte) => marker == b'=' && byte.is_ascii_whitespace(),
            None => marker == b'=',
        }
    };
    // 0: looking for `<<<<<<<`, 1: for `=======`, 2: for `>>>>>>>`.
    let mut state = 0;
    for line in contents.lines() {
        state = match state {
            0 if is_marker(line, b'<') => 1,
            1 if is_marker(line, b'=') => 2,
            2 if is_marker(line, b'>') => return true,
            state => state,
        };
    }
    false
}

#[cfg(test)]
mod tests {
    use super::contains_conflict_block;

    #[test]
    fn a_block_needs_all_three_markers_in_order() {
        let block = b"a\n<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> topic\nb\n";
        assert!(contains_conflict_block(block, 7));
        assert!(
            !contains_conflict_block(b"Title\n=======\n", 7),
            "a setext heading"
        );
        assert!(!contains_conflict_block(b"<<<<<<< a\n>>>>>>> b\n", 7));
        assert!(!contains_conflict_block(
            b">>>>>>> b\n=======\n<<<<<<< a\n",
            7
        ));
    }

    #[test]
    fn markers_must_have_the_exact_size() {
        let long = b"<<<<<<<<<< HEAD\nours\n==========\ntheirs\n>>>>>>>>>> topic\n";
        assert!(contains_conflict_block(long, 10));
        assert!(
            !contains_conflict_block(long, 7),
            "ten characters are not a size-7 marker"
        );
        let short = b"<<<<<<< HEAD\nx\n=======\ny\n>>>>>>> topic\n";
        assert!(!contains_conflict_block(short, 10));
    }

    #[test]
    fn start_and_end_markers_need_a_space() {
        assert!(!contains_conflict_block(
            b"<<<<<<<\n=======\n>>>>>>> t\n",
            7
        ));
        assert!(contains_conflict_block(
            b"<<<<<<< \r\n======= \r\n>>>>>>> t\r\n",
            7
        ));
    }
}
