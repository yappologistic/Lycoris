//! The command log against real commands: every run is recorded with its redacted line, its
//! duration and its exit code, and a secret in a URL never reaches it.

use lycoris_git::{GitCommand, GitError, Interrupt, LoggedCommand, ToolCommand, command_log};
use lycoris_testkit::TestRepo;

use crate::support::env;

/// The entries recorded since `since` (other tests of this binary may record too when they
/// share the process, so tests look their own lines up).
fn recorded_since(since: u64) -> Vec<LoggedCommand> {
    command_log()
        .entries()
        .into_iter()
        .filter(|entry| entry.sequence > since)
        .collect()
}

#[test]
fn a_fetch_from_a_url_with_credentials_is_logged_without_the_secret() {
    let repo = TestRepo::script("write a.txt x\ncommit base");
    let since = command_log().recorded();

    // Nothing listens on port 1 of this machine: git fails at once, without the network.
    let output = GitCommand::new(repo.path())
        .args([
            "fetch",
            "--end-of-options",
            "https://ada:hunter2@127.0.0.1:1/repo.git",
        ])
        .env(&env(&repo))
        .run(&Interrupt::new())
        .unwrap();
    assert!(!output.success(), "the fetch cannot succeed");

    let entries = recorded_since(since);
    let fetch = entries
        .iter()
        .find(|entry| entry.line.starts_with("git fetch"))
        .unwrap_or_else(|| panic!("the fetch is in the log: {entries:?}"));
    assert_eq!(
        fetch.line,
        "git fetch --end-of-options https://***@127.0.0.1:1/repo.git"
    );
    assert_eq!(fetch.exit_code, output.code());
    assert!(fetch.exit_code.is_some_and(|code| code != 0));
    for entry in command_log().entries() {
        assert!(!entry.line.contains("hunter2"), "{entry:?}");
    }
}

#[test]
fn successes_tools_and_commands_that_never_ran_are_all_recorded() {
    let repo = TestRepo::script("write a.txt x\ncommit base");
    let since = command_log().recorded();

    GitCommand::new(repo.path())
        .args(["rev-parse", "HEAD"])
        .env(&env(&repo))
        .run(&Interrupt::new())
        .unwrap();
    ToolCommand::new("sh")
        .args(["-c", "exit 3"])
        .run(&Interrupt::new())
        .unwrap();
    let missing = ToolCommand::new("lycoris-no-such-program").run(&Interrupt::new());
    assert!(
        matches!(missing, Err(GitError::Spawn { .. })),
        "{missing:?}"
    );

    let entries = recorded_since(since);
    let find = |line: &str| {
        entries
            .iter()
            .find(|entry| entry.line == line)
            .unwrap_or_else(|| panic!("{line} is in the log: {entries:?}"))
    };
    let rev_parse = find("git rev-parse HEAD");
    assert_eq!(rev_parse.exit_code, Some(0));
    assert_eq!(find("sh -c exit 3").exit_code, Some(3));
    assert_eq!(find("lycoris-no-such-program").exit_code, None);
    // In the order they ended, each numbered once.
    assert!(rev_parse.sequence < find("sh -c exit 3").sequence);
    assert!(find("sh -c exit 3").sequence < find("lycoris-no-such-program").sequence);
}
