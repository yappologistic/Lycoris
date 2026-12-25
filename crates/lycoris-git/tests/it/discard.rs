//! Discarding changes: whole paths, unstaged changes only, a patch, everything. Each case is
//! checked against git's status and the files on disk; restoring from the returned
//! snapshots is covered in `oplog.rs`.

use bstr::BString;
use lycoris_git::{Discard, Snapshot};
use lycoris_testkit::TestRepo;

use crate::support::open;

fn paths(list: &[&str]) -> Vec<BString> {
    list.iter().map(|path| BString::from(*path)).collect()
}

const DIRTY: &str = "
    write staged.txt base
    write both.txt one\\ntwo
    write unstaged.txt base
    write deleted.txt doomed
    commit base
    write staged.txt staged change
    add staged.txt
    write both.txt one\\nTWO
    add both.txt
    write both.txt one\\nTWO\\nthree
    write unstaged.txt unstaged change
    rm deleted.txt
    write added.txt new and staged
    add added.txt
    write dir/new.txt untracked in a new directory
    write untracked.txt untracked
";

#[test]
fn discarding_paths_returns_them_to_head_and_deletes_untracked_files() {
    let repo = TestRepo::script(DIRTY);
    let snapshots = open(&repo)
        .discard(&Discard::Paths(paths(&[
            "staged.txt",
            "both.txt",
            "deleted.txt",
            "added.txt",
            "dir",
        ])))
        .unwrap();
    assert_eq!(
        repo.git(&["status", "--porcelain"]),
        " M unstaged.txt\n?? untracked.txt\n"
    );
    assert_eq!(repo.read("both.txt"), b"one\ntwo\n");
    assert_eq!(repo.read("deleted.txt"), b"doomed\n");
    assert!(!repo.path().join("added.txt").exists());
    assert!(!repo.path().join("dir/new.txt").exists());
    let mut snapshotted: Vec<String> = snapshots
        .iter()
        .filter_map(|snapshot| match snapshot {
            Snapshot::Path(path) => Some(path.path.to_string()),
            _ => None,
        })
        .collect();
    snapshotted.sort();
    assert_eq!(
        snapshotted,
        [
            "added.txt",
            "both.txt",
            "deleted.txt",
            "dir/new.txt",
            "staged.txt"
        ]
    );
}

#[test]
fn discarding_unstaged_changes_keeps_what_is_staged() {
    let repo = TestRepo::script(DIRTY);
    open(&repo)
        .discard(&Discard::Unstaged(paths(&[
            "both.txt",
            "unstaged.txt",
            "deleted.txt",
            "staged.txt",
            "untracked.txt",
        ])))
        .unwrap();
    assert_eq!(
        repo.git(&["status", "--porcelain"]),
        "A  added.txt\nM  both.txt\nM  staged.txt\n?? dir/\n"
    );
    assert_eq!(repo.read("both.txt"), b"one\nTWO\n");
    assert_eq!(repo.read("deleted.txt"), b"doomed\n");
}

#[test]
fn discarding_unstaged_changes_skips_a_conflicted_path() {
    let repo = TestRepo::script(
        "
        write a.txt one
        write b.txt one
        commit base
        branch other
        write a.txt ours
        commit ours
        switch other
        write a.txt theirs
        commit theirs
        switch main
        git! merge -q other
        write b.txt unstaged change
        ",
    );
    let conflicted = repo.read("a.txt");
    assert!(
        conflicted.starts_with(b"<<<<<<< "),
        "the merge wrote markers"
    );

    open(&repo)
        .discard(&Discard::Unstaged(paths(&["a.txt", "b.txt"])))
        .unwrap();

    assert_eq!(repo.read("b.txt"), b"one\n", "the other path is discarded");
    assert_eq!(repo.read("a.txt"), conflicted, "the markers are kept");
    assert_eq!(
        repo.git(&["status", "--porcelain"]),
        "UU a.txt\n",
        "the path is still conflicted, all three stages in the index"
    );
}

#[test]
fn discarding_everything_leaves_a_clean_tree_but_keeps_ignored_files_and_nested_repositories() {
    let repo = TestRepo::script(
        "
        write .gitignore *.log
        write a.txt one
        commit base
        write a.txt changed
        write keep.log ignored
        write untracked.txt untracked
        ",
    );
    let nested = repo.path().join("nested");
    std::fs::create_dir(&nested).unwrap();
    repo.git(&["-C", nested.to_str().unwrap(), "init", "-q"]);
    std::fs::write(nested.join("inner.txt"), "inside\n").unwrap();

    open(&repo).discard(&Discard::All).unwrap();
    assert_eq!(repo.git(&["status", "--porcelain"]), "?? nested/\n");
    assert_eq!(repo.read("a.txt"), b"one\n");
    assert_eq!(repo.read("keep.log"), b"ignored\n");
    assert_eq!(repo.read("nested/inner.txt"), b"inside\n");
    assert!(!repo.path().join("untracked.txt").exists());
}

