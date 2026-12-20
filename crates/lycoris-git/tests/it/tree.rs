//! A commit's tree, one directory at a time, with `git ls-tree` as the oracle.

use bstr::{BStr, BString, ByteSlice as _};
use lycoris_git::{GitError, Interrupt, Oid, Repository, TreeEntry, TreeEntryKind};
use lycoris_testkit::TestRepo;

use crate::support::open;

fn oid(repo: &TestRepo, rev: &str) -> Oid {
    repo.rev_parse(rev).trim().parse().unwrap()
}

/// A repository with nested folders, an executable, a symbolic link, names that sort
/// differently as files and as folders, a tag and an older commit with other content.
fn fixture() -> TestRepo {
    TestRepo::script(
        "write README.md first
         write src/lib.rs fn one() {}
         write src/deep/er/leaf.txt leaf
         write a.txt before the folder
         write a/inner.txt inside
         write a-b.txt sorts between
         write 'name with spaces.txt' spaced
         write bin/run.sh #!/bin/sh
         chmod +x bin/run.sh
         symlink README.md link
         commit first
         git tag v1
         write src/lib.rs fn two() {}
         write src/new.rs fn new() {}
         rm a.txt
         commit second",
    )
}

/// `git ls-tree -z <commit>:<dir>` as `(mode, oid, name)`, in git's order.
fn ls_tree(repo: &TestRepo, commit: Oid, dir: &str) -> Vec<(String, String, BString)> {
    let spec = format!("{commit}:{dir}");
    let output = repo.git_output(&["ls-tree", "-z", &spec]);
    assert!(output.status.success(), "git ls-tree {spec}");
    output
        .stdout
        .split_str(b"\0")
        .filter(|record| !record.is_empty())
        .map(|record| {
            let (meta, name) = record.split_once_str("\t").unwrap();
            let mut fields = meta.split_str(b" ");
            let mode = fields.next().unwrap().to_str().unwrap().to_owned();
            let _kind = fields.next().unwrap();
            let oid = fields.next().unwrap().to_str().unwrap().to_owned();
            (mode, oid, name.into())
        })
        .collect()
}

fn as_ls_tree(entries: &[TreeEntry]) -> Vec<(String, String, BString)> {
    entries
        .iter()
        .map(|entry| {
            (
                format!("{:06o}", entry.mode),
                entry.oid.to_string(),
                entry.name.clone(),
            )
        })
        .collect()
}

/// Checks `dir` and every directory below it against git, expanding one level per call.
/// Returns how many directories were compared.
fn assert_levels_match(engine: &Repository, repo: &TestRepo, commit: Oid, dir: &str) -> usize {
    let entries = engine.tree_entries(commit, BStr::new(dir)).unwrap();
    assert_eq!(
        as_ls_tree(&entries),
        ls_tree(repo, commit, dir),
        "directory {dir:?} at {commit}"
    );
    let mut compared = 1;
    for entry in entries {
        if entry.kind == TreeEntryKind::Directory {
            let name = entry.name.to_str().unwrap();
            let child = if dir.is_empty() {
                name.to_owned()
            } else {
                format!("{dir}/{name}")
            };
            compared += assert_levels_match(engine, repo, commit, &child);
        }
    }
    compared
}

#[test]
fn every_level_matches_ls_tree_at_head_a_tag_and_an_old_commit() {
    let repo = fixture();
    let engine = open(&repo);
    for rev in ["HEAD", "v1", "HEAD~1"] {
        let commit = oid(&repo, &format!("{rev}^{{commit}}"));
        let compared = assert_levels_match(&engine, &repo, commit, "");
        assert_eq!(
            compared, 6,
            "root, a, bin, src, src/deep, src/deep/er at {rev}"
        );
    }
    // The two commits really differ, so reading "a commit" is not reading HEAD.
    let head = engine
        .tree_entries(oid(&repo, "HEAD"), BStr::new("src"))
        .unwrap();
    let old = engine
        .tree_entries(oid(&repo, "v1^{commit}"), BStr::new("src"))
        .unwrap();
    assert_ne!(as_ls_tree(&head), as_ls_tree(&old));
}

