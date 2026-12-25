//! Git LFS: whether a repository uses it and is set up for it, setting it up, the large-file
//! check before a commit, and tracking a pattern.
//!
//! Lycoris never speaks the LFS protocol. `git-lfs` does the work as git's own filter and
//! hook, exactly as on the command line; this module only looks at what is configured and
//! runs `git lfs` for the two things the user can ask for (set it up, track a pattern).
//!
//! # What costs a process
//!
//! - [`Repository::uses_lfs`] reads attribute files only. A repository that does not use LFS
//!   never starts a process from here: [`Repository::lfs_state`] probes the tool only when an
//!   attribute file names the `lfs` filter.
//! - [`Repository::large_files`] reads the size of each path's staged blob in process and
//!   starts one `git check-attr` only when a path that is *not* staged is at least
//!   [`LARGE_FILE_WARN_BYTES`] long in the working tree, which is rare.
//! - [`lfs_tool_installed`] runs `git lfs version` once; callers keep the answer for the run.
//!
//! # Not destructive
//!
//! Nothing here loses work, so nothing is recorded in the operation log (no `OpKind`, no
//! `CaptureScope`): [`Repository::lfs_install`] adds hooks and filter settings,
//! [`Repository::lfs_track`] adds one line to `.gitattributes`, stages that line and stages
//! again what the caller names. It never replaces a `.gitattributes` that is a symbolic link
//! and never stages the user's other edits to that file.
//!
//! # Threading
//!
//! Everything blocks (files, and for some calls a subprocess): call from a background task.

use std::io::Read as _;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};

use bstr::{BStr, BString, ByteSlice as _, ByteVec as _};

use crate::sparse_index::FoldedFolders;
use crate::{GitCommand, GitEnv, GitError, Interrupt, Repository};

/// From this size GitHub warns about a file in a push (50 MiB).
pub const LARGE_FILE_WARN_BYTES: u64 = 50 * 1024 * 1024;

/// GitHub rejects a push holding a file larger than this (100 MiB).
pub const GITHUB_FILE_LIMIT_BYTES: u64 = 100 * 1024 * 1024;

/// The attribute file at the top of the working tree, as the index names it.
const ATTRIBUTES_FILE: &str = ".gitattributes";

/// The attributes `git lfs track` gives a pattern.
const LFS_ATTRIBUTES: &str = "filter=lfs diff=lfs merge=lfs -text";

/// How much of one attribute file is read when looking for the `lfs` filter. Attribute files
/// are small text files; past this a line further on goes unnoticed rather than the read
/// growing without bound.
const ATTRIBUTES_SCAN_BYTES: u64 = 4 * 1024 * 1024;

/// How Git LFS stands in one repository.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LfsState {
    /// An attribute file gives some path the `lfs` filter.
    pub uses_lfs: bool,
    /// `git lfs` runs. Probed only when `uses_lfs` is true; false otherwise.
    pub tool_installed: bool,
    /// The repository is set up the way `git lfs install --local` leaves it: the `pre-push`
    /// hook runs `git lfs` (without it pushes leave the large files behind) and the `lfs`
    /// filter has a clean command (without it files are committed whole). Read only when
    /// `uses_lfs` is true; false otherwise.
    pub hooks_installed: bool,
}

impl LfsState {
    /// The repository uses LFS and the tool is missing: checked-out files are pointers and
    /// nothing can be done about it from inside the app.
    pub fn tool_missing(self) -> bool {
        self.uses_lfs && !self.tool_installed
    }

    /// The repository uses LFS, the tool runs, and the repository is not set up for it yet.
    pub fn needs_install(self) -> bool {
        self.uses_lfs && self.tool_installed && !self.hooks_installed
    }
}

/// A file that a commit would hold, or would hold once staged, at
/// [`LARGE_FILE_WARN_BYTES`] or more.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LargeFile {
    /// Its path, relative to the working directory.
    pub path: BString,
    /// Its size in bytes: the staged blob's, which is what a commit holds, or the working
    /// file's when the path is not staged.
    pub size: u64,
    /// Staging the file would store an LFS pointer instead of it: the path is not staged
    /// and has the `lfs` filter. Always false for a staged path: a staged blob this large is
    /// the whole file, whatever the attributes say now.
    pub lfs_tracked: bool,
}

