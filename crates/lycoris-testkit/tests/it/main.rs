//! Integration tests of the fixture kit against real git.

use lycoris_testkit::{
    PorcelainKind, TestRepo, apply_check, apply_to, diff_no_index, porcelain_status,
};

const HISTORY: &str = "
    write a.txt one
    commit first
    switch -c topic
    write b.txt two
    commit second
    switch main
    write a.txt three
    commit third
    merge topic
    tag v1
";

/// The id `HISTORY` produces for HEAD. It changes only when the script or the fixture
/// environment changes on purpose.
const PINNED_HEAD: &str = "20dbd81f0f0716fac7a43de9703b186af9c54e83";

#[test]
fn the_same_script_yields_the_same_commit_ids() {
    let first = TestRepo::script(HISTORY);
    let second = TestRepo::script(HISTORY);
    let ids = |repo: &TestRepo| repo.git(&["log", "--format=%H %P", "--all"]);
    assert_eq!(ids(&first), ids(&second));
    assert_eq!(ids(&first).lines().count(), 4);
    // Pinned across processes and machines: nothing from the clock, the user or the host
    // may leak into a fixture commit.
    assert_eq!(first.rev_parse("HEAD"), PINNED_HEAD);
}

#[test]
fn commits_get_increasing_timestamps_and_the_fixture_identity() {
    let repo = TestRepo::script(HISTORY);
    let log = repo.git(&["log", "--format=%at %an <%ae>", "--date-order"]);
    let times: Vec<u64> = log
        .lines()
        .map(|line| line.split(' ').next().unwrap().parse().unwrap())
        .collect();
    assert!(times.windows(2).all(|pair| pair[0] > pair[1]), "{log}");
    assert!(
        log.lines()
            .all(|line| line.ends_with("Lycoris Test <test@lycoris.invalid>"))
    );
}

#[test]
fn global_config_comes_from_the_fixture_home_only() {
    let repo = TestRepo::new();
    let origins = repo.git(&["config", "--list", "--show-origin", "--global"]);
    assert!(origins.contains(&repo.home().join(".gitconfig").display().to_string()));
    assert!(origins.contains("init.defaultbranch=main"));
    let system = repo.git_output(&["config", "--list", "--system"]);
    assert_eq!(system.stdout, b"");
}

#[test]
fn file_commands_shape_the_worktree() {
    let repo = TestRepo::script(
        "
        write 'dir/with space.txt' a\\tb
        printf raw.txt no newline
        append raw.txt !
        write exec.sh echo
        chmod +x exec.sh
        symlink exec.sh link
        mkdir empty/nested
        commit files
        mv raw.txt moved.txt
        rm dir
        ",
    );
    assert_eq!(repo.read("moved.txt"), b"no newline!\n");
    assert!(!repo.path().join("dir").exists());
    assert!(repo.path().join("empty/nested").is_dir());
    let tree = repo.git(&["ls-tree", "-r", "HEAD"]);
    assert!(tree.contains("100755 blob"), "{tree}");
    assert!(tree.contains("120000 blob"), "{tree}");
    assert_eq!(repo.git(&["show", "HEAD:dir/with space.txt"]), "a\tb\n");
}

#[test]
#[should_panic(expected = "script line 2")]
fn a_failing_git_line_names_the_line() {
    TestRepo::script("write a.txt x\ngit switch does-not-exist");
}

#[test]
fn git_bang_tolerates_an_expected_failure() {
    let repo = TestRepo::script(
        "
        write f.txt base
        commit base
        switch -c other
        write f.txt theirs
        commit theirs
        switch main
        write f.txt ours
        commit ours
        git! merge other
        ",
    );
    let status = porcelain_status(repo.path());
    assert_eq!(status.len(), 1);
    assert_eq!(status[0].kind, PorcelainKind::Unmerged);
    assert_eq!(status[0].xy, "UU");
}

#[test]
fn porcelain_status_reports_renames_with_their_source() {
    let repo = TestRepo::script(
        "
        write old.txt some content that is long enough to be detected as a rename
        commit base
        git mv old.txt new.txt
        write 'new file.txt' x
        ",
    );
    let status = porcelain_status(repo.path());
    let renamed = status
        .iter()
        .find(|e| e.kind == PorcelainKind::Renamed)
        .unwrap();
    assert_eq!(renamed.xy, "R.");
    assert_eq!(renamed.path, "new.txt");
    assert_eq!(renamed.orig_path.as_ref().unwrap(), "old.txt");
    let untracked = status
        .iter()
        .find(|e| e.kind == PorcelainKind::Untracked)
        .unwrap();
    assert_eq!(untracked.path, "new file.txt");
}

#[test]
fn diff_no_index_round_trips_through_apply() {
    let old = b"one\ntwo\nthree\n";
    let new = b"one\n2\nthree\nfour";
    let patch = diff_no_index(old, new);
    let text = String::from_utf8_lossy(&patch);
    assert!(text.starts_with("diff --git a/file b/file\n"), "{text}");
    assert!(text.contains("--- a/file\n+++ b/file\n"), "{text}");
    assert!(text.contains("\\ No newline at end of file"), "{text}");
    assert_eq!(apply_to(old, &patch).unwrap(), new);
}

#[test]
fn identical_inputs_give_an_empty_patch() {
    assert_eq!(diff_no_index(b"same\n", b"same\n"), b"");
}

#[test]
fn apply_to_reports_a_patch_that_does_not_fit() {
    let patch = diff_no_index(b"a\nb\n", b"a\nc\n");
    let error = apply_to(b"x\ny\n", &patch).unwrap_err();
    assert!(error.contains("patch does not apply"), "{error}");
}

#[test]
fn apply_check_distinguishes_index_and_worktree() {
    let repo = TestRepo::script("write file line\ncommit base\nwrite file changed");
    // A patch from the committed content applies to the index but not to the edited worktree.
    let patch = diff_no_index(b"line\n", b"line\nmore\n");
    assert_eq!(apply_check(repo.path(), &patch, true), Ok(()));
    assert!(apply_check(repo.path(), &patch, false).is_err());
}

#[test]
fn clones_track_their_origin() {
    let origin = TestRepo::script("write a.txt x\ncommit first");
    let clone = TestRepo::clone_of(&origin);
    assert_eq!(clone.rev_parse("origin/main"), origin.rev_parse("HEAD"));
    assert_eq!(
        clone
            .git(&["rev-parse", "--abbrev-ref", "main@{upstream}"])
            .trim(),
        "origin/main"
    );
    let bare = TestRepo::new_bare();
    assert_eq!(
        bare.git(&["rev-parse", "--is-bare-repository"]).trim(),
        "true"
    );
}
