//! `cherry_pick`, checked against git picking the same commits.

use lycoris_git::{GitError, IntegrationOutcome, Operation};
use lycoris_testkit::TestRepo;

use crate::sequencer::{DIVERGED, fixture, history, message, oid};
use crate::support::open;

/// `topic` adds three files on `base`, one per commit; `main` adds its own.
const SOURCE: &str = "
    write f.txt base
    write h.txt base
    commit base
    switch -c topic
    write a.txt a
    commit add a
    write b.txt b
    commit add b
    write c.txt c
    commit add c
    switch main
    write m.txt m
    commit main edit
";

#[test]
fn one_commit_matches_git() {
    let repo = fixture(SOURCE);
    let outcome = open(&repo)
        .cherry_pick(&[oid(&repo, "topic~1")], false)
        .unwrap();
    assert_eq!(
        outcome,
        IntegrationOutcome::Done {
            head: oid(&repo, "HEAD")
        }
    );
    let twin = TestRepo::script(&format!("{SOURCE}\ngit cherry-pick topic~1"));
    assert_eq!(history(&repo), history(&twin));
}

#[test]
fn several_commits_are_applied_in_history_order_whatever_the_order_given() {
    let repo = fixture(SOURCE);
    let given = [
        oid(&repo, "topic"),
        oid(&repo, "topic~2"),
        oid(&repo, "topic~1"),
    ];
    let outcome = open(&repo).cherry_pick(&given, false).unwrap();
    assert!(matches!(outcome, IntegrationOutcome::Done { .. }));
    let twin = TestRepo::script(&format!("{SOURCE}\ngit cherry-pick topic~2 topic~1 topic"));
    assert_eq!(history(&repo), history(&twin));
    assert_eq!(
        repo.git(&["log", "--format=%s", "-4"]),
        "add c\nadd b\nadd a\nmain edit\n"
    );
}

#[test]
fn record_origin_appends_the_picked_commit() {
    let repo = fixture(SOURCE);
    let picked = oid(&repo, "topic");
    open(&repo).cherry_pick(&[picked], true).unwrap();
    assert_eq!(
        message(&repo, "HEAD"),
        format!("add c\n\n(cherry picked from commit {picked})\n")
    );
}

#[test]
fn a_conflict_stops_the_sequence() {
    let repo = fixture(DIVERGED);
    let outcome = open(&repo)
        .cherry_pick(&[oid(&repo, "topic~1"), oid(&repo, "topic")], false)
        .unwrap();
    let IntegrationOutcome::Stopped {
        operation,
        conflicts,
    } = outcome
    else {
        panic!("{outcome:?}");
    };
    assert_eq!(conflicts, ["f.txt"]);
    assert_eq!(
        operation,
        Operation::CherryPick {
            oid: Some(oid(&repo, "topic~1")),
            sequence: true
        }
    );
}

#[test]
fn an_already_applied_commit_is_empty_and_leaves_nothing_in_progress() {
    let repo = fixture(&format!("{SOURCE}\ngit cherry-pick topic~2"));
    let head = repo.rev_parse("HEAD");
    let outcome = open(&repo)
        .cherry_pick(&[oid(&repo, "topic~2")], false)
        .unwrap();
    assert_eq!(outcome, IntegrationOutcome::Empty);
    assert_eq!(repo.rev_parse("HEAD"), head);
    assert_eq!(open(&repo).operation().unwrap(), Operation::None);
    assert_eq!(repo.git(&["status", "--porcelain"]), "");
}

#[test]
fn already_applied_commits_in_a_sequence_are_left_out() {
    let repo = fixture(&format!("{SOURCE}\ngit cherry-pick topic~1"));
    let given = [
        oid(&repo, "topic~2"),
        oid(&repo, "topic~1"),
        oid(&repo, "topic"),
    ];
    let outcome = open(&repo).cherry_pick(&given, false).unwrap();
    assert_eq!(
        outcome,
        IntegrationOutcome::Done {
            head: oid(&repo, "HEAD")
        }
    );
    assert_eq!(
        repo.git(&["log", "--format=%s", "-4"]),
        "add c\nadd a\nadd b\nmain edit\n"
    );
    assert_eq!(open(&repo).operation().unwrap(), Operation::None);
}

#[test]
fn local_changes_in_the_way_are_named() {
    // An unstaged change to a file the pick changes.
    let repo = fixture(&format!("{DIVERGED}\nwrite f.txt mine"));
    let outcome = open(&repo)
        .cherry_pick(&[oid(&repo, "topic~1")], false)
        .unwrap();
    assert_eq!(
        outcome,
        IntegrationOutcome::WouldOverwrite {
            paths: vec!["f.txt".into()]
        }
    );

    // Any staged change: git commits the index, so it refuses without naming files.
    let repo = fixture(&format!(
        "{SOURCE}\nwrite h.txt staged\nadd h.txt\nwrite f.txt unstaged"
    ));
    let head = repo.rev_parse("HEAD");
    let outcome = open(&repo)
        .cherry_pick(&[oid(&repo, "topic")], false)
        .unwrap();
    assert_eq!(
        outcome,
        IntegrationOutcome::WouldOverwrite {
            paths: vec!["h.txt".into()]
        }
    );
    assert_eq!(repo.rev_parse("HEAD"), head);
    assert_eq!(open(&repo).operation().unwrap(), Operation::None);
}

#[test]
fn nothing_to_pick_is_empty() {
    let repo = fixture(SOURCE);
    assert_eq!(
        open(&repo).cherry_pick(&[], false).unwrap(),
        IntegrationOutcome::Empty
    );
}

/// git would pick the commits before the merge and then stop with "no -m option was given".
#[test]
fn a_merge_commit_among_the_commits_picks_nothing_and_says_why() {
    let repo = fixture(&format!(
        "{SOURCE}\nswitch -c target\nswitch main\nmerge --no-ff topic\nswitch target"
    ));
    let head = oid(&repo, "HEAD");
    let result = open(&repo).cherry_pick(&[oid(&repo, "topic~2"), oid(&repo, "main")], false);
    let Err(GitError::Refused { reason }) = &result else {
        panic!("expected a refusal, got {result:?}");
    };
    assert!(reason.contains("is a merge commit"), "{reason}");
    assert_eq!(oid(&repo, "HEAD"), head, "nothing was picked");
    assert_eq!(open(&repo).operation().unwrap(), Operation::None);
}
