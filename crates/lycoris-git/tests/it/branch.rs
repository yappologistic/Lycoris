//! Local branch writes against git's resulting refs and config.

use bstr::ByteSlice as _;
use lycoris_git::Unmerged;
use lycoris_git::{
    DefaultBranch, DeleteBranchesOutcome, DeleteOutcome, FastForwardOutcome, Interrupt, Oid,
    RefError,
};
use lycoris_testkit::TestRepo;

use crate::support::open;

const TWO_COMMITS: &str = "
    write a.txt one
    commit first
    write a.txt two
    commit second
";

#[test]
fn branches_are_created_at_head_or_a_given_commit_without_switching() {
    let repo = TestRepo::script(TWO_COMMITS);
    let engine = open(&repo);
    engine.create_branch("at-head", None).unwrap();
    let first: Oid = repo.rev_parse("HEAD~1").parse().unwrap();
    engine.create_branch("feature/old", Some(first)).unwrap();

    assert_eq!(repo.rev_parse("at-head"), repo.rev_parse("HEAD"));
    assert_eq!(repo.rev_parse("feature/old"), first.to_string());
    assert_eq!(repo.git(&["branch", "--show-current"]), "main\n");
    let config = repo.git_output(&["config", "--get-regexp", "^branch\\."]);
    assert_eq!(
        String::from_utf8_lossy(&config.stdout),
        "",
        "no upstream is configured"
    );
}

#[test]
fn creating_refuses_existing_and_invalid_names() {
    let repo = TestRepo::script(TWO_COMMITS);
    let engine = open(&repo);
    assert!(matches!(
        engine.create_branch("main", None),
        Err(RefError::Exists { name }) if name == "main"
    ));
    for bad in ["two..dots", "-dash", "HEAD", "end/", "a b", "x.lock"] {
        assert!(
            matches!(
                engine.create_branch(bad, None),
                Err(RefError::InvalidName { .. })
            ),
            "{bad}"
        );
    }
    assert_eq!(repo.git(&["branch", "--format=%(refname:short)"]), "main\n");
}

#[test]
fn renaming_the_current_branch_moves_head_and_its_settings() {
    let repo = TestRepo::script(TWO_COMMITS);
    repo.git(&["config", "branch.main.description", "the trunk"]);
    let tip = repo.rev_parse("HEAD");
    let engine = open(&repo);
    engine.rename_branch("main", "trunk").unwrap();

    assert_eq!(repo.git(&["symbolic-ref", "HEAD"]), "refs/heads/trunk\n");
    assert_eq!(repo.rev_parse("trunk"), tip);
    assert_eq!(
        repo.git(&["config", "branch.trunk.description"]),
        "the trunk\n"
    );
    assert!(
        !repo
            .git_output(&["rev-parse", "--verify", "-q", "main"])
            .status
            .success()
    );

    engine.create_branch("other", None).unwrap();
    assert!(matches!(
        engine.rename_branch("trunk", "other"),
        Err(RefError::Exists { .. })
    ));
    assert!(matches!(
        engine.rename_branch("missing", "new"),
        Err(RefError::NotFound { .. })
    ));
}

#[test]
fn deleting_reports_unmerged_branches_unless_forced() {
    let repo = TestRepo::script(
        "
        write a.txt one
        commit first
        branch merged
        switch -c unmerged
        write b.txt only here
        commit unmerged work
        switch main
        ",
    );
    let engine = open(&repo);
    let merged_tip: Oid = repo.rev_parse("merged").parse().unwrap();
    let unmerged_tip: Oid = repo.rev_parse("unmerged").parse().unwrap();

    assert_eq!(
        engine.delete_branch("merged", Unmerged::Refuse).unwrap(),
        DeleteOutcome::Deleted { oid: merged_tip }
    );
    assert_eq!(
        engine.delete_branch("unmerged", Unmerged::Refuse).unwrap(),
        DeleteOutcome::NotMerged
    );
    assert_eq!(repo.rev_parse("unmerged"), unmerged_tip.to_string());
    assert_eq!(
        engine.delete_branch("unmerged", Unmerged::Delete).unwrap(),
        DeleteOutcome::Deleted { oid: unmerged_tip }
    );
    assert_eq!(repo.git(&["branch", "--format=%(refname:short)"]), "main\n");
    assert!(matches!(
        engine.delete_branch("main", Unmerged::Delete),
        Err(RefError::CheckedOut { name }) if name == "main"
    ));
    assert!(matches!(
        engine.delete_branch("gone", Unmerged::Refuse),
        Err(RefError::NotFound { .. })
    ));
}

