//! Opening repositories and the states the UI explains instead of failing.

use lycoris_git::{OpenError, Repository, RepositoryOptions};
use lycoris_testkit::TestRepo;

use crate::support::env;

fn discover(repo: &TestRepo, path: &std::path::Path) -> Result<Repository, OpenError> {
    Repository::discover_with(
        path,
        RepositoryOptions {
            env: env(repo),
            ..RepositoryOptions::default()
        },
    )
}

#[test]
fn discovers_from_a_subdirectory_and_reports_the_layout() {
    let repo = TestRepo::script("write src/main.rs fn main() {}\ncommit base");
    let opened = discover(&repo, &repo.path().join("src")).unwrap();
    assert_eq!(opened.work_dir(), repo.path());
    assert_eq!(opened.layout().git_dir, repo.path().join(".git"));
    assert_eq!(opened.layout().common_dir, repo.path().join(".git"));
}

#[test]
fn a_linked_worktree_has_its_own_git_dir_and_a_shared_common_dir() {
    let repo = TestRepo::script("write a.txt x\ncommit base");
    let worktree = repo.path().parent().unwrap().join("linked");
    repo.git(&[
        "worktree",
        "add",
        "-q",
        "-b",
        "side",
        worktree.to_str().unwrap(),
    ]);
    let opened = discover(&repo, &worktree).unwrap();
    assert_eq!(opened.work_dir(), worktree);
    assert_eq!(
        opened.layout().git_dir,
        repo.path().join(".git/worktrees/linked")
    );
    assert_eq!(opened.layout().common_dir, repo.path().join(".git"));
}

#[test]
fn a_plain_directory_is_not_a_repository() {
    let repo = TestRepo::new();
    let outside = repo.home();
    let result = discover(&repo, outside);
    assert!(
        matches!(result, Err(OpenError::NotARepository { .. })),
        "{result:?}"
    );
}

#[test]
fn a_missing_path_is_an_io_error() {
    let repo = TestRepo::new();
    let result = discover(&repo, &repo.path().join("does-not-exist"));
    assert!(matches!(result, Err(OpenError::Io { .. })), "{result:?}");
}

#[test]
fn bare_repositories_are_refused() {
    let bare = TestRepo::new_bare();
    let result = discover(&bare, bare.path());
    assert!(matches!(result, Err(OpenError::Bare { .. })), "{result:?}");
}

/// git's own test switch makes it treat every repository as owned by someone else; the engine
/// must refuse the repository exactly when git does.
#[test]
fn a_repository_git_considers_foreign_is_dubious_until_trusted() {
    let repo = TestRepo::script("write a.txt x\ncommit base");
    let foreign = || RepositoryOptions {
        env: env(&repo).with_var("GIT_TEST_ASSUME_DIFFERENT_OWNER", "1"),
        ..RepositoryOptions::default()
    };
    let result = Repository::discover_with(repo.path(), foreign());
    assert!(
        matches!(&result, Err(OpenError::DubiousOwnership { path }) if path == repo.path()),
        "{result:?}"
    );

    let path = repo.path().display().to_string();
    repo.git(&["config", "--global", "--add", "safe.directory", &path]);
    assert!(Repository::discover_with(repo.path(), foreign()).is_ok());
}

#[test]
fn a_file_is_not_a_repository_even_inside_a_work_tree() {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let outside = repo.home().join("notes.txt");
    std::fs::write(&outside, "not a repository").unwrap();
    for file in [repo.path().join("a.txt"), outside] {
        let result = discover(&repo, &file);
        assert!(
            matches!(&result, Err(OpenError::NotARepository { path }) if *path == file),
            "{file:?}: {result:?}"
        );
    }
}

#[test]
fn a_repository_with_sha256_names_is_refused_by_name() {
    let repo = TestRepo::new();
    repo.git(&["init", "-q", "--object-format=sha256", "modern"]);
    let path = repo.path().join("modern");
    let error = discover(&repo, &path).unwrap_err();
    assert!(matches!(error, OpenError::Sha256 { .. }), "{error:?}");
    assert_eq!(
        error.to_string(),
        format!(
            "{} uses SHA-256 object names, which Lycoris cannot read",
            path.display()
        )
    );
}
