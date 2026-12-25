//! Integration tests for the model layer. GPUI tests run on the deterministic test
//! executor (`run_until_parked`, `advance_clock`, never real time); files live under
//! temporary directories (`Paths::under`), secrets in a `MemoryStore`, and GitHub answers
//! come from `ReplayTransport` scenarios. Nothing touches the network, the real XDG
//! directories or the Secret Service.
//!
//! The modules are marked `#[cfg(test)]` (always true in a test binary) so Clippy treats
//! their helper functions as test code, where `unwrap` and `panic!` are allowed.

#[cfg(test)]
mod github_scope;
#[cfg(test)]
mod kept_refs;
#[cfg(test)]
mod notices;
#[cfg(test)]
mod notifications;
#[cfg(test)]
mod publish;
#[cfg(test)]
mod repository;
#[cfg(test)]
mod session;
#[cfg(test)]
mod settings;
#[cfg(test)]
mod support;
#[cfg(test)]
mod sync;
#[cfg(test)]
mod tasks;
#[cfg(test)]
mod undo;
// The undo history and restore.
#[cfg(test)]
mod undo_history;
#[cfg(test)]
mod watcher;
#[cfg(test)]
mod workspace;
#[cfg(test)]
mod write_queue;
// The cached Open list and single sign-on refusals.
#[cfg(test)]
mod open_list_cache;
#[cfg(test)]
mod sso_refusal;
// Requests that outlive the account they were made with.
#[cfg(test)]
mod account_changes;
// Edge cases of the issue detail, job logs, run lists, scope retries and speed, and the
// write queue, many of them written to catch mutants the other tests let survive.
#[cfg(test)]
mod issue_detail;
#[cfg(test)]
mod job_logs;
#[cfg(test)]
mod run_lists;
#[cfg(test)]
mod scope_retries;
#[cfg(test)]
mod scope_speed;
#[cfg(test)]
mod write_queue_edges;
#[cfg(test)]
mod writes_left_in_flight;
// Gaps engine.
#[cfg(test)]
mod merge_job;
#[cfg(test)]
mod pull_base;
#[cfg(test)]
mod remote_only;
#[cfg(test)]
mod signatures;
#[cfg(test)]
mod switcher;
#[cfg(test)]
mod writes_through_outages;
// Prompts, watcher bursts and held writes.
mod held_writes_across_sign_out;
#[cfg(test)]
mod prompts_and_watcher_bursts;
// Drafts.
#[cfg(test)]
mod drafts;
#[cfg(test)]
mod pending_review;
#[cfg(test)]
mod review_threads;
// Accounts and repository bindings.
#[cfg(test)]
mod account_binding;
// Pins, manual order, aliases, branch order and branch pins.
#[cfg(test)]
mod arrangement;
// GitHub Enterprise Server sign-in and the meta probe.
#[cfg(test)]
mod enterprise_server;
// Properties over watcher bursts and scope polls.
#[cfg(test)]
mod proptest_bugs;
// Restoring accounts kept by 0.2.0; a network failure is never "signed out".
#[cfg(test)]
mod account_restore;
// Attachment upload queue.
#[cfg(test)]
mod uploads;
// Unreadable refs and parts, and the staged first snapshot.
#[cfg(test)]
mod opening;
// Editable hidden ref namespaces.
#[cfg(test)]
mod hidden_refs;
// Saved replies: one read per account per run.
#[cfg(test)]
mod saved_replies;
// Actions: artifact downloads, deployment review, attempts, the dispatch form's cache.
#[cfg(test)]
mod actions_deployments;
#[cfg(test)]
mod artifact_downloads;
#[cfg(test)]
mod release_files;
// History: search updates, compare and containment reads.
#[cfg(test)]
mod history_search;
// Branch rules and forks: one read per branch per run, the fork wait and its stops.
#[cfg(test)]
mod branch_rules_forks;
// Undo at the edges, restore jumps, caches and bound accounts.
#[cfg(test)]
mod restore_and_bound_account;
#[cfg(test)]
mod restore_jump_and_caches;
#[cfg(test)]
mod undo_caches_and_bound_accounts;
#[cfg(test)]
mod undo_edges_and_paging;
// Worktree lists and worktree grouping.
#[cfg(test)]
mod worktrees;
// Fetch end to end, measured (ignored unless LYCORIS_SYNC_BENCH is set).
#[cfg(test)]
mod sync_speed;
// The refresh after a fetch or a push.
#[cfg(test)]
mod sync_refresh;
// An automatic fetch never asks.
#[cfg(test)]
mod sync_quiet;
// The fetch lane of the write queue.
#[cfg(test)]
mod sync_lanes;
// The history basis (shallow boundary, grafts, replacements).
#[cfg(test)]
mod history_basis;
#[cfg(test)]
mod invariants;
