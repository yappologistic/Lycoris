//! Repository automation, run as `cargo xtask <command>` (alias in `.cargo/config.toml`).
//!
//! - `tidy`: checks the rules the compiler and Clippy cannot see (lint inheritance, the crate
//!   layering, workspace-only dependencies, colours only in the theme, no competitor names).
//!   `cargo test -p xtask` runs the same checks.
//! - `screenshot`: renders the application shell headlessly to PNG files in `.qa/screens/`.
//! - `dist`: builds the release binary and packs
//!   `target/dist/lycoris-<version>-x86_64-linux.tar.gz`.
//! - `install [--prefix <dir>] [--uninstall]`: installs into a prefix (default `~/.local`) or
//!   removes exactly what an earlier install wrote.
//! - `licenses [--check]`: regenerates `THIRD-PARTY-NOTICES` from `cargo metadata`, failing on
//!   a license outside the allowed set; `--check` fails when the file is stale.
//! - `bench [<row>…]`: measures the performance budgets on the fixtures and fails
//!   when a median exceeds its budget by more than 20 %.
//! - `bench-fixtures [--clean]`: generates the benchmark repositories and files under
//!   `target/bench-fixtures/`, or deletes them.
//!
//! Commands print their findings and exit non-zero on failure. Only `licenses` (without
//! `--check`) modifies the source tree, and only `THIRD-PARTY-NOTICES`.
#![expect(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "a command-line tool"
)]

mod bench;
mod bench_fixtures;
mod bench_t3code;
mod dist;
mod install;
mod licenses;
mod packaging;
mod screenshot;
mod tidy;

use std::path::{Path, PathBuf};

use anyhow::bail;

fn main() -> anyhow::Result<()> {
    let root = workspace_root();
    match std::env::args().nth(1).as_deref() {
        Some("tidy") => {
            let problems = tidy::check(&root, tidy_denylist())?;
            for problem in &problems {
                eprintln!("tidy: {problem}");
            }
            if !problems.is_empty() {
                bail!("{} tidy problem(s)", problems.len());
            }
            println!("tidy: ok");
            Ok(())
        }
        Some("screenshot") => screenshot::run(&root),
        Some("dist") => dist::run(&root, &rest_args()),
        Some("install") => install::run(&root, &rest_args()),
        Some("licenses") => licenses::run(&root, &rest_args()),
        Some("bench") => bench::run(&root, &rest_args()),
        Some("bench-fixtures") => bench_fixtures::run(&root, &rest_args()),
        Some("bench-t3code") => bench_t3code::run(&root, &rest_args()),
        other => {
            if let Some(command) = other {
                eprintln!("unknown command `{command}`");
            }
            eprintln!(
                "usage: cargo xtask <tidy | screenshot | dist | install | licenses | bench | bench-fixtures>"
            );
            bail!("no command run")
        }
    }
}

/// The command-line arguments after the command name.
fn rest_args() -> Vec<String> {
    std::env::args().skip(2).collect()
}

/// A subprocess builder. xtask is a sanctioned place to spawn processes: it drives cargo and
/// git, never the git operations the app performs through `lycoris-git`.
#[expect(
    clippy::disallowed_methods,
    reason = "xtask drives cargo and git directly"
)]
fn command(program: &str) -> std::process::Command {
    std::process::Command::new(program)
}

/// The workspace root: the parent of this crate's manifest directory.
fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
}

/// The optional deny list of `cargo xtask tidy`, named by [`tidy::DENYLIST_VAR`].
#[expect(
    clippy::disallowed_methods,
    reason = "a command-line tool reads its environment"
)]
fn tidy_denylist() -> Option<std::ffi::OsString> {
    std::env::var_os(tidy::DENYLIST_VAR)
}

#[cfg(test)]
mod tests {
    #[test]
    fn tidy() {
        let problems = super::tidy::check(&super::workspace_root(), None).unwrap();
        assert!(
            problems.is_empty(),
            "tidy problems:\n{}",
            problems.join("\n")
        );
    }
}
