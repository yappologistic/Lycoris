//! Test fixtures shared by every crate's tests: scripted git repositories and git oracles.
//!
//! [`TestRepo`] builds a repository in a temporary directory from a short script, running git
//! with a hermetic environment: no system config, a global config inside the fixture's own
//! home, a fixed identity and a per-repository clock, so object ids are reproducible. The
//! oracle helpers parse what git itself reports ([`porcelain_status`], [`apply_check`],
//! [`diff_no_index`], [`apply_to`], [`git_in`]) so tests compare against git rather than against copied
//! logic.
//!
//! # Script language
//!
//! One command per line; blank lines and lines starting with `#` are skipped. Paths are words
//! (quote them to include spaces). File text and commit messages are the rest of the line,
//! taken literally except for the escapes `\n`, `\t`, `\r`, `\\` and `\xHH`.
//!
//! | Command | Effect |
//! |---|---|
//! | `write <path> <text>` | write `text` plus a newline, creating parent directories |
//! | `append <path> <text>` | append `text` plus a newline |
//! | `printf <path> <text>` | write `text` exactly (no newline added) |
//! | `rm <path>` | delete a file, symlink or directory tree |
//! | `mkdir <path>` | create a directory and its parents |
//! | `mv <from> <to>` | rename on disk (not `git mv`) |
//! | `chmod +x <path>` / `chmod -x <path>` | toggle the executable bits |
//! | `symlink <target> <link>` | create a symbolic link |
//! | `add <pathspec>…` | `git add -- <pathspec>…` |
//! | `commit <message>` | `git add -A`, then commit with `message` |
//! | `branch …`, `switch …`, `tag …` | the git command with these arguments |
//! | `merge <args>…` | `git merge --no-edit <args>…`, which must succeed |
//! | `git <args>…` | any git command, which must succeed |
//! | `git! <args>…` | any git command, which may fail (a conflicting merge, a failing hook) |
//!
//! ```
//! use lycoris_testkit::TestRepo;
//!
//! let repo = TestRepo::script(
//!     "write a.txt one
//!      commit first
//!      branch topic
//!      write a.txt two
//!      commit second",
//! );
//! assert_eq!(repo.git(&["log", "--format=%s"]), "second\nfirst\n");
//! ```
//!
//! # Boundary
//!
//! A dev-dependency only, and it depends on no `lycoris-*` crate: a dev-dependency cycle
//! would compile two copies of the crate under test. Helpers that need a crate's own types
//! live in that crate behind `#[cfg(any(test, feature = "test-support"))]`. It spawns git
//! itself through one private helper, the sanctioned exception to the rule that every
//! subprocess goes through `lycoris_git::process`.
//!
//! # Failures
//!
//! Fixture failures panic with git's output: a broken fixture must fail the test at the line
//! that broke, and test code has no better way to report it.

#![expect(
    clippy::panic,
    clippy::expect_used,
    reason = "test fixtures report a broken fixture by failing the test loudly"
)]

mod env;
mod oracle;
mod repo;
mod script;

pub use env::{EMAIL, EPOCH, NAME};
pub use oracle::{
    PorcelainEntry, PorcelainKind, apply_check, apply_to, diff_no_index, git_in,
    parse_porcelain_v2, porcelain_status,
};
pub use repo::TestRepo;
// A controlled `PATH` (a stand-in `git-lfs`, or none) for LFS tests.
mod tools;
pub use tools::ToolPath;