/// What a [`LargeFile`] means for a commit that is pushed to GitHub.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LargeFileVerdict {
    /// Larger than [`GITHUB_FILE_LIMIT_BYTES`] and not in LFS: the push will be rejected.
    TooLarge,
    /// Between the two limits and not in LFS: the push works with a warning.
    Large,
    /// Stored through LFS: no limit applies.
    Tracked,
}

impl LargeFile {
    /// What this file means for a push to GitHub.
    pub fn verdict(&self) -> LargeFileVerdict {
        if self.lfs_tracked {
            LargeFileVerdict::Tracked
        } else if self.size > GITHUB_FILE_LIMIT_BYTES {
            LargeFileVerdict::TooLarge
        } else {
            LargeFileVerdict::Large
        }
    }
}

/// How [`Repository::lfs_install`] ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LfsInstallOutcome {
    /// Hooks and filter settings are in place.
    Installed,
    /// `git lfs` does not run; nothing changed.
    ToolMissing,
    /// A hook of the user's own is in the way and `git lfs` will not replace it; nothing
    /// changed. `message` is what `git lfs` said (it names the hook and how to merge them).
    HookInTheWay {
        /// The tool's explanation.
        message: BString,
    },
}

/// How [`Repository::lfs_track`] ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LfsTrackOutcome {
    /// The pattern is in `.gitattributes` (it may have been there already), the attribute
    /// file is staged and the named paths are staged again through the filter.
    Tracked,
    /// `git lfs` does not run; nothing changed.
    ToolMissing,
    /// The repository could not be set up for LFS first; nothing else changed.
    NotInstalled(LfsInstallOutcome),
}

/// Whether `git lfs` runs with `env` (`git lfs version` exits with success). One short
/// subprocess: ask once per run and keep the answer. Blocks.
pub fn lfs_tool_installed(env: &GitEnv) -> Result<bool, GitError> {
    // Outside every repository: the answer does not depend on one.
    let output = GitCommand::new(Path::new("/"))
        .env(env)
        .args(["lfs", "version"])
        .background_read()
        .run(&Interrupt::new())?;
    Ok(output.success())
}

/// The `.gitattributes` pattern that puts `path` in LFS: every file with its extension
/// (`*.psd`), or the path itself when its name has none.
///
/// The result is escaped for an attribute file: a space, tab, carriage return or line feed
/// becomes `[[:space:]]` (git splits an attribute line at the first three and the file at the
/// last, so any of them left in would turn the rest of the name into attributes) and, for a
/// literal path, the characters a pattern gives meaning to are backslash-escaped.
///
/// ```
/// use lycoris_git::lfs_pattern_for;
///
/// assert_eq!(lfs_pattern_for("art/cover.psd".into()), "*.psd");
/// assert_eq!(lfs_pattern_for("data/big dump".into()), "/data/big[[:space:]]dump");
/// ```
pub fn lfs_pattern_for(path: &BStr) -> BString {
    let name = path.rsplit_str("/").next().unwrap_or(path);
    // A name's extension: what follows its last dot, unless the dot starts or ends the name.
    let extension = name
        .rsplit_once_str(".")
        .filter(|(stem, extension)| !stem.is_empty() && !extension.is_empty())
        .map(|(_, extension)| extension);
    if let Some(extension) = extension {
        let mut pattern = BString::from("*.");
        push_escaped(&mut pattern, extension);
        return pattern;
    }
    // A leading slash anchors the pattern at the top, so only this file matches.
    let mut pattern = BString::from("/");
    push_escaped(&mut pattern, path);
    pattern
}

/// Appends `text` to `pattern` so an attribute file reads it as itself.
fn push_escaped(pattern: &mut BString, text: &[u8]) {
    for &byte in text {
        match byte {
            b' ' | b'\t' | b'\r' | b'\n' => pattern.push_str("[[:space:]]"),
            b'*' | b'?' | b'[' | b'\\' | b'#' | b'!' => {
                pattern.push_byte(b'\\');
                pattern.push_byte(byte);
            }
            _ => pattern.push_byte(byte),
        }
    }
}

