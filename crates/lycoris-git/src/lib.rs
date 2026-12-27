//! The git engine: fast reads in process, every write through the real `git` binary.
//!
//! Reads (status, refs, history pages, ahead/behind, in-progress operation state, worktree
//! and submodule listings) use `gix`. Diffs, blame, every mutation and every network
//! operation (commit, checkout, merge, rebase, stash, fetch, pull, push, clone, ...) run the
//! system `git`, so hooks, signing, credential helpers, SSH config, attributes and LFS behave
//! exactly as on the command line. Diff output is parsed by `lycoris-diff`. The minimum
//! supported git is 2.41.
//!
//! This crate also owns:
//!
//! - The process runner, the only place in the application that spawns processes:
//!   `GitCommand` for git and `ToolCommand` for other programs (`gh`, `git-lfs`, editors,
//!   terminals). It applies the environment overlay (`GitEnv`), injects config through
//!   `GIT_CONFIG_COUNT` (never argv), runs the child in its own process group, streams
//!   progress, records a `tracing` span with a redacted argv, and cancels with SIGTERM then
//!   SIGKILL to the process group.
//! - The credential and askpass protocol: the message types exchanged over a per-operation
//!   Unix socket with a nonce, the client side used when the executable runs as
//!   `lycoris git-credential` or as `SSH_ASKPASS`, and the listener the app answers on.
//! - The operation log: snapshots of refs and discarded content under `refs/lycoris/oplog/`
//!   and the undo plan for each recorded operation.
//! - `classify`, the pure function that maps a changed path to the refresh it requires; the
//!   watcher itself lives in `lycoris-state`.
//!
//! # What is here today
//!
//! The read engine, the process runner, the network side (remotes, sync, clone and the
//! credential protocol), the local writes and the operation log.
//!
//! - [`Repository::discover`] / [`Repository::discover_with`] open the repository around a
//!   path. Ownership is judged by `git` itself (`safe.directory`), so a repository git refuses
//!   is reported as [`OpenError::DubiousOwnership`] instead of being half-opened.
//! - [`Repository::status`] matches `git status --porcelain=v2` (renames, the seven conflict
//!   kinds, submodules, every untracked file listed as with `--untracked-files=all`, ignored
//!   files left out).
//! - [`Repository::head`] and [`Repository::branches`]: upstreams, ahead/behind (through the
//!   commit-graph when one exists, otherwise one `git for-each-ref`), "upstream gone", with
//!   tool namespaces ([`HiddenRefs`]) left out.
//! - [`Repository::log`] pages history in `git log --topo-order` order with decorations, and
//!   [`Repository::log_walk`] resumes that walk page after page ([`LogWalk`]; git's own
//!   topological walk over the commit-graph when one covers the tips, gix's otherwise);
//!   [`Repository::commit`] reads one commit in full, and [`Repository::signature_statuses`]
//!   reads git's verdict on the signatures of a batch of commits (the visible rows).
//! - [`Repository::operation`] (merge, rebase with step/total, cherry-pick, revert, bisect,
//!   `am`), [`Repository::stashes`] (the `refs/stash` reflog) and [`Repository::diff`] (`git
//!   diff` parsed by `lycoris-diff`).
//!   [`Repository::commit_files`] lists a commit's changed files without building its patch,
//!   and [`Repository::commit_line_counts`] counts their lines when asked.
//! - [`git_version`] refuses anything older than [`MIN_GIT`] with [`GitError::GitTooOld`].
//! - [`Repository::remotes`] (URLs as git uses them, `insteadOf` applied),
//!   [`Repository::add_remote`] and [`parse_remote_url`] (which hosted repository a URL names;
//!   SSH host aliases from `~/.ssh/config` are resolved through [`SshAliases`]).
//! - [`Repository::fetch`], [`Repository::pull`], [`Repository::push`] and
//!   [`Repository::fetch_pull_request`] run `git` with `--progress`; a rejected push is a
//!   [`PushOutcome::Rejected`] with a classified [`RejectReason`] (a force push over commits
//!   never integrated locally, [`Repository::unintegrated`], is refused before git runs), a
//!   pull that needs a decision or stopped on conflicts a [`PullOutcome`].
//!   [`Repository::clone`] and [`Repository::clone_with`] ([`CloneOptions`]: branch,
//!   submodules, commit-graph) clean up after a failed or cancelled clone;
//!   [`Repository::enable_commit_graph`] gives a repository Lycoris cloned a commit-graph that
//!   every later fetch keeps current.
//! - [`credential`]: the per-operation [`credential::Listener`] and the helper side the
//!   executable runs as `lycoris git-credential` and as the askpass program.
//! - Local writes: [`Repository::stage`], [`Repository::unstage`] and
//!   [`Repository::apply_patch`] (line selections in three directions), [`Repository::discard`],
//!   [`Repository::create_commit`] (hook and signing failures are [`CommitOutcome`] values),
//!   branches ([`Repository::create_branch`] and friends), [`Repository::checkout`] (a refusal
//!   names exactly git's files, see [`parse_overwritten`]), stashes (named by their commit,
//!   never by position: [`Repository::stash_apply`]), tags, [`Repository::reset`] (and [`Repository::uncommit_root`], undo of a
//!   root commit) and [`Repository::init`].
//! - Reads the screens need: [`Repository::untracked_directories`],
//!   [`Repository::commit_template`] (`core.commentChar` respected) and
//!   [`Repository::is_on_remote`] (and [`Repository::any_on_remote`], one read for many).
//! - Lookups for navigation and comparisons: [`Repository::merge_base`],
//!   [`Repository::resolve_commit`] (any revision to its commit), [`Repository::files`] (the
//!   index paths) and [`Repository::recent_branches`] (checkout order from the `HEAD` reflog).
//! - The operation log: [`Repository::capture`] before a destructive write and
//!   [`Repository::finish_capture`] after it make an [`OpRecord`] (encoded with
//!   [`OpRecord::encode`] for the data database); [`Repository::plan_undo`] checks that
//!   nothing moved since and [`Repository::run_undo`] restores refs, `HEAD`, index, files,
//!   stashes and branch settings. [`Repository::keep_alive`] pins the objects a record needs
//!   under `refs/lycoris/oplog/` so `git gc` keeps them.
//! - History rewriting and conflicts: [`Repository::merge`] (with the read-only
//!   [`Repository::merge_preview`] over `git merge-tree`), [`Repository::rebase`] (with
//!   [`Repository::rebase_preview`]), history edits planned as a [`TodoList`]
//!   ([`Repository::history_plan`], autosquash included) and carried out by
//!   [`Repository::edit_history`] through `git rebase -i` with a scripted
//!   `GIT_SEQUENCE_EDITOR`, [`Repository::cherry_pick`] and [`Repository::revert`]. Each ends in
//!   an [`IntegrationOutcome`] (done, stopped on conflicts or at an `edit`, local changes in
//!   the way, a refused commit, empty); [`Repository::continue_operation`],
//!   [`Repository::skip_step`] and [`Repository::abort_operation`] drive a stopped operation,
//!   [`Repository::resolve`], [`Repository::has_conflict_markers`] (batched:
//!   [`Repository::files_with_conflict_markers`]) and
//!   [`Repository::conflict_sides`] its conflicts, [`Repository::read_conflict`] (a
//!   [`ConflictText`] of git's blocks, rendered per [`BlockChoice`]) and
//!   [`Repository::save_resolution`] the conflict editor; [`Repository::resolution_work`] says
//!   whether aborting would lose resolutions and [`Repository::operation_origin`] where the
//!   operation started. Ranges with merge commits are refused.
//! - Configuration: [`Repository::config_get`] and [`Repository::config_set`] read and write
//!   one file ([`ConfigScope`]), [`Repository::config_value`] is the value git uses, and
//!   [`config_get_global`] / [`config_set_global`] work without a repository;
//!   [`trust_directory`] adds a folder to `safe.directory`.
//! - [`Repository::read_file`]: a file's bytes in the working tree, the index or a commit
//!   ([`FileSource`]), for diff context expansion.
//! - History of one file: [`Repository::blame`] streams `git blame --incremental` chunk by
//!   chunk ([`BlameChunk`]), [`Repository::file_log`] the commits that changed a path (renames
//!   followed on request) and [`Repository::line_log`] those that changed a line range (`git
//!   log -L`), each a row at a time. None of them fetches: contents a partial clone left out
//!   are an outcome ([`BlameOutcome::MissingObjects`], [`FileLogOutcome::MissingObjects`]),
//!   and [`Repository::download_history_contents`] gets them when the user asks
//!   ([`HistoryRead`]).
//! - History search and comparisons: [`Repository::search_commits`] streams the commits that
//!   match a [`CommitQuery`] (message, author, dates, path and content terms; git's own
//!   `log -- <path>` and `log -S` for the last two), [`Repository::compare`] lists what each
//!   of two commits has that the other lacks ([`Comparison`], git's `rev-list a..b` both
//!   ways, capped at [`COMPARE_LIMIT`]), [`Repository::contains`] names the branches and tags
//!   that contain a commit ([`Containment`], `for-each-ref --contains`), and
//!   [`Repository::is_shallow`], [`Repository::deepen`] and [`Repository::unshallow`] read
//!   and fetch more of a shallow clone's history.
//! - [`ignored_dirs`]: the directories git ignores as a whole, which the watcher skips.
//! - [`display_safe`]: text a program reported (a signer's name) with the characters that
//!   could hide or reorder what is drawn replaced, for every view that shows such text;
//!   [`has_bidi_controls`]: whether a file's text could read differently than it is drawn.
//!
//! `setsid` is unstable in the standard library, so children get their own process group
//! (`process_group(0)`) but keep the controlling terminal; `GIT_TERMINAL_PROMPT=0` and, for
//! network operations, the askpass keep git and ssh from prompting on it.
//!
//! # Boundary
//!
//! - No GPUI and no network code of its own (network operations are git subprocesses).
//! - Depends only on `lycoris-diff` inside the workspace.
//! - Never edits the user's global git config on its own: [`config_set_global`] and
//!   [`trust_directory`] run only when the user asks for exactly that change.
//!
//! # Invariants
//!
//! - Expected states are values, not errors: conflicts, a rejected push, a failing hook, an
//!   unborn branch.
//! - A token never appears in argv, the environment, a file or a log line.
//! - Destructive operations record an oplog entry before they run.
//!
//! # Threading
//!
//! The API is synchronous and blocking. Callers run it on a background executor; long reads
//! take an interrupt flag and subprocesses are killed when their guard is dropped.