#[test]
fn kinds_follow_the_modes() {
    let repo = fixture();
    let engine = open(&repo);
    let head = oid(&repo, "HEAD");
    let root = engine.tree_entries(head, BStr::new("")).unwrap();
    let kind = |name: &str| {
        root.iter()
            .find(|entry| entry.name == name)
            .map(|entry| entry.kind)
    };
    assert_eq!(kind("src"), Some(TreeEntryKind::Directory));
    assert_eq!(kind("README.md"), Some(TreeEntryKind::File));
    assert_eq!(kind("link"), Some(TreeEntryKind::Symlink));
    let bin = engine.tree_entries(head, BStr::new("bin")).unwrap();
    assert_eq!(bin[0].kind, TreeEntryKind::Executable);
    assert!(bin[0].kind.is_blob() && !TreeEntryKind::Directory.is_blob());
}

#[test]
fn one_path_is_looked_up_without_listing() {
    let repo = fixture();
    let engine = open(&repo);
    let head = oid(&repo, "HEAD");
    let leaf = engine
        .tree_entry(head, BStr::new("src/deep/er/leaf.txt"))
        .unwrap()
        .unwrap();
    assert_eq!(leaf.name, "leaf.txt");
    assert_eq!(leaf.kind, TreeEntryKind::File);
    assert_eq!(
        leaf.oid.to_string(),
        repo.rev_parse("HEAD:src/deep/er/leaf.txt").trim()
    );
    let folder = engine
        .tree_entry(head, BStr::new("src/deep"))
        .unwrap()
        .unwrap();
    assert_eq!(folder.kind, TreeEntryKind::Directory);
    assert_eq!(engine.tree_entry(head, BStr::new("a.txt")).unwrap(), None);
    assert_eq!(engine.tree_entry(head, BStr::new("")).unwrap(), None);
    // The file removed in the second commit is still in the first.
    let first = oid(&repo, "HEAD~1");
    assert!(
        engine
            .tree_entry(first, BStr::new("a.txt"))
            .unwrap()
            .is_some()
    );
}

#[test]
fn missing_directories_files_and_escapes_are_not_found() {
    let repo = fixture();
    let engine = open(&repo);
    let head = oid(&repo, "HEAD");
    for dir in [
        "nope",
        "README.md",
        "src/lib.rs",
        "../outside",
        "/etc",
        "src/../src",
    ] {
        let result = engine.tree_entries(head, BStr::new(dir));
        assert!(
            matches!(result, Err(GitError::NotFound { .. })),
            "{dir}: {result:?}"
        );
    }
    let unknown: Oid = "ab".repeat(20).parse().unwrap();
    assert!(matches!(
        engine.tree_entries(unknown, BStr::new("")),
        Err(GitError::NotFound { .. })
    ));
    assert!(matches!(
        engine.tree_entry(head, BStr::new("../x")),
        Err(GitError::NotFound { .. })
    ));
}

#[test]
fn every_file_is_listed_in_ls_tree_order() {
    let repo = fixture();
    let engine = open(&repo);
    for rev in ["HEAD", "HEAD~1"] {
        let commit = oid(&repo, rev);
        let spec = commit.to_string();
        let output = repo.git_output(&["ls-tree", "-r", "--name-only", "-z", &spec]);
        let expected: Vec<BString> = output
            .stdout
            .split_str(b"\0")
            .filter(|path| !path.is_empty())
            .map(BString::from)
            .collect();
        let listed = engine.tree_files(commit, &Interrupt::new()).unwrap();
        assert_eq!(listed, expected, "{rev}");
        assert!(listed.len() >= 8);
    }
}

#[test]
fn listing_every_file_stops_when_interrupted() {
    let repo = fixture();
    let engine = open(&repo);
    let interrupt = Interrupt::new();
    interrupt.interrupt();
    assert!(matches!(
        engine.tree_files(oid(&repo, "HEAD"), &interrupt),
        Err(GitError::Cancelled { .. })
    ));
}
