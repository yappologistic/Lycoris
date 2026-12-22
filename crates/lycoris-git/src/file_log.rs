//! The history of one file ([`Repository::file_log`]) and of a range of its lines
//! ([`Repository::line_log`]), streamed as they are found.
//!
//! The lists must equal what `git log [--follow]` and `git log -L` print. Line history runs
//! the system git. File history walks in process when the commit-graph has changed-path
//! Bloom filters (see [`Repository::file_log`]) and runs `git log` otherwise. Either way every
//! commit goes to the caller's sink the moment it is found (from git through
//! `GitCommand::on_stdout`): the first rows can be drawn while the walk goes on. Each commit
//! carries the file's path *in that commit*, so a view can ask for that commit's diff of the
//! file even before a rename.
//!
//! The in-process walk mirrors git's rules: a plain log follows the first TREESAME parent of
//! a merge and lists other merges without a status; `--follow` simplifies nothing (every
//! parent of every merge is walked, no merge is listed) and changes the followed name for
//! the rest of the walk at the commit where git's `try_to_follow_renames` finds a source.
//! That rename and copy search is git's `diffcore-rename` with `--find-copies-harder`,
//! decided in process only where that is exact, else asked of git for that one commit. The
//! user's `log.follow`, `log.showRoot` and `diff.renameLimit` count as they do for git.
//!
//! - **File history** is `git log [--follow] --name-status -z` limited to the path. With
//!   `follow` git continues across renames (and lists what `--follow` lists: it simplifies
//!   merges differently from a plain path-limited log); without it the list is the plain
//!   path-limited log, where a rename shows as the file being added.
//! - **Line history** is `git log -L<first>,<last>:<path>`. git prints each commit with the
//!   patch of the tracked lines; only the patch's file header is read (the names before and
//!   after), never its hunks. `-s` would drop the header and with it the path, and the
//!   `--name-status` form of `-L` needs a git newer than the supported minimum.
//!
//! # Reads never download
//!
//! Following renames and tracking lines read file contents. In a partial clone git would
//! fetch each missing blob from the promisor remote, one request at a time, behind the
//! user's back. Every command here (and blame) runs with `GIT_NO_LAZY_FETCH=1` (git 2.45 and
//! newer; older gits ignore the variable), and a read that stops on a missing object is an
//! outcome ([`FileLogOutcome::MissingObjects`]) the view can offer to fix with a fetch.
//!
//! # Threading
//!
//! Blocking; run on a background executor. The sink is called on the calling thread. Setting
//! the [`Interrupt`] stops git (the whole process group) and returns
//! [`GitError::Cancelled`]; commits already handed to the sink stay valid.

use std::cmp::{Ordering, Reverse};
use std::collections::{BinaryHeap, HashMap};
use std::ffi::{OsStr, OsString};
use std::ops::RangeInclusive;
use std::os::unix::ffi::OsStrExt as _;

use bstr::{BStr, BString, ByteSlice as _};
use gix::objs::{Find as _, FindHeader as _};
use lycoris_diff::FileStatus;

use crate::bloom::{self, BloomChain, BloomKey};
use crate::graph::HybridGraph;
use crate::{GitCommand, GitEnv, GitError, Interrupt, Oid, Output, Repository};

/// The start of each commit record in the formats below: ASCII "record separator", which no
/// status letter and no patch line starts with.
const RECORD: u8 = 0x1e;

/// `git log --format` for one commit: the record mark, then the id, the parents, the author
/// (after `.mailmap`), the author time and the subject, each ended by NUL.
const FORMAT: &str = "--format=%x1e%H%x00%P%x00%aN%x00%at%x00%s%x00";

/// One commit in a file's or a line range's history.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileCommit {
    /// The commit.
    pub oid: Oid,
    /// Its parents, first parent first.
    pub parents: Vec<Oid>,
    /// The author's name, after `.mailmap`.
    pub author: BString,
    /// When it was authored, in seconds since the Unix epoch.
    pub author_time: i64,
    /// The subject line.
    pub summary: BString,
    /// The file's path in this commit: what to ask this commit's diff for.
    pub path: BString,
    /// The path the file had before this commit, when the commit renamed or copied it.
    pub previous_path: Option<BString>,
    /// What the commit did to the file, when git said so (a merge is listed without it).
    pub status: Option<FileStatus>,
}

/// A blame, file history or line history, named so that what it lacks in a partial clone can
/// be downloaded ([`Repository::download_history_contents`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HistoryRead {
    /// [`Repository::blame`] of `path` at `at`.
    Blame {
        /// The file.
        path: BString,
        /// The commit blamed.
        at: Oid,
    },
    /// [`Repository::file_log`] of `path` from `at`.
    FileLog {
        /// The file.
        path: BString,
        /// The commit the walk starts at.
        at: Oid,
        /// Whether the walk continues across renames.
        follow: bool,
    },
    /// [`Repository::line_log`] of `lines` of `path` from `at`.
    LineLog {
        /// The file.
        path: BString,
        /// The commit the walk starts at.
        at: Oid,
        /// The lines, 1-based, both ends included.
        lines: RangeInclusive<u32>,
    },
}

impl HistoryRead {
    /// git's arguments for this read.
    pub(crate) fn args(&self) -> Vec<OsString> {
        let mut args: Vec<OsString> = Vec::new();
        let mut push = |arg: &[u8]| args.push(OsStr::from_bytes(arg).to_owned());
        match self {
            // `blame` refuses `--end-of-options`; a full object id never reads as an option.
            HistoryRead::Blame { path, at } => {
                push(b"blame");
                push(b"--incremental");
                // The view shows the blob's own lines; a `textconv` program would renumber
                // them, and is a command the repository's configuration names.
                push(b"--no-textconv");
                push(at.to_string().as_bytes());
                push(b"--");
                push(path);
            }
            HistoryRead::FileLog { path, at, follow } => {
                push(b"log");
                if *follow {
                    push(b"--follow");
                }
                for arg in [FORMAT, "--name-status", "-z", "--end-of-options"] {
                    push(arg.as_bytes());
                }
                push(at.to_string().as_bytes());
                push(b"--");
                push(path);
            }
            HistoryRead::LineLog { path, at, lines } => {
                let mut range = BString::from(format!("-L{},{}:", lines.start(), lines.end()));
                range.extend_from_slice(&line_log_path(path.as_bstr()));
                push(b"log");
                push(&range);
                push(b"--no-textconv");
                push(FORMAT.as_bytes());
                push(b"--end-of-options");
                push(at.to_string().as_bytes());
            }
        }
        args
    }
}

/// How a file or line history read ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileLogOutcome {
    /// git listed every commit.
    Done,
    /// The path is not a file in the starting commit ([`Repository::line_log`] only: a file
    /// history of a path that never existed is simply empty).
    NotFound,
    /// The line range lies outside the file, which has `lines` lines in the starting commit
    /// ([`Repository::line_log`] only).
    OutOfRange {
        /// How many lines the file has there.
        lines: u32,
    },
    /// A partial clone lacks file contents the walk needs. The commits handed to the sink
    /// before that are right; the list is incomplete.
    MissingObjects,
}

impl Repository {
    /// The commits that changed `path`, newest first, starting at commit `at`: `git log
    /// [--follow] --name-status -z <at> -- <path>`, each handed to `sink` as git prints it.
    ///
    /// When the commit-graph has changed-path Bloom filters (`BIDX`/`BDAT`) and the clone is
    /// complete, walks in process: a Bloom probe skips every commit whose first parent
    /// certainly has the same file, and renames and copies are found as git finds them
    /// (module docs), asking `git log -n 1 --follow` for a commit only where the in-process
    /// answer would not be exact. Runs `git log` instead when the filters are absent or do
    /// not line up with the graph, in partial or shallow clones, with grafts or replace
    /// refs, or when the log output is reencoded (`i18n.logOutputEncoding`).
    ///
    /// `path` is one file, taken literally (never as a pattern). With `follow` the walk
    /// continues under the file's earlier names. A background read that takes no locks and
    /// downloads nothing (module docs). Blocks.
    pub fn file_log(
        &self,
        path: &BStr,
        at: Oid,
        follow: bool,
        mut sink: impl FnMut(FileCommit),
        interrupt: &Interrupt,
    ) -> Result<FileLogOutcome, GitError> {
        if let Some(outcome) = self.file_log_bloom(path, at, follow, &mut sink, interrupt)? {
            return Ok(outcome);
        }
        let mut parser = FileLogParser::new(path);
        let read = HistoryRead::FileLog {
            path: path.to_owned(),
            at,
            follow,
        };
        let output = self
            .blob_read()
            .args(read.args())
            .on_stdout(|chunk| parser.push(chunk, &mut sink))
            .run(interrupt)?;
        parser.finish(&mut sink);
        if output.success() {
            return Ok(FileLogOutcome::Done);
        }
        if self.is_missing_objects(&output) {
            return Ok(FileLogOutcome::MissingObjects);
        }
        Err(output.into_failure())
    }

