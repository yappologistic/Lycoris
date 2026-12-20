//! Checked-out branches and URL redaction:
//! - A batch that holds `feat` and `feature`, with `feature` checked out in a linked
//!   worktree, reports only `feature` as checked out. It catches a prefix match
//!   (`found.starts_with(full)` instead of `*found == full`) in `checked_out_among`, which
//!   `feat` beside `feat/sub` cannot: git refuses that pair of refs (directory/file
//!   conflict).
//! - A URL password with an unencoded `/` is redacted in the command log, even though the
//!   authority scan stops at the first `/`.

use lycoris_git::{DeleteBranchesOutcome, GitCommand, Oid};
use lycoris_testkit::TestRepo;

use crate::support::{env, open};

#[test]
fn a_byte_prefix_branch_is_not_reported_as_checked_out() {
    let repo = TestRepo::script(
        "write a.txt 1\n\
         commit first\n\
         branch feat\n\
         branch feature",
    );
    let worktrees = tempfile::tempdir().unwrap();
    let linked = worktrees.path().join("linked");
    repo.git(&["worktree", "add", "-q", linked.to_str().unwrap(), "feature"]);
    let tip: Oid = repo.rev_parse("HEAD").parse().unwrap();

    let outcome = open(&repo)
        .delete_branches(&[("feat".into(), tip), ("feature".into(), tip)])
        .unwrap();

    assert_eq!(
        outcome,
        DeleteBranchesOutcome::CheckedOut {
            names: vec!["feature".into()]
        },
        "only the branch the worktree holds is checked out; `feat` is a byte prefix of it"
    );
    assert_eq!(repo.rev_parse("refs/heads/feat"), tip.to_string());
}

#[test]
fn a_password_with_a_slash_is_redacted() {
    let repo = TestRepo::new();
    let secret = "pa/ssTESTAUDIT8";
    let command = GitCommand::new(repo.path())
        .args([
            "ls-remote",
            &format!("https://user:{secret}@example.invalid/o/r"),
        ])
        .env(&env(&repo));
    let shown = format!("{command:?}");
    assert!(
        !shown.contains("TESTAUDIT8") && !shown.contains("pa/ss"),
        "password leaked: {shown}"
    );
}
