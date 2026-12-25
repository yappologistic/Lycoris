//! Integration tests for `lycoris-diff`, through its public API only.
//!
//! - `corpus`: expected parses of real git output and of hand-written edge inputs.
//! - `selection`: line selection patches, by example and by property against an
//!   independent patch applier.
//! - `intraline`, `facts`: word ranges, stats, line endings, split rows, size tiers.
//! - `git`: patches checked by git itself, against `git diff --no-index` and real indexes.
//! - `reader`: a diff parsed in pieces, and what is kept of a huge one.
//! - `robustness`: arbitrary bytes never panic and never vanish.
//! - `support`: the shared helpers (renderer, strict applier, generators).
//!
//! The modules are marked `#[cfg(test)]` (always true in a test binary) so Clippy treats
//! their helper functions as test code, where `unwrap` and `panic!` are allowed.

#[cfg(test)]
mod corpus;
#[cfg(test)]
mod facts;
#[cfg(test)]
mod git;
#[cfg(test)]
mod intraline;
#[cfg(test)]
mod intraline_cost;
#[cfg(test)]
mod invariants;
#[cfg(test)]
mod proptest_invariants;
#[cfg(test)]
mod reader;
#[cfg(test)]
mod robustness;
#[cfg(test)]
mod selection;
#[cfg(test)]
mod support;