    /// In-process Bloom-accelerated [`Repository::file_log`]. Returns `Ok(None)` when it
    /// cannot answer (no Bloom filters, partial clone, grafts, non-simple path, copy mode,
    /// or unusable graph), letting [`Repository::file_log`] fall back to `git log`.
    fn file_log_bloom(
        &self,
        path: &BStr,
        at: Oid,
        follow: bool,
        sink: &mut dyn FnMut(FileCommit),
        interrupt: &Interrupt,
    ) -> Result<Option<FileLogOutcome>, GitError> {
        if !is_simple_repo_path(path.as_ref()) || self.is_partial_clone() {
            return Ok(None);
        }
        let repo = self.gix();
        let Some(settings) = LogSettings::read(&repo) else {
            return Ok(None);
        };
        // git applies `log.follow` to a log of one path (what the `git log` fallback runs).
        let follow = follow || settings.follow;
        let Some(mut hybrid) = HybridGraph::open(&repo) else {
            return Ok(None);
        };
        let Some(bloom) = BloomChain::open(&repo, hybrid.commit_graph()) else {
            return Ok(None);
        };
        if interrupt.is_interrupted() {
            return Err(GitError::Cancelled {
                what: "file history".to_owned(),
            });
        }
        let Ok(start_node) = hybrid.load(at, interrupt)? else {
            return Ok(None);
        };
        let graph_len = hybrid.graph_len();
        let odb = repo.objects.clone();
        let object_hash = repo.object_hash();
        let mailmap = repo.open_mailmap();

        let mut cur_path = path.to_owned();
        let mut cur_key = BloomKey::new(&cur_path);
        let mut seen = vec![false; hybrid.len()];
        let mut heap: BinaryHeap<(u64, Reverse<u64>, u32)> = BinaryHeap::new();
        let mut seq = 0_u64;

        let push = |node: u32,
                    seen: &mut [bool],
                    heap: &mut BinaryHeap<(u64, Reverse<u64>, u32)>,
                    seq: &mut u64,
                    hybrid: &HybridGraph| {
            if let Some(slot) = seen.get_mut(node as usize)
                && !*slot
            {
                *slot = true;
                // git's queue: committer date as git reads it (unsigned, so a pre-1970 date
                // sorts first), ties in insertion order.
                heap.push((hybrid.git_date(node), Reverse(*seq), node));
                *seq += 1;
            }
        };
        push(start_node, &mut seen, &mut heap, &mut seq, &hybrid);

        let mut parents = Vec::new();
        let mut tree_buf = Vec::new();
        let mut commit_buf = Vec::new();
        let mut popped = 0_usize;

        while let Some((_, _, node)) = heap.pop() {
            popped += 1;
            if popped.is_multiple_of(1_024) && interrupt.is_interrupted() {
                return Err(GitError::Cancelled {
                    what: "file history".to_owned(),
                });
            }
            if hybrid.parents(node, &mut parents).is_err() {
                return Ok(None);
            }
            // `--follow` turns history simplification off (the path changes during the walk):
            // git walks every parent of a merge, TREESAME or not, and never lists a merge.
            if follow && parents.len() > 1 {
                for &p in &parents {
                    push(p, &mut seen, &mut heap, &mut seq, &hybrid);
                }
                continue;
            }
            // Fast Bloom prune: guaranteed TREESAME to first parent (or absent in root).
            if node < graph_len && !bloom.maybe_changed(node, &cur_key) {
                if let Some(&p0) = parents.first() {
                    push(p0, &mut seen, &mut heap, &mut seq, &hybrid);
                }
                continue;
            }
            let Ok(cur_tree) = hybrid.root_tree(node) else {
                return Ok(None);
            };
            let cur_entry =
                bloom::tree_entry(&odb, object_hash, cur_tree, &cur_path, &mut tree_buf);

            // Root commit (0 parents). Without `log.showRoot` git prints no diff for it: a
            // plain log lists it without a status, `--follow` (which lists only commits whose
            // diff says something) not at all.
            if parents.is_empty() {
                if cur_entry.is_some() && (settings.show_root || !follow) {
                    let commit = decode_file_commit(
                        &odb,
                        object_hash,
                        &mailmap,
                        hybrid.oid(node),
                        &[],
                        cur_path.clone(),
                        None,
                        settings.show_root.then_some(FileStatus::Added),
                        &mut commit_buf,
                    )?;
                    sink(commit);
                    if interrupt.is_interrupted() {
                        return Err(GitError::Cancelled {
                            what: "file history".to_owned(),
                        });
                    }
                }
                continue;
            }

            // Merge commit (>= 2 parents, plain log only): follow the first TREESAME parent.
            if parents.len() > 1 {
                let mut treesame_parent = None;
                for &p in &parents {
                    let Ok(p_tree) = hybrid.root_tree(p) else {
                        return Ok(None);
                    };
                    if bloom::tree_entry(&odb, object_hash, p_tree, &cur_path, &mut tree_buf)
                        == cur_entry
                    {
                        treesame_parent = Some(p);
                        break;
                    }
                }
                if let Some(tp) = treesame_parent {
                    push(tp, &mut seen, &mut heap, &mut seq, &hybrid);
                    continue;
                }
                // Not TREESAME to any parent: listed without a status, every parent walked.
                let parent_oids: Vec<Oid> = parents.iter().map(|&p| hybrid.oid(p)).collect();
                let commit = decode_file_commit(
                    &odb,
                    object_hash,
                    &mailmap,
                    hybrid.oid(node),
                    &parent_oids,
                    cur_path.clone(),
                    None,
                    None,
                    &mut commit_buf,
                )?;
                sink(commit);
                if interrupt.is_interrupted() {
                    return Err(GitError::Cancelled {
                        what: "file history".to_owned(),
                    });
                }
                for &p in &parents {
                    push(p, &mut seen, &mut heap, &mut seq, &hybrid);
                }
                continue;
            }

            // Single-parent commit.
            let Some(&p0) = parents.first() else {
                continue;
            };
            let Ok(p0_tree) = hybrid.root_tree(p0) else {
                return Ok(None);
            };
            let p0_entry = bloom::tree_entry(&odb, object_hash, p0_tree, &cur_path, &mut tree_buf);
            if cur_entry == p0_entry {
                // Bloom false positive: TREESAME to first parent.
                push(p0, &mut seen, &mut heap, &mut seq, &hybrid);
                continue;
            }

            let cur_oid = hybrid.oid(node);
            let p0_oid = hybrid.oid(p0);
            let (status, previous_path) = match (p0_entry, cur_entry) {
                (Some(_), Some(_)) => (Some(FileStatus::Modified), None),
                (Some(_), None) => (Some(FileStatus::Deleted), None),
                (None, Some((target_kind, target_oid))) => {
                    if follow {
                        match self.find_rename_source(
                            &odb,
                            object_hash,
                            &FollowTarget {
                                p0_tree,
                                cur_tree,
                                cur_oid,
                                path: &cur_path,
                                kind: target_kind,
                                oid: target_oid,
                            },
                            &settings,
                            interrupt,
                        )? {
                            Some((old_path, rename_status)) => {
                                (Some(rename_status), Some(old_path))
                            }
                            None => (Some(FileStatus::Added), None),
                        }
                    } else {
                        (Some(FileStatus::Added), None)
                    }
                }
                (None, None) => {
                    push(p0, &mut seen, &mut heap, &mut seq, &hybrid);
                    continue;
                }
            };

            let commit = decode_file_commit(
                &odb,
                object_hash,
                &mailmap,
                cur_oid,
                &[p0_oid],
                cur_path.clone(),
                previous_path.clone(),
                status,
                &mut commit_buf,
            )?;
            if let Some(old_path) = previous_path {
                cur_path = old_path;
                cur_key = BloomKey::new(&cur_path);
            }
            sink(commit);
            if interrupt.is_interrupted() {
                return Err(GitError::Cancelled {
                    what: "file history".to_owned(),
                });
            }
            push(p0, &mut seen, &mut heap, &mut seq, &hybrid);
        }

        Ok(Some(FileLogOutcome::Done))
    }

    /// The earlier name of a file `--follow` finds added in a single-parent commit: what git's
    /// `try_to_follow_renames` decides (`diffcore-rename` with `--find-copies-harder`, every
    /// file of the parent a source, default 50 % similarity), as `(old path, Renamed or
    /// Copied)`, or `None` when the file is simply added.
    ///
    /// Decided in process when that is exact ([`follow_in_process`]); otherwise asks git for
    /// this one commit ([`Repository::git_follow_single_commit`]).
    fn find_rename_source(
        &self,
        odb: &gix::OdbHandle,
        object_hash: gix::hash::Kind,
        target: &FollowTarget<'_>,
        settings: &LogSettings,
        interrupt: &Interrupt,
    ) -> Result<Option<(BString, FileStatus)>, GitError> {
        match follow_in_process(odb, object_hash, target, settings, interrupt)? {
            Follow::Decided(answer) => Ok(answer),
            Follow::AskGit => self.git_follow_single_commit(target.cur_oid, target.path, interrupt),
        }
    }