#[test]
fn upstreams_are_set_and_removed() {
    let repo = TestRepo::script(TWO_COMMITS);
    repo.git(&["remote", "add", "origin", "/nonexistent"]);
    repo.git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
    // A tag of the same name is not the upstream, and not in the way.
    repo.git(&["tag", "origin/main"]);
    let engine = open(&repo);

    engine.set_upstream("main", Some("origin/main")).unwrap();
    assert_eq!(repo.git(&["config", "branch.main.remote"]), "origin\n");
    assert_eq!(
        repo.git(&["config", "branch.main.merge"]),
        "refs/heads/main\n"
    );
    assert_eq!(
        repo.git(&["rev-parse", "--symbolic-full-name", "main@{upstream}"]),
        "refs/remotes/origin/main\n"
    );

    engine.set_upstream("main", None).unwrap();
    assert!(
        !repo
            .git_output(&["config", "branch.main.remote"])
            .status
            .success()
    );
}

#[test]
fn fast_forward_moves_only_a_branch_behind_that_is_not_checked_out() {
    let repo = TestRepo::script(
        "write a.txt one
         commit first
         branch behind
         branch diverged
         write b.txt two
         commit second
         switch diverged
         write c.txt three
         commit elsewhere
         switch main",
    );
    let engine = open(&repo);
    let main: Oid = repo.rev_parse("main").parse().unwrap();
    let first = repo.rev_parse("behind");

    assert_eq!(
        engine.fast_forward_branch("behind", main).unwrap(),
        FastForwardOutcome::Moved {
            from: first.parse().unwrap()
        }
    );
    assert_eq!(repo.rev_parse("behind"), repo.rev_parse("main"));
    assert_eq!(
        engine
            .fast_forward_branch("behind", first.parse().unwrap())
            .unwrap(),
        FastForwardOutcome::UpToDate,
        "an older commit is already contained"
    );
    let diverged = repo.rev_parse("diverged");
    assert_eq!(
        engine.fast_forward_branch("diverged", main).unwrap(),
        FastForwardOutcome::Diverged
    );
    assert_eq!(repo.rev_parse("diverged"), diverged, "left alone");

    repo.run("switch behind\ngit reset -q --hard HEAD~1");
    let checked_out = repo.rev_parse("behind");
    assert_eq!(
        engine.fast_forward_branch("behind", main).unwrap(),
        FastForwardOutcome::CheckedOut
    );
    assert_eq!(repo.rev_parse("behind"), checked_out, "the files would lag");
    assert!(matches!(
        engine.fast_forward_branch("missing", main),
        Err(RefError::NotFound { .. })
    ));
}

/// "Reset to origin/x" moves the branch in place, so its history of tips
/// (the reflog) and its settings survive, and the commits it pointed at stay findable.
#[test]
fn resetting_a_branch_keeps_its_reflog_and_settings() {
    let repo = TestRepo::script(
        "write a.txt one
         commit first
         branch topic
         switch topic
         write b.txt mine
         commit mine
         switch main
         write a.txt two
         commit second",
    );
    repo.git(&["config", "branch.topic.description", "kept"]);
    let engine = open(&repo);
    let mine: Oid = repo.rev_parse("topic").parse().unwrap();
    let second: Oid = repo.rev_parse("main").parse().unwrap();
    let entries_before = repo
        .git(&["reflog", "show", "refs/heads/topic"])
        .lines()
        .count();

    // A stale expectation changes nothing.
    let stale: Oid = repo.rev_parse("topic~1").parse().unwrap();
    assert!(matches!(
        engine.reset_branch("topic", second, stale),
        Err(RefError::Git(_))
    ));
    assert_eq!(repo.rev_parse("topic"), mine.to_string());

    engine.reset_branch("topic", second, mine).unwrap();
    assert_eq!(repo.rev_parse("topic"), second.to_string());
    let reflog = repo.git(&["reflog", "show", "--format=%H %gs", "refs/heads/topic"]);
    let lines: Vec<&str> = reflog.lines().collect();
    assert_eq!(lines.len(), entries_before + 1, "one entry added: {reflog}");
    assert_eq!(lines[0], format!("{second} reset: moving to {second}"));
    assert!(
        lines.iter().any(|line| line.starts_with(&mine.to_string())),
        "the old tip is still in the reflog: {reflog}"
    );
    assert_eq!(
        repo.git(&["config", "branch.topic.description"]).trim(),
        "kept"
    );

    // Never a branch checked out: its files would be left behind.
    assert!(matches!(
        engine.reset_branch("main", mine, second),
        Err(RefError::CheckedOut { .. })
    ));
    assert_eq!(repo.rev_parse("main"), second.to_string());
    assert!(matches!(
        engine.reset_branch("missing", mine, second),
        Err(RefError::NotFound { .. })
    ));
}

