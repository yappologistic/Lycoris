//! `revert`, checked against git reverting the same commit.

use lycoris_git::{IntegrationOutcome, Operation};
use lycoris_testkit::TestRepo;

use crate::sequencer::{fixture, history, message, oid};
use crate::support::open;

/// Three commits on `main`, each adding a file.
const LINEAR: &str = "
    write f.txt base
    commit base
    write a.txt a
    commit add a
    write b.txt b
    commit add b
";

/// `main` merges `side` (which adds `s.txt`) after adding `m.txt` itself.
const MERGED: &str = "
    write f.txt base
    commit base
    switch -c side
    write s.txt s
    commit add s
    switch main
    write m.txt m
    commit add m
    merge side
";

#[test]
fn a_normal_commit_matches_git() {
    let repo = fixture(LINEAR);
    let outcome = open(&repo).revert(oid(&repo, "HEAD~1"), None).unwrap();
    assert_eq!(
        outcome,
        IntegrationOutcome::Done {
            head: oid(&repo, "HEAD")
        }
    );
    let twin = TestRepo::script(&format!("{LINEAR}\ngit revert --no-edit HEAD~1"));
    assert_eq!(history(&repo), history(&twin));
    assert!(!repo.path().join("a.txt").exists());
    assert!(message(&repo, "HEAD").starts_with("Revert \"add a\"\n\nThis reverts commit "));
}

#[test]
fn a_merge_is_reverted_against_the_chosen_parent() {
    for (mainline, gone, kept) in [(1, "s.txt", "m.txt"), (2, "m.txt", "s.txt")] {
        let repo = fixture(MERGED);
        let outcome = open(&repo)
            .revert(oid(&repo, "HEAD"), Some(mainline))
            .unwrap();
        assert!(
            matches!(outcome, IntegrationOutcome::Done { .. }),
            "{outcome:?}"
        );
        let twin = TestRepo::script(&format!(
            "{MERGED}\ngit revert --no-edit -m {mainline} HEAD"
        ));
        assert_eq!(history(&repo), history(&twin), "mainline {mainline}");
        assert!(!repo.path().join(gone).exists(), "mainline {mainline}");
        assert!(repo.path().join(kept).exists(), "mainline {mainline}");
    }
}

#[test]
fn a_merge_without_a_mainline_is_a_failure() {
    let repo = fixture(MERGED);
    assert!(matches!(
        open(&repo).revert(oid(&repo, "HEAD"), None),
        Err(lycoris_git::GitError::Failed { .. })
    ));
}

#[test]
fn a_conflict_stops() {
    let repo = fixture(&format!("{LINEAR}\nwrite a.txt changed\ncommit change a"));
    let outcome = open(&repo).revert(oid(&repo, "HEAD~2"), None).unwrap();
    let IntegrationOutcome::Stopped {
        operation,
        conflicts,
    } = outcome
    else {
        panic!("{outcome:?}");
    };
    assert_eq!(conflicts, ["a.txt"]);
    assert_eq!(
        operation,
        Operation::Revert {
            oid: Some(oid(&repo, "HEAD~2")),
            sequence: false
        }
    );
}

#[test]
fn an_already_reverted_commit_is_empty() {
    let repo = fixture(&format!("{LINEAR}\ngit revert --no-edit HEAD~1"));
    let head = repo.rev_parse("HEAD");
    let outcome = open(&repo).revert(oid(&repo, "HEAD~2"), None).unwrap();
    assert_eq!(outcome, IntegrationOutcome::Empty);
    assert_eq!(repo.rev_parse("HEAD"), head);
    assert_eq!(open(&repo).operation().unwrap(), Operation::None);
}

#[test]
fn local_changes_in_the_way_are_named() {
    let repo = fixture(&format!("{LINEAR}\nwrite a.txt mine"));
    let outcome = open(&repo).revert(oid(&repo, "HEAD~1"), None).unwrap();
    assert_eq!(
        outcome,
        IntegrationOutcome::WouldOverwrite {
            paths: vec!["a.txt".into()]
        }
    );

    let repo = fixture(&format!("{LINEAR}\nwrite f.txt staged\nadd f.txt"));
    let outcome = open(&repo).revert(oid(&repo, "HEAD"), None).unwrap();
    assert_eq!(
        outcome,
        IntegrationOutcome::WouldOverwrite {
            paths: vec!["f.txt".into()]
        }
    );
    assert_eq!(open(&repo).operation().unwrap(), Operation::None);
}
