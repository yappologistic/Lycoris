//! Index writes: staging and unstaging whole files, applying line and hunk patches, and
//! ignoring paths.
//!
//! Lycoris keeps no shadow selection: these methods change git's real index, so the command
//! line and the app always agree. Paths go to git through stdin
//! (`--pathspec-from-file --pathspec-file-nul`) with `--literal-pathspecs`, so names with
//! spaces, newlines, `*` or a leading `:` are taken literally and argv never overflows.
//! Patches come from `lycoris_diff::selection_patch`.

use std::collections::HashSet;
use std::io::Write as _;

use bstr::{BStr, BString, ByteSlice as _};

use crate::many_paths::DistinctPaths;
use crate::sparse_index::UNFOLDED;
use crate::{GitCommand, GitError, Interrupt, Repository};

/// Where [`Repository::apply_patch`] applies a patch, matching the diff it was built from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PatchTarget {
    /// Add to the index (stage lines of an index → worktree diff; `PatchMode::Stage`).
    Index,
    /// Remove from the index (unstage lines of a `HEAD` → index diff; `PatchMode::Unstage`).
    IndexReverse,
    /// Remove from the working tree (discard lines of an index → worktree diff;
    /// `PatchMode::Discard`). Destructive: see [`Discard::Patch`](crate::Discard).
    WorktreeReverse,
}

impl Repository {
    /// Stages the current content of `paths`: new files are added, deleted files removed,
    /// intent-to-add entries filled, both sides of an unstaged rename taken when both are
    /// given. Works on an unborn branch.
    ///
    /// Not destructive and not recorded in the oplog.
    pub fn stage(&self, paths: &[BString]) -> Result<(), GitError> {
        if paths.is_empty() {
            return Ok(());
        }
        if self.may_stage_list(paths)? {
            return self.stage_list(paths);
        }
        if self.is_sparse_checkout() {
            return self.stage_sparse(paths);
        }
        self.add_all(paths)
    }

    /// `git add --all` of `paths`.
    pub(crate) fn add_all(&self, paths: &[BString]) -> Result<(), GitError> {
        if paths.is_empty() {
            return Ok(());
        }
        let mut args = vec!["add", "--all"];
        if self.is_sparse_checkout() {
            // git refuses a file outside the chosen folders otherwise, and `git rm` passes over
            // it without a word. Whoever chose the file means it.
            args.push("--sparse");
        }
        self.with_pathspecs(args, paths)
            .run(&Interrupt::new())?
            .ensure_success()?;
        Ok(())
    }

    /// Unstages `paths`: their index entries return to `HEAD` (a newly added file becomes
    /// untracked again; on an unborn branch every given path does). The source of a staged
    /// rename is unstaged with its destination. File contents are never touched.
    ///
    /// Not destructive and not recorded in the oplog.
    pub fn unstage(&self, paths: &[BString]) -> Result<(), GitError> {
        if paths.is_empty() {
            return Ok(());
        }
        let status = self.status(&Interrupt::new())?;
        let requested: HashSet<&BString> = paths.iter().collect();
        let mut all: DistinctPaths = paths.iter().cloned().collect();
        for entry in &status.entries {
            if let Some(from) = &entry.renamed_from
                && requested.contains(&entry.path)
            {
                all.push(from.as_bstr());
            }
        }
        let all = all.into_vec();
        let head = self.head_tree()?;
        if let Some(entries) = self.unstaged_list(&all, &status, head)? {
            self.write_index_list(all.iter().zip(entries))?;
            return self.refresh_index();
        }
        // Before the first commit git refuses to drop a file edited after it was staged, unless
        // forced to; `--cached` leaves the file itself alone.
        let command = if head.is_some() {
            // Without the option git does not find a new file that a sparse checkout leaves out.
            let restore = ["restore", "--staged", "--ignore-skip-worktree-bits"];
            self.with_pathspecs(UNFOLDED.into_iter().chain(restore), &all)
        } else {
            self.with_pathspecs(
                [
                    "rm",
                    "--cached",
                    "--sparse",
                    "--force",
                    "--quiet",
                    "-r",
                    "--ignore-unmatch",
                ],
                &all,
            )
        };
        self.keeping_files_left_out(|| {
            command.run(&Interrupt::new())?.ensure_success()?;
            Ok(())
        })
    }