    /// Runs git's own `try_to_follow_renames` for a single commit and single path.
    fn git_follow_single_commit(
        &self,
        cur_oid: Oid,
        cur_path: &BString,
        interrupt: &Interrupt,
    ) -> Result<Option<(BString, FileStatus)>, GitError> {
        let output = self
            .blob_read()
            .args([
                "log",
                "-n",
                "1",
                "--follow",
                "--name-status",
                "--format=",
                "-z",
                "--end-of-options",
            ])
            .arg(cur_oid.to_string())
            .arg("--")
            .arg(OsStr::from_bytes(cur_path.as_slice()))
            .run(interrupt)?
            .ensure_success()?;
        let trimmed = output.stdout.trim_start_with(|ch| ch == '\n' || ch == '\0');
        let mut parts = trimmed.split(|&byte| byte == 0);
        while let Some(status_bytes) = parts.next() {
            if status_bytes.is_empty() {
                break;
            }
            if status_bytes.starts_with(b"R") || status_bytes.starts_with(b"C") {
                let Some(old) = parts.next() else { break };
                let Some(new) = parts.next() else { break };
                if new == cur_path.as_slice() {
                    let kind = if status_bytes.starts_with(b"C") {
                        FileStatus::Copied
                    } else {
                        FileStatus::Renamed
                    };
                    return Ok(Some((BString::from(old), kind)));
                }
            } else {
                let _ = parts.next();
            }
        }
        Ok(None)
    }

    /// The commits that changed lines `lines` (1-based, both ends included) of `path` as it
    /// is in commit `at`, newest first: `git log -L<first>,<last>:<path> <at>`, each handed
    /// to `sink` as git prints it. git follows the lines through earlier versions and names
    /// of the file.
    ///
    /// A range outside the file and a path the commit does not have are outcomes. A
    /// background read that takes no locks and downloads nothing (module docs). Blocks.
    pub fn line_log(
        &self,
        path: &BStr,
        at: Oid,
        lines: RangeInclusive<u32>,
        mut sink: impl FnMut(FileCommit),
        interrupt: &Interrupt,
    ) -> Result<FileLogOutcome, GitError> {
        let mut parser = LineLogParser::new(path);
        let read = HistoryRead::LineLog {
            path: path.to_owned(),
            at,
            lines,
        };
        let output = self
            .blob_read()
            .args(read.args())
            .on_stdout(|chunk| parser.push(chunk, &mut sink))
            .run(interrupt)?;
        parser.finish(&mut sink);
        if output.success() {
            return Ok(FileLogOutcome::Done);
        }
        if self.is_missing_objects(&output) {
            return Ok(FileLogOutcome::MissingObjects);
        }
        let stderr = output.stderr.as_bstr();
        if stderr.contains_str("There is no path ") {
            return Ok(FileLogOutcome::NotFound);
        }
        if let Some(lines) = only_lines(stderr) {
            return Ok(FileLogOutcome::OutOfRange { lines });
        }
        Err(output.into_failure())
    }

    /// Downloads the file contents `read` lacks in a partial clone: runs the same git command
    /// once with on-demand fetching from the promisor remote allowed, through `net` (the
    /// environment of a network job, so git can ask for credentials), and throws its output
    /// away. Afterwards the read itself finds everything locally.
    ///
    /// Only ever started by the user, from the "missing file contents" offer. git fetches
    /// what it needs object by object, so a long history takes a while; `interrupt` stops it
    /// and keeps what arrived. A network operation; blocks.
    pub fn download_history_contents(
        &self,
        read: &HistoryRead,
        net: &GitEnv,
        interrupt: &Interrupt,
    ) -> Result<(), GitError> {
        let env = net.clone().with_var("GIT_LITERAL_PATHSPECS", "1");
        self.git()
            .env(&env)
            .args(read.args())
            .on_stdout(|_| {})
            .run(interrupt)?
            .ensure_success()?;
        Ok(())
    }

    /// A git command for a background read that may need file contents: no optional locks,
    /// pathspecs taken literally, and no lazy fetch from a promisor remote (module docs).
    pub(crate) fn blob_read(&self) -> GitCommand<'static> {
        let env = self
            .env()
            .clone()
            .with_var("GIT_LITERAL_PATHSPECS", "1")
            .with_var("GIT_NO_LAZY_FETCH", "1");
        self.git().env(&env).background_read()
    }

    /// Whether `output` is git giving up on an object a partial clone does not have: the
    /// repository has a promisor remote and stderr is one of git's "cannot read" endings.
    pub(crate) fn is_missing_objects(&self, output: &Output) -> bool {
        const SIGNS: [&str; 4] = [
            "lazy fetching disabled",
            "from promisor remote",
            "Cannot read blob ",
            "unable to read ",
        ];
        !output.success()
            && SIGNS
                .iter()
                .any(|sign| output.stderr.as_bstr().contains_str(sign))
            && self.is_partial_clone()
    }

    /// Whether this clone leaves objects out on purpose (`extensions.partialClone`, or a
    /// remote marked as promisor), as of when the repository was opened.
    pub(crate) fn is_partial_clone(&self) -> bool {
        let repo = self.gix();
        let config = repo.config_snapshot();
        config.string("extensions.partialClone").is_some()
            || repo.remote_names().iter().any(|name| {
                config
                    .boolean(format!("remote.{name}.promisor").as_str())
                    .unwrap_or(false)
            })
    }
}

/// `path` as `-L<range>:<path>` takes it. git reads a leading `^` or `:` of that argument's
/// path part as syntax of its own; `./` in front keeps such a name a plain path.
fn line_log_path(path: &BStr) -> BString {
    let mut safe = BString::default();
    if path.starts_with(b"^") || path.starts_with(b":") {
        safe.extend_from_slice(b"./");
    }
    safe.extend_from_slice(path);
    safe
}

/// The line count in git's `fatal: file <path> has only <n> lines`.
fn only_lines(stderr: &BStr) -> Option<u32> {
    let (_, rest) = stderr.split_once_str(" has only ")?;
    let (count, _) = rest.split_once_str(" line")?;
    count.to_str().ok()?.trim().parse().ok()
}

/// Cuts a byte stream that arrives in arbitrary chunks into records ending with a delimiter.
#[derive(Debug)]
pub(crate) struct Records {
    delimiter: u8,
    /// The start of a record whose delimiter has not arrived yet.
    pending: Vec<u8>,
}

impl Records {
    /// A splitter for records ending with `delimiter`.
    pub(crate) fn new(delimiter: u8) -> Records {
        Records {
            delimiter,
            pending: Vec::new(),
        }
    }

    /// Feeds `chunk`, calling `each` with every record it completes, without its delimiter.
    pub(crate) fn push(&mut self, chunk: &[u8], mut each: impl FnMut(&[u8])) {
        let mut rest = chunk;
        while let Some(end) = rest.find_byte(self.delimiter) {
            let (record, tail) = rest.split_at(end);
            if self.pending.is_empty() {
                each(record);
            } else {
                self.pending.extend_from_slice(record);
                each(&self.pending);
                self.pending.clear();
            }
            rest = tail.get(1..).unwrap_or_default();
        }
        self.pending.extend_from_slice(rest);
    }

    /// What arrived after the last delimiter: a final record without its terminator, or
    /// nothing.
    pub(crate) fn finish(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.pending)
    }
}

/// The header fields of a commit record (after the record mark), in [`FORMAT`]'s order.
#[derive(Debug, Default)]
struct Header {
    oid: Option<Oid>,
    parents: Vec<Oid>,
    author: BString,
    author_time: i64,
    summary: BString,
}

impl Header {
    /// Stores header field number `index` (0 = the id).
    fn set(&mut self, index: usize, field: &[u8]) {
        match index {
            0 => self.oid = field.to_str().ok().and_then(|hex| hex.parse().ok()),
            1 => {
                self.parents = field
                    .split_str(" ")
                    .filter_map(|hex| hex.to_str().ok()?.parse().ok())
                    .collect();
            }
            2 => self.author = field.into(),
            3 => {
                self.author_time = field
                    .to_str()
                    .ok()
                    .and_then(|time| time.parse().ok())
                    .unwrap_or(0);
            }
            _ => self.summary = field.into(),
        }
    }

    /// The commit, with `path` as the file's name in it.
    fn into_commit(
        self,
        path: BString,
        previous_path: Option<BString>,
        status: Option<FileStatus>,
    ) -> Option<FileCommit> {
        Some(FileCommit {
            oid: self.oid?,
            parents: self.parents,
            author: self.author,
            author_time: self.author_time,
            summary: self.summary,
            path,
            previous_path,
            status,
        })
    }
}

/// Number of NUL-ended header fields in [`FORMAT`].
const HEADER_FIELDS: usize = 5;

/// Where the file-history parser is inside a record.
#[derive(Debug)]
enum FileLogState {
    /// Before the first record, or after a complete one.
    Between,
    /// Reading header field `index` of the record.
    Header(usize),
    /// The header is complete; a status token or the next record follows.
    AfterHeader,
    /// A status token was read; `left` path tokens follow.
    Paths { left: usize },
}

