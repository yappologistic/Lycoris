//! Diffs: `git diff` run as a subprocess and parsed by `lycoris-diff`.
//!
//! git, not gix, produces diffs so the output is exactly what `git apply` accepts back when a
//! selection is staged, unstaged or discarded, and so attributes, `diff.algorithm` and
//! submodule settings behave as on the command line.
//!
//! git prints `* Unmerged path <path>` for every unmerged path it does not show as a two-way
//! patch, and before the patch `--ours` prints. Those lines are notices, not patch text, and
//! never reach the parser.
//!
//! The output is parsed while git prints it and never held whole. The lines of a file with far
//! more of them than any view shows are counted, not kept ([`lycoris_diff::DiffReader`]).

use bstr::BString;

use crate::{GitError, Interrupt, Oid, Repository};

/// git's id of the empty tree, the "parent" of a root commit.
pub(crate) const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/// What to compare.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiffTarget {
    /// Index → working tree: the unstaged changes.
    Unstaged,
    /// `HEAD` → index: the staged changes (everything staged, on an unborn branch).
    Staged,
    /// An untracked file shown as wholly added.
    Untracked {
        /// The file, relative to the working directory.
        path: BString,
    },
    /// An unmerged path: the working-tree file, conflict markers included, against git's
    /// "ours" side (index stage 2), as `git diff --ours` shows it. Each conflict block reads
    /// as added marker lines around the other side's text, ours' text being context.
    ///
    /// A binary file comes back as binary content even though git leaves ours in the working
    /// tree (the combined diff says it is binary). No entry comes back when the working tree
    /// matches ours exactly, or when ours has no file (a delete/modify or added-by-them
    /// conflict): the conflict's kind says more about those than a diff could.
    Conflict {
        /// The file, relative to the working directory.
        path: BString,
    },
    /// A commit against its first parent (a root commit against the empty tree).
    Commit(Oid),
    /// The untracked files a stash saved (`git stash -u`): its third parent against the empty
    /// tree, every file shown as added. A stash without untracked files has no third parent,
    /// which is [`GitError::NotFound`]; [`Stash::has_untracked`](crate::Stash::has_untracked)
    /// says which stashes have one.
    StashUntracked(Oid),
    /// One commit against another.
    Range {
        /// The old side.
        from: Oid,
        /// The new side.
        to: Oid,
    },
}

/// How to treat whitespace-only differences.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Whitespace {
    /// Show every change.
    #[default]
    Show,
    /// Ignore whitespace entirely (`--ignore-all-space`). The result is for reading only:
    /// patches built from it do not apply.
    IgnoreAll,
}

/// A diff to compute.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffRequest {
    /// What to compare.
    pub target: DiffTarget,
    /// Limit to these paths (relative to the working directory); empty means everything.
    /// Ignored for [`DiffTarget::Untracked`] and [`DiffTarget::Conflict`], which name their
    /// file.
    pub paths: Vec<BString>,
    /// Lines of context around each change.
    pub context_lines: u32,
    /// Whitespace handling.
    pub whitespace: Whitespace,
}

impl DiffRequest {
    /// A request for `target` with git's defaults (all paths, 3 context lines).
    pub fn new(target: DiffTarget) -> DiffRequest {
        DiffRequest {
            target,
            paths: Vec::new(),
            context_lines: 3,
            whitespace: Whitespace::Show,
        }
    }

    /// Limits the request to `paths`, taken literally: a file named `*.txt` or `:(top)x` is
    /// that file, never a pattern (a directory still covers what is inside it).
    #[must_use]
    pub fn paths(mut self, paths: impl IntoIterator<Item = impl Into<BString>>) -> DiffRequest {
        self.paths = paths.into_iter().map(Into::into).collect();
        self
    }
}

