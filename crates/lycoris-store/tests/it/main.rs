//! Integration tests for the store. Every test works under a temporary directory through
//! `Paths::under`; none touches the real XDG directories or the real Secret Service.
//!
//! The modules are marked `#[cfg(test)]` (always true in a test binary) so Clippy treats
//! their helper functions as test code, where `unwrap` and `panic!` are allowed.

#[cfg(test)]
mod cache_db;
#[cfg(test)]
mod cache_v2;
#[cfg(test)]
mod data_db;
#[cfg(test)]
mod log_file;
#[cfg(test)]
mod paths;
#[cfg(test)]
mod secrets;
#[cfg(test)]
mod settings;
// Tests that catch mutants the other tests let survive.
#[cfg(test)]
mod avatar_budget;
#[cfg(test)]
mod drafts;
// Repository arrangement and branch pins (schema version 6).
#[cfg(test)]
mod pins;
// Where a fork's pull requests and issues go (schema version 7).
#[cfg(test)]
mod contribution;
// Properties that generalise every fixed store bug.
#[cfg(test)]
mod proptest_bugs;
// DataDb schema 1..=9 migrations and full Settings round-trip invariants.
#[cfg(test)]
mod proptest_invariants;
// The persisted push memory (cache schema step 3).
#[cfg(test)]
mod recent_pushes;
#[cfg(test)]
mod settings_and_migration_properties;
#[cfg(test)]
mod settings_hosts_round_trip;
// Per-repository settings (schema version 8).
#[cfg(test)]
mod repo_settings;
// Core invariants and migration idempotence; remembered interface state (schema version 9).
#[cfg(test)]
mod invariants;
#[cfg(test)]
mod ui_state;
#[cfg(test)]
mod user_commands;
