//! `revert`, checked against git reverting the same commit.

use lycoris_git::{GitError, IntegrationOutcome, Operation};
use lycoris_testkit::TestRepo;

use crate::history_edit::{assert_refused_at_cut, shallow_of};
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
        Err(GitError::Failed { .. })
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

/// A clone of depth 1 of a repository whose branch `side` still has a file that `main` dropped.
fn depth_one() -> TestRepo {
    let origin = TestRepo::script(
        "write a.txt a\nwrite dropped.txt d\ncommit first\nswitch -c side\nwrite s.txt s\n\
         commit side\nswitch main\ngit rm -q dropped.txt\ncommit drop",
    );
    let clone = shallow_of(&origin, 1);
    let url = format!("file://{}", origin.path().display());
    clone.git(&["fetch", "-q", "--depth=1", &url, "side:side"]);
    clone
}

/// Expects a refusal, with no commit made and the one file still there.
#[track_caller]
fn assert_untouched<T: std::fmt::Debug>(
    clone: &TestRepo,
    before: &str,
    outcome: Result<T, GitError>,
) {
    let files = clone.git(&["ls-files"]);
    assert_eq!(files, "a.txt\n", "the files after {outcome:?}");
    assert_eq!(clone.rev_parse("HEAD"), before);
    assert_refused_at_cut(&outcome.unwrap_err());
}

/// git takes the commit for a root, whose change is every file: the revert deleted them all.
#[test]
fn reverting_the_commit_a_shallow_clone_is_cut_at_deletes_no_files() {
    let clone = depth_one();
    let (repo, head) = (open(&clone), clone.rev_parse("HEAD"));
    let cut = oid(&clone, "HEAD");
    assert_untouched(&clone, &head, repo.revert(cut, None));
    assert_untouched(&clone, &head, repo.revert_many(&[cut]));
}

/// Picked as a root, the commit brings every file of its branch: the dropped one came back.
#[test]
fn picking_the_commit_a_shallow_clone_is_cut_at_brings_no_other_files() {
    let clone = depth_one();
    let (repo, head) = (open(&clone), clone.rev_parse("HEAD"));
    let cut = oid(&clone, "side");
    assert_untouched(&clone, &head, repo.cherry_pick(&[cut], false));
    clone.git(&["branch", "other"]);
    assert_untouched(&clone, &head, repo.pick_onto(&[cut], "other".into(), false));
    assert_eq!(clone.rev_parse("other"), head);
}

#[test]
fn commits_above_the_cut_and_a_real_root_are_reverted_and_picked() {
    let clone = depth_one();
    clone
        .run("write m.txt m\ncommit more\nswitch -c next\nwrite n.txt n\ncommit next\nswitch main");
    let repo = open(&clone);
    repo.revert(oid(&clone, "HEAD"), None).unwrap();
    assert_eq!(clone.git(&["ls-files"]), "a.txt\n");
    repo.cherry_pick(&[oid(&clone, "next")], false).unwrap();
    assert_eq!(clone.git(&["ls-files"]), "a.txt\nn.txt\n");
    // Listed with the cut-off commits, but it has no parent that is missing.
    let root = shallow_of(&TestRepo::script("write a.txt a\ncommit only"), 1);
    open(&root).revert(oid(&root, "HEAD"), None).unwrap();
    assert_eq!(root.git(&["ls-files"]), "");
}