impl Repository {
    /// Computes a diff with `git diff` (no external diff, no textconv, no colour) and parses
    /// it. Binary files come back as binary content without sizes, and a text file with more
    /// lines than are kept as [`lycoris_diff::Content::Omitted`].
    #[tracing::instrument(skip_all, fields(repo = %self.work_dir().display(), target = ?request.target))]
    pub fn diff(
        &self,
        request: &DiffRequest,
        interrupt: &Interrupt,
    ) -> Result<lycoris_diff::Diff, GitError> {
        let mut args: Vec<String> = Vec::new();
        if request.target == DiffTarget::Staged {
            // git finds nothing at a path inside a folder that the index holds as one entry.
            args.extend(["-c".into(), "index.sparse=false".into()]);
        }
        args.extend([
            "diff".into(),
            "--no-color".into(),
            "--no-ext-diff".into(),
            "--no-textconv".into(),
            "--src-prefix=a/".into(),
            "--dst-prefix=b/".into(),
            "--submodule=short".into(),
            format!("--unified={}", request.context_lines),
        ]);
        if request.whitespace == Whitespace::IgnoreAll {
            args.push("--ignore-all-space".into());
        }
        let mut paths: Vec<BString> = request.paths.clone();
        // `--no-index` exits 1 when the sides differ; every other form exits 0.
        let mut differ_exit = None;
        match &request.target {
            DiffTarget::Unstaged => {}
            DiffTarget::Staged => args.extend(["--cached".into(), "--find-renames".into()]),
            DiffTarget::Untracked { path } => {
                args.push("--no-index".into());
                paths = vec![BString::from("/dev/null"), path.clone()];
                differ_exit = Some(1);
            }
            DiffTarget::Conflict { path } => {
                args.push("--ours".into());
                paths = vec![path.clone()];
            }
            DiffTarget::Commit(oid) => {
                let parent = self.parent(*oid, 0)?;
                args.extend([
                    "--find-renames".into(),
                    "--end-of-options".into(),
                    parent.unwrap_or_else(|| EMPTY_TREE.to_owned()),
                    oid.to_string(),
                ]);
            }
            DiffTarget::StashUntracked(stash) => {
                let untracked = self.parent(*stash, 2)?.ok_or_else(|| GitError::NotFound {
                    what: format!("untracked files in stash {}", stash.short(7)),
                })?;
                args.extend(["--end-of-options".into(), EMPTY_TREE.to_owned(), untracked]);
            }
            DiffTarget::Range { from, to } => args.extend([
                "--find-renames".into(),
                "--end-of-options".into(),
                from.to_string(),
                to.to_string(),
            ]),
        }
        let mut reader = lycoris_diff::DiffReader::new();
        // Paths are file names, not pathspecs (`--no-index` takes plain paths anyway).
        let output = self
            .literal_git()
            .args(&args)
            .arg("--")
            .args(paths.iter().map(bytes_to_os))
            .on_stdout(|chunk| reader.push(chunk))
            .background_read()
            .run(interrupt)?;
        if !(output.success() || differ_exit.is_some() && output.code() == differ_exit) {
            return Err(output.into_failure());
        }
        let diff = reader.finish();
        match &request.target {
            DiffTarget::Conflict { path } if diff.files.is_empty() => {
                self.binary_conflict(path, interrupt)
            }
            _ => Ok(diff),
        }
    }

    /// The binary entry of the unmerged `path`, or no entry when it is not binary. git leaves
    /// ours in the working tree for a binary conflict, so `--ours` shows nothing; the combined
    /// diff (`--cc`, git's default for an unmerged path) still says the file is binary.
    fn binary_conflict(
        &self,
        path: &BString,
        interrupt: &Interrupt,
    ) -> Result<lycoris_diff::Diff, GitError> {
        let mut reader = lycoris_diff::DiffReader::new();
        self.literal_git()
            .args([
                "diff",
                "--cc",
                "--no-color",
                "--no-ext-diff",
                "--no-textconv",
                "--",
            ])
            .arg(bytes_to_os(path))
            .on_stdout(|chunk| reader.push(chunk))
            .background_read()
            .run(interrupt)?
            .ensure_success()?;
        let mut diff = reader.finish();
        diff.files
            .retain(|file| matches!(file.content, lycoris_diff::Content::Binary { .. }));
        Ok(diff)
    }

    /// Parent number `index` (0 is the first) of commit `oid`, or `None` when it has fewer
    /// parents (a root commit has none).
    ///
    /// The parents are the ones git walks: a commit a shallow clone's history is cut at
    /// records parents that were never downloaded, and git treats it as a root commit (its
    /// diff adds every file). Naming such a parent to git would fail with "bad object".
    pub(crate) fn parent(&self, oid: Oid, index: usize) -> Result<Option<String>, GitError> {
        let repo = self.gix();
        let commit = crate::history::find_commit(&repo, oid)?;
        if is_shallow_boundary(&repo, oid)? {
            return Ok(None);
        }
        Ok(commit
            .parent_ids()
            .nth(index)
            .map(|parent| parent.to_string()))
    }
}

/// Whether `repo` is a shallow clone whose history is cut at commit `oid`: the commit names
/// parents, but they were never downloaded (`git clone --depth`). One read of the small
/// `shallow` file, which the handle keeps until it changes.
pub(crate) fn is_shallow_boundary(repo: &gix::Repository, oid: Oid) -> Result<bool, GitError> {
    let boundary = repo
        .shallow_commits()
        .map_err(|error| GitError::gix("cannot read the shallow boundary", error))?;
    let oid = gix::ObjectId::from(oid);
    Ok(boundary.is_some_and(|commits| commits.iter().any(|commit| *commit == oid)))
}

/// A path as an argument: git paths are bytes, and so are Unix arguments.
fn bytes_to_os(path: &BString) -> std::ffi::OsString {
    use std::os::unix::ffi::OsStringExt as _;
    std::ffi::OsString::from_vec(path.to_vec())
}