impl Repository {
    /// Whether an attribute file gives some path the `lfs` filter: the working tree's top
    /// `.gitattributes`, the repository's `info/attributes`, and every `.gitattributes` the
    /// index lists further down (read from the working tree).
    ///
    /// Files only, no subprocess. A file that cannot be read counts as not naming the filter.
    /// Blocks.
    pub fn uses_lfs(&self) -> Result<bool, GitError> {
        let layout = self.layout();
        let top = [
            layout.work_dir.join(".gitattributes"),
            layout.common_dir.join("info").join("attributes"),
        ];
        if top.iter().any(|file| names_lfs_filter(file)) {
            return Ok(true);
        }
        let repo = self.gix();
        let index = repo
            .index_or_empty()
            .map_err(|error| GitError::gix("cannot read the index", error))?;
        let nested = index
            .entries()
            .iter()
            .map(|entry| entry.path(&index))
            .filter(|path| path.ends_with_str("/.gitattributes"));
        for path in nested {
            let file = layout
                .work_dir
                .join(Path::new(std::ffi::OsStr::from_bytes(path)));
            if names_lfs_filter(&file) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// How Git LFS stands here. A repository that does not use LFS is answered from its
    /// attribute files alone; one that does costs a `git lfs version` and a look at its
    /// hooks and configuration (read afresh, so a set-up made since counts). Blocks.
    pub fn lfs_state(&self) -> Result<LfsState, GitError> {
        self.lfs_state_with(None)
    }

    /// [`lfs_state`](Self::lfs_state) for a caller that may already know whether `git lfs`
    /// runs (`Some`): the tool is then not probed again, so a repository that uses LFS costs
    /// file reads only. Blocks.
    pub fn lfs_state_with(&self, tool_installed: Option<bool>) -> Result<LfsState, GitError> {
        if !self.uses_lfs()? {
            return Ok(LfsState::default());
        }
        let tool_installed = match tool_installed {
            Some(installed) => installed,
            None => lfs_tool_installed(self.env())?,
        };
        Ok(LfsState {
            uses_lfs: true,
            tool_installed,
            hooks_installed: self.lfs_set_up()?,
        })
    }

    /// Sets the repository up for LFS (`git lfs install --local`): the hooks and the `lfs`
    /// filter's commands in the repository's own configuration, the global file untouched.
    ///
    /// Not destructive: no oplog entry. The state layer reopens the repository afterwards
    /// (the configuration changed). Blocks.
    pub fn lfs_install(&self) -> Result<LfsInstallOutcome, GitError> {
        if !lfs_tool_installed(self.env())? {
            return Ok(LfsInstallOutcome::ToolMissing);
        }
        let output = self
            .git()
            .args(["lfs", "install", "--local"])
            .run(&Interrupt::new())?;
        if output.success() {
            return Ok(LfsInstallOutcome::Installed);
        }
        // `git lfs install` keeps a hook it did not write and says so on stderr.
        if output.stderr.contains_str("Hook already exists") {
            return Ok(LfsInstallOutcome::HookInTheWay {
                message: output.stderr.trim().into(),
            });
        }
        Err(output.into_failure())
    }

    /// Of `paths` (relative to the working directory), the files a commit would hold at
    /// [`LARGE_FILE_WARN_BYTES`] or more, in the order given.
    ///
    /// **A staged path is measured by its staged blob**, never by the working file: a file
    /// staged small and grown since is not large, one staged large and shrunk or deleted
    /// since still is, and one staged as an LFS pointer is as small as its pointer. A path
    /// that is not in the index is measured in the working tree (what staging it would
    /// hold), with whether the `lfs` filter would turn it into a pointer; missing paths,
    /// directories and symbolic links are left out.
    ///
    /// One object-header read per staged path, in process; one `lstat` per path that is not
    /// staged, and one `git check-attr` for all of those that are large. For the commit
    /// box's large-file guard: pass the staged paths. Blocks.
    pub fn large_files(&self, paths: &[&BStr]) -> Result<Vec<LargeFile>, GitError> {
        use gix::index::entry::Mode;

        let repo = self.gix();
        let index = repo
            .index_or_empty()
            .map_err(|error| GitError::gix("cannot read the index", error))?;
        let mut folded = FoldedFolders::new(&repo, &index);
        let mut large: Vec<LargeFile> = Vec::new();
        // Positions in `large` of the files measured in the working tree.
        let mut unstaged: Vec<usize> = Vec::new();
        for path in paths {
            let staged = match index.entry_by_path(path) {
                Some(entry) => Some((entry.mode, entry.id)),
                None => folded
                    .get(path)?
                    .map(|entry| (Mode::from_bits_retain(entry.mode), entry.oid.into())),
            };
            let size = if let Some((mode, id)) = staged {
                if mode != Mode::FILE && mode != Mode::FILE_EXECUTABLE {
                    // A symbolic link or a submodule: no file content is committed.
                    continue;
                }
                repo.find_header(id)
                    .map_err(|error| GitError::gix("cannot read a staged file's size", error))?
                    .size()
            } else {
                let full = self.work_dir().join(path.to_path_lossy());
                match std::fs::symlink_metadata(full) {
                    Ok(metadata) if metadata.is_file() => {
                        if metadata.len() >= LARGE_FILE_WARN_BYTES {
                            unstaged.push(large.len());
                        }
                        metadata.len()
                    }
                    _ => continue,
                }
            };
            if size >= LARGE_FILE_WARN_BYTES {
                large.push(LargeFile {
                    path: (*path).to_owned(),
                    size,
                    lfs_tracked: false,
                });
            }
        }
        if unstaged.is_empty() {
            return Ok(large);
        }
        let asked: Vec<BString> = unstaged
            .iter()
            .filter_map(|&at| large.get(at).map(|file| file.path.clone()))
            .collect();
        let filtered = self.paths_with_lfs_filter(asked.iter().map(|path| path.as_bstr()))?;
        for (at, filtered) in unstaged.into_iter().zip(filtered) {
            if let Some(file) = large.get_mut(at) {
                file.lfs_tracked = filtered;
            }
        }
        Ok(large)
    }

    /// Puts `pattern` (a `.gitattributes` pattern, see [`lfs_pattern_for`]) in LFS and stages
    /// `restage` again so files staged whole become pointers:
    ///
    /// 1. sets the repository up for LFS when it is not ([`lfs_install`](Self::lfs_install));
    /// 2. adds `<pattern> filter=lfs diff=lfs merge=lfs -text` to the top `.gitattributes`
    ///    (the line `git lfs track` writes) unless a line already gives the pattern the
    ///    filter, with the line ending the file uses (a CRLF file stays CRLF);
    /// 3. stages **that line only**: the staged `.gitattributes` becomes its staged text plus
    ///    the line (`git hash-object -w`, `git update-index --cacheinfo`), so edits the user
    ///    left unstaged in the file stay unstaged;
    /// 4. runs `git add --renormalize` on `restage`, which sends each through the clean
    ///    filter again whatever git remembers about it.
    ///
    /// Refused with [`GitError::Refused`] before anything changes when the working tree's
    /// `.gitattributes` is not a regular file (git reads no attributes through a symbolic
    /// link, so the line would do nothing, and the link is never replaced) or is in a merge
    /// conflict.
    ///
    /// Not destructive: no oplog entry; the working tree's files keep their content. Blocks.
    pub fn lfs_track(
        &self,
        pattern: &BStr,
        restage: &[&BStr],
    ) -> Result<LfsTrackOutcome, GitError> {
        if !lfs_tool_installed(self.env())? {
            return Ok(LfsTrackOutcome::ToolMissing);
        }
        let attributes = self.work_dir().join(".gitattributes");
        if let Some(reason) = self.attributes_refusal(&attributes)? {
            return Err(GitError::Refused { reason });
        }
        if !self.lfs_set_up()? {
            match self.lfs_install()? {
                LfsInstallOutcome::Installed => {}
                LfsInstallOutcome::ToolMissing => return Ok(LfsTrackOutcome::ToolMissing),
                refused @ LfsInstallOutcome::HookInTheWay { .. } => {
                    return Ok(LfsTrackOutcome::NotInstalled(refused));
                }
            }
        }
        let current = match std::fs::read(&attributes) {
            Ok(current) => current,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(source) => {
                return Err(GitError::ReadFile {
                    path: attributes,
                    source,
                });
            }
        };
        if !gives_lfs_filter(&current, pattern) {
            write_replacing(&attributes, &with_lfs_line(&current, pattern))?;
        }
        self.stage_lfs_line(pattern)?;
        if !restage.is_empty() {
            self.literal_git()
                .args(["add", "--renormalize"])
                .args(self.is_sparse_checkout().then_some("--sparse"))
                .arg("--")
                .args(restage.iter().map(|path| path.to_os_str_lossy()))
                .run(&Interrupt::new())?
                .ensure_success()?;
        }
        Ok(LfsTrackOutcome::Tracked)
    }

    /// Why [`lfs_track`](Self::lfs_track) must not write `attributes` (the working tree's
    /// `.gitattributes`), as a sentence for the user; `None` when it may.
    fn attributes_refusal(&self, attributes: &Path) -> Result<Option<String>, GitError> {
        match std::fs::symlink_metadata(attributes) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Ok(Some(
                    ".gitattributes is a symbolic link. git reads no attributes through one, \
                     so nothing was tracked. Replace the link with a regular file, then try \
                     again."
                        .into(),
                ));
            }
            Ok(metadata) if !metadata.is_file() => {
                return Ok(Some(
                    ".gitattributes is not a file, so nothing was tracked.".into(),
                ));
            }
            _ => {}
        }
        let repo = self.gix();
        let index = repo
            .index_or_empty()
            .map_err(|error| GitError::gix("cannot read the index", error))?;
        let conflicted = index
            .entry_by_path(ATTRIBUTES_FILE.into())
            .is_some_and(|entry| entry.stage_raw() != 0);
        Ok(conflicted.then(|| {
            ".gitattributes has a merge conflict, so nothing was tracked. Resolve it, then \
             try again."
                .into()
        }))
    }