/// Parses `git log --format=FORMAT --name-status -z` for one path.
///
/// NUL-separated tokens: `\x1e<id>`, parents, author, time, subject, then for a commit with
/// a change entry `\n<status>` and one path (two for a rename or copy: old, new). A token
/// that starts with the record mark where a status could stand starts the next commit (a
/// merge has no entry).
#[derive(Debug)]
struct FileLogParser {
    records: Records,
    state: FileLogState,
    header: Header,
    status: Option<FileStatus>,
    paths: Vec<BString>,
    /// The name the walk is following: the file's path in the next (older) commit.
    current: BString,
}

impl FileLogParser {
    fn new(path: &BStr) -> FileLogParser {
        FileLogParser {
            records: Records::new(0),
            state: FileLogState::Between,
            header: Header::default(),
            status: None,
            paths: Vec::new(),
            current: path.to_owned(),
        }
    }

    fn push(&mut self, chunk: &[u8], sink: &mut impl FnMut(FileCommit)) {
        // The splitter is moved out so its callback can borrow the rest of the parser.
        let mut records = std::mem::replace(&mut self.records, Records::new(0));
        records.push(chunk, |token| self.token(token, sink));
        self.records = records;
    }

    fn finish(&mut self, sink: &mut impl FnMut(FileCommit)) {
        let tail = self.records.finish();
        if !tail.is_empty() {
            self.token(&tail, sink);
        }
        self.emit(sink);
    }

    fn token(&mut self, token: &[u8], sink: &mut impl FnMut(FileCommit)) {
        match self.state {
            FileLogState::Header(index) => {
                self.header.set(index, token);
                self.state = if index + 1 == HEADER_FIELDS {
                    FileLogState::AfterHeader
                } else {
                    FileLogState::Header(index + 1)
                };
            }
            FileLogState::Paths { left } => {
                self.paths.push(token.into());
                if left <= 1 {
                    self.emit(sink);
                } else {
                    self.state = FileLogState::Paths { left: left - 1 };
                }
            }
            FileLogState::Between | FileLogState::AfterHeader => {
                if let Some(oid) = token.strip_prefix(&[RECORD]) {
                    self.emit(sink);
                    self.header.set(0, oid);
                    self.state = FileLogState::Header(1);
                } else if let Some(status) = token.trim_start().first() {
                    // git separates the header from the entry with a newline.
                    self.status = file_status(*status);
                    self.state = FileLogState::Paths {
                        left: if matches!(status, b'R' | b'C') { 2 } else { 1 },
                    };
                }
            }
        }
    }

    /// Hands the commit read so far to the sink, if there is one, and resets for the next.
    fn emit(&mut self, sink: &mut impl FnMut(FileCommit)) {
        let header = std::mem::take(&mut self.header);
        let status = self.status.take();
        let mut paths = std::mem::take(&mut self.paths);
        self.state = FileLogState::Between;
        let path = paths.pop();
        let previous = paths.pop();
        let path = path.unwrap_or_else(|| self.current.clone());
        // Older commits know the file by the name it had before a rename (or by the name of
        // the file it was copied from: `--follow` continues there).
        if let Some(previous) = &previous {
            self.current.clone_from(previous);
        }
        if let Some(commit) = header.into_commit(path, previous, status) {
            sink(commit);
        }
    }
}

/// The status a `--name-status` letter names.
fn file_status(letter: u8) -> Option<FileStatus> {
    match letter {
        b'A' => Some(FileStatus::Added),
        b'D' => Some(FileStatus::Deleted),
        b'M' | b'T' => Some(FileStatus::Modified),
        b'R' => Some(FileStatus::Renamed),
        b'C' => Some(FileStatus::Copied),
        _ => None,
    }
}

/// Parses `git log -L… --format=FORMAT`: per commit one header line (the fields of
/// [`FORMAT`], NUL-separated, behind the record mark), then the patch of the tracked lines.
/// Of the patch only the `---`/`+++` names right after `diff --git` are read.
#[derive(Debug)]
struct LineLogParser {
    records: Records,
    header: Option<Header>,
    /// Between a commit's first `diff --git` line and its first hunk: where names are read.
    in_file_header: bool,
    old_name: Option<BString>,
    new_name: Option<BString>,
    /// The file's path in the next (older) commit without a patch of its own.
    current: BString,
}

impl LineLogParser {
    fn new(path: &BStr) -> LineLogParser {
        LineLogParser {
            records: Records::new(b'\n'),
            header: None,
            in_file_header: false,
            old_name: None,
            new_name: None,
            current: path.to_owned(),
        }
    }

    fn push(&mut self, chunk: &[u8], sink: &mut impl FnMut(FileCommit)) {
        let mut records = std::mem::replace(&mut self.records, Records::new(b'\n'));
        records.push(chunk, |line| self.line(line, sink));
        self.records = records;
    }

    fn finish(&mut self, sink: &mut impl FnMut(FileCommit)) {
        let tail = self.records.finish();
        if !tail.is_empty() {
            self.line(&tail, sink);
        }
        self.emit(sink);
    }

    fn line(&mut self, line: &[u8], sink: &mut impl FnMut(FileCommit)) {
        if let Some(fields) = line.strip_prefix(&[RECORD]) {
            self.emit(sink);
            let mut header = Header::default();
            for (index, field) in fields.split_str("\0").take(HEADER_FIELDS).enumerate() {
                header.set(index, field);
            }
            self.header = Some(header);
            return;
        }
        if line.starts_with(b"diff --git ") {
            self.in_file_header = self.new_name.is_none();
        } else if line.starts_with(b"@@") {
            // Past the file header: a content line may look like anything.
            self.in_file_header = false;
        } else if self.in_file_header {
            if let Some(name) = line.strip_prefix(b"--- ") {
                self.old_name = patch_name(name);
            } else if let Some(name) = line.strip_prefix(b"+++ ") {
                self.new_name = patch_name(name);
            }
        }
    }

    fn emit(&mut self, sink: &mut impl FnMut(FileCommit)) {
        let Some(header) = self.header.take() else {
            return;
        };
        self.in_file_header = false;
        let old = self.old_name.take();
        let new = self.new_name.take();
        let path = new
            .clone()
            .or_else(|| old.clone())
            .unwrap_or_else(|| self.current.clone());
        let status = match (&old, &new) {
            (None, Some(_)) => Some(FileStatus::Added),
            (Some(_), None) => Some(FileStatus::Deleted),
            (Some(old), Some(new)) if old != new => Some(FileStatus::Renamed),
            (Some(_), Some(_)) => Some(FileStatus::Modified),
            (None, None) => None,
        };
        let previous = old.filter(|_| status == Some(FileStatus::Renamed));
        // Older commits know the file by the name this commit's patch starts from.
        if let Some(previous) = &previous {
            self.current.clone_from(previous);
        } else {
            self.current.clone_from(&path);
        }
        if let Some(commit) = header.into_commit(path, previous, status) {
            sink(commit);
        }
    }
}

/// The path a patch's `---` or `+++` line names (after the marker): `None` for `/dev/null`.
/// git quotes unusual names C-style, ends a name holding spaces with a tab, and puts `a/` or
/// `b/` in front.
fn patch_name(name: &[u8]) -> Option<BString> {
    let name = name.strip_suffix(b"\t").unwrap_or(name);
    if name == b"/dev/null" {
        return None;
    }
    let name = unquote_path(name);
    let stripped = name
        .find_byte(b'/')
        .and_then(|slash| name.get(slash + 1..))
        .unwrap_or(&name);
    Some(stripped.into())
}

/// A path as git prints it in line-oriented output: as is, or C-quoted (`"a\tb\303\251"`)
/// when it holds a control character, a quote or a backslash. Malformed quoting is returned
/// unchanged.
pub(crate) fn unquote_path(text: &[u8]) -> BString {
    let Some(inner) = text
        .strip_prefix(b"\"")
        .and_then(|rest| rest.strip_suffix(b"\""))
    else {
        return text.into();
    };
    let mut out = Vec::with_capacity(inner.len());
    let mut bytes = inner.iter().copied();
    while let Some(byte) = bytes.next() {
        if byte != b'\\' {
            out.push(byte);
            continue;
        }
        let decoded = match bytes.next() {
            Some(b'a') => 0x07,
            Some(b'b') => 0x08,
            Some(b't') => b'\t',
            Some(b'n') => b'\n',
            Some(b'v') => 0x0b,
            Some(b'f') => 0x0c,
            Some(b'r') => b'\r',
            Some(escape @ (b'"' | b'\\')) => escape,
            Some(first @ b'0'..=b'3') => {
                let digits = [bytes.next(), bytes.next()];
                let mut value = first - b'0';
                for digit in digits {
                    match digit {
                        Some(digit @ b'0'..=b'7') => value = value * 8 + (digit - b'0'),
                        _ => return text.into(),
                    }
                }
                value
            }
            _ => return text.into(),
        };
        out.push(decoded);
    }
    out.into()
}

