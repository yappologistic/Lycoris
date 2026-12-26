//! Integration tests of the git engine against real repositories built with the testkit.
//!
//! Most tests use git itself as the oracle: the same fixture is read through the engine
//! and through the matching git porcelain command, and the two must agree.
//!
//! The modules are marked `#[cfg(test)]` (always true in a test binary) so Clippy treats
//! their helper functions as test code, where `unwrap` and `panic!` are allowed.

#[cfg(test)]
mod askpass;
#[cfg(test)]
mod branch;
#[cfg(test)]
mod changed_files;
#[cfg(test)]
mod checkout;
#[cfg(test)]
mod cherry_pick;
#[cfg(test)]
mod clone;
#[cfg(test)]
mod commit;
#[cfg(test)]
mod config;
#[cfg(test)]
mod credential;
#[cfg(test)]
mod diff;
#[cfg(test)]
mod discard;
#[cfg(test)]
mod discard_edges;
#[cfg(test)]
mod history;
#[cfg(test)]
mod history_edit;
#[cfg(test)]
mod history_ref_costs;
#[cfg(test)]
mod ignored;
#[cfg(test)]
mod index;
#[cfg(test)]
mod init;
#[cfg(test)]
mod lookup;
#[cfg(test)]
mod merge;
#[cfg(test)]
mod open;
#[cfg(test)]
mod operation;
#[cfg(test)]
mod oplog;
#[cfg(test)]
mod process;
#[cfg(test)]
mod read_file;
#[cfg(test)]
mod rebase;
#[cfg(test)]
mod refs;
#[cfg(test)]
mod remote;
#[cfg(test)]
mod reset;
#[cfg(test)]
mod resolve;
#[cfg(test)]
mod revert;
#[cfg(test)]
mod sequencer;
#[cfg(test)]
mod signatures;
#[cfg(test)]
mod stash;
#[cfg(test)]
mod stashes;
#[cfg(test)]
mod status;
#[cfg(test)]
mod support;
#[cfg(test)]
mod sync;
#[cfg(test)]
mod sync_and_history_edges;
#[cfg(test)]
mod tag;
// Discarding in and around submodules.
#[cfg(test)]
mod discard_submodules;
// Suggested changes.
#[cfg(test)]
mod suggestion;
// Conflict editor: git's conflict blocks against `git merge-file`.
#[cfg(test)]
mod conflict_text;
// Properties that generalise every fixed engine bug.
#[cfg(test)]
mod proptest_bugs;
// Refs that cannot be read are left out and named, never fatal.
#[cfg(test)]
mod unreadable_refs;
// The command log ("Show git commands").
#[cfg(test)]
mod command_log;
// The stdout stream (`GitCommand::on_stdout`).
#[cfg(test)]
mod stdout_stream;
// Blame, file history and line history against git.
#[cfg(test)]
mod blame;
#[cfg(test)]
mod file_log;
// Multi-commit revert, amend an older commit, move commits to a branch, cherry-pick
// onto another branch, squash merge, path and staged stashes.
#[cfg(test)]
mod rewrite;

#[cfg(test)]
mod many_paths;
// History search, compare, containment and shallow clones against git.
#[cfg(test)]
mod compare;
#[cfg(test)]
mod search;
// Checked-out refs, redaction, the fast paths and refs resolved through the commit-graph,
// against git.
#[cfg(test)]
mod checked_out_and_redaction;
#[cfg(test)]
mod fast_path_oracle;
#[cfg(test)]
mod fast_path_prototypes;
#[cfg(test)]
mod redaction_ranges_and_oplog_properties;
#[cfg(test)]
mod redaction_undo_and_status_properties;
#[cfg(test)]
mod ref_scan;
// A commit's tree and `git grep`, with git as the oracle.
#[cfg(test)]
mod grep;
#[cfg(test)]
mod tree;
// Restoring a file from a commit and patch files, with git as the oracle.
#[cfg(test)]
mod patches;
// The edges of both (untracked, binary, CRLF, conflicts, renames, empty commits,
// local changes in the way, option-like names).
#[cfg(test)]
mod patch_edges;
// Git LFS and linked worktrees, with git as the oracle.
#[cfg(test)]
mod lfs;
#[cfg(test)]
mod repo_settings;
#[cfg(test)]
mod submodule;
#[cfg(test)]
mod worktree;
// Independent oracle checks of the engine's graph, Bloom and search code.
#[cfg(test)]
mod file_log_oracle;
#[cfg(test)]
mod graph_oracle;
#[cfg(test)]
mod search_oracle;
// Oplog chains, rebase todo/autosquash oracle, conflict-text oracle.
#[cfg(test)]
mod proptest_invariants;
// Core invariants: background reads never run a program the repository configures, and
// signature checks stay isolated.
#[cfg(test)]
mod invariants;
#[cfg(test)]
mod repository_programs;
// First-day edge cases: the empty repository, conflicts, identity, host names, no network.
#[cfg(test)]
mod day_one;
// An index that holds whole folders as one entry.
#[cfg(test)]
mod sparse_index;
// Splitting a commit in two, against git, for every kind of file.
#[cfg(test)]
mod split;
// The settings of many branches, edited at once.
#[cfg(test)]
mod branch_settings;
