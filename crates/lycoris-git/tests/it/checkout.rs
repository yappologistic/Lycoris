//! Switching `HEAD`: branches, remote branches, tags and commits, carrying or stashing local
//! changes, and refusals that name exactly the files git names.

use bstr::BString;
use lycoris_git::{
    CaptureScope, CarryChanges, CheckoutOutcome, CheckoutTarget, GitError, IntegrationOutcome,
    MergeRequest, OpKind, UndoBlocked, parse_overwritten,
};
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

/// `main` ignores `local.conf` and `build`; `old`, from before that, tracks both as files.
fn ignored_here_tracked_there() -> TestRepo {
    let repo = TestRepo::script(
        "
        write local.conf shared
        write build shared
        commit first
        branch old
        git rm -q local.conf build
        ",
    );
    repo.write(".gitignore", "/local.conf\n/build\n");
    repo.run("add .gitignore\ncommit ignore them");
    write_ignored(&repo);
    assert_eq!(repo.git(&["status", "--porcelain"]), "");
    repo
}

fn write_ignored(repo: &TestRepo) {
    repo.write("local.conf", "mine\n");
    repo.write("build/out", "made\n");
}

#[track_caller]
fn assert_ignored_kept(repo: &TestRepo) {
    let read = |path: &str| std::fs::read_to_string(repo.path().join(path)).unwrap_or_default();
    assert_eq!(read("local.conf"), "mine\n", "the ignored file is gone");
    assert_eq!(read("build/out"), "made\n", "the ignored folder is gone");
}

fn in_the_way() -> Vec<BString> {
    vec!["build".into(), "local.conf".into()]
}

#[test]
fn a_switch_names_the_ignored_files_it_would_replace() {
    let repo = ignored_here_tracked_there();
    let old = repo.rev_parse("old").parse().unwrap();
    for target in [branch("old"), CheckoutTarget::Detached(old)] {
        let outcome = open(&repo).checkout(&target, CarryChanges::Carry).unwrap();
        assert_ignored_kept(&repo);
        assert_eq!(
            outcome,
            CheckoutOutcome::WouldOverwrite {
                paths: in_the_way()
            }
        );
        assert_eq!(repo.git(&["symbolic-ref", "HEAD"]), "refs/heads/main\n");
    }
}

#[test]
fn stash_mode_keeps_ignored_files_in_the_way_and_undo_brings_them_back() {
    let repo = ignored_here_tracked_there();
    std::fs::remove_dir_all(repo.path().join("build")).unwrap();
    repo.write(".git/info/exclude", "/other.conf\n");
    repo.write("other.conf", "not in the way\n");
    let engine = open(&repo);
    let scope = CaptureScope::checkout(&branch("old"), CarryChanges::Stash);
    let mut record = engine.capture(OpKind::Checkout, &scope).unwrap();
    let outcome = engine
        .checkout(&branch("old"), CarryChanges::Stash)
        .unwrap();
    assert_eq!(outcome, CheckoutOutcome::Switched);
    engine.finish_capture(&mut record).unwrap();
    assert_eq!(repo.read("local.conf"), b"shared\n");
    assert_eq!(repo.read("other.conf"), b"not in the way\n");
    assert_eq!(
        repo.git(&["ls-tree", "-r", "--name-only", "stash@{0}^3"]),
        "local.conf\n",
        "only the file in the way"
    );
    assert_eq!(
        repo.git(&["stash", "list", "--format=%gs"]),
        "On main: lycoris: ignored files on main\n"
    );

    engine
        .run_undo(&engine.plan_undo(&record).unwrap())
        .unwrap();
    assert_eq!(repo.read("local.conf"), b"mine\n");
    assert_eq!(repo.git(&["symbolic-ref", "HEAD"]), "refs/heads/main\n");
    assert_eq!(repo.git(&["stash", "list"]), "");
}