/// Whether `path` is a clean repository-relative path with no `.`/`..` segments or leading
/// or trailing slashes (anything unusual falls back to git's pathspec normalization).
pub(crate) fn is_simple_repo_path(path: &[u8]) -> bool {
    !path.is_empty()
        && !path.starts_with(b"/")
        && !path.ends_with(b"/")
        && path
            .split(|&b| b == b'/')
            .all(|seg| !seg.is_empty() && seg != b"." && seg != b"..")
}

/// Decodes `oid` from `odb` into a [`FileCommit`] matching `FORMAT` (`%H`, `%P`, `%aN`,
/// `%at`, `%s`).
#[expect(
    clippy::too_many_arguments,
    reason = "internal helper constructing FileCommit from already-resolved walk fields"
)]
fn decode_file_commit(
    odb: &gix::OdbHandle,
    object_hash: gix::hash::Kind,
    mailmap: &gix::mailmap::Snapshot,
    oid: Oid,
    parents: &[Oid],
    path: BString,
    previous_path: Option<BString>,
    status: Option<FileStatus>,
    buffer: &mut Vec<u8>,
) -> Result<FileCommit, GitError> {
    let id = gix::ObjectId::from(oid);
    let data = odb
        .try_find(&id, buffer)
        .map_err(|error| GitError::gix(format!("cannot read commit {oid}"), error))?
        .ok_or_else(|| GitError::NotFound {
            what: format!("commit {oid}"),
        })?;
    let commit = gix::objs::CommitRef::from_bytes(data.data, object_hash)
        .map_err(|error| GitError::gix(format!("cannot decode commit {oid}"), error))?;
    let raw_author = commit
        .author()
        .map_err(|error| GitError::gix(format!("cannot decode author of {oid}"), error))?;
    // `%at` prints nothing for a date git cannot read, a negative one included; the
    // `git log` reader takes that as 0.
    let author_time = raw_author.time().map_or(0, |t| t.seconds.max(0));
    let resolved = mailmap.resolve(raw_author.trim());
    let latin1 = commit.encoding.is_some_and(|name| {
        name.eq_ignore_ascii_case(b"iso-8859-1")
            || name.eq_ignore_ascii_case(b"iso8859-1")
            || name.eq_ignore_ascii_case(b"latin1")
    });
    let reencode = |text: BString| if latin1 { latin1_to_utf8(&text) } else { text };
    Ok(FileCommit {
        oid,
        parents: parents.to_vec(),
        author: reencode(resolved.name),
        author_time,
        summary: reencode(subject(commit.message)),
        path,
        previous_path,
        status,
    })
}

/// What git's `%s` prints for a commit message: leading blank lines skipped, then the
/// lines of the first paragraph without their trailing whitespace, joined by spaces
/// (`format_subject`; leading whitespace stays).
fn subject(message: &[u8]) -> BString {
    let is_space = |byte: &u8| matches!(byte, b' ' | b'\t' | b'\n' | b'\r');
    let mut out = BString::default();
    let mut started = false;
    for line in message.split_inclusive(|&byte| byte == b'\n') {
        let end = line
            .iter()
            .rposition(|byte| !is_space(byte))
            .map_or(0, |at| at + 1);
        let Some(text) = line.get(..end).filter(|text| !text.is_empty()) else {
            if started {
                break;
            }
            continue;
        };
        if started {
            out.push(b' ');
        }
        out.extend_from_slice(text);
        started = true;
    }
    out
}

/// `text` (ISO-8859-1) as UTF-8: what git's reencoding prints for a commit marked latin1.
fn latin1_to_utf8(text: &[u8]) -> BString {
    let decoded: String = text.iter().map(|&byte| char::from(byte)).collect();
    BString::from(decoded)
}

/// Whether a tree entry is a regular file (`100644` or `100755`): the only kind git's
/// `estimate_similarity` scores, and the kind exact matches compare without their modes.
fn is_regular(kind: gix::objs::tree::EntryKind) -> bool {
    matches!(
        kind,
        gix::objs::tree::EntryKind::Blob | gix::objs::tree::EntryKind::BlobExecutable
    )
}

/// The settings in the user's configuration that change what `git log [--follow]
/// --name-status` prints for one path, read once per walk.
#[derive(Debug)]
struct LogSettings {
    /// `log.follow`: git follows renames in a log of one path even without `--follow`.
    follow: bool,
    /// `log.showRoot` (default true): whether git prints the root commit's diff.
    show_root: bool,
    /// Whether `diff.renameLimit` is set: it bounds `--follow`'s inexact rename search,
    /// which then only git itself decides.
    rename_limit_set: bool,
}

impl LogSettings {
    /// Reads the settings, or `None` when the output is reencoded (`i18n.logOutputEncoding`
    /// or `i18n.commitEncoding` other than UTF-8), which only git's own log reproduces.
    fn read(repo: &gix::Repository) -> Option<LogSettings> {
        let config = repo.config_snapshot();
        for key in ["i18n.logOutputEncoding", "i18n.commitEncoding"] {
            if let Some(value) = config.string(key)
                && !is_utf8_name(value.as_ref())
            {
                return None;
            }
        }
        Some(LogSettings {
            follow: config.boolean("log.follow").unwrap_or(false),
            show_root: config.boolean("log.showRoot").unwrap_or(true),
            rename_limit_set: config.string("diff.renameLimit").is_some(),
        })
    }
}

/// Whether an encoding name means UTF-8 to git (`utf-8`, `UTF8`, …).
fn is_utf8_name(name: &BStr) -> bool {
    name.eq_ignore_ascii_case(b"utf-8") || name.eq_ignore_ascii_case(b"utf8")
}

/// A file `--follow` found added in a single-parent commit: where to look for its source.
struct FollowTarget<'a> {
    /// The parent's root tree.
    p0_tree: gix::ObjectId,
    /// The commit's root tree.
    cur_tree: gix::ObjectId,
    /// The commit.
    cur_oid: Oid,
    /// The file's path in the commit.
    path: &'a BString,
    /// Its kind there.
    kind: gix::objs::tree::EntryKind,
    /// Its blob.
    oid: gix::ObjectId,
}

/// One rename source of git's `--find-copies-harder`: a regular file of the parent.
struct Source {
    /// Byte range inside [`SourceList::paths`].
    path: std::ops::Range<usize>,
    oid: gix::ObjectId,
    /// Gone from (or a directory in) the commit: git's "deleted" source, the only kind a
    /// rename (rather than a copy) can come from.
    deleted: bool,
}

/// All regular files of a parent tree in git's tree order, with paths stored contiguously in
/// one byte arena to avoid tens of thousands of per-file heap allocations.
#[derive(Default)]
struct SourceList {
    paths: Vec<u8>,
    sources: Vec<Source>,
    files: usize,
}

impl SourceList {
    fn path_of(&self, source: &Source) -> &[u8] {
        self.paths.get(source.path.clone()).unwrap_or_default()
    }

    fn push_file(&mut self, path: &[u8], oid: gix::ObjectId, deleted: bool) {
        let start = self.paths.len();
        self.paths.extend_from_slice(path);
        let end = self.paths.len();
        self.sources.push(Source {
            path: start..end,
            oid,
            deleted,
        });
    }
}

/// Owned decoded entry from one tree object, used only when diffing two differing trees.
struct OwnedEntry {
    name: Vec<u8>,
    kind: gix::objs::tree::EntryKind,
    oid: gix::ObjectId,
}

/// The entries of tree `id`, in tree order, reusing `buf`; `Err` when it cannot be read.
fn read_tree_into(
    odb: &gix::OdbHandle,
    object_hash: gix::hash::Kind,
    id: gix::ObjectId,
    buf: &mut Vec<u8>,
) -> Result<Vec<OwnedEntry>, ()> {
    let data = odb.try_find(&id, buf).map_err(|_| ())?.ok_or(())?;
    if data.kind != gix::object::Kind::Tree {
        return Err(());
    }
    let mut entries = Vec::new();
    for entry in gix::objs::TreeRefIter::from_bytes(data.data, object_hash) {
        let entry = entry.map_err(|_| ())?;
        entries.push(OwnedEntry {
            name: entry.filename.as_bytes().to_vec(),
            kind: entry.mode.kind(),
            oid: entry.oid.to_owned(),
        });
    }
    Ok(entries)
}