    /// Makes the staged `.gitattributes` give `pattern` the `lfs` filter by adding the line
    /// to the *staged* text (nothing, when it is not staged), leaving whatever else differs
    /// in the working file unstaged. Nothing is written when the staged text has the line.
    fn stage_lfs_line(&self, pattern: &BStr) -> Result<(), GitError> {
        use gix::index::entry::Mode;

        let repo = self.gix();
        let index = repo
            .index_or_empty()
            .map_err(|error| GitError::gix("cannot read the index", error))?;
        // A staged symbolic link (replaced by a file in the working tree since) has no
        // attribute text to keep.
        let staged = index
            .entry_by_path(ATTRIBUTES_FILE.into())
            .filter(|entry| entry.mode == Mode::FILE || entry.mode == Mode::FILE_EXECUTABLE);
        let (mode, current) = match staged {
            Some(entry) => {
                let blob = repo.find_object(entry.id).map_err(|error| {
                    GitError::gix("cannot read the staged .gitattributes", error)
                })?;
                let mode = if entry.mode == Mode::FILE_EXECUTABLE {
                    "100755"
                } else {
                    "100644"
                };
                (mode, blob.data.clone())
            }
            None => ("100644", Vec::new()),
        };
        if gives_lfs_filter(&current, pattern) {
            return Ok(());
        }
        // From standard input git hashes the bytes as they are (no clean filter, no line
        // ending conversion): they are already in the form the index holds.
        let written = self
            .git()
            .args(["hash-object", "-w", "--stdin"])
            .stdin(with_lfs_line(&current, pattern))
            .run(&Interrupt::new())?
            .ensure_success()?;
        let oid = written.stdout.trim().to_str_lossy().into_owned();
        self.git()
            .args(["update-index", "--add", "--cacheinfo"])
            .arg(format!("{mode},{oid},{ATTRIBUTES_FILE}"))
            .run(&Interrupt::new())?
            .ensure_success()?;
        Ok(())
    }

