//! Regression tests for discarding changes in and around submodules. git is the oracle: each case
//! is built twice, the engine discards in one and `git restore --source=HEAD --staged --worktree`
//! runs in the other.

use bstr::BString;
use lycoris_git::Discard;
use lycoris_testkit::{TestRepo, porcelain_status};

use crate::support::open;

/// A superproject with a committed submodule `sub` (of `library`) and a tracked `top.txt`.
fn with_submodule(library: &TestRepo) -> TestRepo {
    let repo = TestRepo::script("write top.txt x\ncommit top");
    repo.git(&[
        "submodule",
        "add",
        "-q",
        &library.path().display().to_string(),
        "sub",
    ]);
    repo.run("commit add submodule");
    repo
}

/// Status lines without object ids (the twins' submodule commits differ in time).
fn status(repo: &TestRepo) -> Vec<(String, String, BString)> {
    porcelain_status(repo.path())
        .into_iter()
        .map(|entry| (entry.xy, entry.submodule, entry.path))
        .collect()
}

/// The submodule's own files changed, and `top.txt`. Discard all must restore
/// `top.txt` and leave the submodule's contents alone, as `git restore` does.
#[test]
fn discard_all_with_a_modified_submodule_matches_git_restore() {
    let library = TestRepo::script("write lib.txt v1\ncommit lib");
    let [ours, theirs] = [with_submodule(&library), with_submodule(&library)];
    for repo in [&ours, &theirs] {
        repo.write("top.txt", "edited\n");
        repo.write("sub/lib.txt", "changed in the submodule\n");
    }
    theirs.git(&[
        "restore",
        "--source=HEAD",
        "--staged",
        "--worktree",
        "--",
        "top.txt",
        "sub",
    ]);

    let discarded = open(&ours).discard(&Discard::All);

    assert!(discarded.is_ok(), "{discarded:?}");
    assert_eq!(status(&ours), status(&theirs));
    assert_eq!(ours.read("sub/lib.txt"), b"changed in the submodule\n");
}

/// A staged submodule pointer (a new commit inside `sub`, then `git add sub`).
/// Discarding the row resets the index's gitlink like `git restore`.
#[test]
fn discarding_a_staged_submodule_pointer_matches_git_restore() {
    let library = TestRepo::script("write lib.txt v1\ncommit lib");
    let [ours, theirs] = [with_submodule(&library), with_submodule(&library)];
    for repo in [&ours, &theirs] {
        repo.run("git -C sub commit -q --allow-empty -m moved\nadd sub");
    }
    theirs.git(&[
        "restore",
        "--source=HEAD",
        "--staged",
        "--worktree",
        "--",
        "sub",
    ]);

    let discarded = open(&ours).discard(&Discard::Paths(vec![BString::from("sub")]));

    assert!(discarded.is_ok(), "{discarded:?}");
    assert_eq!(status(&ours), status(&theirs));
    assert_eq!(
        ours.git(&["ls-files", "-s", "sub"])
            .split_whitespace()
            .nth(1),
        ours.git(&["ls-tree", "HEAD", "sub"])
            .split_whitespace()
            .nth(2),
        "the index holds HEAD's gitlink again"
    );
}

/// An uninitialised submodule (its mount folder empty) whose gitlink was changed
/// in the index. `git restore` keeps the mount folder; the discard must too.
#[test]
fn discarding_an_uninitialised_submodule_keeps_its_folder() {
    let library = TestRepo::script("write lib.txt v1\ncommit lib\nwrite lib.txt v2\ncommit two");
    let first = library.rev_parse("HEAD~1");
    let origin = with_submodule(&library);
    let [ours, theirs] = [TestRepo::clone_of(&origin), TestRepo::clone_of(&origin)];
    for repo in [&ours, &theirs] {
        assert!(repo.path().join("sub").is_dir(), "the mount folder exists");
        repo.git(&[
            "update-index",
            "--cacheinfo",
            &format!("160000,{first},sub"),
        ]);
    }
    theirs.git(&[
        "restore",
        "--source=HEAD",
        "--staged",
        "--worktree",
        "--",
        "sub",
    ]);

    let discarded = open(&ours).discard(&Discard::Paths(vec![BString::from("sub")]));

    assert!(discarded.is_ok(), "{discarded:?}");
    assert_eq!(status(&ours), status(&theirs));
    assert_eq!(
        ours.path().join("sub").is_dir(),
        theirs.path().join("sub").is_dir(),
        "the mount folder is where git leaves it"
    );
}