/// Every regular file under tree `id` (at `prefix`) in tree order, each marked `deleted` or not
/// as given, with one buffer per recursion depth (`bufs`).
fn collect_all_sources(
    odb: &gix::OdbHandle,
    object_hash: gix::hash::Kind,
    id: gix::ObjectId,
    deleted: bool,
    prefix: &mut Vec<u8>,
    bufs: &mut Vec<Vec<u8>>,
    depth: usize,
    out: &mut SourceList,
) -> Result<(), ()> {
    if bufs.len() <= depth {
        bufs.resize_with(depth + 1, Vec::new);
    }
    let mut buf = std::mem::take(bufs.get_mut(depth).ok_or(())?);
    let result = (|| -> Result<(), ()> {
        let data = odb.try_find(&id, &mut buf).map_err(|_| ())?.ok_or(())?;
        if data.kind != gix::object::Kind::Tree {
            return Err(());
        }
        for entry in gix::objs::TreeRefIter::from_bytes(data.data, object_hash) {
            let entry = entry.map_err(|_| ())?;
            let saved = prefix.len();
            push_segment(prefix, entry.filename.as_bytes());
            let kind = entry.mode.kind();
            if kind == gix::objs::tree::EntryKind::Tree {
                let child = entry.oid.to_owned();
                collect_all_sources(
                    odb,
                    object_hash,
                    child,
                    deleted,
                    prefix,
                    bufs,
                    depth + 1,
                    out,
                )?;
            } else {
                out.files += 1;
                if is_regular(kind) {
                    out.push_file(prefix, entry.oid.to_owned(), deleted);
                }
            }
            prefix.truncate(saved);
        }
        Ok(())
    })();
    if let Some(slot) = bufs.get_mut(depth) {
        *slot = buf;
    }
    result
}

/// Every regular file of `old` (at `prefix`) in tree order, marking those git lists as deleted
/// in the diff to `new`: gone, or replaced by a directory.
fn collect_sources_diff(
    odb: &gix::OdbHandle,
    object_hash: gix::hash::Kind,
    old: gix::ObjectId,
    new: gix::ObjectId,
    prefix: &mut Vec<u8>,
    bufs: &mut Vec<Vec<u8>>,
    scratch: &mut Vec<u8>,
    out: &mut SourceList,
) -> Result<(), ()> {
    if old == new {
        return collect_all_sources(odb, object_hash, old, false, prefix, bufs, 0, out);
    }
    let a_entries = read_tree_into(odb, object_hash, old, scratch)?;
    let b_entries = read_tree_into(odb, object_hash, new, scratch)?;
    let is_tree = |entry: &OwnedEntry| entry.kind == gix::objs::tree::EntryKind::Tree;
    let mut b_iter = b_entries.iter().peekable();
    for a in &a_entries {
        // Entries of `new` that sort before `a` are additions: irrelevant here.
        while b_iter
            .peek()
            .is_some_and(|b| cmp_tree_name(&a.name, is_tree(a), &b.name, is_tree(b)).is_gt())
        {
            b_iter.next();
        }
        let saved = prefix.len();
        push_segment(prefix, &a.name);
        let same_name = b_iter
            .peek()
            .filter(|b| cmp_tree_name(&a.name, is_tree(a), &b.name, is_tree(b)).is_eq());
        match same_name {
            // Both directories (a name is equal only when both are or both are not).
            Some(b) if is_tree(a) => {
                collect_sources_diff(odb, object_hash, a.oid, b.oid, prefix, bufs, scratch, out)?;
            }
            // A file in both (maybe of another type): modified or unmodified, not deleted.
            Some(_) => {
                out.files += 1;
                if is_regular(a.kind) {
                    out.push_file(prefix, a.oid, false);
                }
            }
            None if is_tree(a) => {
                collect_all_sources(odb, object_hash, a.oid, true, prefix, bufs, 0, out)?;
            }
            None => {
                out.files += 1;
                if is_regular(a.kind) {
                    out.push_file(prefix, a.oid, true);
                }
            }
        }
        prefix.truncate(saved);
    }
    Ok(())
}

/// The part of `path` after its last `/`.
fn basename(path: &[u8]) -> &[u8] {
    path.rsplit(|&byte| byte == b'/').next().unwrap_or(path)
}

/// Most files git's default `diff.renameLimit` (1000, squared) lets `--follow` score.
const DEFAULT_RENAME_SOURCES: usize = 1_000_000;
/// Most blobs scored in process before asking git instead.
const MAX_IN_PROCESS_CANDIDATES: usize = 256;
/// Exact-match candidates git looks at before it picks one (`find_identical_files`).
const IDENTICAL_ALTERNATIVES: usize = 100;
/// Sources git keeps per destination before it looks for a rename (`NUM_CANDIDATE_PER_DST`).
const CANDIDATES_PER_DST: usize = 4;
/// git's default minimum similarity (`DEFAULT_RENAME_SCORE`, 50 % of `MAX_SCORE`).
const MIN_SCORE: u32 = 30_000;
/// Hash modulus of git's `diffcore-delta.c` (`HASHBASE`).
const DELTA_HASHBASE: usize = 107_927;
/// Maximum similarity score in git (`MAX_SCORE`).
const DELTA_MAX_SCORE: u32 = 60_000;

/// The highest score a source of `src_size` bytes can reach against a destination of
/// `dst_size` bytes: git counts at most the smaller file's bytes as copied.
fn score_bound(src_size: u64, dst_size: u64) -> u32 {
    let max = src_size.max(dst_size);
    if max == 0 || src_size == 0 || dst_size == 0 {
        return 0;
    }
    let scaled = u128::from(src_size.min(dst_size)) * u128::from(DELTA_MAX_SCORE) / u128::from(max);
    u32::try_from(scaled).unwrap_or(DELTA_MAX_SCORE)
}

/// Whether git's `estimate_similarity` scores this pair at all at the default minimum
/// score: it gives 0 without looking when the sizes differ too much (`2 * min < max`).
fn size_can_reach_50pct(src_size: u64, dst_size: u64) -> bool {
    src_size > 0
        && dst_size > 0
        && src_size.min(dst_size).saturating_mul(2) >= src_size.max(dst_size)
}

/// What the in-process rename and copy search for one commit concluded.
enum Follow {
    /// git's answer: `Some((old path, Renamed or Copied))`, or `None` for a plain addition.
    Decided(Option<(BString, FileStatus)>),
    /// Not decidable exactly in process: ask git for this commit.
    AskGit,
}