// Cleaning up branches

/// `main` with two branches whose work it contains (one at an older commit, one merged with
/// a merge commit), one branch with a commit of its own, and `main` checked out.
const CLEANUP: &str = "
    write a.txt one
    commit first
    branch behind
    write a.txt two
    commit second
    branch joined
    switch joined
    write b.txt side
    commit side
    switch main
    merge joined
    branch open
    switch open
    write c.txt open
    commit open work
    switch main
";

fn local_branches(repo: &TestRepo) -> Vec<String> {
    repo.git(&["for-each-ref", "--format=%(refname:short)", "refs/heads"])
        .lines()
        .map(str::to_owned)
        .collect()
}

fn oid_of(repo: &TestRepo, rev: &str) -> Oid {
    repo.rev_parse(rev).parse().unwrap()
}

#[test]
fn merged_branches_are_the_ones_git_branch_merged_lists() {
    let repo = TestRepo::script(CLEANUP);
    let engine = open(&repo);

    let merged = engine
        .merged_branches(b"refs/heads/main".as_bstr(), &Interrupt::new())
        .unwrap();

    let names: Vec<String> = merged
        .iter()
        .map(|branch| branch.name.to_string())
        .collect();
    let oracle: Vec<String> = repo
        .git(&["branch", "--merged", "main", "--format=%(refname:short)"])
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(names, oracle);
    assert_eq!(
        names,
        ["behind", "joined", "main"],
        "`open` has its own commit"
    );
    for branch in &merged {
        assert_eq!(
            branch.oid.to_string(),
            repo.rev_parse(&branch.name.to_string()),
            "{} comes with its tip",
            branch.name
        );
    }
    // A commit works as well as a ref name: nothing but `behind` is in the first commit.
    let first = repo.rev_parse("behind");
    let merged = engine
        .merged_branches(first.as_bytes().as_bstr(), &Interrupt::new())
        .unwrap();
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].name, "behind");
}

#[test]
fn several_branches_are_deleted_together_with_their_settings() {
    let repo = TestRepo::script(CLEANUP);
    repo.git(&["config", "branch.behind.description", "old work"]);
    repo.git(&["config", "branch.open.remote", "origin"]);
    repo.git(&["config", "branch.open.merge", "refs/heads/open"]);
    let engine = open(&repo);
    let doomed = vec![
        ("behind".to_owned(), oid_of(&repo, "behind")),
        ("joined".to_owned(), oid_of(&repo, "joined")),
        ("open".to_owned(), oid_of(&repo, "open")),
    ];

    let outcome = engine.delete_branches(&doomed).unwrap();

    assert_eq!(outcome, DeleteBranchesOutcome::Deleted);
    assert_eq!(local_branches(&repo), ["main"]);
    let config = repo.git_output(&["config", "--get-regexp", "^branch\\."]);
    assert_eq!(
        String::from_utf8_lossy(&config.stdout),
        "",
        "their settings went with them, as `git branch -d` does"
    );
    assert_eq!(
        engine.delete_branches(&[]).unwrap(),
        DeleteBranchesOutcome::Deleted,
        "nothing to delete is done"
    );
}

#[test]
fn a_branch_that_moved_stops_the_whole_deletion() {
    let repo = TestRepo::script(CLEANUP);
    let engine = open(&repo);
    let stale = oid_of(&repo, "open");
    // `open` gains a commit after its tip was read.
    repo.run("switch open\nwrite d.txt more\ncommit later\nswitch main");
    let before = local_branches(&repo);
    let doomed = vec![
        ("behind".to_owned(), oid_of(&repo, "behind")),
        ("open".to_owned(), stale),
        ("joined".to_owned(), oid_of(&repo, "joined")),
    ];

    let outcome = engine.delete_branches(&doomed).unwrap();

    assert_eq!(
        outcome,
        DeleteBranchesOutcome::Moved {
            names: vec!["open".to_owned()]
        }
    );
    assert_eq!(local_branches(&repo), before, "all or nothing");

    // A branch that is gone counts as moved too.
    repo.git(&["branch", "-D", "joined"]);
    let outcome = engine
        .delete_branches(&[
            ("behind".to_owned(), oid_of(&repo, "behind")),
            ("joined".to_owned(), stale),
        ])
        .unwrap();
    assert_eq!(
        outcome,
        DeleteBranchesOutcome::Moved {
            names: vec!["joined".to_owned()]
        }
    );
    assert!(local_branches(&repo).contains(&"behind".to_owned()));
}