    /// Whether the repository is set up as `git lfs install --local` leaves it
    /// ([`LfsState::hooks_installed`]). Reads the configuration afresh and one hook file.
    fn lfs_set_up(&self) -> Result<bool, GitError> {
        let repo = self
            .fresh_gix()
            .map_err(|error| GitError::gix("cannot read the repository configuration", error))?;
        let config = repo.config_snapshot();
        let has_clean = config
            .string("filter.lfs.clean")
            .is_some_and(|command| !command.trim().is_empty());
        if !has_clean {
            return Ok(false);
        }
        let Some(hook) = read_capped(&self.hooks_dir(&config).join("pre-push")) else {
            return Ok(false);
        };
        Ok(hook.contains_str("git lfs") || hook.contains_str("git-lfs"))
    }

    /// The folder git runs hooks from.
    pub(crate) fn hooks_dir(&self, config: &gix::config::Snapshot<'_>) -> PathBuf {
        match config.trusted_path("core.hooksPath") {
            // git resolves a relative hooks path against the working directory.
            Ok(Some(path)) => self.work_dir().join(path),
            _ => self.layout().common_dir.join("hooks"),
        }
    }

    /// For each path, whether git's attributes give it the `lfs` filter (one
    /// `git check-attr -z --stdin`, answers in the order asked).
    fn paths_with_lfs_filter<'a>(
        &self,
        paths: impl Iterator<Item = &'a BStr>,
    ) -> Result<Vec<bool>, GitError> {
        let mut stdin = Vec::new();
        let mut asked = 0_usize;
        for path in paths {
            stdin.extend_from_slice(path);
            stdin.push(0);
            asked += 1;
        }
        let output = self
            .git()
            .args(["check-attr", "-z", "--stdin", "filter"])
            .stdin(stdin)
            .background_read()
            .run(&Interrupt::new())?
            .ensure_success()?;
        // Records are `<path> NUL <attribute> NUL <value> NUL`.
        let mut fields = output.stdout.split_str("\0");
        let mut answers = Vec::with_capacity(asked);
        while let (Some(_path), Some(_attribute), Some(value)) =
            (fields.next(), fields.next(), fields.next())
        {
            answers.push(value == b"lfs");
        }
        debug_assert_eq!(answers.len(), asked, "one answer per path asked");
        answers.resize(asked, false);
        Ok(answers)
    }
}