/// git's `diffcore-rename` for the one file `--follow` found added, decided in process
/// when that is exact: `Ok(Some(Some((old, status))))` for a rename or copy,
/// `Ok(Follow::Decided(None))` for a plain addition, `Ok(Follow::AskGit)` to ask git.
///
/// git registers every file of the parent as a source (`--find-copies-harder`), in path
/// order; a deleted file is "unused", the others are already "used" once.
///
/// 1. **Exact matches** (`find_identical_files`): every regular source with the target's
///    blob is a candidate, scored "unused" + "same basename"; the first highest score in
///    path order wins (a score of 2 stops at once), looking at most at 100. An unused
///    (deleted) winner is a rename, any other a copy.
/// 2. **Similar files** (`estimate_similarity`, `record_if_better`, `find_renames`): each
///    regular source within the size bound is scored with git's `diffcore-delta`; git keeps
///    the best four (score, then same basename) and takes the best deleted one among them
///    as a rename, else the best of all as a copy, if it reaches 50 %. Only sources that
///    can matter are read: those whose size allows the deciding score.
///
/// Asks git for: an empty or non-regular target, unreadable objects, a configured
/// `diff.renameLimit` or more files than the default limit allows, more than
/// [`MAX_IN_PROCESS_CANDIDATES`] blobs to score, a `\r\n` in the target or in a source whose
/// score as text or as binary (attributes decide which) could reach the deciding score, and
/// equal (score, basename) pairs at the deciding place (git breaks those by slot order).
fn follow_in_process(
    odb: &gix::OdbHandle,
    object_hash: gix::hash::Kind,
    target: &FollowTarget<'_>,
    settings: &LogSettings,
    interrupt: &Interrupt,
) -> Result<Follow, GitError> {
    if !is_regular(target.kind) {
        return Ok(Follow::AskGit);
    }
    let Some(dst_size) = blob_size(odb, target.oid) else {
        return Ok(Follow::AskGit);
    };
    if dst_size == 0 {
        return Ok(Follow::AskGit);
    }
    let mut list = SourceList::default();
    if collect_sources_diff(
        odb,
        object_hash,
        target.p0_tree,
        target.cur_tree,
        &mut Vec::new(),
        &mut Vec::new(),
        &mut Vec::new(),
        &mut list,
    )
    .is_err()
    {
        return Ok(Follow::AskGit);
    }
    let sources = &list.sources;
    let files = list.files;
    if interrupt.is_interrupted() {
        return Err(GitError::Cancelled {
            what: "file history".to_owned(),
        });
    }
    let target_name = basename(target.path);

    // 1. Exact matches.
    let mut best: Option<(&Source, u8)> = None;
    for source in sources
        .iter()
        .filter(|source| source.oid == target.oid)
        .take(IDENTICAL_ALTERNATIVES)
    {
        let score =
            u8::from(source.deleted) + u8::from(basename(list.path_of(source)) == target_name);
        if best.is_none_or(|(_, best_score)| score > best_score) {
            best = Some((source, score));
            if score == 2 {
                break;
            }
        }
    }
    if let Some((source, _)) = best {
        let status = if source.deleted {
            FileStatus::Renamed
        } else {
            FileStatus::Copied
        };
        return Ok(Follow::Decided(Some((
            BString::from(list.path_of(source)),
            status,
        ))));
    }

    // 2. Similar files.
    if settings.rename_limit_set || files > DEFAULT_RENAME_SOURCES {
        return Ok(Follow::AskGit);
    }
    let Some(sized) = collect_sized_sources(odb, sources, dst_size, interrupt)? else {
        return Ok(Follow::AskGit);
    };
    let mut dst_buf = Vec::new();
    let Ok(Some(dst_data)) = odb.try_find(&target.oid, &mut dst_buf) else {
        return Ok(Follow::AskGit);
    };
    if dst_data.kind != gix::object::Kind::Blob || has_crlf(dst_data.data) {
        return Ok(Follow::AskGit);
    }
    let table = DeltaTable::new(dst_data.data);
    let mut scored: Vec<Scored> = Vec::new();
    let score_all = |indices: Vec<usize>, scored: &mut Vec<Scored>| {
        if scored.len() + indices.len() > MAX_IN_PROCESS_CANDIDATES {
            return Ok(false);
        }
        let mut oids: Vec<gix::ObjectId> = indices
            .iter()
            .filter_map(|&index| sources.get(index).map(|source| source.oid))
            .collect();
        // A blob at several paths (vendored copies) is scored once.
        oids.sort_unstable();
        oids.dedup();
        let Some(scores) = score_blob_oids(odb, &table, &oids, interrupt)? else {
            return Ok(false);
        };
        let scores: HashMap<gix::ObjectId, (u32, u32)> = oids.into_iter().zip(scores).collect();
        for index in indices {
            if let Some(source) = sources.get(index)
                && let Some(&(score, high)) = scores.get(&source.oid)
            {
                scored.push(Scored {
                    index,
                    score,
                    high,
                    same_name: basename(list.path_of(source)) == target_name,
                    deleted: source.deleted,
                });
            }
        }
        Ok::<bool, GitError>(true)
    };
    let deleted_indices: Vec<usize> = sized
        .iter()
        .filter(|&&(index, _)| sources.get(index).is_some_and(|source| source.deleted))
        .map(|&(index, _)| index)
        .collect();
    if !score_all(deleted_indices, &mut scored)? {
        return Ok(Follow::AskGit);
    }
    // A source holding `\r\n` scores differently as text or binary (attributes decide), so
    // it has a range; one whose range reaches the deciding score leaves the answer to git,
    // one entirely below it cannot change the answer.
    let best_deleted = scored
        .iter()
        .filter(|candidate| candidate.exact())
        .max_by_key(|candidate| candidate.key())
        .copied();
    let threshold = best_deleted.map_or(MIN_SCORE, |best| best.score.max(MIN_SCORE));
    if scored
        .iter()
        .any(|candidate| !candidate.exact() && candidate.high >= threshold)
    {
        return Ok(Follow::AskGit);
    }
    let others: Vec<usize> = sized
        .iter()
        .filter(|&&(index, size)| {
            sources.get(index).is_some_and(|source| !source.deleted)
                && score_bound(size, dst_size) >= threshold
        })
        .map(|&(index, _)| index)
        .collect();
    if !score_all(others, &mut scored)? {
        return Ok(Follow::AskGit);
    }
    if scored
        .iter()
        .any(|candidate| !candidate.exact() && candidate.high >= threshold)
    {
        return Ok(Follow::AskGit);
    }
    scored.retain(Scored::exact);
    let ties = |winner: &Scored| {
        scored
            .iter()
            .any(|other| other.index != winner.index && other.key() == winner.key())
    };
    let source_of = |winner: &Scored, status| {
        sources.get(winner.index).map_or(Follow::AskGit, |source| {
            Follow::Decided(Some((BString::from(list.path_of(source)), status)))
        })
    };
    // First pass: the best deleted source, if it reached 50 % and stayed in the best four.
    if let Some(best) = best_deleted
        && best.score >= MIN_SCORE
    {
        if ties(&best) {
            return Ok(Follow::AskGit);
        }
        let better = scored
            .iter()
            .filter(|other| other.key() > best.key())
            .count();
        if better < CANDIDATES_PER_DST {
            return Ok(source_of(&best, FileStatus::Renamed));
        }
    }
    // Second pass: the best source of all, as a copy.
    match scored.iter().max_by_key(|candidate| candidate.key()) {
        Some(top) if top.score >= MIN_SCORE => {
            if ties(top) || top.deleted {
                return Ok(Follow::AskGit);
            }
            Ok(source_of(top, FileStatus::Copied))
        }
        _ => Ok(Follow::Decided(None)),
    }
}

/// A scored rename source: its place in `sources`, git's score and tie-breaker.
#[derive(Clone, Copy, Debug)]
struct Scored {
    index: usize,
    /// The score (the lower one when text and binary differ).
    score: u32,
    /// The higher score when text and binary differ, else `score`.
    high: u32,
    same_name: bool,
    deleted: bool,
}

impl Scored {
    /// Whether the score does not depend on text or binary.
    fn exact(&self) -> bool {
        self.score == self.high
    }

    /// git's order of candidates (`score_compare`): score, then same basename.
    fn key(&self) -> (u32, bool) {
        (self.score, self.same_name)
    }
}

/// Sources by index with their blob sizes; `None` when a blob cannot be read.
type SizedBatch = Result<Option<Vec<(usize, u64)>>, GitError>;

/// Finds `(source_index, blob_size)` for every source within the 50 % size bound of
/// `dst_size`, reading headers in parallel across threads on large trees; `None` when a source
/// blob cannot be read.
fn collect_sized_sources(
    odb: &gix::OdbHandle,
    sources: &[Source],
    dst_size: u64,
    interrupt: &Interrupt,
) -> SizedBatch {
    let scan_slice = |local_odb: &gix::OdbHandle, base: usize, slice: &[Source]| -> SizedBatch {
        let mut out = Vec::new();
        for (offset, source) in slice.iter().enumerate() {
            if offset.is_multiple_of(1_024) && interrupt.is_interrupted() {
                return Err(GitError::Cancelled {
                    what: "file history".to_owned(),
                });
            }
            let Some(size) = blob_size(local_odb, source.oid) else {
                return Ok(None);
            };
            if size_can_reach_50pct(size, dst_size) {
                out.push((base + offset, size));
            }
        }
        Ok(Some(out))
    };
    let workers = if sources.len() >= 1_024 {
        std::thread::available_parallelism()
            .map_or(1, std::num::NonZeroUsize::get)
            .clamp(1, 8)
    } else {
        1
    };
    if workers == 1 {
        return scan_slice(odb, 0, sources);
    }
    let chunk_size = sources.len().div_ceil(workers);
    let results: Vec<SizedBatch> = std::thread::scope(|scope| {
        let handles: Vec<_> = sources
            .chunks(chunk_size)
            .enumerate()
            .map(|(chunk_idx, chunk)| {
                let local_odb = odb.clone();
                let base = chunk_idx * chunk_size;
                scope.spawn(move || scan_slice(&local_odb, base, chunk))
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().unwrap_or(Ok(None)))
            .collect()
    });
    let mut sized = Vec::new();
    for part in results {
        let Some(entries) = part? else {
            return Ok(None);
        };
        sized.extend(entries);
    }
    Ok(Some(sized))
}

/// The size of blob `oid`, or `None` when it is missing or not a blob.
fn blob_size(odb: &gix::OdbHandle, oid: gix::ObjectId) -> Option<u64> {
    odb.try_header(&oid)
        .ok()
        .flatten()
        .filter(|header| header.kind == gix::object::Kind::Blob)
        .map(|header| header.size)
}

/// Whether `data` holds a `\r\n`, which git's `diffcore-delta` skips the `\r` of in text
/// (attributes decide what is text), so the score depends on them.
fn has_crlf(data: &[u8]) -> bool {
    data.find(b"\r\n").is_some()
}

/// Dense hash-count table matching git's `diffcore-delta.c::hash_chars` for one destination
/// blob without `\r\n` (so text and binary hash the same).
struct DeltaTable {
    size: u64,
    counts: Vec<u32>,
}

impl DeltaTable {
    #[expect(
        clippy::indexing_slicing,
        reason = "hash is reduced modulo DELTA_HASHBASE == counts.len()"
    )]
    fn new(data: &[u8]) -> DeltaTable {
        let mut counts = vec![0_u32; DELTA_HASHBASE];
        hash_delta_spans(data, false, |hash, len| {
            counts[hash] = counts[hash].saturating_add(len);
        });
        DeltaTable {
            size: u64::try_from(data.len()).unwrap_or(u64::MAX),
            counts,
        }
    }

    /// git's similarity score (`0..=60_000`) of `src_data` against this destination (which
    /// holds no `\r\n`): bytes in spans both share, scaled by the larger size. `text` skips
    /// the `\r` of each `\r\n` in `src_data`, as git does for a text file.
    #[expect(
        clippy::indexing_slicing,
        reason = "hash is reduced modulo DELTA_HASHBASE == src_counts.len() == self.counts.len()"
    )]
    fn score(
        &self,
        src_data: &[u8],
        text: bool,
        src_counts: &mut [u32],
        touched: &mut Vec<usize>,
    ) -> u32 {
        let src_size = u64::try_from(src_data.len()).unwrap_or(u64::MAX);
        let max_size = self.size.max(src_size);
        if max_size == 0 || src_size == 0 || self.size == 0 {
            return 0;
        }
        touched.clear();
        hash_delta_spans(src_data, text, |hash, len| {
            if src_counts[hash] == 0 {
                touched.push(hash);
            }
            src_counts[hash] = src_counts[hash].saturating_add(len);
        });
        let mut copied: u64 = 0;
        for &hash in touched.iter() {
            let shared = src_counts[hash].min(self.counts[hash]);
            copied = copied.saturating_add(u64::from(shared));
            src_counts[hash] = 0;
        }
        let scaled =
            (u128::from(copied.min(max_size)) * u128::from(DELTA_MAX_SCORE)) / u128::from(max_size);
        u32::try_from(scaled).unwrap_or(DELTA_MAX_SCORE)
    }
}

