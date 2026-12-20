//! Switching `HEAD`: branches, remote branches, tags and commits, carrying or stashing local
//! changes, and refusals that name exactly the files git names.

use bstr::BString;
use lycoris_git::{CarryChanges, CheckoutOutcome, CheckoutTarget, parse_overwritten};
use lycoris_testkit::TestRepo;

use crate::support::open;

/// `main` and `other` differ in `a.txt`; `b.txt` is the same on both.
const TWO_BRANCHES: &str = "
    write a.txt one
    write b.txt same
    commit first
    branch other
    write a.txt two
    commit second
";

fn branch(name: &str) -> CheckoutTarget {
    CheckoutTarget::Branch(BString::from(name))
}

#[test]
fn switching_to_a_branch_carries_unrelated_changes() {
    let repo = TestRepo::script(TWO_BRANCHES);
    repo.write("b.txt", "local\n");
    repo.write("new.txt", "untracked\n");
    let outcome = open(&repo)
        .checkout(&branch("other"), CarryChanges::Carry)
        .unwrap();
    assert_eq!(outcome, CheckoutOutcome::Switched);
    assert_eq!(repo.git(&["symbolic-ref", "HEAD"]), "refs/heads/other\n");
    assert_eq!(repo.read("a.txt"), b"one\n");
    assert_eq!(repo.read("b.txt"), b"local\n");
    assert_eq!(repo.read("new.txt"), b"untracked\n");
}

#[test]
fn a_refused_switch_names_exactly_the_files_git_names_and_changes_nothing() {
    let repo = TestRepo::script(TWO_BRANCHES);
    repo.write("a.txt", "local edit\n");
    let stderr = repo.git_output(&["switch", "other"]).stderr;
    let git_paths = parse_overwritten(&stderr).unwrap();
    assert_eq!(git_paths, [BString::from("a.txt")]);

    let outcome = open(&repo)
        .checkout(&branch("other"), CarryChanges::Carry)
        .unwrap();
    assert_eq!(
        outcome,
        CheckoutOutcome::WouldOverwrite { paths: git_paths }
    );
    assert_eq!(repo.git(&["symbolic-ref", "HEAD"]), "refs/heads/main\n");
    assert_eq!(repo.read("a.txt"), b"local edit\n");
}

#[test]
fn an_untracked_file_in_the_way_is_named_too() {
    let repo = TestRepo::script(
        "
        write a.txt one
        commit first
        switch -c other
        write tracked-there.txt on other
        commit other
        switch main
        write tracked-there.txt untracked here
        ",
    );
    let outcome = open(&repo)
        .checkout(&branch("other"), CarryChanges::Carry)
        .unwrap();
    assert_eq!(
        outcome,
        CheckoutOutcome::WouldOverwrite {
            paths: vec![BString::from("tracked-there.txt")]
        }
    );
}

#[test]
fn stash_mode_stashes_everything_first_and_labels_the_entry() {
    let repo = TestRepo::script(TWO_BRANCHES);
    repo.write("a.txt", "conflicting local edit\n");
    repo.write("new.txt", "untracked\n");
    let outcome = open(&repo)
        .checkout(&branch("other"), CarryChanges::Stash)
        .unwrap();
    assert_eq!(outcome, CheckoutOutcome::Switched);
    assert_eq!(repo.git(&["symbolic-ref", "HEAD"]), "refs/heads/other\n");
    assert_eq!(repo.read("a.txt"), b"one\n");
    assert!(!repo.path().join("new.txt").exists());
    assert_eq!(
        repo.git(&["stash", "list", "--format=%gs"]),
        "On main: lycoris: auto-stash on main\n"
    );
    assert_eq!(repo.git(&["status", "--porcelain"]), "");
}

#[test]
fn a_stash_mode_switch_that_fails_puts_the_changes_back() {
    let repo = TestRepo::script(TWO_BRANCHES);
    repo.write("a.txt", "staged edit\n");
    repo.git(&["add", "a.txt"]);
    repo.write("a.txt", "unstaged edit\n");
    repo.write("new.txt", "untracked\n");
    let status = repo.git(&["status", "--porcelain"]);
    assert!(
        open(&repo)
            .checkout(&branch("missing"), CarryChanges::Stash)
            .is_err()
    );
    assert_eq!(repo.git(&["symbolic-ref", "HEAD"]), "refs/heads/main\n");
    assert_eq!(
        repo.git(&["status", "--porcelain"]),
        status,
        "staged parts stay staged"
    );
    assert_eq!(repo.read("a.txt"), b"unstaged edit\n");
    assert_eq!(
        repo.git(&["stash", "list"]),
        "",
        "the auto-stash was popped back"
    );
}

#[test]
fn a_remote_branch_becomes_a_local_branch_tracking_it() {
    let origin = TestRepo::script(
        "
        write a.txt one
        commit first
        switch -c feature/x
        write a.txt remote
        commit remote
        switch main
        ",
    );
    let repo = TestRepo::clone_of(&origin);
    let outcome = open(&repo)
        .checkout(
            &CheckoutTarget::RemoteBranch {
                remote: BString::from("origin"),
                branch: BString::from("feature/x"),
            },
            CarryChanges::Carry,
        )
        .unwrap();
    assert_eq!(outcome, CheckoutOutcome::Switched);
    assert_eq!(
        repo.git(&["symbolic-ref", "HEAD"]),
        "refs/heads/feature/x\n"
    );
    assert_eq!(
        repo.rev_parse("feature/x"),
        repo.rev_parse("origin/feature/x")
    );
    assert_eq!(
        repo.git(&["rev-parse", "--abbrev-ref", "feature/x@{upstream}"]),
        "origin/feature/x\n"
    );
}

#[test]
fn tags_and_commits_detach_head() {
    let repo = TestRepo::script(TWO_BRANCHES);
    repo.git(&["tag", "-a", "-m", "annotated", "v1", "HEAD~1"]);
    let engine = open(&repo);
    engine
        .checkout(
            &CheckoutTarget::Tag(BString::from("v1")),
            CarryChanges::Carry,
        )
        .unwrap();
    assert!(
        !repo
            .git_output(&["symbolic-ref", "-q", "HEAD"])
            .status
            .success()
    );
    assert_eq!(repo.rev_parse("HEAD"), repo.rev_parse("v1^{commit}"));

    let main = repo.rev_parse("main").parse().unwrap();
    engine
        .checkout(&CheckoutTarget::Detached(main), CarryChanges::Carry)
        .unwrap();
    assert_eq!(repo.rev_parse("HEAD"), main.to_string());
    assert!(
        !repo
            .git_output(&["symbolic-ref", "-q", "HEAD"])
            .status
            .success()
    );
}

#[test]
fn a_missing_branch_is_an_error_not_a_guess() {
    let origin = TestRepo::script("write a.txt one\ncommit first\nbranch only-on-origin");
    let repo = TestRepo::clone_of(&origin);
    assert!(
        open(&repo)
            .checkout(&branch("only-on-origin"), CarryChanges::Carry)
            .is_err()
    );
    assert!(
        !repo
            .git_output(&["rev-parse", "-q", "--verify", "refs/heads/only-on-origin"])
            .status
            .success()
    );
}