#[test]
fn a_branch_checked_out_anywhere_stops_the_whole_deletion() {
    let repo = TestRepo::script(CLEANUP);
    let linked = tempfile::tempdir().unwrap();
    repo.git(&[
        "worktree",
        "add",
        "-q",
        linked.path().join("wt").to_str().unwrap(),
        "joined",
    ]);
    let engine = open(&repo);
    let before = local_branches(&repo);
    let doomed = vec![
        ("behind".to_owned(), oid_of(&repo, "behind")),
        ("joined".to_owned(), oid_of(&repo, "joined")),
        ("main".to_owned(), oid_of(&repo, "main")),
    ];

    let outcome = engine.delete_branches(&doomed).unwrap();

    assert_eq!(
        outcome,
        DeleteBranchesOutcome::CheckedOut {
            names: vec!["joined".to_owned(), "main".to_owned()]
        },
        "the other worktree's branch and this one's"
    );
    assert_eq!(local_branches(&repo), before, "all or nothing");
}

#[test]
fn the_default_branch_follows_the_remote_head_then_the_usual_names() {
    // No remote: the usual names.
    let solo = TestRepo::script("write a.txt one\ncommit first");
    assert_eq!(
        open(&solo).default_branch().unwrap(),
        Some(DefaultBranch {
            name: "main".into(),
            full_name: "refs/heads/main".into(),
        })
    );
    solo.git(&["branch", "-m", "work"]);
    assert_eq!(open(&solo).default_branch().unwrap(), None);
    solo.git(&["config", "init.defaultBranch", "work"]);
    assert_eq!(
        open(&solo).default_branch().unwrap().unwrap().full_name,
        "refs/heads/work"
    );

    // A remote whose HEAD names `trunk`: that wins over a local `main`.
    let origin = TestRepo::new_bare();
    let seed = TestRepo::script("write a.txt one\ncommit first\nbranch trunk");
    seed.git(&[
        "push",
        "-q",
        origin.path().to_str().unwrap(),
        "main",
        "trunk",
    ]);
    origin.git(&["symbolic-ref", "HEAD", "refs/heads/trunk"]);
    let clone = TestRepo::clone_of(&origin);
    clone.git(&["branch", "main", "origin/main"]);
    assert_eq!(
        open(&clone).default_branch().unwrap(),
        Some(DefaultBranch {
            name: "trunk".into(),
            full_name: "refs/heads/trunk".into(),
        })
    );
    // Without the local branch, the remote-tracking one stands for it.
    clone.git(&["switch", "-q", "main"]);
    clone.git(&["branch", "-D", "trunk"]);
    assert_eq!(
        open(&clone).default_branch().unwrap(),
        Some(DefaultBranch {
            name: "trunk".into(),
            full_name: "refs/remotes/origin/trunk".into(),
        })
    );
}

#[test]
fn the_unborn_branch_of_a_new_repository_can_be_renamed() {
    let repo = TestRepo::new();
    let unborn = repo.git(&["symbolic-ref", "--short", "HEAD"]);
    let unborn = unborn.trim();
    let engine = open(&repo);
    assert!(matches!(
        engine.rename_branch("not-head", "other"),
        Err(RefError::NotFound { .. })
    ));

    engine.rename_branch(unborn, "trunk").unwrap();

    assert_eq!(repo.git(&["symbolic-ref", "HEAD"]), "refs/heads/trunk\n");
    // Still unborn: no branch was created on the way.
    assert_eq!(repo.git(&["for-each-ref", "refs/heads/"]), "");
    // The first commit lands on the new name.
    repo.run("write a.txt one\ncommit first");
    assert_eq!(
        repo.git(&["branch", "--format=%(refname:short)"]),
        "trunk\n"
    );
}