#[test]
fn discarding_on_an_unborn_branch_removes_new_files() {
    let repo = TestRepo::script("write a.txt staged\nadd a.txt\nwrite b.txt untracked");
    open(&repo).discard(&Discard::All).unwrap();
    assert_eq!(repo.git(&["status", "--porcelain"]), "");
    assert!(!repo.path().join("a.txt").exists());
    assert!(!repo.path().join("b.txt").exists());
}

#[test]
fn discarding_a_patch_reverts_only_those_lines() {
    let repo =
        TestRepo::script("write f one\\ntwo\\nthree\ncommit base\nwrite f ONE\\ntwo\\nTHREE");
    let engine = open(&repo);
    let file = engine
        .diff(
            &lycoris_git::DiffRequest::new(lycoris_git::DiffTarget::Unstaged),
            &lycoris_git::Interrupt::new(),
        )
        .unwrap()
        .files
        .remove(0);
    let mut first = lycoris_diff::LineSelection::new();
    first.insert(lycoris_diff::LineId { hunk: 0, line: 0 });
    first.insert(lycoris_diff::LineId { hunk: 0, line: 1 });
    let patch =
        lycoris_diff::selection_patch(&file, &first, lycoris_diff::PatchMode::Discard).unwrap();
    engine
        .discard(&Discard::Patch {
            path: BString::from("f"),
            patch,
        })
        .unwrap();
    assert_eq!(repo.read("f"), b"one\ntwo\nTHREE\n");
}

#[test]
fn discarding_a_path_without_changes_leaves_it_alone() {
    let repo = TestRepo::script(
        "
        write .gitignore .env
        write tracked.txt same
        commit base
        write .env secret
        ",
    );
    // The fixture's home sits next to the working tree: `../home/.gitconfig` names a file
    // outside the repository.
    let outside = repo.home().join(".gitconfig");
    assert!(outside.exists());
    for what in [
        Discard::Paths(paths(&[".env", "tracked.txt", "../home/.gitconfig"])),
        Discard::Unstaged(paths(&[".env", "../home/.gitconfig"])),
    ] {
        let snapshots = open(&repo).discard(&what).unwrap();
        assert!(snapshots.is_empty(), "nothing changed, nothing to snapshot");
        assert_eq!(repo.read(".env"), b"secret\n", "an ignored file is kept");
        assert!(outside.exists(), "a file outside the working tree is kept");
    }
}

/// A file added with `git add -N` (intent-to-add) is new in the working tree and holds
/// nothing in the index. Discarding its unstaged changes removes it, placeholder included;
/// `git restore --worktree` would instead leave an emptied file behind, still listed as new.
#[test]
fn discarding_the_unstaged_changes_of_an_intent_to_add_file_removes_it() {
    use lycoris_git::{CaptureScope, OpKind};

    let repo = TestRepo::script("write a.txt one\ncommit first");
    repo.write("new.txt", "work in progress\n");
    repo.git(&["add", "--intent-to-add", "new.txt"]);
    assert_eq!(repo.git(&["status", "--porcelain"]), " A new.txt\n");

    let engine = open(&repo);
    let what = Discard::Unstaged(paths(&["new.txt"]));
    let mut record = engine
        .capture(OpKind::Discard, &CaptureScope::discard(&what))
        .unwrap();
    engine.discard(&what).unwrap();
    engine.finish_capture(&mut record).unwrap();
    assert!(
        !repo.path().join("new.txt").exists(),
        "the file is removed, not left empty: {:?}",
        std::fs::read_to_string(repo.path().join("new.txt"))
    );
    assert_eq!(repo.git(&["status", "--porcelain"]), "", "no row is left");

    // Undo brings the content back.
    let plan = engine.plan_undo(&record).unwrap();
    engine.run_undo(&plan).unwrap();
    assert_eq!(repo.read("new.txt"), b"work in progress\n");
}

/// A new file that was staged and then edited again holds something else in the index than on
/// disk, which `git rm --cached` refuses to drop unless told to.
#[test]
fn a_new_file_edited_after_staging_is_discarded_and_can_be_undone() {
    let repo = TestRepo::script(
        "write a.txt one\ncommit first\nwrite new.txt staged\nadd new.txt\nwrite new.txt edited",
    );
    let discard = Discard::Paths(paths(&["new.txt"]));
    crate::oplog::round_trip(
        &repo,
        lycoris_git::OpKind::Discard,
        &lycoris_git::CaptureScope::discard(&discard),
        |engine| drop(engine.discard(&discard).unwrap()),
    );
    open(&repo).discard(&Discard::All).unwrap();
    assert_eq!(repo.git(&["status", "--porcelain"]), "");
}
