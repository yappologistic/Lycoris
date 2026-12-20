//! The hermetic environment fixture git processes run in, and the testkit's one spawning helper.
//!
//! Every variable that could carry the developer's own git setup into a test is replaced or
//! removed: no system config, a global config file inside the fixture's own home directory,
//! a fixed identity, UTC, the C locale and no terminal prompts. Commit timestamps come from the
//! caller (a per-repository clock), so the same script yields the same object ids on every run.
//! `lycoris_git::GitEnv::hermetic` applies the same rules to the engine under test.

use std::path::Path;
use std::process::{Command, Stdio};

/// Author and committer name of every fixture commit.
pub const NAME: &str = "Lycoris Test";
/// Author and committer email of every fixture commit.
pub const EMAIL: &str = "test@lycoris.invalid";
/// Timestamp of a repository's first git invocation (2023-11-14 22:13:20 UTC); each later
/// invocation is one minute later.
pub const EPOCH: u64 = 1_700_000_000;

/// The global config written into each fixture home. Lower priority than repository config, so
/// a script can still override any of it.
pub(crate) const GLOBAL_CONFIG: &str = "\
[init]
\tdefaultBranch = main
[protocol \"file\"]
\tallow = always
[advice]
\tdetachedHead = false
";

/// Variables git exports to hooks and aliases that point it at a specific repository
/// (`git rev-parse --local-env-vars`, git 2.56), plus tracing and namespace variables. Tests can
/// run inside a hook (a pre-commit `cargo test`), where these would redirect every fixture
/// command into the developer's repository.
const CLEARED: &[&str] = &[
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_CONFIG",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_OBJECT_DIRECTORY",
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_IMPLICIT_WORK_TREE",
    "GIT_GRAFT_FILE",
    "GIT_INDEX_FILE",
    "GIT_NO_REPLACE_OBJECTS",
    "GIT_REPLACE_REF_BASE",
    "GIT_PREFIX",
    "GIT_SHALLOW_FILE",
    "GIT_COMMON_DIR",
    "GIT_NAMESPACE",
    "GIT_TRACE",
    "GIT_TRACE2",
    "GIT_TRACE2_EVENT",
    "GIT_TRACE2_PERF",
    "GIT_EXTERNAL_DIFF",
    "GIT_DIFF_OPTS",
    "GIT_ASKPASS",
    "SSH_ASKPASS",
    "LANGUAGE",
];

/// Where a fixture command reads its global configuration from.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Home<'a> {
    /// A fixture home holding `.gitconfig` with [`GLOBAL_CONFIG`].
    Fixture(&'a Path),
    /// No global configuration at all (oracles that only read).
    None,
}

/// Builds a `git` command in `dir` with the hermetic environment and commit time `time`.
///
/// `ceiling` stops repository discovery above it, so a command run in a plain temporary
/// directory never finds a repository the temporary directory happens to live in.
pub(crate) fn git(dir: &Path, home: Home<'_>, time: u64, ceiling: Option<&Path>) -> Command {
    #[expect(
        clippy::disallowed_methods,
        reason = "the testkit's single spawning helper: fixtures cannot depend on lycoris-git"
    )]
    let mut command = Command::new("git");
    command.current_dir(dir).stdin(Stdio::null());
    for name in CLEARED {
        command.env_remove(name);
    }
    let date = format!("@{time} +0000");
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        // NOSYSTEM skips the system file for ordinary reads, but `git config --system` still
        // reads it; pointing it at /dev/null keeps a machine's /etc/gitconfig out entirely.
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_AUTHOR_NAME", NAME)
        .env("GIT_AUTHOR_EMAIL", EMAIL)
        .env("GIT_AUTHOR_DATE", &date)
        .env("GIT_COMMITTER_NAME", NAME)
        .env("GIT_COMMITTER_EMAIL", EMAIL)
        .env("GIT_COMMITTER_DATE", &date)
        .env("TZ", "UTC")
        .env("LC_ALL", "C")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_EDITOR", "true")
        .env("GIT_SEQUENCE_EDITOR", "true")
        .env("GIT_MERGE_AUTOEDIT", "no")
        .env("GIT_PAGER", "cat");
    match home {
        Home::Fixture(home) => {
            command
                .env("HOME", home)
                .env("XDG_CONFIG_HOME", home.join(".config"))
                .env("GIT_CONFIG_GLOBAL", home.join(".gitconfig"));
        }
        Home::None => {
            command
                .env("HOME", dir)
                .env("XDG_CONFIG_HOME", dir.join(".lycoris-no-config"))
                .env("GIT_CONFIG_GLOBAL", "/dev/null");
        }
    }
    if let Some(ceiling) = ceiling {
        command.env("GIT_CEILING_DIRECTORIES", ceiling);
    }
    command
}