    /// Applies a patch built by `lycoris_diff::selection_patch` to `target`.
    ///
    /// Line counts are recomputed by git (`--recount`) and the user's `apply.whitespace`
    /// setting cannot block staging (`--whitespace=nowarn`). A patch for a new untracked file
    /// (`new file` header) applies to the index directly. A patch that no longer applies (the
    /// file changed since the diff was taken) is a [`GitError::Failed`]; refresh the diff and
    /// ask again.
    ///
    /// [`PatchTarget::WorktreeReverse`] is destructive; the others are not recorded.
    pub fn apply_patch(&self, patch: &[u8], target: PatchTarget) -> Result<(), GitError> {
        let mut command = self
            .git()
            .args(["apply", "--recount", "--whitespace=nowarn"]);
        command = match target {
            PatchTarget::Index => command.arg("--cached"),
            PatchTarget::IndexReverse => command.args(["--cached", "--reverse"]),
            PatchTarget::WorktreeReverse => command.arg("--reverse"),
        };
        self.keeping_files_left_out(|| {
            command
                .arg("-")
                .stdin(patch)
                .run(&Interrupt::new())?
                .ensure_success()?;
            Ok(())
        })
    }

    /// Appends `pattern` as a line of the `.gitignore` at the root of the working tree,
    /// creating the file if needed and adding the missing newline at the end of the existing
    /// last line first. Ignoring affects only untracked files.
    ///
    /// Destructive in the sense of undo: the write queue records
    /// [`OpKind::Ignore`](crate::OpKind::Ignore) with
    /// [`CaptureScope::ignore`](crate::CaptureScope::ignore) first, and undo writes the
    /// previous `.gitignore` back.
    pub fn ignore(&self, pattern: &BStr) -> Result<(), GitError> {
        append_pattern(self.work_dir().join(".gitignore"), pattern)
    }

    /// Appends `pattern` as a line of the repository's own `info/exclude` ("Ignore
    /// only for me"): ignored here and never committed, so nobody else gets the rule. The file
    /// is in the common git directory, shared by every worktree, and is created (with its
    /// `info` folder) when missing; the missing newline at its end is added first.
    pub fn exclude_locally(&self, pattern: &BStr) -> Result<(), GitError> {
        let info = self.layout().common_dir.join("info");
        std::fs::create_dir_all(&info).map_err(|source| GitError::WriteFile {
            path: info.clone(),
            source,
        })?;
        append_pattern(info.join("exclude"), pattern)
    }

    /// `git --literal-pathspecs <args> --pathspec-from-file=- --pathspec-file-nul`, with the
    /// paths on stdin.
    pub(crate) fn with_pathspecs<'a>(
        &self,
        args: impl IntoIterator<Item = &'a str>,
        paths: &[BString],
    ) -> GitCommand<'static> {
        self.git()
            .arg("--literal-pathspecs")
            .args(args)
            .args(["--pathspec-from-file=-", "--pathspec-file-nul"])
            .stdin(nul_joined(paths))
    }
}

/// Appends `pattern` as a line of the ignore file at `path`, creating it if needed and adding
/// the missing newline at the end of its last line first.
fn append_pattern(path: std::path::PathBuf, pattern: &BStr) -> Result<(), GitError> {
    let existing = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(source) => return Err(GitError::ReadFile { path, source }),
    };
    let mut addition = Vec::new();
    if existing.last().is_some_and(|&last| last != b'\n') {
        addition.push(b'\n');
    }
    addition.extend_from_slice(pattern.trim_end_with(|c| c == '\n' || c == '\r'));
    addition.push(b'\n');
    let write_error = |source| GitError::WriteFile {
        path: path.clone(),
        source,
    };
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(write_error)?;
    file.write_all(&addition).map_err(write_error)
}

/// `paths` separated by NUL bytes.
pub(crate) fn nul_joined(paths: &[BString]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for path in paths {
        bytes.extend_from_slice(path);
        bytes.push(0);
    }
    bytes
}
