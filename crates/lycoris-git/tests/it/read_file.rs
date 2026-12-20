//! Reading a file at a revision, in the index and in the working tree, with `git show` as the
//! oracle.

use bstr::BStr;
use lycoris_git::{FileSource, GitError, Oid};
use lycoris_testkit::TestRepo;

use crate::support::open;

fn oid(repo: &TestRepo, rev: &str) -> Oid {
    repo.rev_parse(rev).parse().unwrap()
}

/// What `git show <spec>` prints, as bytes.
fn git_show(repo: &TestRepo, spec: &str) -> Vec<u8> {
    let output = repo.git_output(&["show", spec]);
    assert!(output.status.success(), "git show {spec}");
    output.stdout
}

#[test]
fn each_source_matches_git() {
    let repo = TestRepo::script(
        "write src/lib.rs fn one() {}
         printf crlf.txt one\\r\\ntwo\\r\\n
         printf 'name with spaces.txt' no newline at the end
         commit first
         write src/lib.rs fn two() {}
         commit second
         write src/lib.rs fn staged() {}
         add src/lib.rs
         write src/lib.rs fn worktree() {}",
    );
    let engine = open(&repo);
    let first = oid(&repo, "HEAD~1");
    let second = oid(&repo, "HEAD");
    let read = |source, path: &str| engine.read_file(source, BStr::new(path)).unwrap();

    for path in ["src/lib.rs", "crlf.txt", "name with spaces.txt"] {
        assert_eq!(
            read(FileSource::Commit(first), path),
            git_show(&repo, &format!("{first}:{path}")),
            "{path} in the first commit"
        );
        assert_eq!(
            read(FileSource::Commit(second), path),
            git_show(&repo, &format!("HEAD:{path}"))
        );
        assert_eq!(
            read(FileSource::Index, path),
            git_show(&repo, &format!(":{path}"))
        );
        assert_eq!(read(FileSource::Worktree, path), repo.read(path));
    }
    assert_eq!(read(FileSource::Index, "src/lib.rs"), b"fn staged() {}\n");
    assert_eq!(
        read(FileSource::Worktree, "src/lib.rs"),
        b"fn worktree() {}\n"
    );
    assert_eq!(
        read(FileSource::Commit(first), "crlf.txt"),
        b"one\r\ntwo\r\n"
    );
}

#[test]
fn missing_paths_and_paths_outside_the_tree_are_not_found() {
    let repo = TestRepo::script(
        "write a.txt one
         write dir/b.txt two
         commit first
         write new.txt untracked",
    );
    let engine = open(&repo);
    let head = oid(&repo, "HEAD");
    let not_found = |source, path: &str| {
        matches!(
            engine.read_file(source, BStr::new(path)),
            Err(GitError::NotFound { .. })
        )
    };

    assert!(not_found(FileSource::Commit(head), "new.txt"));
    assert!(not_found(FileSource::Index, "new.txt"), "untracked");
    assert!(not_found(FileSource::Worktree, "gone.txt"));
    assert!(
        not_found(FileSource::Commit(head), "dir"),
        "a tree is not a file"
    );
    for escaping in ["../a.txt", "/etc/hostname", "dir/../a.txt", ""] {
        assert!(not_found(FileSource::Worktree, escaping), "{escaping:?}");
        assert!(
            not_found(FileSource::Commit(head), escaping),
            "{escaping:?}"
        );
    }
    let unknown: Oid = "1111111111111111111111111111111111111111".parse().unwrap();
    assert!(not_found(FileSource::Commit(unknown), "a.txt"));
}

#[test]
fn an_unborn_repository_has_no_index_entries() {
    let repo = TestRepo::script("write a.txt one");
    assert!(matches!(
        open(&repo).read_file(FileSource::Index, BStr::new("a.txt")),
        Err(GitError::NotFound { .. })
    ));
}
