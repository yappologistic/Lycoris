//! Creating repositories: the branch, the files, the optional first commit, and refusals.

use std::path::{Path, PathBuf};

use lycoris_git::{GitEnv, InitError, InitFile, InitRequest, Repository};
use lycoris_testkit::TestRepo;

/// Runs the fixture's hermetic git in `dir`.
fn git(fixture: &TestRepo, dir: &Path, args: &[&str]) -> String {
    let mut full = vec!["-C", dir.to_str().unwrap()];
    full.extend_from_slice(args);
    fixture.git(&full)
}

fn file(path: &str, contents: &str) -> InitFile {
    InitFile {
        path: PathBuf::from(path),
        contents: contents.as_bytes().to_vec(),
    }
}

/// A fixture (for its hermetic home and git) and an empty directory outside any repository.
fn scratch() -> (TestRepo, PathBuf, GitEnv) {
    let fixture = TestRepo::new();
    let env = GitEnv::hermetic(fixture.home());
    let dir = fixture.home().join("new");
    std::fs::create_dir(&dir).unwrap();
    (fixture, dir, env)
}

#[test]
fn a_new_repository_has_the_branch_files_and_first_commit() {
    let (fixture, dir, env) = scratch();
    let path = dir.join("project");
    let request = InitRequest {
        default_branch: "trunk".to_owned(),
        files: vec![
            file("README.md", "# Project\n"),
            file(".gitignore", "target/\n"),
            file("docs/guide.md", "nested\n"),
        ],
        first_commit: Some("Initial commit".to_owned()),
    };
    let repo = Repository::init(&path, &request, &env).unwrap();
    assert_eq!(
        repo.head().unwrap().branch_name().map(ToString::to_string),
        Some("trunk".to_owned())
    );
    assert_eq!(
        git(&fixture, &path, &["log", "--format=%s"]),
        "Initial commit\n"
    );
    assert_eq!(
        git(&fixture, &path, &["ls-tree", "-r", "--name-only", "HEAD"]),
        ".gitignore\nREADME.md\ndocs/guide.md\n"
    );
    assert_eq!(git(&fixture, &path, &["status", "--porcelain"]), "");
    assert_eq!(
        std::fs::read(path.join("docs/guide.md")).unwrap(),
        b"nested\n"
    );
}

#[test]
fn without_a_first_commit_the_branch_is_unborn_and_the_files_untracked() {
    let (fixture, dir, env) = scratch();
    let request = InitRequest {
        default_branch: "main".to_owned(),
        files: vec![file("README.md", "hi\n")],
        first_commit: None,
    };
    Repository::init(&dir, &request, &env).unwrap();
    assert_eq!(
        git(&fixture, &dir, &["symbolic-ref", "HEAD"]),
        "refs/heads/main\n"
    );
    assert_eq!(
        git(&fixture, &dir, &["status", "--porcelain"]),
        "?? README.md\n"
    );
}

#[test]
fn a_first_commit_with_no_files_is_empty() {
    let (fixture, dir, env) = scratch();
    let request = InitRequest {
        default_branch: "main".to_owned(),
        files: Vec::new(),
        first_commit: Some("Empty start".to_owned()),
    };
    Repository::init(&dir, &request, &env).unwrap();
    assert_eq!(git(&fixture, &dir, &["ls-tree", "HEAD"]), "");
    assert_eq!(
        git(&fixture, &dir, &["log", "--format=%s"]),
        "Empty start\n"
    );
}

#[test]
fn existing_repositories_bad_branches_and_escaping_paths_are_refused_untouched() {
    let (fixture, dir, env) = scratch();
    let request = |branch: &str, files: Vec<InitFile>| InitRequest {
        default_branch: branch.to_owned(),
        files,
        first_commit: None,
    };
    assert!(matches!(
        Repository::init(fixture.path(), &request("main", Vec::new()), &env),
        Err(InitError::AlreadyARepository { .. })
    ));
    let bare = TestRepo::new_bare();
    assert!(matches!(
        Repository::init(bare.path(), &request("main", Vec::new()), &env),
        Err(InitError::AlreadyARepository { .. })
    ));
    for branch in ["two..dots", "-x", "end/", ""] {
        assert!(
            matches!(
                Repository::init(&dir, &request(branch, Vec::new()), &env),
                Err(InitError::InvalidBranchName { .. })
            ),
            "{branch:?}"
        );
    }
    for path in [
        "../outside.txt",
        "/etc/absolute",
        "a/../../b",
        ".git/config",
    ] {
        assert!(
            matches!(
                Repository::init(&dir, &request("main", vec![file(path, "x")]), &env),
                Err(InitError::InvalidFilePath { .. })
            ),
            "{path}"
        );
    }
    assert_eq!(
        std::fs::read_dir(&dir).unwrap().count(),
        0,
        "nothing was created"
    );
}

#[test]
fn an_existing_file_is_never_overwritten() {
    let (_fixture, dir, env) = scratch();
    std::fs::write(dir.join("README.md"), "mine\n").unwrap();
    let request = InitRequest {
        default_branch: "main".to_owned(),
        files: vec![
            file(".gitignore", "target/\n"),
            file("README.md", "# New\n"),
        ],
        first_commit: Some("Initial commit".to_owned()),
    };
    let error = Repository::init(&dir, &request, &env).unwrap_err();
    assert!(
        matches!(&error, InitError::FileExists { path } if path == Path::new("README.md")),
        "{error:?}"
    );
    assert_eq!(std::fs::read(dir.join("README.md")).unwrap(), b"mine\n");
    assert!(!dir.join(".git").exists(), "refused before git init");
    assert!(
        !dir.join(".gitignore").exists(),
        "refused before any file was written"
    );
}

#[test]
fn a_repository_inside_another_working_tree_is_allowed() {
    let (fixture, _, env) = scratch();
    let inner = fixture.path().join("inner");
    let request = InitRequest {
        default_branch: "main".to_owned(),
        files: Vec::new(),
        first_commit: None,
    };
    let repo = Repository::init(&inner, &request, &env).unwrap();
    assert_eq!(repo.work_dir(), inner);
}