/// `text` (an attribute file) with the line that gives `pattern` the `lfs` filter appended,
/// after a line ending when the text lacks its last one. The new line ends the way the
/// text's first line does (CRLF or LF; LF for an empty text), so a file keeps one kind of
/// line ending.
fn with_lfs_line(text: &[u8], pattern: &BStr) -> Vec<u8> {
    let crlf = text
        .lines_with_terminator()
        .next()
        .is_some_and(|line| line.ends_with(b"\r\n"));
    let ending: &[u8] = if crlf { b"\r\n" } else { b"\n" };
    let mut next = text.to_vec();
    if !next.is_empty() && !next.ends_with(b"\n") {
        next.extend_from_slice(ending);
    }
    next.extend_from_slice(pattern);
    next.push(b' ');
    next.extend_from_slice(LFS_ATTRIBUTES.as_bytes());
    next.extend_from_slice(ending);
    next
}

/// Whether the attribute file at `file` gives some pattern the `lfs` filter. A file that is
/// missing or unreadable does not.
fn names_lfs_filter(file: &Path) -> bool {
    read_capped(file).is_some_and(|text| {
        text.lines()
            .any(|line| attribute_line(line).is_some_and(|(_, attributes)| has_lfs(attributes)))
    })
}

/// Whether attribute text `text` already has a line giving exactly `pattern` the `lfs` filter.
fn gives_lfs_filter(text: &[u8], pattern: &BStr) -> bool {
    text.lines().any(|line| {
        attribute_line(line)
            .is_some_and(|(found, attributes)| found == pattern.as_bytes() && has_lfs(attributes))
    })
}

/// Splits one line of an attribute file into its pattern and the rest; `None` for blank
/// lines and comments.
fn attribute_line(line: &[u8]) -> Option<(&[u8], &[u8])> {
    let line = line.trim();
    if line.is_empty() || line.starts_with(b"#") {
        return None;
    }
    let end = line
        .iter()
        .position(u8::is_ascii_whitespace)
        .unwrap_or(line.len());
    line.split_at_checked(end)
}

/// Whether the attribute list of one line sets `filter=lfs`.
fn has_lfs(attributes: &[u8]) -> bool {
    attributes
        .split(u8::is_ascii_whitespace)
        .any(|attribute| attribute == b"filter=lfs")
}

/// The first [`ATTRIBUTES_SCAN_BYTES`] of a regular file; `None` when it is missing, not a
/// regular file or unreadable.
fn read_capped(file: &Path) -> Option<Vec<u8>> {
    let opened = std::fs::File::open(file).ok()?;
    if !opened.metadata().ok()?.is_file() {
        return None;
    }
    let mut text = Vec::new();
    opened
        .take(ATTRIBUTES_SCAN_BYTES)
        .read_to_end(&mut text)
        .ok()?;
    Some(text)
}

