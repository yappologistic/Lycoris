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