/// Port of git's `diffcore-delta.c::hash_chars`: spans end at a newline or after 64 bytes;
/// `on_span(hash, length)` for each. `text` skips a `\r` right before a `\n`.
fn hash_delta_spans(data: &[u8], text: bool, mut on_span: impl FnMut(usize, u32)) {
    let mut first: u32 = 0;
    let mut second: u32 = 0;
    let mut len: u32 = 0;
    for (at, &byte) in data.iter().enumerate() {
        if text && byte == b'\r' && data.get(at + 1) == Some(&b'\n') {
            continue;
        }
        let prev = first;
        first = ((first << 7) ^ (second >> 25)).wrapping_add(u32::from(byte));
        second = (second << 7) ^ (prev >> 25);
        len += 1;
        if len == 64 || byte == b'\n' {
            let hash = (first.wrapping_add(second.wrapping_mul(0x61)) as usize) % DELTA_HASHBASE;
            on_span(hash, len);
            len = 0;
            first = 0;
            second = 0;
        }
    }
    if len != 0 {
        let hash = (first.wrapping_add(second.wrapping_mul(0x61)) as usize) % DELTA_HASHBASE;
        on_span(hash, len);
    }
}

/// Scores for one chunk of blob ids, as (lower, higher) of binary and text (equal without
/// `\r\n`); `None` when any is missing or not a blob.
type ScoreBatch = Result<Option<Vec<(u32, u32)>>, GitError>;

/// Scores blob ids against `dst`, in parallel across scoped threads when worthwhile.
fn score_blob_oids(
    odb: &gix::OdbHandle,
    dst: &DeltaTable,
    oids: &[gix::ObjectId],
    interrupt: &Interrupt,
) -> ScoreBatch {
    if oids.is_empty() {
        return Ok(Some(Vec::new()));
    }
    let workers = if oids.len() >= 2 && dst.size >= 32_768 {
        std::thread::available_parallelism()
            .map_or(1, std::num::NonZeroUsize::get)
            .clamp(1, 8)
            .min(oids.len())
    } else {
        1
    };
    if workers > 1 {
        let chunk_size = oids.len().div_ceil(workers);
        let chunk_results: Vec<ScoreBatch> = std::thread::scope(|scope| {
            let handles: Vec<_> = oids
                .chunks(chunk_size)
                .map(|chunk| {
                    let local_odb = odb.clone();
                    scope.spawn(move || score_blob_oids_serial(&local_odb, dst, chunk, interrupt))
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().unwrap_or(Ok(None)))
                .collect()
        });
        let mut out = Vec::with_capacity(oids.len());
        for result in chunk_results {
            let Some(part) = result? else {
                return Ok(None);
            };
            out.extend(part);
        }
        return Ok(Some(out));
    }
    score_blob_oids_serial(odb, dst, oids, interrupt)
}

fn score_blob_oids_serial(
    odb: &gix::OdbHandle,
    dst: &DeltaTable,
    oids: &[gix::ObjectId],
    interrupt: &Interrupt,
) -> ScoreBatch {
    let mut buf = Vec::new();
    let mut src_counts = vec![0_u32; DELTA_HASHBASE];
    let mut touched = Vec::new();
    let mut out = Vec::with_capacity(oids.len());
    for oid in oids {
        if interrupt.is_interrupted() {
            return Err(GitError::Cancelled {
                what: "file history".to_owned(),
            });
        }
        let Ok(Some(data)) = odb.try_find(oid, &mut buf) else {
            return Ok(None);
        };
        if data.kind != gix::object::Kind::Blob {
            return Ok(None);
        }
        let binary = dst.score(data.data, false, &mut src_counts, &mut touched);
        if has_crlf(data.data) {
            let text = dst.score(data.data, true, &mut src_counts, &mut touched);
            out.push((binary.min(text), binary.max(text)));
        } else {
            out.push((binary, binary));
        }
    }
    Ok(Some(out))
}

fn push_segment(prefix: &mut Vec<u8>, name: &[u8]) {
    if !prefix.is_empty() {
        prefix.push(b'/');
    }
    prefix.extend_from_slice(name);
}

/// Git's `base_name_compare`: tree entries sort as if directories have a trailing `/`.
fn cmp_tree_name(a: &[u8], a_is_tree: bool, b: &[u8], b_is_tree: bool) -> Ordering {
    let min_len = a.len().min(b.len());
    let head = a.get(..min_len).cmp(&b.get(..min_len));
    if head != Ordering::Equal {
        return head;
    }
    let a_next = a
        .get(min_len)
        .copied()
        .or_else(|| a_is_tree.then_some(b'/'));
    let b_next = b
        .get(min_len)
        .copied()
        .or_else(|| b_is_tree.then_some(b'/'));
    a_next.cmp(&b_next)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect_records(delimiter: u8, chunks: &[&[u8]]) -> (Vec<Vec<u8>>, Vec<u8>) {
        let mut records = Records::new(delimiter);
        let mut seen = Vec::new();
        for chunk in chunks {
            records.push(chunk, |record| seen.push(record.to_vec()));
        }
        (seen, records.finish())
    }

    #[test]
    fn records_join_across_chunks_and_keep_the_unfinished_tail() {
        let (seen, tail) = collect_records(b'\n', &[b"one\ntw", b"o", b"\n\nthr", b"ee"]);
        assert_eq!(seen, [&b"one"[..], b"two", b""]);
        assert_eq!(tail, b"three");
    }

    #[test]
    fn records_cut_at_every_byte_boundary_give_the_same_result() {
        let input = b"a\0bc\0\0def\0g";
        let whole = collect_records(0, &[input]);
        for cut in 0..=input.len() {
            let (left, right) = input.split_at(cut);
            assert_eq!(collect_records(0, &[left, right]), whole, "cut at {cut}");
        }
    }

    #[test]
    fn quoted_paths_decode_and_plain_ones_pass_through() {
        assert_eq!(unquote_path(b"plain name.txt"), "plain name.txt");
        assert_eq!(unquote_path(br#""tab\there""#), "tab\there");
        assert_eq!(unquote_path(br#""q\"uote\\slash""#), "q\"uote\\slash");
        assert_eq!(unquote_path(br#""\303\251.txt""#), "é.txt");
        // Malformed: left as printed rather than guessed at.
        assert_eq!(unquote_path(br#""bad\q""#), br#""bad\q""#.as_bstr());
    }

    #[test]
    fn patch_names_lose_their_prefix_tab_and_quotes() {
        assert_eq!(patch_name(b"a/src/lib.rs"), Some("src/lib.rs".into()));
        assert_eq!(patch_name(b"b/two file.txt\t"), Some("two file.txt".into()));
        assert_eq!(patch_name(br#""b/tab\there""#), Some("tab\there".into()));
        assert_eq!(patch_name(b"/dev/null"), None);
    }

    #[test]
    fn a_line_log_path_that_starts_like_syntax_is_anchored() {
        assert_eq!(line_log_path(b"src/a.rs".as_bstr()), "src/a.rs");
        assert_eq!(line_log_path(b":odd".as_bstr()), "./:odd");
        assert_eq!(line_log_path(b"^odd".as_bstr()), "./^odd");
    }

    #[test]
    fn the_line_count_is_read_from_gits_refusal() {
        assert_eq!(
            only_lines(b"fatal: file two file.txt has only 10 lines\n".as_bstr()),
            Some(10)
        );
        assert_eq!(only_lines(b"fatal: something else\n".as_bstr()), None);
    }

    #[test]
    fn a_content_line_that_looks_like_a_file_header_is_not_a_name() {
        let oid = "a".repeat(40);
        let text = format!(
            "\x1e{oid}\0\0T\x001\0subject\0\n\ndiff --git a/x.txt b/x.txt\n--- a/x.txt\n+++ b/x.txt\n@@ -1,1 +1,1 @@\n--- a/decoy\n+++ b/decoy\n"
        );
        let mut parser = LineLogParser::new(b"x.txt".as_bstr());
        let mut seen = Vec::new();
        let mut sink = |commit: FileCommit| seen.push(commit);
        parser.push(text.as_bytes(), &mut sink);
        parser.finish(&mut sink);
        assert_eq!(seen.len(), 1);
        assert_eq!(
            seen.first().map(|commit| commit.path.clone()),
            Some("x.txt".into())
        );
    }
}