/// Writes `contents` to `file` through a new file in the same directory renamed over it, so
/// a reader never sees half of it. An existing file's permissions are kept.
fn write_replacing(file: &Path, contents: &[u8]) -> Result<(), GitError> {
    use std::io::Write as _;
    use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};

    let write_error = |path: &Path| {
        let path: PathBuf = path.to_owned();
        move |source| GitError::WriteFile { path, source }
    };
    let mode = std::fs::symlink_metadata(file)
        .map_or(0o644, |metadata| metadata.permissions().mode() & 0o7777);
    let name = file.file_name().unwrap_or_default().to_string_lossy();
    let staging = file.with_file_name(format!(".{name}.lycoris-{}", std::process::id()));
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(&staging)
        .and_then(|mut new| {
            new.write_all(contents)?;
            new.sync_all()
        });
    if let Err(source) = written {
        let _ = std::fs::remove_file(&staging);
        return Err(write_error(&staging)(source));
    }
    std::fs::rename(&staging, file).map_err(|source| {
        let _ = std::fs::remove_file(&staging);
        write_error(file)(source)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_filter_attribute_on_a_real_line_counts() {
        let text = b"# *.bin filter=lfs\n*.txt text\n*.psd  filter=lfs diff=lfs merge=lfs -text\n";
        assert!(gives_lfs_filter(text, "*.psd".into()));
        assert!(!gives_lfs_filter(text, "*.bin".into()), "a comment");
        assert!(!gives_lfs_filter(text, "*.txt".into()), "another attribute");
        assert!(!gives_lfs_filter(b"*.psd filter=lfsx\n", "*.psd".into()));
        assert!(!gives_lfs_filter(b"*.psd -filter=lfs\n", "*.psd".into()));
    }

    #[test]
    fn patterns_are_an_extension_or_the_escaped_path() {
        assert_eq!(lfs_pattern_for("a/b/video.MP4".into()), "*.MP4");
        assert_eq!(lfs_pattern_for("archive.tar.gz".into()), "*.gz");
        // A dot file and a trailing dot have no extension.
        assert_eq!(lfs_pattern_for(".hidden".into()), "/.hidden");
        assert_eq!(lfs_pattern_for("dir/odd.".into()), "/dir/odd.");
        assert_eq!(
            lfs_pattern_for("dir/my [big] file".into()),
            "/dir/my[[:space:]]\\[big][[:space:]]file"
        );
        assert_eq!(lfs_pattern_for("x.a b".into()), "*.a[[:space:]]b");
    }

    #[test]
    fn whitespace_in_a_name_never_ends_the_pattern() {
        // git splits an attribute line at a space, a tab or a carriage return, and the file
        // at a line feed: any of them left in a pattern would turn the rest of the name into
        // attributes, or into a line of its own.
        for path in [
            "dir/two\tparts",
            "dir/x.a\nb",
            "dir/line\r\nbreak",
            "two words",
        ] {
            let pattern = lfs_pattern_for(path.into());
            assert!(
                !pattern.iter().any(u8::is_ascii_whitespace),
                "{path:?} gave {pattern:?}"
            );
        }
        assert_eq!(
            lfs_pattern_for("dir/two\tparts".into()),
            "/dir/two[[:space:]]parts"
        );
        assert_eq!(lfs_pattern_for("x.a\nb".into()), "*.a[[:space:]]b");
    }

    #[test]
    fn the_added_line_ends_the_way_the_file_does() {
        let line = "*.bin filter=lfs diff=lfs merge=lfs -text";
        let added = |text: &str| {
            with_lfs_line(text.as_bytes(), "*.bin".into())
                .to_str_lossy()
                .into_owned()
        };
        assert_eq!(added(""), format!("{line}\n"));
        assert_eq!(added("*.txt text\n"), format!("*.txt text\n{line}\n"));
        assert_eq!(added("*.txt text"), format!("*.txt text\n{line}\n"));
        assert_eq!(
            added("*.txt text\r\n*.md text\r\n"),
            format!("*.txt text\r\n*.md text\r\n{line}\r\n")
        );
        assert_eq!(
            added("*.txt text\r\n*.md text"),
            format!("*.txt text\r\n*.md text\r\n{line}\r\n"),
            "the missing last line ending is the file's own kind too"
        );
    }

    #[test]
    fn verdicts_follow_the_two_limits() {
        let file = |size, lfs_tracked| LargeFile {
            path: "f".into(),
            size,
            lfs_tracked,
        };
        assert_eq!(
            file(GITHUB_FILE_LIMIT_BYTES, false).verdict(),
            LargeFileVerdict::Large,
            "exactly the limit still pushes"
        );
        assert_eq!(
            file(GITHUB_FILE_LIMIT_BYTES + 1, false).verdict(),
            LargeFileVerdict::TooLarge
        );
        assert_eq!(
            file(GITHUB_FILE_LIMIT_BYTES * 3, true).verdict(),
            LargeFileVerdict::Tracked
        );
    }
}
