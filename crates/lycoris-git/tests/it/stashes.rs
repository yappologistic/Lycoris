//! `Repository::stashes` against `git stash list`.

use lycoris_testkit::TestRepo;

use crate::support::open;

#[test]
fn stashes_match_git_stash_list_newest_first() {
    let repo = TestRepo::script(
        "
        write a.txt base
        commit base
        write a.txt first
        git stash push -q
        write a.txt second
        write new.txt untracked
        git stash push -q --include-untracked -m 'named stash'
        switch -c other
        write a.txt third
        git stash push -q
        ",
    );
    let expected: Vec<(usize, String, String, i64)> = repo
        .git(&["stash", "list", "--format=%gd%x00%H%x00%gs%x00%ct"])
        .lines()
        .map(|line| {
            let fields: Vec<&str> = line.split('\0').collect();
            let index = fields[0]
                .trim_start_matches("stash@{")
                .trim_end_matches('}')
                .parse()
                .unwrap();
            (
                index,
                fields[1].to_owned(),
                fields[2].to_owned(),
                fields[3].parse().unwrap(),
            )
        })
        .collect();
    let actual: Vec<(usize, String, String, i64)> = open(&repo)
        .stashes()
        .unwrap()
        .into_iter()
        .map(|stash| {
            (
                stash.index,
                stash.oid.to_string(),
                stash.message.to_string(),
                stash.time,
            )
        })
        .collect();
    assert_eq!(actual.len(), 3);
    assert_eq!(actual, expected);
    assert!(actual[1].2.ends_with("named stash"), "{:?}", actual[1]);
}

#[test]
fn no_stash_ref_means_no_stashes() {
    let repo = TestRepo::script("write a.txt x\ncommit base");
    assert_eq!(open(&repo).stashes().unwrap(), Vec::new());
}

#[test]
fn a_dropped_stash_disappears_and_the_rest_renumber() {
    let repo = TestRepo::script(
        "
        write a.txt base
        commit base
        write a.txt one
        git stash push -q -m one
        write a.txt two
        git stash push -q -m two
        git stash drop -q stash@{0}
        ",
    );
    let stashes = open(&repo).stashes().unwrap();
    assert_eq!(stashes.len(), 1);
    assert_eq!(stashes[0].index, 0);
    assert!(stashes[0].message.ends_with(b"one"));
}

#[test]
fn only_stashes_with_a_third_parent_have_untracked_files() {
    let repo = TestRepo::script(
        "
        write a.txt base
        commit base
        write a.txt first
        git stash push -q
        write a.txt second
        write new.txt untracked
        git stash push -q --include-untracked
        ",
    );

    let flags: Vec<bool> = open(&repo)
        .stashes()
        .unwrap()
        .iter()
        .map(|stash| stash.has_untracked)
        .collect();

    // git agrees: `stash@{0}^3` exists, `stash@{1}^3` does not.
    assert!(
        repo.git_output(&["rev-parse", "--verify", "-q", "stash@{0}^3"])
            .status
            .success()
    );
    assert!(
        !repo
            .git_output(&["rev-parse", "--verify", "-q", "stash@{1}^3"])
            .status
            .success()
    );
    assert_eq!(flags, [true, false]);
}