mod askpass;
mod branch;
mod branch_settings;
mod changed_files;
mod checkout;
mod cherry_pick;
mod classify;
mod clone;
mod commit;
mod commit_graph;
mod commit_signature;
mod config;
pub mod credential;
mod diff;
mod discard;
mod display_text;
mod error;
mod history;
mod ignored;
mod index;
mod init;
mod lookup;
mod many_paths;
mod merge;
mod merge_tool;
mod oid;
mod operation;
mod oplog;
mod overwrite;
mod process;
mod read_file;
mod read_media;
mod rebase;
mod ref_scan;
mod refs;
mod remote;
mod repository;
mod reset;
mod resolve;
mod revert;
mod sequencer;
mod sparse_index;
mod ssh_alias;
mod stash;
mod stashes;
mod status;
mod sync;
mod tag;
mod template;

pub use branch::{DefaultBranch, DeleteBranchesOutcome, MergedBranch};
pub use branch::{DeleteOutcome, FastForwardOutcome, RefError, Unmerged};
pub use changed_files::{ChangedFile, FileLineCounts, LineCounts};
pub use checkout::{CarryChanges, CheckoutOutcome, CheckoutTarget};
pub use classify::{Invalidation, classify};
pub use clone::{CloneError, CloneOptions};
pub use commit::{CoAuthor, CommitOutcome, CommitRequest};
pub use commit_signature::VERIFY_DEADLINE;
pub use commit_signature::{CommitSignature, SignatureFormat, SignatureStatus, SignatureVerdict};
pub use config::{
    ConfigScope, config_get_global, config_get_global_flag, config_set_global, trust_directory,
};
pub use diff::{DiffRequest, DiffTarget, Whitespace};
pub use discard::Discard;
pub use display_text::{display_safe, has_bidi_controls};
pub use error::{ExitCode, GitError, OpenError};
pub use history::{
    CommitDetail, CommitSummary, LARGE_HISTORY_COMMITS, LogPage, LogQuery, LogRefs, LogScope,
    LogWalk, RefKind, RefLabel, Signature,
};
pub use ignored::ignored_dirs;
pub use index::PatchTarget;
pub use init::{InitError, InitFile, InitRequest};
pub use merge::{MergePreview, MergeRequest};
pub use oid::{InvalidOid, Oid};
pub use operation::{Operation, OperationId};
pub use oplog::{
    CaptureScope, IndexCapture, IndexEntry, OpKind, OpRecord, OplogDecodeError, PathScope,
    PathSnapshot, PathState, RefMove, Snapshot, StashEntry, UndoBlocked, UndoPlan, WorktreeState,
};
pub use overwrite::parse_overwritten;
pub use process::{
    GitCommand, GitEnv, GitVersion, Interrupt, InterruptOnDrop, MIN_GIT, Output, Progress,
    ToolCommand, git_version, parse_progress,
};
pub use process::{LOGIN_SHELL_READ_LIMIT, LoginShell, OutputTail};
pub use process::{STDERR_KEPT_HEAD, STDERR_KEPT_TAIL};
// The last commands run, for the task centre's "Recent commands".
pub use merge_tool::MergeToolOutcome;
pub use process::{COMMAND_LOG_CAPACITY, CommandLog, LoggedCommand, command_log};
pub use read_file::FileSource;
pub use read_media::SizedFile;
pub use rebase::{PlanError, RebasePreview, RebaseRequest, TodoError, TodoItem, TodoList, Verb};
pub use refs::{
    AheadBehind, Branch, BranchKind, Head, Listed, UnreadableRef, Upstream, UpstreamState,
};
pub use remote::{Remote, RemoteRepo, parse_remote_url};
pub use repository::{HiddenRefs, RepoLayout, Repository, RepositoryOptions};
pub use reset::ResetMode;
pub use resolve::{
    BlockChoice, BlockSide, ConflictBlock, ConflictRead, ConflictText, MAX_EDITABLE_BYTES,
    SaveOutcome, marker_blocks,
};
pub use resolve::{ConflictSide, ConflictSides, Resolution, ResolutionWork};
pub use sequencer::IntegrationOutcome;
pub use ssh_alias::{
    HostResolver, RESOLVE_DEADLINE, SshAliases, SshConfigResolver, install_host_resolver,
    ssh_aliases,
};
pub use stash::{StashOutcome, StashUse};
pub use stashes::Stash;
pub use status::{Change, ConflictKind, Status, StatusEntry, StatusWarning, SubmoduleChanges};
pub use sync::unreachable_host;
pub use sync::{DetectedSecret, EmailCommit, detected_secrets, permission_denied, remotes_gone};
pub use sync::{
    FetchOutcome, FetchRequest, FetchTarget, HookSide, PullMode, PullOutcome, PullRequest,
    PushOutcome, PushPlan, PushRequest, PushRoute, PushedRef, PushedRefKind, RefUpdate,
    RefUpdateKind, RejectReason, UnintegratedCommit,
};
pub use tag::{NewTag, Tag, TagAnnotation, TagOutcome};
// Suggested changes.
mod suggestion;
pub use suggestion::{
    Suggestion, SuggestionCommit, SuggestionOutcome, apply_to_text, suggestion_block,
    suggestions_in,
};
// Blame, file history and line history (git's own, streamed; module docs).
mod blame;
mod bloom;
mod file_log;
pub use blame::{BlameChunk, BlameCommit, BlameFile, BlameOutcome, BlamePrevious};
pub use file_log::{FileCommit, FileLogOutcome, HistoryRead};
// History search, compare, containment and shallow clones (module docs).
mod compare;
mod contains;
mod graph;
mod search;
mod shallow;
pub use compare::{COMPARE_LIMIT, ComparedIds, ComparedSide, Comparison, ComparisonIds};
pub use contains::{CONTAINED_LIMIT, Containment};
pub use search::{CommitQuery, QueryError, SearchBatch, SearchDates, SearchEnd, Verdict};
pub use shallow::{DeepenOutcome, HistoryBasis};
// Rewriting: cherry-pick onto another branch without a worktree, amend an older commit,
// move commits to a new branch, split a commit (module docs of `pick_onto` and `rebase`).
mod pick_onto;
pub use pick_onto::PickOntoOutcome;
pub use rebase::{AmendOlder, MoveCommits, SplitMessage, SplitOutcome, SplitPart, SplitRequest};
// Restoring a file from a commit, patch files and the diff tool (module docs).
mod diff_tool;
mod patch;
mod restore;
mod signing_key;
pub use diff_tool::DiffToolOutcome;
pub use patch::{DiffApplyOutcome, ImportOutcome, PatchFile, PatchKind, PatchSummary};
pub use restore::RestoreOutcome;
pub use signing_key::SigningKey;
// Browsing a commit's files and searching their text (module docs of `tree` and `grep`).
mod grep;
mod tree;
pub use grep::{GrepMatch, GrepOutcome, GrepQuery, MAX_LINE_BYTES as GREP_MAX_LINE_BYTES};
pub use tree::{TreeEntry, TreeEntryKind};
// Git LFS (state, set-up, the large-file check, tracking) and linked worktrees (module
// docs).
mod lfs;
mod worktree;
pub use lfs::{
    GITHUB_FILE_LIMIT_BYTES, LARGE_FILE_WARN_BYTES, LargeFile, LargeFileVerdict, LfsInstallOutcome,
    LfsState, LfsTrackOutcome, lfs_pattern_for, lfs_tool_installed,
};
pub use worktree::{
    AddWorktreeOutcome, MoveWorktreeOutcome, RemoveWorktreeOutcome, Worktree, WorktreeBranch,
    WorktreeRemoval, main_worktree_of,
};
// Submodule list and actions, remote edits, and where a configuration value comes from.
mod config_origin;
mod submodule;
pub use config_origin::{ConfigOrigin, ConfigOriginScope};
pub use remote::{RemoteCheck, remote_has_branches};
pub use submodule::{Submodule, SubmoduleState};
