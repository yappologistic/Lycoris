//! Reset in its three modes, judged by git's `HEAD`, index and files.

use lycoris_git::ResetMode;
use lycoris_testkit::TestRepo;

use crate::support::open;

const TWO_COMMITS_AND_CHANGES: &str = "
    write a.txt one
    commit first
    write a.txt two
    write b.txt added
    commit second
    write a.txt local
";

#[test]
fn soft_mixed_and_hard_move_head_index_and_files_as_git_does() {
    let cases = [
        (ResetMode::Soft, "MM a.txt\nA  b.txt\n", "local\n"),
        (ResetMode::Mixed, " M a.txt\n?? b.txt\n", "local\n"),
        (ResetMode::Hard, "", "one\n"),
    ];
    for (mode, status, a_txt) in cases {
        let repo = TestRepo::script(TWO_COMMITS_AND_CHANGES);
        let first = repo.rev_parse("HEAD~1");
        open(&repo).reset(first.parse().unwrap(), mode).unwrap();
        assert_eq!(repo.rev_parse("HEAD"), first, "{mode:?}");
        assert_eq!(repo.git(&["status", "--porcelain"]), status, "{mode:?}");
        assert_eq!(
            String::from_utf8(repo.read("a.txt")).unwrap(),
            a_txt,
            "{mode:?}"
        );
        assert_eq!(repo.git(&["symbolic-ref", "HEAD"]), "refs/heads/main\n");
    }
}

#[test]
fn reset_can_move_forward_too() {
    let repo = TestRepo::script(TWO_COMMITS_AND_CHANGES);
    let second = repo.rev_parse("HEAD");
    repo.git(&["reset", "-q", "--hard", "HEAD~1"]);
    open(&repo)
        .reset(second.parse().unwrap(), ResetMode::Hard)
        .unwrap();
    assert_eq!(repo.rev_parse("HEAD"), second);
    assert_eq!(repo.read("b.txt"), b"added\n");
}

/// "Undo last commit" is asked about the commit the caller saw. When another commit was made
/// since, a reset to the seen commit's parent would take both back: it is refused instead.
#[test]
fn uncommit_takes_back_only_the_commit_it_was_asked_about() {
    let repo = TestRepo::script("write a.txt one\ncommit first\nwrite a.txt two\ncommit second");
    let engine = open(&repo);
    let second: lycoris_git::Oid = repo.rev_parse("HEAD").parse().unwrap();
    // Made since the caller looked.
    repo.run("write b.txt new\ncommit third");
    let third = repo.rev_parse("HEAD");
    let refused = engine.uncommit(second);
    assert!(
        matches!(refused, Err(lycoris_git::GitError::Refused { .. })),
        "{refused:?}"
    );
    assert_eq!(repo.rev_parse("HEAD"), third, "nothing was undone");

    engine.uncommit(third.parse().unwrap()).unwrap();
    assert_eq!(repo.rev_parse("HEAD"), second.to_string());
    assert_eq!(
        repo.git(&["status", "--porcelain"]),
        "A  b.txt\n",
        "the commit's changes stay staged"
    );
}

/// Taking a merge commit back leaves what it merged staged; the merge is in progress again,
/// so the next commit has both parents, not one.
#[test]
fn uncommit_of_a_merge_commit_puts_the_merge_back_in_progress() {
    let repo = TestRepo::script(
        "write a.txt base\ncommit first\nswitch -c feature\nwrite f.txt feature\n\
         commit feature work\nswitch main\nwrite m.txt main\ncommit main work\n\
         git merge -q --no-ff --no-edit feature",
    );
    let engine = open(&repo);
    let (main, feature) = (repo.rev_parse("HEAD^1"), repo.rev_parse("HEAD^2"));
    engine
        .uncommit(repo.rev_parse("HEAD").parse().unwrap())
        .unwrap();
    assert_eq!(repo.rev_parse("HEAD"), main);
    assert_eq!(repo.git(&["status", "--porcelain"]), "A  f.txt\n");
    assert_eq!(
        engine.operation().unwrap(),
        lycoris_git::Operation::Merge {
            heads: vec![feature.parse().unwrap()],
            message: Some("Merge branch 'feature'".into()),
        }
    );
    repo.git(&["commit", "-q", "-m", "Merge feature again"]);
    assert_eq!(
        repo.git(&["rev-parse", "HEAD^1", "HEAD^2"]),
        format!("{main}\n{feature}\n")
    );
}