#[test]
fn stash_mode_leaves_an_ignored_folder_in_the_way_alone() {
    let repo = ignored_here_tracked_there();
    repo.write("new.txt", "untracked\n");
    let refused = open(&repo).checkout(&branch("old"), CarryChanges::Stash);
    assert!(
        matches!(&refused, Err(GitError::Refused { reason }) if reason.contains("folder build")),
        "{refused:?}"
    );
    assert_ignored_kept(&repo);
    assert_eq!(repo.read("new.txt"), b"untracked\n");
    assert_eq!(repo.git(&["stash", "list"]), "");
    assert_eq!(repo.git(&["symbolic-ref", "HEAD"]), "refs/heads/main\n");
}

#[test]
fn stash_mode_keeps_changes_and_ignored_files_apart() {
    let repo = ignored_here_tracked_there();
    std::fs::remove_dir_all(repo.path().join("build")).unwrap();
    repo.write("new.txt", "untracked\n");
    let outcome = open(&repo)
        .checkout(&branch("old"), CarryChanges::Stash)
        .unwrap();
    assert_eq!(outcome, CheckoutOutcome::Switched);
    assert_eq!(
        repo.git(&["stash", "list", "--format=%gs"]),
        "On main: lycoris: ignored files on main\nOn main: lycoris: auto-stash on main\n"
    );
}

#[test]
fn undoing_a_switch_never_replaces_ignored_files() {
    let repo = ignored_here_tracked_there();
    std::fs::remove_file(repo.path().join("local.conf")).unwrap();
    std::fs::remove_dir_all(repo.path().join("build")).unwrap();
    repo.git(&["switch", "-q", "old"]);
    let engine = open(&repo);
    let scope = CaptureScope::checkout(&branch("main"), CarryChanges::Carry);
    let mut record = engine.capture(OpKind::Checkout, &scope).unwrap();
    engine
        .checkout(&branch("main"), CarryChanges::Carry)
        .unwrap();
    engine.finish_capture(&mut record).unwrap();
    write_ignored(&repo);

    let plan = engine.plan_undo(&record);
    let Err(UndoBlocked::LocalChanges { paths }) = plan else {
        panic!("{plan:?}");
    };
    assert_eq!(paths, in_the_way());
}

#[test]
fn a_fast_forward_names_the_ignored_files_it_would_replace() {
    // `main` ignores the files without having had them; `next` adds them.
    let repo = TestRepo::new();
    repo.write(".gitignore", "/local.conf\n/build\n");
    repo.run("add .gitignore\ncommit first\nswitch -c next");
    repo.write("local.conf", "shared\n");
    repo.write("build", "shared\n");
    repo.git(&["add", "-f", "local.conf", "build"]);
    repo.run("commit track them\nswitch main");
    write_ignored(&repo);
    let engine = open(&repo);
    let request = MergeRequest {
        theirs: "refs/heads/next".into(),
        no_ff: false,
        squash: false,
    };
    let outcome = engine.merge(&request).unwrap();
    assert_ignored_kept(&repo);
    let paths = in_the_way();
    assert_eq!(
        outcome,
        IntegrationOutcome::WouldOverwrite {
            paths: paths.clone()
        }
    );
    // A folder stays with the user; a file goes to a stash, and the merge runs.
    assert!(matches!(
        engine.stash_ignored("kept", &paths),
        Err(GitError::Refused { .. })
    ));
    assert_ignored_kept(&repo);
    assert_eq!(repo.git(&["stash", "list"]), "");
    std::fs::remove_dir_all(repo.path().join("build")).unwrap();
    assert!(engine.stash_ignored("kept", &paths).unwrap().is_some());
    assert!(matches!(
        engine.merge(&request).unwrap(),
        IntegrationOutcome::Done { .. }
    ));
    assert_eq!(repo.read("local.conf"), b"shared\n");
    // Back where the file is ignored, the entry gives it back.
    repo.git(&["switch", "-q", "--detach", "ORIG_HEAD"]);
    repo.git(&["stash", "pop", "-q"]);
    assert_eq!(repo.read("local.conf"), b"mine\n");
}
